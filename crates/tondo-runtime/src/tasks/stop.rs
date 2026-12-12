//! Stopping the world: the threads that run Tondo code, each stopped at a safe
//! point while the cycle collector, a dump or a logpoint needs them out, one
//! stop at a time, and the count of reasons compiled code checks after a call
//! that may wait (docs/refactor.md, phase 2).

use super::*;

/// Set while the cycle collector needs every thread out of Tondo code.
pub(super) static STOPPING: AtomicBool = AtomicBool::new(false);
/// Set while someone has the world stopped, or is stopping it.
pub(super) static STOPPER: AtomicBool = AtomicBool::new(false);
/// The thread that stops the world, by `this_thread`: the Tondo code it
/// runs while the others stand still, as a context's computed value that
/// a dump shows, does not wait for its own stop, which would never end.
static STOPPED_BY: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static HERE: u8 = const { 0 };
}

/// This thread, by the address of a thread-local of its own, which a fork
/// keeps for the thread it copies.
fn this_thread() -> usize {
    HERE.with(|here| here as *const u8 as usize)
}

/// How many reasons there are for compiled code to call
/// `tondo_rt_cancelled` after a call that may wait: a stop of the world, a
/// thread that owes the collector, an exploration of orders, a task
/// cancelled, stopped by its group's `recover` or past its deadline, or one
/// whose statement starts again. Compiled code reads it, and at zero, nearly
/// always, goes on without the call; so do the operations that end at once
/// in a stopped task (`stops`). Each reason counts before it holds.
#[unsafe(export_name = "tondo_rt_attention")]
pub static ATTENTION: AtomicU32 = AtomicU32::new(0);

/// Whether anything asks for attention now.
pub(crate) fn attended() -> bool {
    ATTENTION.load(Ordering::Relaxed) != 0
}

/// One more reason, or one less, to call `tondo_rt_cancelled`.
pub(crate) fn attend(more: bool) {
    match more {
        true => ATTENTION.fetch_add(1, Ordering::SeqCst),
        false => ATTENTION.fetch_sub(1, Ordering::SeqCst),
    };
}
pub(super) static RESUMED: Condvar = Condvar::new();
pub(super) static RESUMED_LOCK: Mutex<()> = Mutex::new(());
/// A thread that ever ran Tondo code: whether it runs it now, and while
/// it stands still for a stop, its task and the frame it stopped in, for a
/// dump.
pub(super) struct Runner {
    pub(super) running: AtomicBool,
    pub(super) task: std::sync::atomic::AtomicPtr<Task>,
    pub(super) frame: AtomicUsize,
    /// For a dump, a thread that runs on is asked where it is with a
    /// signal, and answers here. The thread's handle, a pointer with musl
    /// and on macOS, is another thread's once it ended (`runner_ended`).
    pub(super) thread: AtomicUsize,
    pub(super) asked: AtomicBool,
    pub(super) answer: [AtomicUsize; ANSWER],
    pub(super) answered: AtomicUsize,
    /// Whether it is a thread of C's, whose calls run on its own stack
    /// (`Task::native`), not a worker.
    pub(super) native: AtomicBool,
    /// How many threads it served, which tells one's use of it from the
    /// next's, as a handle may be another thread's again.
    pub(super) uses: AtomicUsize,
}

pub(super) const ANSWER: usize = 64;

pub(super) static IN_TONDO: Mutex<Vec<&'static Runner>> = Mutex::new(Vec::new());
/// The runners of threads that ended, for the next to start: a list of
/// them taken before may still read one.
static SPARE_RUNNERS: Mutex<Vec<&'static Runner>> = Mutex::new(Vec::new());

/// This thread's state, registered the first time it runs Tondo code.
#[inline]
pub(super) fn running_here() -> &'static Runner {
    match worker(|w| w.runner.get()) {
        Some(runner) => runner,
        None => first_running_here(),
    }
}

