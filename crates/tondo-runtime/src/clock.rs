//! The virtual clock of `testing.withVirtualTime` (testing 7.9).
//!
//! While a test runs the closure, the clock of the task that calls it and
//! of the tasks it starts is a domain's: `time.now()` reads the domain's
//! instant and timers wait on it. When every task of the domain waits on
//! something only the domain can bring, the domain moves on: it finishes a
//! `settle`, or goes to the next deadline (no further than an `advance`'s
//! target), or, with nothing left that could happen, is the panic `P2003`.
//! A task waiting on the host keeps it where it is.
//!
//! A worker runs one test at a time, so there is at most one domain. Each has a
//! number, which its tasks keep: one that was detached and goes on after its
//! domain ended has the host's clock, and is no part of the next domain.

use super::tasks::{CANCELLED, Claim, Task, Wait, current, deliver_all};
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Timer {
    at: u64,
    sequence: u64,
    wait: Arc<Wait>,
    index: usize,
}

impl PartialEq for Timer {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.sequence) == (other.at, other.sequence)
    }
}

impl Eq for Timer {}

impl PartialOrd for Timer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timer {
    // The earliest first, and among them the first set.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (other.at, other.sequence).cmp(&(self.at, self.sequence))
    }
}

struct Domain {
    number: u32,
    /// The caller resumes its own clock after the closure.
    previous: u32,
    /// Children still alive, whether running or parked.
    children: usize,
    now: u64,
    /// Where its zero lies among the instants of the host's clock, which
    /// deadlines are kept as.
    zero: Instant,
    timers: BinaryHeap<Timer>,
    sequence: u64,
    /// Its tasks that run or can run.
    active: usize,
    /// Waits of its tasks on the host, which the domain cannot bring.
    external: usize,
    /// Calls in registration order. Only an advance has a target.
    waiters: Vec<(Arc<Wait>, Option<u64>)>,
    /// Set while one thread moves the domain on.
    driving: bool,
    automatic: u64,
    explicit: u64,
    settles: u64,
}

/// Only the origin of a deadline's time scale survives the clock. A child
/// may spawn more tasks after the closure, so keep it until the last one
/// ends. No change to a task's size or to the host clock's fast path.
struct Ended {
    number: u32,
    children: usize,
    at: Instant,
    host: Instant,
}

impl Ended {
    fn instant(&self, host: Instant) -> Instant {
        self.at + host.saturating_duration_since(self.host)
    }
}

struct Clocks {
    running: Option<Domain>,
    ended: Vec<Ended>,
}

static DOMAIN: Mutex<Clocks> = Mutex::new(Clocks { running: None, ended: Vec::new() });
/// How many domains there were, which numbers the next.
static DOMAINS: AtomicU32 = AtomicU32::new(0);

fn domain() -> std::sync::MutexGuard<'static, Clocks> {
    DOMAIN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `run` gives for the domain with that number, while it is the one that
/// runs; none for the host's clock.
fn with<R>(number: u32, run: impl FnOnce(&mut Domain) -> R) -> Option<R> {
    if number == 0 {
        return None;
    }
    domain().running.as_mut().filter(|d| d.number == number).map(run)
}

/// The number of the running task's domain, or 0.
fn own() -> u32 {
    unsafe { current().as_ref() }.map_or(0, |task| task.clock)
}

/// The domain's instant, for `time.now()` in one of its tasks.
pub(crate) fn now() -> Option<i64> {
    with(own(), |d| d.now as i64)
}

/// Deadlines stay in their original coordinates. After the closure they
/// count host time from the final instant, even during a later domain.
pub(crate) fn instant(number: u32) -> Option<Instant> {
    if number == 0 {
        return None;
    }
    let clocks = domain();
    if let Some(d) = clocks.running.as_ref().filter(|d| d.number == number) {
        return Some(d.zero + Duration::from_nanos(d.now));
    }
    clocks.ended.iter().find(|d| d.number == number).map(|d| d.instant(super::tasks::clock_now()))
}

/// Sets a timer on the domain's clock; false when the task's clock is the
/// host's.
pub(crate) fn add_timer(nanos: u64, wait: &Arc<Wait>, index: usize) -> bool {
    let set = with(own(), |d| {
        d.sequence += 1;
        let at = d.now.saturating_add(nanos);
        d.timers.push(Timer { at, sequence: d.sequence, wait: wait.clone(), index });
    });
    set.is_some()
}

/// A newly registered task inherits its parent's deadline clock.
pub(crate) fn started(number: u32) {
    if number == 0 {
        return;
    }
    let mut clocks = domain();
    if let Some(d) = clocks.running.as_mut().filter(|d| d.number == number) {
        d.children += 1;
        d.active += 1;
    } else if let Some(d) = clocks.ended.iter_mut().find(|d| d.number == number) {
        d.children += 1;
    }
}

