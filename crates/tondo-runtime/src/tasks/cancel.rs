//! Cancellation: whether a task is cancelled or past its deadline, `within`
//! and `defer`, the checks compiled code makes, and cancelling a task by its id
//! (docs/refactor.md, phase 2).

use super::*;

/// Whether the current task has to stop: it is cancelled, past a deadline or
/// alarmed by a `recover`, whose panic nothing holds.
pub(crate) fn cancelled() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.is_told() || task.stops_at(Place::Release, None).is_some())
}

/// Whether the current task itself is cancelled, not only past a deadline
/// or alarmed by a `recover`.
pub(crate) fn cancelled_itself() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.cancelled.load(Ordering::Acquire))
}

/// A `within` that a task runs (11.17).
pub(crate) struct Within {
    /// Its own deadline, whatever others there are around it (`Task::nearest`).
    pub(crate) at: Instant,
    /// That deadline in the system's clock, once asked (`past`).
    system: u64,
    /// How many cleanups the task had registered as it entered it: those
    /// are outside it, and later ones inside.
    cleanups: usize,
}

/// Only calls that can take something ask for this count. An open deadline
/// does not make compiled code call the runtime after every call, as raising
/// ATTENTION would. The task that checks has entered its own blocks already.
static WITHINS: AtomicUsize = AtomicUsize::new(0);

impl Drop for Within {
    fn drop(&mut self) {
        WITHINS.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Within {
    fn new(at: Instant, cleanups: usize) -> Within {
        WITHINS.fetch_add(1, Ordering::Relaxed);
        Within { at, system: 0, cleanups }
    }
}

/// A `within` of the task starts, with its deadline: in a `defer`, its waits go on until
/// its deadline, whether the task is cancelled by now or while they wait. In a
/// `defer` that runs inside the `within` of another, it is that one's time that
/// goes on, as what is between them no longer ends its waits (`stop_for`).
#[inline]
pub(crate) fn within_starts(task: &mut Task, at: Instant) {
    task.withins.push(Within::new(at, task.cleanups.len()));
    if task.blocks.enter_within() {
        // Code that enters it was not cut short: what a `recover` ended was.
        task.blocks.cuts(false);
        graces::say(task);
    }
}

/// Whether the running task is in a `defer`, and in no `within` that one
/// entered, whose deadline would say how long the cleanup may take: work that
/// a cancel could stop is then done whole.
pub(crate) fn cleans_whole() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.blocks.runs_defer() && task.blocks.own_time().is_none())
}

