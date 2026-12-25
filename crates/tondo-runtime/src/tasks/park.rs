//! Parking and waking: a task that waits parks, another thread notifies it,
//! and a task pinned to its thread waits there (docs/refactor.md, phase 2).

use super::*;

/// Wakes a task for its current wait, or makes its next `park` return at
/// once if it has not parked yet; `run` makes it runnable. The state is
/// written even when it says notified already, as the task takes a
/// notification with a write too: a notifier that only read it could see
/// one the task has just taken, while the task, which then reads its wait,
/// may not see what this notifier claimed, and both would let it sleep.
/// What touches the task is done here; the wake of a thread it owes, which
/// touches only what every task shares, is returned, for a delivery to pay
/// once it marked the wait delivered (decision 392).
pub(super) fn notify_with(task: *mut Task, run: impl FnOnce(*mut Task) -> Owed) -> Owed {
    let state = unsafe { &(*task).state };
    loop {
        let current = state.load(Ordering::Acquire);
        let next = if current == PARKED || current == PINNED { RUNNING } else { NOTIFIED };
        if state.compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return match current {
                PARKED => {
                    crate::clock::woke(task);
                    run(task)
                }
                PINNED => Owed::Pinned,
                _ => Owed::Nothing,
            };
        }
    }
}

/// Switches the current task out until it is notified; returns at once if
/// it already was.
pub(super) fn park() {
    crate::shared::none_pinned("a task parks");
    cycles::none_collecting("a task parks");
    let task = current();
    if task.is_null() {
        runtime_fault("waiting outside a task");
    }
    none_undelivered("a task parks");
    if unsafe { (*task).is_showing(ALONE) && (*task).state.load(Ordering::Acquire) == RUNNING } {
        left_alone();
    }
    unsafe {
        let state = &(*task).state;
        // With C frames on its stack, or on the stack of the thread of C
        // that called, the task cannot resume on another thread, so it
        // waits on this one; the monitor may start another worker meanwhile.
        if stays(task) {
            if state.compare_exchange(RUNNING, PINNED, Ordering::AcqRel, Ordering::Acquire).is_err() {
                state.swap(RUNNING, Ordering::AcqRel);
                return;
            }
            wait_pinned(task);
            return;
        }
        // Notified already: the notification is taken with a write, which
        // `notify_with` says why.
        if state.compare_exchange(RUNNING, PARKING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            state.swap(RUNNING, Ordering::AcqRel);
            return;
        }
        switch(&mut (*task).sp, *home());
    }
}

/// A breakpoint's condition waits for a task that it started, in a run that is
/// recorded or replayed (`panics::condition_waits`): that wait cannot end with
/// nothing, and no other task may run meanwhile.
#[cold]
fn left_alone() -> ! {
    let run = if crate::replay::replaying() { "replay" } else { "recording" };
    crate::debugger::stop_for_good(format!(
        "the {run} ends here: a breakpoint's condition starts a task and waits for it, which the run does not have"
    ))
}

/// The last to stop, which waits with its worker, delivers what the program
/// wrote, as a worker that finds nothing to do does (`work_loop`); and so
/// does one that waits already, of what a thread of C printed since, and a
/// library's host whose call waits, of what it printed on that thread.
pub(super) fn delivers(queue: MutexGuard<'static, Queue>) -> MutexGuard<'static, Queue> {
    if at_rest(&queue) < queue.workers || !crate::stdout_waits() {
        return queue;
    }
    drop(queue);
    crate::console::flush_stdout_idle();
    self::queue()
}

/// Waits on this thread until the task is notified, as one more worker
/// that waits for the deadlock check, which runs again now and then while
/// only C could wake the program.
pub(super) fn wait_pinned(task: *mut Task) {
    let state = unsafe { &(*task).state };
    // Where it waits, for the report of a deadlock another thread says.
    let frame = crate::trace::frame_pointer();
    // The queue is let go first: a debugger reads it while it shows the
    // deadlock.
    let check = |queue: MutexGuard<'static, Queue>| {
        if matches!(stalled(&queue), Stalled::Deadlock) {
            drop(queue);
            deadlock();
        }
    };
    {
        let mut queue = queue();
        queue.pinned.push((task, frame));
        check(delivers(queue));
    }
    // One worker has no other to run what it waits for: a thread stands in
    // for it meanwhile. A call of C's on that thread's stack needs the
    // workers to run what it waits for. Either thread may be one of C's, as
    // that of a call into a library is, which cannot call while it waits.
    let standing_in = exploring().is_some().then(|| stand_in(state));
    let native = unsafe { (*task).native };
    if native {
        start_workers();
    }
    let of_c = native || standing_in.is_some() || kept().calling.load(Ordering::Relaxed);
    if of_c {
        kept().cannot_call();
    }
    // Waiting, the thread runs no Tondo code that a collection could meet.
    leave_tondo();
    // The wait's own reading of the clock is not the program's.
    let outside = crate::replay::Outside::enter();
    loop {
        let lock = PINNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if state.load(Ordering::Acquire) == RUNNING {
            break;
        }
        let (lock, _) = PINNED_WAKE.wait_timeout(lock, RECHECK).unwrap_or_else(|e| e.into_inner());
        if state.load(Ordering::Acquire) == RUNNING {
            break;
        }
        drop(lock);
        // The thread that stands in for this one looks itself, as a worker,
        // in its turn of a recorded run: a deadlock said here, at no place
        // of the recording, was one its replay did not say.
        if standing_in.is_none() {
            check(delivers(queue()));
        }
    }
    if let Some(thread) = standing_in {
        // It reads the task's state, which is this thread's again.
        thread.join();
        crate::replay::waited();
    }
    drop(outside);
    if of_c {
        kept().may_call();
    }
    enter_tondo();
    queue().pinned.retain(|&(t, _)| t != task);
}

/// Starts a thread that runs the program, with the baton, for a worker
/// that waits with C's frames on its task's stack, until the task's `state`
/// says it goes on, which comes at the same place of the program in a replay.
pub(super) fn stand_in(state: &AtomicU8) -> RuntimeThread {
    let state = state as *const AtomicU8 as usize;
    let outside = crate::replay::Outside::enter();
    let thread = spawn_thread(Some(256 * 1024), move || {
        let state = unsafe { &*(state as *const AtomicU8) };
        crate::replay::entered(0);
        queue().workers += 1;
        work_until(false, Some(&|| state.load(Ordering::Acquire) == RUNNING));
        queue().workers -= 1;
        crate::replay::left();
    });
    drop(outside);
    crate::replay::waits();
    thread
}

// ---------------------------------------------------------------------------
