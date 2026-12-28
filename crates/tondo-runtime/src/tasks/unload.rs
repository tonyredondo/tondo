//! The end of a library's runtime, before the library is unloaded
//! (toolchain 7.7): its tasks stop and run their `defer`s, and every thread
//! it started ends. A later call starts it again, as a first call does.

use super::*;

/// Set while a library's runtime ends: the threads it started end too.
static STOPPING: AtomicBool = AtomicBool::new(false);

pub(crate) fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// Says the runtime stops, or no longer does, for a test.
#[cfg(test)]
pub(crate) fn say_stopping(on: bool) {
    STOPPING.store(on, Ordering::Release);
}

/// For the tests: what the end runs once, after its first drain of the
/// pool and before the runtime of HTTP closes, as a thread that is neither
/// a task nor a turn gives the pool work there.
#[cfg(test)]
pub(crate) static BETWEEN_DRAINS: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = std::sync::Mutex::new(None);

/// For the tests: what the end runs once, after its last drain, as such a
/// thread does that gives the pool work then.
#[cfg(test)]
pub(crate) static AFTER_DRAINS: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = std::sync::Mutex::new(None);

/// Ends the tasks and the threads of the runtime, once the calls of the
/// library in progress on other threads have returned.
pub(crate) fn stop_runtime() {
    while FOREIGN_CALLS.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    // Each task stops at its next wait, as a cancelled one does.
    ending::library_stops();
    // And the processes they started end, as when a program ends.
    crate::process::cancel_live();
    // Where one worker runs the tasks in an order, a library has none but the
    // threads that wait in a call of it (`tondo_rt_callback`). No call is
    // left, so this thread runs them to their end.
    // The threads that worked for those calls end with it.
    if exploring().is_some() {
        crate::replay::entered(0);
        super::turn::works_again(|| {
            while live_tasks() > 0 {
                work_until(false, Some(&ending::library_round_ended));
                ending::library_stops();
            }
        });
        super::turn::spares_end();
        crate::replay::left();
    }
    while live_tasks() > 0 {
        std::thread::sleep(Duration::from_millis(1));
        ending::library_stops();
    }
    // No task makes garbage any more, and what a collection leaves the pool
    // is there before the drains.
    crate::cycles::rest();
    // The turns of the host's futures end first: one let in polls what it
    // took and gives the pool what it let go of before it leaves, and none
    // is let in after. Meanwhile the workers poll the network, for what
    // the pool waits on.
    HOST_TURNS.close();
    // Then the host's futures end, and what they let go of closes, and the
    // pool's jobs end, while what they wait on runs and before the runtime
    // of HTTP that closing may wait in ends.
    crate::server::end_host_futures();
    crate::io::drain(false);
    #[cfg(test)]
    if let Some(between) = BETWEEN_DRAINS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        between();
    }
    // Nothing of the program writes now: the connections let go with bytes
    // to send end without them, as at a program's exit.
    crate::net::let_go_kept();
    // Then the runtime of HTTP closes to the threads that are neither tasks
    // nor turns, as a process's feeder: those that wait in it stop, and the
    // end waits for them while the workers' poll runs; none asks for it
    // after, and `http::stop` below frees it once.
    crate::http::close();
    // What those threads gave the pool after the drain, as the closes of
    // what a feeder's poll let go: when the system gave no thread for them,
    // they wait in its queue, which this drain owns as the first did. Once
    // it returns, none does: a thread refused after it ends the host, as
    // on main.
    crate::io::drain(true);
    #[cfg(test)]
    if let Some(after) = AFTER_DRAINS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        after();
    }
    STOPPING.store(true, Ordering::Release);
    // A thread that started as that was said is among those joined below.
    starts_settled();
    // Every worker leaves as a surplus one does.
    let mut every = queue();
    every.surplus = usize::MAX / 2;
    wake_every_sleeper(every);
    if let Some(poller) = crate::poll::poller() {
        poller.wake();
    }
    MONITOR.unpark();
    WATCHER.unpark();
    crate::cycles::stop();
    crate::io::stop();
    crate::diagnostics::stop();
    crate::logpoints::stop();
    // The host's handlers come back, and the thread that reads the signals
    // ends, so that nothing starts a thread after those are joined.
    crate::signals::stop();
    crate::recorder::give_back();
    crate::http::stop();
    join_threads();
    crate::signals::joined();
    super::turn::starts_again();
    // The host's futures still listed for a turn, which have all ended.
    work::drop_host_ready();
    give_back_kept();
    graces::give_back();
    // As before the first call.
    ending::library_stopped();
    MONITOR.clear();
    WATCHER.clear();
    MONITOR_ASLEEP.store(false, Ordering::SeqCst);
    super::foreign::REFUSED.store(false, Ordering::SeqCst);
    WATCHER_ASLEEP.store(false, Ordering::SeqCst);
    {
        // What the workers at rest left, `idle` and `polling`, is so
        // already, as each came back from its wait before it left the loop.
        let mut queue = queue();
        queue.surplus = 0;
        queue.resting_added = 0;
        queue.workers = 1;
        queue.idle = 0;
        queue.idle_in = [0; domains::MOST];
        queue.added_in = [0; domains::MOST];
        queue.waking = [false; domains::MOST];
        queue.called_in = [[0; 2]; domains::MOST];
        (queue.polling, queue.poller_called) = (false, false);
        queue.poller_added = false;
        queue.unheard = false;
        queue.monitor_until = None;
        no_timers(&mut queue);
    }
    IDLE.store(0, Ordering::SeqCst);
    SEEKING.iter().for_each(|seeking| seeking.store(false, Ordering::SeqCst));
    clear_slots(&NEXTS, &NEXT_COUNT);
    STARTED.store(false, Ordering::SeqCst);
    super::checker::restart();
    crate::cycles::restart();
    crate::profiling::restart();
    HOST_TURNS.open();
    crate::server::allow_host_futures();
    crate::io::open();
    crate::http::open();
    STOPPING.store(false, Ordering::Release);
}