/// The innermost `within` of the task ended, and with it the time that it gave to
/// its cleanup.
#[inline]
pub(crate) fn within_ends(task: &mut Task) {
    if task.withins.pop().is_some() && task.blocks.leave_within() {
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

/// Whether the call must ask its task before taking a value or a turn.
#[inline(always)]
pub(crate) fn may_stop() -> bool {
    ATTENTION.load(Ordering::Relaxed) as usize | WITHINS.load(Ordering::Relaxed) != 0
}

/// Whether an operation that may wait ends at once without being done: in
/// a cancelled task or past its deadline, but not while a cleanup or C
/// holds the reason. Those do what needs no wait, and `Wait::block` ends their waits at
/// once (11.15).
#[inline(always)]
pub(crate) fn stops() -> bool {
    // Nearly always nothing asks for attention, as exploring orders does, and
    // the running task, which costs a call to find, is not read.
    may_stop() && stops_apart(current(), Place::Before)
}

/// `stops` with a lock of the runtime's held, where no other task may come.
pub(super) fn stops_here() -> bool {
    may_stop() && stops_as_it_is(current(), Place::Before)
}

/// `stops`, before a call that brings something or takes a turn, as a read or
/// a connect, by which it is not made (11.15): what it would bring stays for
/// who reads next. The task then ends as one whose wait was cut, and the call
/// gives back nothing. So does one of a breakpoint's condition where the run is
/// recorded or replayed, before it takes what the program had.
#[inline]
pub(crate) fn refused() -> bool {
    may_stop() && (crate::panics::alone_cannot("waits") || refused_apart(Place::Before))
}

/// `refused`, for a call that may be of what is in memory, or that says itself what a
/// condition cannot do.
#[inline]
pub(crate) fn refused_if_told() -> bool {
    may_stop() && refused_apart(Place::Before)
}

/// The next piece of a value the same call has already started reading.
/// A deadline may still cut a wait, but leaves a ready value to its caller.
#[inline]
pub(crate) fn refused_midway() -> bool {
    attended() && refused_apart(Place::Brought)
}

/// Out of line, as nearly no call comes here: in place it had each event of
/// JSON save two registers more.
#[cold]
#[inline(never)]
fn refused_apart(place: Place) -> bool {
    let stops = stops_apart(current(), place);
    if stops {
        crate::panics::start_noted();
    }
    stops
}

/// Out of line as `refused_apart`: in place it was too much to have in each
/// send and receive, which called `stops` to read that nothing asks.
#[cold]
#[inline(never)]
fn stops_apart(task: *mut Task, place: Place) -> bool {
    asks();
    stops_as_it_is(task, place)
}

#[inline]
fn stops_as_it_is(task: *mut Task, place: Place) -> bool {
    let Some(running) = (unsafe { task.as_ref() }) else { return false };
    // A ready call may never park. Ask before it takes anything, while it
    // can still leave the value for the next caller (11.15 and 11.17).
    let late = if place == Place::Before && !running.withins.is_empty() { late_now(running) } else { None };
    if late.is_none() && running.told.is_none() && !running.is_asked() {
        return false;
    }
    stop_before_call(unsafe { &mut *task }, place, late)
}

/// A coarse tick, as at a checkpoint, could take a value even after
/// time.remaining() reported zero.
#[inline(never)]
fn late_now(task: &Task) -> Option<usize> {
    let level = task.nearest_to_stop()?;
    let now = if task.clock == 0 && ahead() == 0 { Instant::now() } else { deadline_now(task.clock) };
    (now >= task.withins[level].at).then_some(level)
}

#[cold]
#[inline(never)]
fn stop_before_call(task: &mut Task, place: Place, late: Option<usize>) -> bool {
    if task.is_told() && !task.blocks.runs_defer() {
        return true;
    }
    let Some(stop) = task.stops_at(place, late) else { return false };
    // A cancellation or a panic is already visible to start_noted. A
    // deadline needs the block to unwind to, just as after a cut wait.
    if matches!(stop.reason, Reason::Deadline(_)) {
        task.is_told_to(stop);
    }
    true
}

impl Task {
    /// Whether the cancel ended a wait of the innermost `defer` that runs, or
    /// of the task's code outside of any.
    pub(crate) fn is_cut(&self) -> bool {
        self.blocks.is_cut().unwrap_or(self.cut)
    }

    /// The cancel ended one there.
    pub(crate) fn is_cut_short(&mut self) {
        if !self.blocks.cuts(true) {
            self.cut = true;
        }
    }
}

/// A `defer` starts to run.
#[inline]
pub(crate) fn defer_starts() {
    if let Some(task) = unsafe { current().as_mut() } {
        task.blocks.enter(Block::Defer(false));
    }
}

/// What a tool had the running task run, started as a `defer`, ended: whether a
/// cancel ended a wait of it. The task goes on as it was.
pub(crate) fn tools_code_ends(task: &mut Task) -> bool {
    let cut = task.is_cut() && task.cancelled.load(Ordering::Acquire);
    task.blocks.leave_defer();
    cut
}

/// Whether the running task runs a `defer`, or is part of one.
pub(crate) fn in_defer() -> bool {
    in_cleanup(unsafe { current().as_ref() })
}

pub(super) fn in_cleanup(task: Option<&Task>) -> bool {
    task.is_some_and(|task| task.blocks.runs_defer() || task.cleaning)
}

/// The `defer` ended, however it did: the code that ran it goes on. The wait
/// that the cancel ended in it, as that of a `close`, was the function's too:
/// outside of any other `defer`, the task stops as that one returns, also when
/// it only gives something out (`tondo_rt_cancelled_in_wait`). What a passed
/// deadline or the panic of a `recover`'s task cut is over with the `within` or
/// the `recover`: that mark does not reach a cancel that comes later.
pub(crate) fn defer_ends() {
    if let Some(task) = unsafe { current().as_mut() } {
        let cut = task.blocks.leave_defer() == Some(true) && task.cancelled.load(Ordering::Acquire);
        if cut {
            task.cut |= !task.blocks.runs_defer();
        }
    }
}

/// A function that unwinds because its task is cancelled returns: inside
/// a `defer`, its caller unwinds too, up to the `defer`. Outside one the
/// whole task does, which ends with no value.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancel_return() {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    super::super::panics::cancel_returns(task);
    if task.blocks.runs_defer() {
        task.is_cut_short();
    } else if let Some(join) = unsafe { task.join.as_mut() } {
        join.empty = join.size > 0;
    }
}

/// The running task waited for one that ended with no value: the wait ends
/// as one a cancellation ended, also inside a `within` of a cleanup, so the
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
    // Also in a function that C called, which holds a cancel.
    task.is_cut_short();
}

