//! Cancellation: whether a task is cancelled or past its deadline, `within`
//! and `defer`, the checks compiled code makes, and cancelling a task by its id
//! (docs/refactor.md, phase 2).

use super::*;

/// Whether the current task has to stop: it is cancelled, past a deadline or
/// alarmed by a `recover`, whose panic nothing holds.
pub(crate) fn cancelled() -> bool {
    unsafe { current().as_ref() }.is_some_and(must_stop)
}

/// Whether the current task itself is cancelled, not only past a deadline
/// or alarmed by a `recover`.
pub(crate) fn cancelled_itself() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.cancelled.load(Ordering::Acquire))
}

/// Whether a task's waits end at once: it is cancelled, but for those of a
/// `within` its cleanup entered, or a deadline of its passed (11.15). Where
/// a `defer` of it is cut short, that one's end too, inside a `within`.
pub(super) fn halted(task: &Task) -> bool {
    halted_itself(task) || (task.alarm.load(Ordering::Acquire) && task.grace.is_none())
}

/// `halted`, by a cancel or a deadline.
fn halted_itself(task: &Task) -> bool {
    task.expired || (task.cancelled.load(Ordering::Acquire) && (task.grace.is_none() || task.is_cut()))
}

/// Whether a task whose waits end at once also has to stop where it waits for
/// nothing, and to cancel the tasks that it lets go of. Not where all that ends
/// them is a panic that a call of C holds (`panics::held_by_c`), as in a
/// `defer`: the task was not cancelled, and gives C what it asked for.
fn must_stop(task: &Task) -> bool {
    halted(task) && !only_held(task)
}

/// Whether all that ends the waits of the task is a panic that a call of C
/// holds. Never asked under the lock of its wait, which whoever gives a panic to
/// a `recover` takes after the one that this takes.
pub(super) fn only_held(task: &Task) -> bool {
    !halted_itself(task) && crate::panics::held_by_c(task)
}

/// A `within` that a task runs (11.17).
pub(crate) struct Within {
    /// The deadline that holds, the nearest, and the index among the task's
    /// of the block that set it.
    pub(crate) at: Instant,
    pub(crate) setter: usize,
    /// That deadline in the system's clock, once asked (`past_deadline`).
    pub(crate) system: u64,
    /// When it gave the task its grace: how many `defer`s ran, and the grace
    /// there was, which comes back as it ends.
    gave: Option<(u32, Option<usize>)>,
    /// How many cleanups the task had registered as it entered it: those
    /// are outside it, and later ones inside.
    cleanups: usize,
}

impl Within {
    pub(crate) fn new(at: Instant, setter: usize, system: u64) -> Within {
        Within { at, setter, system, gave: None, cleanups: 0 }
    }

    /// Whether a cleanup entered it and has its time.
    pub(super) fn gives(&self) -> bool {
        self.gave.is_some()
    }
}

/// A `within` starts at `level` among the task's: in a `defer`, its waits
/// go on until its deadline, whether the task is cancelled by now or while
/// they wait. In a `defer` that runs inside the `within` of another, it
/// takes that one's grace, as what is between them no longer ends its waits.
pub(crate) fn within_starts(task: &mut Task, level: usize) {
    task.withins[level].cleanups = task.cleanups.len();
    let gave = |level: usize| task.withins[level].gave.map_or(0, |(deferring, _)| deferring);
    if task.deferring > task.grace.map_or(0, gave) {
        task.withins[level].gave = Some((task.deferring, task.grace));
        task.grace = Some(level);
        // Code that enters it was not cut short: what a `recover` ended was.
        task.cut &= !1;
        graces::say(task);
    }
}

/// Whether the running task is in a `defer`, and in no `within` that one
/// entered, whose deadline would say how long the cleanup may take: work that
/// a cancel could stop is then done whole.
pub(crate) fn cleans_whole() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.deferring > 0 && task.grace.is_none())
}

/// The `within` at `level` ended, and the grace it gave with it.
pub(crate) fn within_ends(task: &mut Task, level: usize) {
    if let Some((_, former)) = task.withins.get_mut(level).and_then(|within| within.gave.take()) {
        task.grace = former;
        graces::say(task);
    }
}