/// A task leaves its clock for good, as distinct from parking.
pub(crate) fn finished(number: u32) {
    if number == 0 {
        return;
    }
    let mut clocks = domain();
    if let Some(d) = clocks.running.as_mut().filter(|d| d.number == number) {
        d.children -= 1;
        d.active -= 1;
        drop(clocks);
        drive(number);
    } else if let Some(i) = clocks.ended.iter().position(|d| d.number == number) {
        clocks.ended[i].children -= 1;
        if clocks.ended[i].children == 0 {
            clocks.ended.swap_remove(i);
        }
    }
}

/// A task of the domain woke.
pub(crate) fn woke(task: *mut Task) {
    with(unsafe { (*task).clock }, |d| d.active += 1);
}

/// `woke` for a task that waits on its thread, which `tells` tells to go on, and gives
/// the task's clock, unless another did: counted as it is told, or the domain might
/// move on, or the task stop again, before. Every such task is told under this lock,
/// one with the host's clock too: it stays where it is, with the clock that `tells`
/// reads, until this one tells it.
pub(crate) fn wakes(tells: impl FnOnce() -> Option<u32>) -> bool {
    let mut domain = domain();
    let Some(number) = tells() else { return false };
    if let Some(d) = domain.running.as_mut().filter(|d| d.number == number) {
        d.active += 1;
    }
    true
}

/// A task of the domain with that number parked or ended: the domain may move
/// on.
pub(crate) fn stopped(number: u32) {
    if with(number, |d| d.active -= 1).is_some() {
        drive(number);
    }
}

/// The running task waits on the host, which keeps its domain where it is
/// until `host_ended` is told the number given here, 0 without a domain.
pub(crate) fn host_begins() -> u32 {
    let number = own();
    host_begins_for(number);
    number
}

/// The clock of a wait that may become the host's later. A detached task
/// of an earlier domain has the host's clock by now.
#[inline(never)]
pub(crate) fn current_domain() -> u32 {
    let number =
        if current().is_null() { super::tasks::kept_if_made().map_or(0, |k| k.pool_clock.get()) } else { own() };
    with(number, |d| d.number).unwrap_or(0)
}

/// Only a wait on an internal pipe can release a long operation's hold.
/// Its other waits, and the rest of the pool's jobs, are still the host's.
pub(crate) fn on_pool<R>(number: u32, job: impl FnOnce() -> R) -> R {
    debug_assert!(current().is_null());
    let saved = super::tasks::kept().pool_clock.replace(number);
    let result = job();
    super::tasks::kept().pool_clock.set(saved);
    result
}

/// The host takes a wait, possibly on a thread other than the task's.
pub(crate) fn host_begins_for(number: u32) {
    with(number, |d| d.external += 1);
}

#[cfg(test)]
pub(crate) fn held() -> bool {
    with(own(), |d| d.external != 0).unwrap()
}

/// The host is done with a wait of that domain.
pub(crate) fn host_ended(number: u32) {
    if with(number, |d| d.external -= 1).is_some() {
        drive(number);
    }
}

/// Moves the domain with that number on while none of its tasks can run. The
/// task it wakes may end it, and start another, before this goes on.
fn drive(number: u32) {
    loop {
        let mut wake: Vec<Claim> = Vec::new();
        {
            let mut guard = domain();
            let Some(d) = guard.running.as_mut().filter(|d| d.number == number) else { return };
            if d.active > 0 || d.external > 0 || d.driving {
                return;
            }
            d.driving = true;
            let next = d.timers.peek().map(|t| t.at);
            // Every settle observes this instant. Otherwise visit a timer
            // before completing advances at the same instant, so that the
            // tasks it wakes run to rest before the callers return.
            let target = d.waiters.iter().filter_map(|(_, target)| *target).min();
            let settles = d.waiters.iter().any(|(_, target)| target.is_none());
            if let Some(at) = next.filter(|&at| !settles && target.is_none_or(|t| at <= t)) {
                if target.is_none() {
                    d.automatic += 1;
                }
                d.now = at;
                while d.timers.peek().is_some_and(|t| t.at == at) {
                    let timer = d.timers.pop().unwrap();
                    wake.extend(timer.wait.claim(timer.index));
                }
            } else if settles || target.is_some() {
                let due = if settles { None } else { target };
                if let Some(at) = due {
                    d.now = at;
                }
                d.waiters.retain(|(wait, target)| {
                    if *target != due {
                        return true;
                    }
                    wake.extend(wait.claim(0));
                    false
                });
                if settles {
                    d.settles += wake.len() as u64;
                } else {
                    d.explicit += wake.len() as u64;
                }
            } else {
                drop(guard);
                deadlock();
                return;
            }
        }
        deliver_all(wake);
        let mut guard = domain();
        let Some(d) = guard.running.as_mut().filter(|d| d.number == number) else { return };
        d.driving = false;
        if d.active > 0 || d.external > 0 {
            return;
        }
    }
}

/// Every task of the domain waits and nothing can wake them (`P2003`).
fn deadlock() {
    let report = "panic[P2003]: test-virtual-time-deadlock: every task waits and no timer or other task of the virtual clock can wake them";
    if !super::testing::terminal(report, None, None) {
        super::console::tell(format!("{report}\n").as_bytes());
    }
    // One that waits below C finds it out on its own thread, and has cleanups too.
    super::tasks::abandon_all(super::PANIC_EXIT_CODE);
}

