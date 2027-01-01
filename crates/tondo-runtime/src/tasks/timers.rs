//! Timers: the waits that end at a time, which the monitor sleeps until and
//! fires, as a worker does at its turns where they are due (`foreign::waits`), and
//! those of waits that ended another way, dropped once they are most of them
//! (docs/refactor.md, phase 2).

use super::*;
use std::sync::atomic::AtomicIsize;

/// How many of the queue's timers are of waits that ended another way. Each
/// is counted once its wait ended, by the task that waited, and taken out as
/// the timer goes, which may come first: below zero in between. It only says
/// when to look and what to show, so nothing is ordered by it.
static STALE: AtomicIsize = AtomicIsize::new(0);

/// How many stale timers are left alone, and how many more come between two
/// looks at whether they are most.
const FEW: usize = 64;
const LOOKS: usize = 32;

/// Fires the timers that are due, whose tasks join `runnable`: whether one did.
pub(super) fn fire_timers(queue: &mut Queue) -> bool {
    if queue.timers.is_empty() {
        return false;
    }
    let (now, mut fired) = (clock_now(), false);
    while queue.timers.peek().is_some_and(|t| t.at <= now) {
        fire(queue, |_| fired = true);
    }
    fired
}

/// Fires the next timer, and tells whose wait it ends.
#[inline]
pub(super) fn fire(queue: &mut Queue, ended: impl FnOnce(*mut Task)) {
    let Some(Timer { wait, index, .. }) = queue.timers.pop() else { return };
    if !ends(queue, wait, index, ended) {
        STALE.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Ends `wait` with `index`, unless something else did, and tells whose it is.
#[inline]
pub(super) fn ends(queue: &mut Queue, wait: Arc<Wait>, index: usize, ended: impl FnOnce(*mut Task)) -> bool {
    match wait.claim(index) {
        Some(claim) => {
            // The task holds the wait until the claim is delivered.
            drop(wait);
            let owed = claim.delivered_owing(|task| {
                ended(task);
                queue.runnable.push_back(task);
                Owed::Nothing
            });
            // Where one thread at a time runs the program, this one has the
            // turn, and gives it to a task below C as it looks again: the wake
            // would take the queue's lock, which it holds.
            if exploring().is_none() {
                owed.pay();
            }
            true
        }
        None => false,
    }
}

/// Whether a wait has the next timer, without those before it whose waits
/// ended another way.
pub(super) fn waited(queue: &mut Queue) -> bool {
    while queue.timers.peek().is_some_and(|timer| timer.wait.index() != NONE) {
        fire(queue, |_| ());
    }
    !queue.timers.is_empty()
}

/// Notes `count` timers of the queue whose wait ended another way, and drops
/// those there are once they are most of the timers. The queue's lock is
/// taken only to look, once in `LOOKS`: a wait in a `within` comes here each
/// time.
pub(super) fn timers_ended(count: usize) {
    let before = STALE.fetch_add(count as isize, Ordering::Relaxed).max(0) as usize;
    let stale = before + count;
    if stale > FEW && before / LOOKS != stale / LOOKS {
        drop_stale();
    }
}

#[cold]
#[inline(never)]
fn drop_stale() {
    let mut queue = queue();
    let timers = queue.timers.len();
    if stale_timers() * 2 > timers {
        queue.timers.retain(|t| !t.wait.over());
        STALE.fetch_sub((timers - queue.timers.len()) as isize, Ordering::Relaxed);
    }
}

/// How many timers are of waits that ended another way.
pub(super) fn stale_timers() -> usize {
    STALE.load(Ordering::Relaxed).max(0) as usize
}

/// Whether a timer, of before `until` where it is given, may yet wake a task:
/// one of a wait that goes on, or that was claimed and not delivered, whose
/// task is about to run. One whose wait is over wakes nobody as its time
/// comes, so a program that has only those stands still already. The last of
/// the list, most often the last one set, is asked first, as it answers most
/// looks. Where it does not, the old ones are taken out as they come first,
/// each counted as `fire_timers` counts it, so that the first left answers and
/// none is read twice.
pub(super) fn timer_awaited(queue: &mut Queue, until: Option<Instant>) -> bool {
    let comes = |timer: &Timer| !timer.wait.over() && until.is_none_or(|until| timer.at < until);
    if queue.timers.iter().next_back().is_some_and(comes) {
        return true;
    }
    while queue.timers.peek().is_some_and(|first| first.wait.over()) {
        queue.timers.pop();
        STALE.fetch_sub(1, Ordering::Relaxed);
    }
    queue.timers.peek().is_some_and(comes)
}

/// No timer is left, at the end of a library's runtime.
pub(super) fn no_timers(queue: &mut Queue) {
    queue.timers.clear();
    STALE.store(0, Ordering::Relaxed);
}

/// A timer that the host's clock has from here on, if its wait goes on, whatever the
/// clock of the task that runs: one of a virtual clock that ended, `left` before its
/// time, or of a limit that C held as the program ends (`free_from_c`). That wait was
/// told that its timer is no queue's, so it notes none if it ends another way, and the
/// count of the stale ones is short by one, which only delays a look at them.
pub(crate) fn goes_on(left: Duration, wait: Arc<Wait>, index: usize) {
    if wait.index() == NONE {
        set_timer(left, wait, index);
    }
}

/// Sets a timer that ends `wait` with operation `index` after `delay`. Says
/// whether it is the queue's, which hears of it if the wait ends another way
/// (`timers_ended`), and not a virtual clock's. A condition that runs alone waits
/// for none (`parked`), and one left behind would wake a worker of the run.
#[must_use = "a timer of the queue's is noted when its wait ends another way"]
pub(super) fn add_timer(delay: Duration, wait: Arc<Wait>, index: usize) -> bool {
    if super::orders::runs_alone() {
        return false;
    }
    if crate::clock::add_timer(delay.as_nanos() as u64, &wait, index) {
        return false;
    }
    set_timer(delay, wait, index);
    true
}

/// How long until the deadline that may stop a wait here, if any: the time that the
/// wait has of its own, as a `sleep`'s or a `timeout:`'s, sets a timer only if it
/// ends no later (language 11.17). The monitor, or a worker at its turn, fires what
/// is due while the task is still on its way to look at the deadline
/// (`Wait::parked`), so with a timer for each the later one could win.
pub(super) fn time_to_deadline() -> Duration {
    let task = unsafe { current().as_ref() };
    let nearest = task.and_then(|task| Some((task, task.nearest_to_stop()?)));
    nearest.map_or(Duration::MAX, |(task, level)| {
        task.withins[level].at.saturating_duration_since(super::cancel::deadline_now(task.clock))
    })
}

/// The same on the host's clock, in the queue.
fn set_timer(delay: Duration, wait: Arc<Wait>, index: usize) {
    takes_time();
    super::stalls::here(super::stalls::Point::Sets);
    let mut queue = queue();
    queue.sequence += 1;
    let sequence = queue.sequence;
    let at = clock_now() + delay;
    queue.timers.push(Timer { at, sequence, wait, index });
    // Where one thread at a time runs the program there is no monitor: the one
    // that rests, if any, sleeps until the first, which it reads again.
    if exploring().is_some() {
        return wake_one(queue);
    }
    // The monitor is told of one before what it waits for, which it says under
    // this lock (testing/models/tests/timers.to).
    if queue.monitor_until.is_none_or(|until| at < until) {
        queue.monitor_until = Some(at);
        drop(queue);
        super::foreign::keep_first();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A task under a virtual clock ends the program, and the limit that C held in
    /// another is of the host's: its timer goes in the queue and not on that clock,
    /// which jumps to it as soon as its own tasks wait.
    unsafe extern "C" fn sets_one_beside_a_virtual_clock() -> i32 {
        let clock = crate::clock::tondo_rt_clock_begin(std::ptr::null());
        let (wait, hour) = (Wait::new(), Duration::from_secs(3600));
        goes_on(hour, wait.clone(), DEADLINE);
        let queued = queue().timers.iter().any(|timer| Arc::ptr_eq(&timer.wait, &wait));
        assert!(!add_timer(hour, Wait::new(), DEADLINE), "the task has no virtual clock");
        crate::clock::tondo_rt_clock_end();
        unsafe { crate::clock::tondo_rt_clock_release(clock) };
        i32::from(!queued)
    }

    #[test]
    fn a_timer_that_goes_on_is_the_hosts() {
        if crate::passes_alone("tasks::timers::tests::a_timer_that_goes_on_is_the_hosts", None) {
            assert_eq!(run_main(sets_one_beside_a_virtual_clock), 0, "it went to the virtual clock");
        }
    }

    /// The file that stands while the monitor is held about to park with no end.
    fn parks() -> PathBuf {
        PathBuf::from(crate::config::config().stalls_note.as_ref().unwrap()).join("parks")
    }

    /// A timer that `main` sets after the monitor read the first and before it parks
    /// with no end, where it is held (`stalls::Point::Parks`). Nothing else tells it to
    /// look from there on: `main` enters no C, starts no task, and the one worker rests.
    unsafe extern "C" fn sets_one_as_the_monitor_parks() -> i32 {
        // The checker starts with the workers; and the monitor, which finds nothing to
        // watch.
        start_workers();
        super::super::foreign::watch_busy();
        while !parks().exists() {
            std::thread::yield_now();
        }
        // How many were ever set, and not whether one is there: on a machine that stops the
        // worker for as long as the timer lasts, it fires it itself at its next turn, which
        // may come before a look at the queue.
        let set = queue().sequence;
        let lets_go = std::thread::spawn(move || {
            while queue().sequence == set {
                std::thread::yield_now();
            }
            std::fs::remove_file(parks()).unwrap();
        });
        tondo_rt_sleep(1_000_000);
        lets_go.join().unwrap();
        0
    }

    static WAITS: Mutex<Vec<Arc<Wait>>> = Mutex::new(Vec::new());
    static GONE_ON: AtomicUsize = AtomicUsize::new(0);

    /// Waits for its timer, and then computes until both of the two have gone on. The
    /// first lets the monitor go, with nothing left to fire.
    unsafe extern "C" fn goes_on_and_computes(_: *mut u8) {
        let wait = Wait::new();
        WAITS.lock().unwrap().push(wait.clone());
        wait.block();
        if GONE_ON.fetch_add(1, Ordering::SeqCst) == 0 {
            std::fs::remove_file(parks()).unwrap();
        }
        while GONE_ON.load(Ordering::SeqCst) < 2 {
            std::thread::yield_now();
        }
    }

    /// The two wait, `main` computes until the timers it set for them are due, and the
    /// monitor, about to park, has not looked again: the one worker fires both at its
    /// turn, and the task it takes never ends unless the other goes on.
    unsafe extern "C" fn leaves_one_of_two_that_it_fires() -> i32 {
        let joins = [(); 2].map(|()| {
            let body = crate::tondo_rt_fn_new(goes_on_and_computes as *const u8, 0, None, None);
            unsafe { tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) }
        });
        while WAITS.lock().unwrap().len() < 2 {
            super::super::cancel::give_way_to_waiting(current());
        }
        while !parks().exists() {
            std::thread::yield_now();
        }
        for wait in WAITS.lock().unwrap().drain(..) {
            assert!(add_timer(Duration::from_millis(1), wait, 0));
        }
        let due = queue().timers.iter().map(|timer| timer.at).max().unwrap();
        while clock_now() < due {
            std::thread::yield_now();
        }
        for join in joins {
            unsafe {
                tondo_rt_join_wait(join, std::ptr::null_mut());
                tondo_rt_join_release(join);
            }
        }
        // A join can return before its task leaves the registry. While
        // another task still runs on the first thread, main may end the
        // process from a different thread, before the test harness returns.
        while live_tasks() > 1 {
            std::thread::yield_now();
        }
        0
    }

    /// Who sets it leaves a word that ends that park at once (`foreign::keep_first`,
    /// testing/models/tests/timers.to). Were it lost, the program would wait for good,
    /// and the checker would end it.
    #[test]
    fn a_timer_set_as_the_monitor_parks_fires() {
        if crate::passes_alone("tasks::timers::tests::a_timer_set_as_the_monitor_parks_fires", None) {
            held_as_the_monitor_parks(sets_one_as_the_monitor_parks);
        }
    }

    /// The two of the timers that a worker fires at its turn: it takes one and leaves the
    /// other to nobody at rest, so it tells the monitor, which has nothing to fire and
    /// would park again. The checker would end the program.
    #[test]
    fn a_task_left_by_who_fired_its_timer_is_told_of() {
        if crate::passes_alone("tasks::timers::tests::a_task_left_by_who_fired_its_timer_is_told_of", None) {
            held_as_the_monitor_parks(leaves_one_of_two_that_it_fires);
        }
    }

    /// Runs `main` with one worker, the checker, and the monitor held the first time it
    /// is about to park with no end.
    fn held_as_the_monitor_parks(main: unsafe extern "C" fn() -> i32) {
        let dir = std::env::temp_dir().join(format!("tondo-parks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let set = |name: &str, value: &std::ffi::OsStr| unsafe { std::env::set_var(name, value) };
        set("TONDO_WORKERS", "1".as_ref());
        set("TONDO_CHECK_SCHEDULER", "1".as_ref());
        set("TONDO_RT_STALLS_HOLD", "parks 1".as_ref());
        set("TONDO_RT_STALLS_NOTE", dir.as_os_str());
        let status = run_main(main);
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(status, 0);
    }
}