/// A panic that nothing recovers left the `within`s that the cleanup it
/// runs next is outside of, whose frames never return: they end here, as
/// where one unwinds through them, and hold no time of that cleanup.
pub(super) fn withins_left() {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    while task.withins.last().is_some_and(|within| within.cleanups > task.cleanups.len()) {
        crate::contexts::tondo_rt_within_leave();
    }
}

/// Whether an operation that may wait ends at once without being done: in
/// a cancelled task, but not in its `defer`s, nor while C holds the panic that
/// stops it. Those do what needs no wait, and `Wait::block` ends their waits at
/// once (11.15).
#[inline(always)]
pub(crate) fn stops() -> bool {
    // Nearly always nothing asks for attention, as exploring orders does, and
    // the running task, which costs a call to find, is not read.
    attended() && stops_apart(current())
}

/// `stops` with a lock of the runtime's held, where no other task may come.
pub(super) fn stops_here() -> bool {
    attended() && stops_as_it_is(current())
}

/// `stops`, before a call that brings something or takes a turn, as a read or
/// a connect, by which it is not made (11.15): what it would bring stays for
/// who reads next. The task then ends as one whose wait was cut, and the call
/// gives back nothing.
#[inline]
pub(crate) fn refused() -> bool {
    attended() && refused_apart()
}

/// Out of line, as nearly no call comes here: in place it had each event of
/// JSON save two registers more.
#[cold]
#[inline(never)]
fn refused_apart() -> bool {
    let stops = stops();
    if stops {
        crate::panics::start_noted();
    }
    stops
}

/// Out of line as `refused_apart`: in place it was too much to have in each
/// send and receive, which called `stops` to read that nothing asks.
#[cold]
#[inline(never)]
fn stops_apart(task: *mut Task) -> bool {
    asks();
    stops_as_it_is(task)
}

fn stops_as_it_is(task: *mut Task) -> bool {
    unsafe { task.as_ref() }.is_some_and(|task| task.deferring == 0 && must_stop(task))
}

/// A wait of the running task ends with nothing to give, or a turn of a loop
/// that waits (`tasks.checkpoint()`, `sync::changed_nothing`): whether the
/// panic of a task of a `recover` may be why, for the check that comes next
/// (`panics::take_alarm`). Never of a wait for a task let go of, which one that
/// C holds does not end: the panic of a `recover` on this side of C goes on with
/// no mark.
pub(crate) fn ends_early(task: &mut Task) {
    task.ended_early |= !task.lets_go && task.alarm.load(Ordering::Acquire);
}

/// A wait of the running task ended with nothing to give. In a `defer` the
/// code that waited unwinds to it, unless what ended the wait comes from
/// inside the `defer` and goes only that far: the panic of a task of a
/// `recover` there, or the deadline of a `within`.
pub(super) fn cuts(task: &mut Task) {
    if task.lets_go && only_held(task) {
        return;
    }
    ends_early(task);
    if task.deferring == 0 {
        return;
    }
    let around = task.grace.is_none() && (task.cancelled.load(Ordering::Acquire) || task.expired);
    if around || crate::panics::alarmed_around(task) {
        task.cut |= 1;
    }
}

/// Whether all that ends the waits of the running task is a panic that a call of
/// C holds: a wait of `finish_owned` goes on then.
pub(super) fn only_held_here() -> bool {
    unsafe { current().as_ref() }.is_some_and(only_held)
}

impl Task {
    /// Whether the cancel ended a wait of the innermost `defer` that runs, or
    /// of the task's code outside of any.
    pub(crate) fn is_cut(&self) -> bool {
        self.cut & 1 != 0
    }
}

/// A `defer` starts to run.
pub(crate) fn defer_starts() {
    if let Some(task) = unsafe { current().as_mut() } {
        task.deferring += 1;
        task.cut <<= 1;
    }
}

/// What a tool had the running task run, started as a `defer`, ended: whether a
/// cancel ended a wait of it. The task goes on as it was.
pub(crate) fn tools_code_ends(task: &mut Task) -> bool {
    let cut = task.is_cut() && task.cancelled.load(Ordering::Acquire);
    task.deferring -= 1;
    task.cut >>= 1;
    cut
}

/// Whether the running task runs a `defer`, or is part of one.
pub(crate) fn in_defer() -> bool {
    in_cleanup(unsafe { current().as_ref() })
}

