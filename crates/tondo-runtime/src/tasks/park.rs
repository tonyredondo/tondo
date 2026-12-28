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
        let tells = || state.compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire).is_ok();
        // One that waits on its thread goes on by itself once told, and may end
        // before anything else is done here.
        let told = match current {
            PINNED => crate::clock::wakes(|| {
                let waits = state.load(Ordering::Acquire) == PINNED;
                let clock = waits.then(|| unsafe { (*task).clock })?;
                tells().then_some(clock)
            }),
            _ => tells(),
        };
        if told {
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
            // Its clock may move on, and wake it.
            crate::clock::stopped((*task).clock);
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
    // Where it waits, for the report of a deadlock another thread says.
    let frame = crate::trace::frame_pointer();
    if exploring().is_some() {
        return turn::waits_below(task, frame);
    }
    let state = unsafe { &(*task).state };
    // The queue is let go first: a debugger reads it while it shows the
    // deadlock.
    let check = |mut queue: MutexGuard<'static, Queue>| {
        if matches!(stalled(&mut queue), Stalled::Deadlock) {
            drop(queue);
            deadlock();
        }
    };
    let native = unsafe { (*task).native };
    // In a call from outside of any that Tondo code made, nobody told the monitor yet,
    // which finds another worker for what this waits for.
    if !native {
        super::foreign::watch_busy();
    }
    // A call of a thread of C runs on that thread until it first waits
    // (`tondo_rt_callback`), on the thread's own stack or on one of its own.
    let calling = kept().calling.load(Ordering::Relaxed);
    // In a library, which judges no deadlock, the call stands for the worker
    // that is counted and may not be there yet: what it printed is delivered.
    let works = !native && (!calling || crate::library());
    {
        let mut queue = queue();
        queue.pinned.push(Pinned { task, frame, works, thread: 0 });
        check(delivers(queue));
    }
    // A call of C's on that thread's stack needs the workers to run what it
    // waits for. The thread may be one of C's too, as that of a call into a
    // library is, which cannot call while it waits.
    if native {
        start_workers();
    }
    let of_c = native || calling;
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
        check(delivers(queue()));
    }
    drop(outside);
    if of_c {
        kept().may_call();
    }
    enter_tondo();
    queue().pinned.retain(|pinned| pinned.task != task);
}

// ---------------------------------------------------------------------------
