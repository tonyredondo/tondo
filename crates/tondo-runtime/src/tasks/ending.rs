//! How the program ends: every task cancelled, with a time for their cleanups
//! when a panic ends it, and the status the program ends with (docs/refactor.md,
//! phase 2).

use super::*;

/// How long a program that ends waits for its cleanups, and for what is left
/// of them after a `within` of one.
pub(super) const PANIC_GRACE: Duration = Duration::from_secs(5);

/// What the time that cleanups have is counted from (`graces`).
pub(super) static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// What the other tasks have at least from when a program that ends cancels
/// them, which may be late in its time, or past it: a cleanup reaches its
/// `within`, or does what is short.
const LEAST: Duration = Duration::from_secs(1);

/// How often the thread that ends the program looks.
const PACE: Duration = Duration::from_millis(10);

/// The exit status of a panic or a test's skip that ends the program, once it
/// cancels its tasks.
pub(super) static ENDING: AtomicUsize = AtomicUsize::new(usize::MAX);

/// When the program that ends cancelled its tasks, in nanoseconds after
/// `EPOCH`, or 0.
static CANCELLED_AT: AtomicU64 = AtomicU64::new(0);

/// Every task ran its cleanups. What is left is the end of any program, which
/// waits for whoever reads its output, and which nothing cuts.
static CLEANED: AtomicBool = AtomicBool::new(false);

/// When a program that ends may stop waiting for its cleanups: `PANIC_GRACE`
/// after `from`, `LEAST` after it cancelled its tasks, or what the `within`s
/// they entered give (`graces`).
pub(super) fn cleaned_by(from: Instant) -> Instant {
    let cancelled = match CANCELLED_AT.load(Ordering::SeqCst) {
        0 => from,
        at => *EPOCH + Duration::from_nanos(at) + LEAST,
    };
    (from + PANIC_GRACE).max(cancelled).max(graces::last())
}

/// Set as the tasks there are are about to be cancelled, for one that starts
/// from then on, which nobody would cancel: why they are, or 0.
static CANCELS: AtomicU8 = AtomicU8::new(0);
/// `main` returned: the detached tasks are cancelled in turn, each once the
/// one before has cleaned up. Those that there were by then work as before
/// until theirs (`works`).
pub(super) const RETURNED: u8 = 1;
/// A library's runtime stops: every task is cancelled, and it waits for all.
pub(super) const STOPS: u8 = 2;
/// A panic or a signal ends the program: the cleanups have a time.
const ENDED: u8 = 3;

/// How a task stands to that, in the bits of `Task::late`: its cleanups give
/// the end no time (`graces::say`), as it started once the others had theirs.
pub(super) const NO_TIME: u8 = 1;
/// Detached since, or started by one so: what it detaches does not start.
const LOOSE: u8 = 2;
/// Detached by one that is `LOOSE`: it does not start, or if it had, nothing
/// that it starts from then on does.
pub(super) const NEVER: u8 = 4;
/// Started since: what it detaches starts cancelled.
const LATE: u8 = 8;
/// What it detaches next is the library's (`tondo_rt_tasks_helps`).
const HELPED: u8 = 16;

/// The marks that tasks which have begun have by now, `LOOSE` and `NEVER`. A
/// call from a thread of C has them all: it has no parent, and may come from
/// the cleanup of any of those tasks, which would go on for good through it.
static MARKS: AtomicU8 = AtomicU8::new(0);

/// `main` returned: whoever is cancelled from here on reads it (`starts`).
pub(super) fn returned() {
    CANCELS.fetch_max(RETURNED, Ordering::SeqCst);
}

/// `cancels` every task there is; those that start from then on read it
/// (`starts`). Meanwhile none goes on from detaching another, which takes this
/// lock: one not cancelled yet would lose what it detaches, and go on without
/// it.
pub(super) fn cancels_all(why: u8, cancels: unsafe fn(*mut Task)) {
    let _detaches = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
    CANCELS.fetch_max(why, Ordering::SeqCst);
    let me = current();
    for task in tasks().in_start_order() {
        if task != me {
            unsafe { cancels(task) };
        }
    }
}