pub(super) fn in_cleanup(task: Option<&Task>) -> bool {
    task.is_some_and(|task| task.deferring > 0 || task.cleaning)
}

/// The `defer` ended, however it did: the code that ran it goes on. The wait
/// that the cancel ended in it, as that of a `close`, was the function's too:
/// outside of any other `defer`, the task stops as that one returns, also when
/// it only gives something out (`tondo_rt_cancelled_in_wait`). What a passed
/// deadline or the panic of a `recover`'s task cut is over with the `within` or
/// the `recover`: that mark does not reach a cancel that comes later.
pub(crate) fn defer_ends() {
    if let Some(task) = unsafe { current().as_mut() } {
        let cut = task.is_cut() && task.cancelled.load(Ordering::Acquire);
        task.deferring = task.deferring.saturating_sub(1);
        task.cut >>= 1;
        task.cut |= u64::from(cut && task.deferring == 0);
    }
}

/// A function that unwinds because its task is cancelled returns: inside
/// a `defer`, its caller unwinds too, up to the `defer`. Outside one the
/// whole task does, which ends with no value.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancel_return() {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    super::super::panics::cancel_returns(task);
    if task.deferring > 0 {
        task.cut |= 1;
    } else if let Some(join) = unsafe { task.join.as_mut() } {
        join.empty = join.size > 0;
    }
}

/// The running task waited for one that ended with no value: the wait ends
/// as one a cancellation ended, also under the grace of a `within`, so the
/// `defer` it is in ends there (11.15); a `within` around that `defer`, in
/// another, keeps its time. As a rule this task is cancelled too, or is
/// about to be, by the end of the program or of a library's runtime. One
/// that is not, as a task a `defer` started since, or one whose task was
/// cancelled by its number, is cancelled here: the code after the wait has
/// no value to go on with. Where that is a tool's, only it ends.
#[cold]
pub(crate) fn given_nothing() {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    if task.is_showing(EVALUATES) {
        return crate::panics::evaluated_fails(task, "it waits for a task that ended with no value".into());
    }
    if !task.cancelled.load(Ordering::Acquire) {
        unsafe { cancel_always(task) };
    }
    task.cut |= u64::from(task.deferring > 0);
}

/// The standard library has detached a task that what the caller does next
/// depends on, as the one that serves a server's connections. In the last round
/// of the end, which leaves it out (11.11), the caller ends at its next
/// checkpoint as a wait cut short does, rather than wait for what nobody does
/// or take what did not happen for done.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_needs_detached() {
    if ending::leaves_out() {
        given_nothing();
    }
}

/// Checked by compiled code after every call that may wait: a cancelled
/// task unwinds from there. While exploring orders, the task gives way
/// there too.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancelled() -> u8 {
    safe_point();
    if exploring().is_some() {
        gives_way_there(crate::race::on());
    }
    let Some(task) = (unsafe { current().as_ref() }) else { return 0 };
    // In a `defer`, only after a wait that ended at once.
    if task.cancelled.load(Ordering::Acquire) && (task.is_cut() || (task.grace.is_none() && task.deferring == 0)) {
        return 1;
    }
    // A panic unwinds to a `recover` (language 15.9).
    if task.unwinding.is_some() {
        return 3;
    }
    // The statement starts again.
    if starts_again(task) { 2 } else { 0 }
}

/// A run that explores orders, `every`, asks in a step of its own; a recorded
/// one, or its replay, whose order is one, gives way alone.
#[cold]
#[inline(never)]
fn gives_way_there(every: bool) {
    match every {
        true => asks(),
        false => give_way(),
    }
}

/// Whether a live build's reload ended a wait of the running task, `task`,
/// whose mark this takes.
fn starts_again(task: &Task) -> bool {
    // Read first: a swap at every call would cost more than the call.
    let again = task.again.load(Ordering::Relaxed) && task.again.swap(false, Ordering::AcqRel);
    if again {
        attend(false);
    }
    again
}

/// The same for a wait of the runtime's own, which it then makes again.
pub(super) fn reload_ended_it() -> bool {
    unsafe { current().as_ref() }.is_some_and(starts_again)
}