#[cold]
#[inline(never)]
fn first_running_here() -> &'static Runner {
    let spare = SPARE_RUNNERS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let runner: &'static Runner = spare.unwrap_or_else(|| {
        Box::leak(Box::new(Runner {
            running: AtomicBool::new(false),
            task: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            frame: AtomicUsize::new(0),
            thread: AtomicUsize::new(0),
            asked: AtomicBool::new(false),
            answer: [const { AtomicUsize::new(0) }; ANSWER],
            answered: AtomicUsize::new(0),
            native: AtomicBool::new(false),
            uses: AtomicUsize::new(0),
        }))
    });
    runner.uses.fetch_add(1, Ordering::SeqCst);
    runner.thread.store(unsafe { libc::pthread_self() } as usize, Ordering::SeqCst);
    IN_TONDO.lock().unwrap_or_else(|e| e.into_inner()).push(runner);
    worker(|w| w.runner.set(Some(runner)));
    kept().runner.set(Some(runner));
    runner
}

/// As a thread that ran Tondo code ends: its runner leaves the list, so that
/// no signal goes to the thread, and serves the next thread that starts.
pub(super) fn runner_ended(kept: &Kept) {
    let Some(runner) = kept.runner.take() else { return };
    IN_TONDO.lock().unwrap_or_else(|e| e.into_inner()).retain(|&other| !std::ptr::eq(other, runner));
    runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    runner.frame.store(0, Ordering::SeqCst);
    runner.asked.store(false, Ordering::SeqCst);
    runner.native.store(false, Ordering::SeqCst);
    SPARE_RUNNERS.lock().unwrap_or_else(|e| e.into_inner()).push(runner);
}

/// From now on this thread runs Tondo code, once no collection runs.
pub(crate) fn enter_tondo() {
    let runner = running_here();
    loop {
        runner.running.store(true, Ordering::SeqCst);
        if !STOPPING.load(Ordering::SeqCst) {
            return;
        }
        // The thread that stopped the world runs on, and stays out of what
        // this stop and the next wait for.
        if STOPPED_BY.load(Ordering::SeqCst) == this_thread() {
            runner.running.store(false, Ordering::SeqCst);
            return;
        }
        runner.task.store(current(), Ordering::SeqCst);
        runner.frame.store(crate::trace::frame_pointer(), Ordering::SeqCst);
        runner.running.store(false, Ordering::SeqCst);
        let mut resumed = RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        while STOPPING.load(Ordering::SeqCst) {
            resumed = RESUMED.wait(resumed).unwrap_or_else(|e| e.into_inner());
        }
        drop(resumed);
        runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
}

pub(super) fn leave_tondo() {
    running_here().running.store(false, Ordering::SeqCst);
}

/// Takes this thread out of Tondo code where it is, as when it waits for
/// memory inside an allocation; whether it was in, to `enter_tondo` again.
/// Allocates nothing.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn pause_here() -> bool {
    worker(|w| w.runner.get()).is_some_and(|runner| runner.running.swap(false, Ordering::SeqCst))
}