/// The library detaches a task next whose work ends with what the running one
/// gives it: a cleanup may need it, so it starts as before the end.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_helps() {
    if CANCELS.load(Ordering::SeqCst) != 0
        && let Some(task) = unsafe { current().as_ref() }
    {
        task.late.fetch_or(HELPED, Ordering::SeqCst);
    }
}

/// A library's runtime has ended: a call starts it again.
pub(super) fn cancels_none() {
    CANCELS.store(0, Ordering::SeqCst);
    MARKS.store(0, Ordering::SeqCst);
}

/// `parent` starts `task`, which is already among the tasks alive: if the end
/// did not find it there, it reads here that the end cancels them.
#[inline]
pub(super) fn starts(task: *mut Task, parent: *mut Task, detached: bool) {
    let cancels = CANCELS.load(Ordering::SeqCst);
    if cancels != 0 {
        starts_late(unsafe { &*task }, parent, detached, cancels);
    }
}

#[cold]
#[inline(never)]
fn starts_late(task: &Task, parent: *mut Task, detached: bool, cancels: u8) {
    let time = if cancels == ENDED { NO_TIME } else { 0 };
    let helped = |parent: &Task| parent.late.fetch_and(!HELPED, Ordering::SeqCst) & HELPED != 0;
    if unsafe { parent.as_ref() }.is_some_and(helped) {
        // It always starts, as its caller waits for it, but in a chain what
        // it detaches does not.
        let chain = if marks(parent) != 0 { LOOSE } else { 0 };
        task.late.fetch_or(LATE | time | chain, Ordering::SeqCst);
        return;
    }
    task.late.fetch_or(LATE | time | marks(parent), Ordering::SeqCst);
    if detached && !works(parent, cancels) {
        goes_loose(task, parent, false);
    }
}

/// Whether `parent` works as before `main` returned, its turn to be cancelled
/// yet to come: so will come that of what it detaches. Only one that there was
/// by then does: workers that hand over to the next and end, each before its
/// turn, would keep the end for good.
fn works(parent: *mut Task, cancels: u8) -> bool {
    let parent = unsafe { parent.as_ref() };
    let before = |parent: &Task| !parent.cancelled.load(Ordering::SeqCst) && parent.late.load(Ordering::SeqCst) == 0;
    cancels == RETURNED && parent.is_some_and(before)
}

/// What a task has from `parent`, which starts it, or from C. One started
/// since may be the next link of a chain already, though who started it has
/// yet to detach it: once a link that has begun is `NEVER`, so is what it
/// starts.
fn marks(parent: *mut Task) -> u8 {
    let all = MARKS.load(Ordering::SeqCst);
    let Some(parent) = (unsafe { parent.as_ref() }) else { return all };
    let late = parent.late.load(Ordering::SeqCst);
    let chain = if late & LATE != 0 { all & NEVER } else { 0 };
    late & (LOOSE | NEVER) | chain
}

/// `parent` detaches `task`, which may have `begun`, once it was cancelled: the
/// other is cancelled too, and what it detaches, or a task that it starts
/// does, does not start (11.11): a worker that starts itself again in its
/// `defer` would keep the end for good.
fn goes_loose(task: &Task, parent: *mut Task, begun: bool) {
    let late = if marks(parent) != 0 { LOOSE | NEVER } else { LOOSE };
    // One that never starts calls nothing.
    if begun || late & NEVER == 0 {
        MARKS.fetch_or(late, Ordering::SeqCst);
    }
    task.late.fetch_or(late, Ordering::SeqCst);
    if !task.cancelled.load(Ordering::SeqCst) {
        unsafe { cancel_task(std::ptr::from_ref(task).cast_mut()) };
    }
}