/// Checked by compiled code after a call that only gives something out, as a
/// write: a cancelled task unwinds from there only when the call had to wait
/// and the cancel ended that wait (11.15), which `start_noted` marked, or
/// `cuts` in a `defer`. A reload's mark stays for the next check that may start
/// its statement again.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancelled_in_wait() -> u8 {
    let Some(task) = (unsafe { current().as_ref() }) else { return 0 };
    u8::from(task.is_cut() && task.cancelled.load(Ordering::Acquire))
}

/// What a checkpoint must see to, which compiled code reads beside the
/// count of reasons to ask: until a bit is set, a checkpoint asks the
/// runtime only when something else does.
#[unsafe(export_name = "tondo_rt_checkpoint_asks")]
pub static CHECKPOINT_ASKS: AtomicU32 = AtomicU32::new(0);
/// The program entered a `within` with a deadline, which a checkpoint must
/// compare with the clock. Set once, never cleared.
const DEADLINES: u32 = 1;
/// A worker is held by one task while tasks wait for one: the first task
/// to ask gives its worker away. Set by the monitor, swapped off by it.
pub(super) const GIVE_WAY: u32 = 2;

/// A `within` with a deadline starts: a load each time, a write the first.
pub(crate) fn deadline_entered() {
    if CHECKPOINT_ASKS.load(Ordering::Relaxed) & DEADLINES == 0 {
        CHECKPOINT_ASKS.fetch_or(DEADLINES, Ordering::Relaxed);
    }
}

/// Nanoseconds of the system's monotonic clock, exactly or as of its last
/// tick: the coarse reading costs a fourth of the exact one and is never
/// ahead of it.
pub(super) fn monotonic(coarse: bool) -> u64 {
    #[cfg(target_os = "macos")]
    let clock = if coarse { libc::CLOCK_UPTIME_RAW_APPROX } else { libc::CLOCK_UPTIME_RAW };
    #[cfg(not(target_os = "macos"))]
    let clock = if coarse { libc::CLOCK_MONOTONIC_COARSE } else { libc::CLOCK_MONOTONIC };
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(clock, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// Now, by the clock that a task's deadlines are of, whose number it keeps: a
/// test's virtual one, whatever real time passes (testing 7.9), or the host's.
pub(crate) fn deadline_now(clock: u32) -> Instant {
    crate::clock::instant(clock).unwrap_or_else(clock_now)
}

/// Whether a deadline of the block the task runs has passed. The first
/// time a `within` is asked, its deadline is read in the system's clock,
/// whose coarse reading answers after that: a deadline is seen at most a
/// tick of that clock late, never early, a tick being 1 to 10 ms on Linux
/// by how its kernel was built, and a few at most on macOS. A run given its
/// choices moves its clock itself, which only the exact reading follows, and
/// so does a test's virtual clock.
fn past_deadline(task: &mut Task) -> bool {
    if task.expired {
        return true;
    }
    let Some(entry) = task.withins.last_mut() else { return false };
    if task.clock != 0 || ahead() != 0 {
        return deadline_now(task.clock) >= entry.at;
    }
    if entry.system == 0 {
        let now = Instant::now();
        // Asked first past it: past, without the coarse clock, which may
        // lag the exact one by a tick and so see it a tick after the ask.
        if entry.at <= now {
            return true;
        }
        entry.system = monotonic(false) + entry.at.saturating_duration_since(now).as_nanos() as u64;
    }
    monotonic(true) >= entry.system
}

/// `tasks.checkpoint()`, in a program that entered a deadline or when the
/// runtime is asked something (11.15): a deadline of the running task that
/// passed while it computed unwinds it to its `within`, at the check for a
/// panic that follows, as a wait would have seen it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_checkpoint() {
    let task = current();
    if task.is_null() {
        return;
    }
    // A worker held while tasks wait: this task gives its own away, once
    // for each time the monitor asks, unless frames of C on its stack keep
    // it on its thread, or one worker runs the tasks in the order given. Nor
    // on a thread with no slot, none of which the monitor judges held: the
    // host's of a call into a library is no worker and takes no task after
    // this one, which nobody would be told to run; nor from a condition that runs
    // alone. The ask stays for another.
    if CHECKPOINT_ASKS.load(Ordering::Relaxed) & GIVE_WAY != 0
        && exploring().is_none()
        && !stays(task)
        && unsafe { !(*task).is_showing(ALONE) }
        && own_next().is_some()
        && CHECKPOINT_ASKS.fetch_and(!GIVE_WAY, Ordering::SeqCst) & GIVE_WAY != 0
    {
        give_way_to_waiting(task);
    }
    let task = unsafe { &mut *task };
    if !task.expired && past_deadline(task) {
        expire(task);
    }
    ends_early(task);
}

/// Switches the running task out to its worker, as a wait does, to run
/// again behind the tasks that wait for a worker (`run`).
#[inline(never)]
fn give_way_to_waiting(task: *mut Task) {
    crate::diagnostics::TASKS_YIELDS.add(1);
    worker(|w| w.yielded.set(true));
    unsafe { switch(&mut (*task).sp, *home()) };
}

/// `tasks.cancelled()`: whether the running task was cancelled, or a
/// deadline of the block it runs passed; not a panic its `recover` passes
/// on, which is no cancel (11.15).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_cancelled() -> u8 {
    // A cancel asks for attention before it marks its task, and so does a run
    // that explores orders: with none, only a deadline can have passed.
    if !attended() && CHECKPOINT_ASKS.load(Ordering::Relaxed) & DEADLINES == 0 {
        return 0;
    }
    asks();
    let Some(task) = (unsafe { current().as_mut() }) else { return 0 };
    u8::from(task.cancelled.load(Ordering::Acquire) || past_deadline(task))
}