/// The standard library has detached a task that what the caller does next
/// depends on, as the one that serves a server's connections. In the last round
/// of the end, which leaves it out (11.11), the caller ends here as a wait cut
/// short does (`hir::ENDS_ITS_TASK`), rather than wait for what nobody does or
/// take what did not happen for done. For no other reason: what it gives next,
/// as a server, would be lost.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_needs_detached() {
    if ending::leaves_out() {
        given_nothing();
    }
}

/// Checked by compiled code after every call that may wait, or that calls a
/// function value: a cancelled task unwinds from there if a wait of it was cut or
/// a call not made, or once it passed enough of these checks (`cancel_stops`).
/// While exploring orders, the task gives way there too.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancelled() -> u8 {
    safe_point();
    if exploring().is_some() {
        gives_way_there(crate::race::on());
    }
    let Some(task) = (unsafe { current().as_mut() }) else { return 0 };
    // In a `defer`, only after a wait that ended at once.
    if task.cancel_stops() {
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

/// Whether a reload ended the wait that the running task comes from and nothing stops the
/// task: the statement starts again at the check after the call.
#[cold]
pub(crate) fn will_start_again() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| task.again.load(Ordering::Relaxed)) && !stops()
}

/// Whether a reload ended a wait of the runtime's own, which it then makes again.
pub(super) fn reload_ended_it() -> bool {
    unsafe { current().as_ref() }.is_some_and(starts_again)
}

/// Checked by compiled code after a call that only gives something out, as a
/// write: a cancelled task unwinds from there only when the call had to wait
/// and the cancel ended that wait (11.15), which `start_noted` marked, or
/// `is_told_to` in a `defer`. A reload's mark stays for the next check that may start
/// its statement again.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_cancelled_in_wait() -> u8 {
    let Some(task) = (unsafe { current().as_ref() }) else { return 0 };
    u8::from(task.cancelled.load(Ordering::Acquire) && task.is_cut())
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

/// Whether the deadline of the `within` at `level` has passed. The first
/// time that it is asked, its deadline is read in the system's clock,
/// whose coarse reading answers after that: a deadline is seen at most a
/// tick of that clock late, never early, a tick being 1 to 10 ms on Linux
/// by how its kernel was built, and a few at most on macOS. A run given its
/// choices moves its clock itself, which only the exact reading follows, and
/// so does a test's virtual clock.
#[inline]
fn past(task: &mut Task, level: usize) -> bool {
    let entry = &task.withins[level];
    if task.clock != 0 || ahead() != 0 || entry.system == 0 {
        return past_exactly(task, level);
    }
    monotonic(true) >= entry.system
}