/// `pause_here` for a task that waits on its thread, at `frame`, a frame of
/// its that lives while it waits: where it stands is kept, as a stop keeps
/// it, so that a dump or a stop of the debugger's (`standing`) finds its
/// frames, not those of its last switch. `go_on_here` takes it back.
pub(crate) fn pause_standing(frame: usize) -> bool {
    let Some(runner) = worker(|w| w.runner.get()) else { return false };
    runner.task.store(current(), Ordering::SeqCst);
    runner.frame.store(frame, Ordering::SeqCst);
    let paused = runner.running.swap(false, Ordering::SeqCst);
    if !paused {
        runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
    paused
}

/// Back into Tondo code after `pause_standing`.
pub(crate) fn go_on_here() {
    enter_tondo();
    if let Some(runner) = worker(|w| w.runner.get()) {
        runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
}

/// Where a line of a debug build lets a stop of the world, as a dump's or
/// the collector's, take its thread: a loop that calls nothing stops at
/// its next line.
pub(crate) fn stop_point() {
    if STOPPING.load(Ordering::Relaxed) {
        leave_tondo();
        enter_tondo();
    }
}

/// Where a running task lets a collection run: between two steps.
pub(super) fn safe_point() {
    if STOPPING.load(Ordering::Relaxed) {
        leave_tondo();
        enter_tondo();
    }
    if cycles::owed() {
        leave_tondo();
        cycles::assist();
        enter_tondo();
    }
}

/// Stops every thread at its next safe point, for the cycle collector;
/// gives up after `timeout`, when a task runs long without one.
pub(crate) fn stop_world(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    // One at a time: the first to end would let the world go on under another.
    while STOPPER.swap(true, Ordering::SeqCst) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::yield_now();
    }
    STOPPED_BY.store(this_thread(), Ordering::SeqCst);
    STOPPING.store(true, Ordering::SeqCst);
    attend(true);
    let threads = IN_TONDO.lock().unwrap_or_else(|e| e.into_inner()).clone();
    loop {
        if threads.iter().all(|runner| !runner.running.load(Ordering::SeqCst)) {
            return true;
        }
        if Instant::now() >= deadline {
            resume_world();
            return false;
        }
        std::thread::yield_now();
    }
}

/// A lock if it comes soon: another thread may be in what it guards, and
/// a fork does not wait for long.
pub(crate) fn soon<T>(lock: &'static Mutex<T>) -> Option<MutexGuard<'static, T>> {
    held_within(lock, Waiting::Each)
}

/// How long a fork waits for the locks another thread may keep: fifty
/// tries a millisecond apart for each, or until one time for all of them.
#[derive(Clone, Copy)]
pub(crate) enum Waiting {
    Each,
    Until(Instant),
}

impl Waiting {
    /// After the `tries`-th try that failed: a millisecond, and whether to
    /// try again.
    pub(crate) fn again(self, tries: u32) -> bool {
        std::thread::sleep(Duration::from_millis(1));
        match self {
            Waiting::Each => tries < 50,
            Waiting::Until(until) => Instant::now() < until,
        }
    }
}

/// A lock if it comes within `waiting`.
pub(crate) fn held_within<T>(lock: &'static Mutex<T>, waiting: Waiting) -> Option<MutexGuard<'static, T>> {
    let mut tries = 0;
    loop {
        match lock.try_lock() {
            Ok(held) => return Some(held),
            Err(std::sync::TryLockError::Poisoned(held)) => return Some(held.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                tries += 1;
                if !waiting.again(tries) {
                    return None;
                }
            }
        }
    }
}

/// Forks a copy of the process that goes on running, on this thread alone.
/// What another thread is in the middle of stays so in the copy, with no
/// one to end it: the scheduler's locks, those of the objects a tool may
/// follow, of the positions of long texts and of the chunks regions share,
/// are held across the fork, so that the copy has them free, and a stop of
/// the world ends there. When another thread keeps one of them longer than
/// a fork waits, as on a machine too busy to run it, there is no copy,
/// which would wait for it forever.
pub(crate) fn fork_copy() -> std::io::Result<i32> {
    // In order, and none after one that does not come.
    let held = (|| {
        Some((
            soon(&QUEUE)?,
            soon(&IN_TONDO)?,
            soon(crate::cycles::wanted())?,
            crate::strings::positions_held(Waiting::Each).ok()?,
            crate::heap::objects_held(Waiting::Each).ok()?,
            crate::regions::shared_held(Waiting::Each).ok()?,
        ))
    })();
    let Some(held) = held else {
        let why = "another thread holds the scheduler, which a copy could never have: try again";
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, why));
    };
    let pid = unsafe { libc::fork() };
    drop(held);
    if pid < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if pid == 0 {
        if STOPPING.swap(false, Ordering::SeqCst) {
            attend(false);
        }
        STOPPED_BY.store(0, Ordering::SeqCst);
        STOPPER.store(false, Ordering::SeqCst);
        crate::cycles::forked();
    }
    Ok(pid)
}

pub(crate) fn resume_world() {
    STOPPING.store(false, Ordering::SeqCst);
    attend(false);
    let resumed = RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    RESUMED.notify_all();
    drop(resumed);
    STOPPED_BY.store(0, Ordering::SeqCst);
    STOPPER.store(false, Ordering::SeqCst);
}

/// The tests that keep a lock a copy takes, or take them all: one at a
/// time, as one's copy would wait for what another keeps, or fail on it and
/// name a lock that is not the one it kept. And those that stop the world
/// against a timeout, which takes `IN_TONDO`: the stoppers of one, taking
/// `STOPPER` in turns as fast as they can, would keep another's stop from
/// ever taking it before its timeout.
#[cfg(test)]
pub(super) static COPY_TESTS: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// The cycle collector, a dump and a logpoint each stop the world, and
    /// the first to end must not let it go on under another
    /// (testing/models/Stop.tla).
    /// A fork while another thread keeps the scheduler's queue longer than it
    /// waits makes no copy: the copy would wait for that lock forever, as a
    /// held copy of a recording once did on a busy machine.
    #[test]
    fn a_fork_makes_no_copy_while_the_scheduler_is_held() {
        no_copy_while(|| super::super::QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// The same while another thread keeps the objects a tool follows.
    #[test]
    fn a_fork_makes_no_copy_while_the_objects_are_held() {
        no_copy_while(|| crate::heap::objects_held(super::Waiting::Each).expect("the objects' shards"));
    }

    /// The same while another thread takes or gives back one of the chunks
    /// regions share: the copy would spin for their lock forever.
    #[test]
    fn a_fork_makes_no_copy_while_the_chunks_of_regions_are_held() {
        no_copy_while(|| crate::regions::shared_held(super::Waiting::Each).expect("the chunks' lock"));
    }

    /// The same while another thread indexes or frees a long text: the copy
    /// would wait for the slot of its positions forever.
    #[test]
    fn a_fork_makes_no_copy_while_the_positions_of_a_text_are_held() {
        no_copy_while(|| crate::strings::POSITIONS[3].lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// A fork while another thread keeps what `hold` takes until the fork
    /// answers, however long its waits take on a busy machine. One at a
    /// time, as a fork takes what the others hold.
    fn no_copy_while<G>(hold: impl FnOnce() -> G + Send + 'static) {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (held, taken) = std::sync::mpsc::channel();
        let (answered, heard) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let guard = hold();
            held.send(()).unwrap();
            let _ = heard.recv();
            drop(guard);
        });
        taken.recv().unwrap();
        let forked = super::fork_copy();
        if let Ok(0) = forked {
            unsafe { libc::_exit(0) };
        }
        answered.send(()).unwrap();
        assert!(forked.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock), "{forked:?}");
        holder.join().unwrap();
    }

    /// A thread that ran Tondo code and called C, as a thread of C that
    /// calls a program does, leaves neither list as it ends: no signal goes
    /// to a thread that is gone, and the lists do not grow with every thread.
    #[test]
    fn a_thread_that_ends_leaves_the_lists() {
        let (runner, in_c, uses) = std::thread::spawn(|| {
            super::super::kept();
            super::enter_tondo();
            super::leave_tondo();
            let runner = super::running_here();
            let in_c = super::super::in_c() as *const super::super::InC as usize;
            (runner as *const super::Runner as usize, in_c, runner.uses.load(Ordering::SeqCst))
        })
        .join()
        .unwrap();
        let runners = super::IN_TONDO.lock().unwrap_or_else(|e| e.into_inner());
        // Another test's thread may have taken the runner since, as its
        // next use, with a handle that may be this thread's again.
        assert!(
            !runners
                .iter()
                .any(|&r| r as *const super::Runner as usize == runner && r.uses.load(Ordering::SeqCst) == uses)
        );
        drop(runners);
        // Only this test calls C outside compiled code.
        let callers = super::super::CALLERS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!callers.iter().any(|&c| c as *const super::super::InC as usize == in_c));
    }

    #[test]
    fn one_stops_the_world_at_a_time() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        let stoppers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..2000 {
                        if super::stop_world(Duration::from_millis(50)) {
                            assert_eq!(INSIDE.fetch_add(1, Ordering::SeqCst), 0, "two stopped the world");
                            std::thread::yield_now();
                            INSIDE.fetch_sub(1, Ordering::SeqCst);
                            super::resume_world();
                        }
                    }
                })
            })
            .collect();
        stoppers.into_iter().for_each(|stopper| stopper.join().unwrap());
    }
}