fn fail(code: u32, message: &str, location: *const super::Str) -> ! {
    super::panic_with(code, message, location)
}

/// The value a `VirtualTime` holds: a count of its copies, and the number of
/// its domain, which it moves while that one runs.
#[repr(C)]
pub struct ClockObject {
    rc: std::sync::atomic::AtomicUsize,
    number: u32,
}

/// Starts a domain for the running task (`P2004` if one is running).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_clock_begin(location: *const super::Str) -> *mut ClockObject {
    let task = current();
    // A task it starts keeps its deadline as the time since `base`, and one of
    // this clock may lie next to its zero, however late it is set.
    super::contexts::base();
    let previous = own();
    let zero = super::tasks::deadline_now(previous);
    let number;
    {
        let mut guard = domain();
        if guard.running.is_some() {
            drop(guard);
            fail(2004, "a virtual clock is already running; one closure of `withVirtualTime` at a time", location);
        }
        number = DOMAINS.fetch_add(1, Ordering::Relaxed) + 1;
        guard.running = Some(Domain {
            number,
            previous,
            children: 0,
            now: 0,
            zero,
            timers: BinaryHeap::new(),
            sequence: 0,
            active: 1,
            external: 0,
            waiters: Vec::new(),
            driving: false,
            automatic: 0,
            explicit: 0,
            settles: 0,
        });
    }
    if !task.is_null() {
        unsafe { (*task).clock = number };
    }
    super::LIVE_OBJECTS.made();
    Box::into_raw(Box::new(ClockObject { rc: std::sync::atomic::AtomicUsize::new(1), number }))
}

/// Ends the domain and reports what it did. What a detached task still waits
/// for has the time it had left, on the host's clock; its `settle` or `advance`
/// is over, as nothing moves this one again.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_clock_end() {
    let task = current();
    let mut clocks = domain();
    if let Some(d) = clocks.running.take() {
        if !task.is_null() {
            unsafe { (*task).clock = d.previous };
        }
        if d.children != 0 {
            clocks.ended.push(Ended {
                number: d.number,
                children: d.children,
                at: d.zero + Duration::from_nanos(d.now),
                host: super::tasks::clock_now(),
            });
        }
        drop(clocks);
        super::testing::virtual_time(d.now, d.automatic, d.explicit, d.settles);
        for timer in d.timers.into_sorted_vec().into_iter().rev() {
            super::tasks::goes_on(Duration::from_nanos(timer.at.saturating_sub(d.now)), timer.wait, timer.index);
        }
        deliver_all(d.waiters.iter().filter_map(|(wait, _)| wait.claim(0)));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_clock_release(clock: *mut ClockObject) {
    if clock.is_null() || unsafe { (*clock).rc.fetch_sub(1, Ordering::Release) } != 1 {
        return;
    }
    std::sync::atomic::fence(Ordering::Acquire);
    drop(unsafe { Box::from_raw(clock) });
    super::LIVE_OBJECTS.gone();
}

/// `clock.settle()`: the other tasks run until each ends or waits on the
/// clock, which does not move.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_clock_settle(clock: *mut ClockObject) {
    wait_for(unsafe { (*clock).number }, None);
}

/// `clock.advance(duration)`: the clock moves to `now + duration`, waking
/// each deadline on the way; `P2005` for a negative duration or one past
/// the clock's range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_clock_advance(clock: *mut ClockObject, nanos: i64, location: *const super::Str) {
    let number = unsafe { (*clock).number };
    let now = with(number, |d| d.now).unwrap_or(0);
    let Some(target) = u64::try_from(nanos).ok().and_then(|n| now.checked_add(n)).filter(|&t| t <= i64::MAX as u64)
    else {
        fail(2005, "the virtual clock cannot move back or past its range", location);
    };
    wait_for(number, Some(target));
}

fn wait_for(number: u32, target: Option<u64>) {
    let wait = Wait::new();
    if with(number, |d| d.waiters.push((wait.clone(), target))).is_none() {
        return;
    }
    if wait.block() == CANCELLED {
        with(number, |d| d.waiters.retain(|(other, _)| !Arc::ptr_eq(other, &wait)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_host_time_after_the_clock_ends_counts_against_the_remaining_limit() {
        let zero = Instant::now();
        for (elapsed, advanced) in [(700, 0), (0, 3_599_000)] {
            let at = zero + Duration::from_millis(advanced);
            let host = zero + Duration::from_millis(elapsed);
            let ended = Ended { number: 1, children: 1, at, host };
            let limit = at + Duration::from_millis(500);
            assert_eq!(limit - ended.instant(host), Duration::from_millis(500));
            assert_eq!(limit - ended.instant(host + Duration::from_millis(200)), Duration::from_millis(300));
            assert_eq!(ended.instant(host + Duration::from_millis(500)), limit);
        }
    }
}