#[cold]
#[inline(never)]
fn past_exactly(task: &mut Task, level: usize) -> bool {
    let entry = &mut task.withins[level];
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
    let late = task.nearest_to_stop().filter(|&level| past(task, level));
    if late.is_some() || task.is_asked() {
        stops_at_checkpoint(task, late);
    }
}

/// `tasks.checkpoint()` in the middle of an operation that has all it needs
/// for long: whether the task is to stop there instead of going on, as after a
/// wait that was cut.
#[cold]
#[inline(never)]
pub(crate) fn gives_a_turn() -> bool {
    let told = || unsafe { current().as_ref() }.is_some_and(|task| task.told.is_some());
    let before = told();
    tondo_rt_tasks_checkpoint();
    (!before && told()) || stops()
}

#[cold]
#[inline(never)]
fn stops_at_checkpoint(task: &mut Task, late: Option<usize>) {
    if !task.is_told()
        && let Some(stop) = task.stops_at(Place::Checkpoint, late)
    {
        task.is_told_to(stop);
    }
}

/// Switches the running task out to its worker, as a wait does, to run
/// again behind the tasks that wait for a worker (`run`).
#[inline(never)]
pub(super) fn give_way_to_waiting(task: *mut Task) {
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
    let over = |task: &mut Task| task.nearest(0).is_some_and(|level| past(task, level));
    u8::from(task.cancelled.load(Ordering::Acquire) || over(task))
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
        // Its blocks are read only while it waits, which it leaves only under
        // this lock.
        let woken = match !t.waiting.is_null() && t.wait_stops(Reason::Cancel).is_some() {
            true => (*t.waiting).claim(CANCELLED),
            false => None,
        };
        unlock(&t.waiting_lock);
        deliver_all(woken);
    }
}

/// The program ends, and C holds `task` no more: a wait of it in a function that C
/// called ends now if a cancel or a passed deadline waited for C. Of a deadline to
/// come, which its cleanup gave itself, nobody had set the timer.
pub(super) unsafe fn free_from_c(task: *mut Task) {
    unsafe {
        let t = &mut *task;
        if t.cancelled.load(Ordering::SeqCst) {
            cancel_task(task);
        }
        touch_task(t);
        lock_unseen(&t.waiting_lock);
        let (mut woken, mut timer) = (None, None);
        if !t.waiting.is_null()
            && t.blocks.held_by_c()
            && let Some(level) = t.nearest_to_stop()
        {
            let left = t.withins[level].at.saturating_duration_since(deadline_now(t.clock));
            if left.is_zero() {
                woken = (*t.waiting).claim(DEADLINE);
            } else {
                timer = Some((left, Wait::shared(t.waiting)));
            }
        }
        unlock(&t.waiting_lock);
        deliver_all(woken);
        if let Some((left, wait)) = timer {
            timers::goes_on(left, wait, DEADLINE);
        }
    }
}

/// Stops `task`, which runs a `recover` a task of which ended with a panic
/// (language 15.9), as soon as it can: its wait ends as a cancellation's
/// would, and it unwinds from there. Called while it runs the `recover`, which
/// has `level` others of the task around it, and whose place gives the `reason`.
pub(crate) unsafe fn alarm(task: *mut Task, level: usize, reason: fn(u32) -> Reason) {
    unsafe {
        let t = &mut *task;
        if !t.alarm.swap(true, Ordering::SeqCst) {
            attend(true);
        }
        touch_task(t);
        lock_unseen(&t.waiting_lock);
        // Without a wait the task runs, and may be changing its blocks: they are
        // read only once it is seen waiting, which it leaves only under this lock.
        // It looks for a panic once it is.
        let stops = |t: &Task| t.wait_stops(reason(t.blocks.place(Block::Recover, level))).is_some();
        let woken = match !t.waiting.is_null() && stops(t) {
            true => (*t.waiting).claim(CANCELLED),
            false => None,
        };
        unlock(&t.waiting_lock);
        deliver_all(woken);
    }
}