/// The running task detaches `task`, which it started before, and which may
/// have begun: from here on it is as one that started detached.
pub(super) fn detaches(task: *mut Task) {
    let cancels = CANCELS.load(Ordering::SeqCst);
    if cancels != 0 && !works(current(), cancels) {
        goes_loose(unsafe { &*task }, current(), true);
    }
}

/// Waits at a `pace` until `by`, asked again each time, as a `within` may end
/// before its deadline, or until it is `done`. What a debugger holds the
/// program for counts in `held`, which the wait has besides.
fn wait_until(held: &mut Duration, pace: Duration, by: impl Fn() -> Instant, done: impl Fn() -> bool) {
    let mut now = Instant::now();
    while !done() && now < by() + *held {
        let looked = now;
        std::thread::sleep(pace);
        now = Instant::now();
        if crate::debugger::holding() {
            *held += now - looked;
        }
    }
}

/// After a panic, or a test's skip, ran its task's cleanups (11.11): cancels
/// every other task, which runs its own `defer`s at its next wait, but for
/// those whose panic ends it too, and finishes this one. The process then
/// ends with `status` once the main task has finished and the other tasks
/// with it, or at `cleaned_by`.
pub(crate) fn end_all(status: i32) -> ! {
    ends_now(status);
    end_others(status);
    let me = current();
    if me.is_null() {
        CLEANED.store(true, Ordering::SeqCst);
        flush_stdout();
        crate::terminal::give_back();
        crate::process::cancel_live();
        // What the live region last showed.
        flush_stdout();
        exit(status)
    }
    unsafe {
        let join = (*me).join;
        if (*me).main {
            MAIN_STATUS.store(status as usize, Ordering::SeqCst);
        } else if !(*me).foreign.is_null() {
            // The thread of C that waits for the callback goes on.
            (*(*me).foreign).end();
            // Its thread may be working for it, and sleep.
            wake_every_sleeper(queue());
        } else if !join.is_null() {
            join::gives_nothing(&mut *join);
            give_places(&mut *me);
            if complete(join) {
                DETACHED.lock().unwrap_or_else(|e| e.into_inner()).retain(|&j| j != join as usize);
                tondo_rt_join_release(join);
            }
        }
        graces::finish(&*me);
        (*me).finished = true;
        // A call on the stack of a thread of C has no worker to go back
        // to: its thread waits, as the program ends.
        if (*me).native {
            loop {
                std::thread::park();
            }
        }
        switch(&mut (*me).sp, *home());
    }
    runtime_fault("a finished task resumed")
}

/// The panic of the running task ends the program: nothing but a signal
/// cancels the task from here on, and its cleanups, which come next, have
/// their time (`count_down`).
pub(crate) fn ends_in_panic() {
    if let Some(task) = unsafe { current().as_ref() } {
        task.ends.store(true, Ordering::SeqCst);
    }
    count_down(crate::PANIC_EXIT_CODE);
}

/// The program ends, with `status`: its cleanups have their time from here,
/// the first call, and the process ends anyway at `cleaned_by`. A panic calls
/// it before the cleanups of its own task, which come before `end_all`: until
/// then no other task is cancelled, and one where every task waits is told.
/// Says whether the time runs: with no thread to be had, it does not.
fn count_down(status: i32) -> bool {
    static STARTED: AtomicBool = AtomicBool::new(false);
    // Read here, a call of the program's, and not first by the thread below,
    // which a replay does not have.
    std::sync::LazyLock::force(&EPOCH);
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    // The program ends after a while, unless it replays a recording, which
    // ends where the recording does.
    if crate::replay::replaying() {
        return true;
    }
    let _outside = crate::replay::Outside::enter();
    let own = unsafe { current().as_ref() }.map(graces::of);
    let from = Instant::now();
    let started = try_spawn_thread(Some(64 * 1024), move || watch(status, own, from)).is_ok();
    STARTED.store(started, Ordering::SeqCst);
    started
}