/// Cancels the task numbered `id` if it is still alive, as a client that
/// went away cancels the task that answers it. Its number is never reused,
/// and while the set of tasks is locked none of them is freed.
pub(crate) fn cancel_by_id(id: u64) {
    let alive = tasks();
    for &task in alive.iter() {
        let task = task as *mut Task;
        if unsafe { (*task).id == id && !(*task).finished } {
            unsafe { cancel_task(task) };
            return;
        }
    }
}

/// Cancels a running task, unless its own panic ends the program: it unwinds
/// already, and only the time that the program has left bounds its cleanups
/// (11.11), whoever cancels it: the end of the program, that of the function
/// that started it, or a cleanup of another task, which waits for it.
pub(super) unsafe fn cancel_task(task: *mut Task) {
    if unsafe { !(*task).ends.load(Ordering::SeqCst) } {
        unsafe { cancel_always(task) };
    }
}

/// Cancels a running task: marks it and ends the wait it is blocked in,
/// unless a `within` its cleanup entered gives that wait until its deadline
/// (11.15), as when the end of `main` cancels a detached task again.
pub(super) unsafe fn cancel_always(task: *mut Task) {
    unsafe {
        let t = &mut *task;
        // Attention first: a task that sees itself cancelled, as a lock
        // that returns at once without its guard, unwinds only if compiled
        // code then calls `tondo_rt_cancelled`.
        attend(true);
        if t.cancelled.swap(true, Ordering::SeqCst) {
            attend(false);
        }
        // Every step of a task is one that this could come before.
        touch_task(t);
        lock_unseen(&t.waiting_lock);
        // Its grace is read only while it waits, which it leaves only under
        // this lock.
        let woken = match t.waiting.is_null() || t.grace.is_some() {
            true => None,
            false => (*t.waiting).claim(CANCELLED),
        };
        unlock(&t.waiting_lock);
        deliver_all(woken);
    }
}

/// Stops `task`, which runs a `recover` a task of which ended with a panic
/// (language 15.9), as soon as it can: its wait ends as a cancellation's
/// would, and it unwinds from there. Called while it runs the `recover`;
/// `within` is how many `within` blocks it ran as it entered it: the grace
/// of a cleanup's `within` entered after that, inside the `recover`, holds
/// the panic (11.15).
pub(crate) unsafe fn alarm(task: *mut Task, within: usize) {
    unsafe {
        let t = &mut *task;
        if !t.alarm.swap(true, Ordering::SeqCst) {
            attend(true);
        }
        touch_task(t);
        lock_unseen(&t.waiting_lock);
        // A task sets its grace before it waits, so a wait read here was
        // made under the grace read with it. Without a wait the task runs,
        // and may be setting its grace: it is read only once the task is
        // seen waiting, which it leaves only under this lock.
        let woken = if t.waiting.is_null() || t.grace.is_some_and(|level| within <= level) {
            None
        } else {
            (*t.waiting).claim(CANCELLED)
        };
        unlock(&t.waiting_lock);
        deliver_all(woken);
    }
}
