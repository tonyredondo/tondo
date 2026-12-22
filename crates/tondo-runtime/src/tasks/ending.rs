//! How the program ends: every task cancelled, with a time for their cleanups
//! when a panic ends it, and the status the program ends with (docs/refactor.md,
//! phase 2).

use super::*;

/// How long a program that ends waits for its cleanups, and for what is left
/// of them after a `within` of one.
pub(super) const PANIC_GRACE: Duration = Duration::from_secs(5);

/// What the time that cleanups have is counted from (`graces`).
pub(super) static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// When a program that ends may stop waiting for its cleanups: `PANIC_GRACE`
/// after `from`, or what the `within`s they entered give (`graces`).
pub(super) fn cleaned_by(from: Instant) -> Instant {
    (from + PANIC_GRACE).max(graces::last())
}

/// Waits at a `pace` until the cleanups of a program that ends are `done`,
/// or have had their time, counted `from` then: asked again each time, as a
/// `within` may end before its deadline. What a debugger holds the program
/// for is none of it.
fn wait_for_cleanups(from: Instant, pace: Duration, done: impl Fn() -> bool) {
    let (mut held, mut now) = (Duration::ZERO, Instant::now());
    while !done() && now < cleaned_by(from) + held {
        let looked = now;
        std::thread::sleep(pace);
        now = Instant::now();
        if crate::debugger::holding() {
            held += now - looked;
        }
    }
}

/// The exit status of a panic or a test's skip that ends the program.
pub(super) static ENDING: AtomicUsize = AtomicUsize::new(usize::MAX);

/// After a panic, or a test's skip, ran its task's cleanups (11.11): cancels
/// every other task, which runs its own `defer`s at its next wait, and
/// finishes this one. The process then ends with `status` once the main
/// task has finished and the other tasks with it, or at `cleaned_by`.
pub(crate) fn end_all(status: i32) -> ! {
    abandon(status);
    let me = current();
    if me.is_null() {
        flush_stdout();
        crate::terminal::give_back();
        crate::process::cancel_live();
        std::process::exit(status)
    }
    unsafe {
        let join = (*me).join;
        if (*me).main {
            MAIN_STATUS.store(status as usize, Ordering::SeqCst);
        } else if !(*me).foreign.is_null() {
            // The thread of C that waits for the callback goes on.
            (*(*me).foreign).end();
            // Its thread may be working for it, and sleep.
            drop(queue());
            wake_every_sleeper();
        } else if !join.is_null() {
            // Its join completes without a result, so whoever waits for
            // it goes on and nothing releases what it never made.
            if !(*join).result.is_null() {
                std::ptr::write_bytes((*join).result, 0, (*join).size);
            }
            (*join).taken = true;
            (*join).empty = (*join).size > 0;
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

/// The program ends, with `status`: its cleanups have their time from here,
/// the first call, and the process ends anyway at `cleaned_by`. A panic calls
/// it before the cleanups of its own task, which come before `abandon`: until
/// then no other task is cancelled, and one where every task waits is told.
pub(crate) fn count_down(status: i32) {
    // Read here, a call of the program's, and not first by the thread below,
    // which a replay does not have.
    std::sync::LazyLock::force(&EPOCH);
    // The program ends after a while, unless it replays a recording, which
    // ends where the recording does.
    static WATCHDOG: std::sync::Once = std::sync::Once::new();
    WATCHDOG.call_once(|| {
        if crate::replay::replaying() {
            return;
        }
        let _outside = crate::replay::Outside::enter();
        let from = Instant::now();
        spawn_thread(Some(64 * 1024), move || {
            wait_for_cleanups(from, Duration::from_millis(10), || false);
            flush_stdout();
            crate::terminal::give_back();
            crate::process::cancel_live();
            let ending = ENDING.load(Ordering::SeqCst);
            std::process::exit(if ending == usize::MAX { status } else { ending as i32 })
        });
    });
}

/// Ends the program with `status` once its tasks have run their cleanups:
/// cancels every task but the running one, and counts their time down, if
/// nothing did yet.
pub(crate) fn abandon(status: i32) {
    let _ = ENDING.compare_exchange(usize::MAX, status as usize, Ordering::SeqCst, Ordering::SeqCst);
    count_down(status);
    let me = current();
    let all = tasks();
    for task in all.in_start_order() {
        if task != me {
            unsafe { cancel_task(task) };
        }
    }
}

/// Ends the program as a signal nothing listens for does, from a task:
/// cancels every task, this one too, which unwinds at its next wait.
pub(crate) fn abandon_all(status: i32) {
    abandon(status);
    let me = current();
    if !me.is_null() {
        unsafe { cancel_task(me) };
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
    wait_for_cleanups(Instant::now(), Duration::from_millis(1), || live_tasks() == 0);
    Some(status as i32)
}