/// Ends the program when its cleanups have had their time, counted `from`
/// then. That of the first task whose panic ends it comes first, with what
/// its `within`s say in `own`. Once it is over the others are cancelled, if
/// that task has not ended and done it: from there none of those goes on but
/// at its cleanups, whose `within`s give time. A task that a cleanup starts
/// later is not among them: it goes on, but its `within`s give none (`starts`).
/// Were the others cancelled sooner, a job that a cleanup of that task
/// started and waits for would be cut.
fn watch(status: i32, own: Option<&'static graces::Word>, from: Instant) {
    let mut held = Duration::ZERO;
    let its_own = || (from + PANIC_GRACE).max(own.map_or(from, graces::said));
    let ending = || ENDING.load(Ordering::SeqCst) != usize::MAX;
    wait_until(&mut held, PACE, its_own, ending);
    if !ending() {
        // With no task to cancel nobody has the second that these have, and
        // that a cleanup which waited for one of theirs has with them.
        if tasks().iter().any(|&task| unsafe { !(*(task as *mut Task)).ends.load(Ordering::SeqCst) }) {
            cancelled_now();
        }
        match crate::replay::on() {
            // As a signal does, which its replay has at the same turn.
            true => crate::signals::ask_for_the_end(),
            false => end_others(status),
        }
    }
    // With no task left the main thread ends the program, which waits for
    // whoever reads its output. A library has no such thread.
    let done = || CLEANED.load(Ordering::SeqCst) || (MAIN_DONE.load(Ordering::SeqCst) && live_tasks() == 0);
    wait_until(&mut held, PACE, || cleaned_by(from), done);
    if done() {
        return;
    }
    let ending = ENDING.load(Ordering::SeqCst);
    cut_short(if ending == usize::MAX { status } else { ending as i32 })
}

/// Ends the program from a thread that is not its own, whose cleanups go on: a
/// recording says that it ended here.
fn cut_short(status: i32) -> ! {
    while !crate::replay::cut(status, true) {
        // Another thread ends it.
        std::thread::park();
    }
    crate::replay::ends_with_its_status();
    flush_what_goes();
    crate::terminal::give_back();
    crate::process::cancel_live();
    exit(status)
}

/// In a recorded run, whose signals wait for a turn of its worker, one came
/// that cancels the program, with `status`: held in a call that takes time, or
/// in a task that computes, the worker may never come to its turn, and then the
/// program ends once its cleanups would have had their time, unless the signal
/// is `taken` before.
pub(crate) fn ends_untaken(status: i32, taken: impl Fn() -> bool + Send + 'static) {
    let from = Instant::now();
    // With no thread to be had, a second signal ends it.
    let _ = try_spawn_thread(Some(64 * 1024), move || {
        wait_until(&mut Duration::default(), PACE, || from + PANIC_GRACE, &taken);
        if !taken() {
            cut_short(status);
        }
    });
}

/// Delivers the output that is left, for as long as a reader takes it
/// (`while_it_goes`): a cleanup may hold it as it writes where nobody reads,
/// which a write here would wait for too.
pub(crate) fn flush_what_goes() {
    while_it_goes(|steps| {
        crate::console::flush_by_parts(|| {
            steps.fetch_add(1, Ordering::SeqCst);
        })
    });
}

/// Has a thread do `work`, which counts the steps it does, and waits for it
/// until it is done or has done no other step for `LEAST`: it may wait for a
/// reader that never comes. Says whether there was a thread to be had.
pub(crate) fn while_it_goes(work: impl FnOnce(&AtomicUsize) + Send + 'static) -> bool {
    const DONE: usize = usize::MAX;
    let steps = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = steps.clone();
    let works = move || {
        work(&counted);
        counted.store(DONE, Ordering::SeqCst);
    };
    if try_spawn_thread(Some(64 * 1024), works).is_err() {
        return false;
    }
    let mut seen = 0;
    while seen != DONE {
        let by = Instant::now() + LEAST;
        let goes = || steps.load(Ordering::SeqCst) != seen;
        wait_until(&mut Duration::default(), Duration::from_millis(1), || by, goes);
        match steps.load(Ordering::SeqCst) {
            same if same == seen => break,
            now => seen = now,
        }
    }
    true
}

/// The program cancels its tasks now, if it had not.
fn cancelled_now() {
    let _outside = crate::replay::Outside::enter();
    let now = EPOCH.elapsed().as_nanos().max(1) as u64;
    let _ = CANCELLED_AT.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst);
}

/// Cancels every task but those whose own panic ends the program, with
/// `status`: their cleanups still run (`cancel_task`).
pub(crate) fn end_others(status: i32) {
    end_with(status, cancel_task);
}

/// The program ends with `status`: `cancels` every task but the running one.
fn end_with(status: i32, cancels: unsafe fn(*mut Task)) {
    let _ = ENDING.compare_exchange(usize::MAX, status as usize, Ordering::SeqCst, Ordering::SeqCst);
    cancels_all(ENDED, cancels);
}

/// The time of the cleanups runs, if it did not yet, and the program cancels
/// its tasks now.
fn ends_now(status: i32) {
    let _ = ENDING.compare_exchange(usize::MAX, status as usize, Ordering::SeqCst, Ordering::SeqCst);
    if !count_down(status) {
        runtime_fault("cannot start a thread");
    }
    cancelled_now();
}

/// Ends the program with `status`, as a signal does, once its tasks have run
/// their cleanups: cancels every task but the running one, those that a panic
/// of theirs ends too.
pub(crate) fn abandon(status: i32) {
    ends_now(status);
    end_with(status, cancel_always);
}

/// Ends the program as a signal nothing listens for does, from a task:
/// cancels every task, this one too, which unwinds at its next wait.
pub(crate) fn abandon_all(status: i32) {
    abandon(status);
    let me = current();
    if !me.is_null() {
        unsafe { cancel_always(me) };
    }
}

/// When the main task has finished after a panic: waits for the other
/// tasks to run their cleanups, and gives the panic's exit status.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn ending() -> Option<i32> {
    let status = ENDING.load(Ordering::SeqCst);
    if status == usize::MAX {
        return None;
    }
    // How long this takes is no part of a recording.
    let _outside = crate::replay::Outside::enter();
    let (from, cleaned) = (Instant::now(), || live_tasks() == 0);
    wait_until(&mut Duration::default(), Duration::from_millis(1), || cleaned_by(from), cleaned);
    if cleaned() {
        super::stalls::here(super::stalls::Point::Cleaned);
        CLEANED.store(true, Ordering::SeqCst);
    }
    Some(status as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no thread to be had at the panic its cleanups run with no time,
    /// and the end asks again. The end of the process is what is asked for,
    /// so it runs alone in one.
    #[test]
    fn a_panic_with_no_thread_to_be_had_goes_on() {
        if !crate::passes_alone("tasks::ending::tests::a_panic_with_no_thread_to_be_had_goes_on", None) {
            return;
        }
        THREADS_REFUSE_NEXT.store(1, Ordering::SeqCst);
        assert!(!count_down(crate::PANIC_EXIT_CODE), "a refused thread was started");
        assert!(count_down(crate::PANIC_EXIT_CODE), "the end did not ask again");
    }

    /// Tasks cancelled when the time is over, or nearly, have `LEAST`.
    #[test]
    fn cancelled_tasks_have_the_least() {
        if !crate::passes_alone("tasks::ending::tests::cancelled_tasks_have_the_least", None) {
            return;
        }
        std::sync::LazyLock::force(&EPOCH);
        let Some(long_ago) = Instant::now().checked_sub(PANIC_GRACE * 2) else { return };
        assert!(cleaned_by(long_ago) < Instant::now());
        let before = Instant::now();
        cancelled_now();
        assert!(cleaned_by(long_ago) >= before + LEAST);
        assert_eq!(cleaned_by(before), before + PANIC_GRACE);
    }
}
