//! The threads of the runtime and those of C that wait for it: how many there
//! are, how the runtime starts one, and how the program waits for those of C
//! and for its tasks to be freed as it ends (docs/refactor.md, phase 2).

use super::*;

/// The threads there were as the program started that cannot call it back,
/// by the number the system lists them under: the one it starts on, and an
/// emulator's own.
static STARTED_WITH: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// At the program's start, on its thread, before the runtime starts any.
/// Another there is already is one a library's constructor started, which
/// may call the program later, or an emulator's, which is there in every
/// program it runs: only under one are they all taken for its own.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn started_with() {
    let listed = if emulated() { thread_ids().ok() } else { None };
    let threads = listed.unwrap_or_else(|| vec![thread_id()]);
    *STARTED_WITH.lock().unwrap_or_else(|e| e.into_inner()) = threads;
}

/// In a copy of the process (`fork_copy`), on the one thread it has, which
/// the system lists under a number of its own.
pub(super) fn started_as_a_copy() {
    *STARTED_WITH.lock().unwrap_or_else(|e| e.into_inner()) = vec![thread_id()];
}

/// The threads that cannot call the program back, by the number the system
/// lists them under: those it started with, the runtime's, each from its
/// first step to its last, and those of C that wait for a task of theirs,
/// until it is notified or ends. Each says so of itself in what is kept for
/// it anyway, with no lock, and only a look for a deadlock gathers them.
/// None while a thread is being started: the look comes again.
///
/// They are named, not counted: against a count, a thread that ended
/// between it and the system's, or since the start, left its place to one
/// of C's, and a deadlock was said while that one was about to call.
fn known() -> Option<Vec<u64>> {
    let mut known = STARTED_WITH.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // One that starts a thread may hold this until another ends, and the
    // look has the scheduler's lock.
    known.extend(STARTED_THREADS.try_lock().ok()?.iter().map(|started| started.number.load(Ordering::SeqCst)));
    let every = EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner());
    known.extend(every.iter().map(|&kept| unsafe { &*(kept as *const Kept) }.cannot_call_as()));
    drop(every);
    // Of one that has not begun or does not wait: no thread's, which the
    // system's list may give for one it could not name.
    known.retain(|&number| number != 0);
    Some(known)
}

/// Whether a thread of C's may call the program back: one the system lists
/// that is not known, as one of the runtime's being made or ending is until
/// a later look. The known are read first, so that one that ends meanwhile
/// hides nobody, and one that begins is not known yet. Nobody is said only
/// by two lists that agree: Linux leaves a living thread out of
/// `/proc/self/task` when the one before it ends as it is read, and the next
/// list does not have the one that ended.
pub(super) fn may_call_back(mut listed: impl FnMut() -> std::io::Result<Vec<u64>>) -> bool {
    let Some(known) = known() else { return true };
    let mut all_known = || -> std::io::Result<Option<Vec<u64>>> {
        let threads = listed()?;
        Ok(threads.iter().all(|thread| known.contains(thread)).then_some(threads))
    };
    let nobody = all_known().and_then(|first| Ok(first.is_some() && all_known()? == first));
    match nobody {
        Ok(nobody) => !nobody,
        // Not to know is not to know of nobody, unless C has no function of
        // the program to call.
        Err(error) => {
            let known = super::foreign::known_to_c();
            if known {
                waits_unknown(error);
            }
            known
        }
    }
}

/// How long every task waits, with no list of the threads, before the
/// program says so.
const UNKNOWN_SAID_AFTER: Duration = Duration::from_secs(5);

/// The system does not list the threads, as at the limit of descriptors, so
/// a program whose tasks all wait may be in a deadlock that no look can say:
/// after a while it says that once, and goes on waiting.
fn waits_unknown(error: std::io::Error) {
    static LOOKS: Mutex<Option<(Instant, Instant)>> = Mutex::new(None);
    static SAID: AtomicBool = AtomicBool::new(false);
    let now = Instant::now();
    let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
    // Looks far apart are of different waits.
    let since = looks.filter(|&(_, last)| now - last < 10 * super::work::RECHECK).map_or(now, |(since, _)| since);
    *looks = Some((since, now));
    if now - since >= UNKNOWN_SAID_AFTER && !SAID.swap(true, Ordering::SeqCst) {
        let line = format!(
            "tondo: every task has waited for {} seconds, which is a deadlock unless a thread of C wakes one, and the system does not list the program's threads ({error}): it goes on waiting\n",
            UNKNOWN_SAID_AFTER.as_secs()
        );
        unsafe { libc::write(2, line.as_ptr().cast(), line.len()) };
    }
}

/// Calls from threads of C that have not returned.
pub(super) static FOREIGN_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Whether a call from a thread of C still runs.
pub(crate) fn foreign_calls() -> bool {
    FOREIGN_CALLS.load(Ordering::SeqCst) > 0 || calls_on_their_stacks()
}

/// Whether a call of C's runs on its thread, which each counts for itself:
/// most are in no other count (`Task::native`).
fn calls_on_their_stacks() -> bool {
    let every = EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner());
    every.iter().any(|&kept| unsafe { &*(kept as *const Kept) }.calling.load(Ordering::SeqCst))
}

/// Whether the calls from threads of C that begin wait (`HeldCalls`), and how
/// many do.
static CALLS_HELD: AtomicBool = AtomicBool::new(false);
static CALLS_THAT_WAIT: AtomicUsize = AtomicUsize::new(0);

/// Whether a call from a thread of C waits for the calls to be let go. One that
/// came is seen here, or in `foreign_calls` by who looks there first.
pub(crate) fn a_call_waits() -> bool {
    CALLS_THAT_WAIT.load(Ordering::SeqCst) > 0
}

/// While it lives, a call from a thread of C that begins waits: the check of
/// leaks lets go of what such a call would use, or make again. Not in a recorded
/// run, whose calls come in their order.
pub(crate) struct HeldCalls;

impl HeldCalls {
    pub(crate) fn new() -> HeldCalls {
        CALLS_HELD.store(true, Ordering::SeqCst);
        HeldCalls
    }
}

impl Drop for HeldCalls {
    fn drop(&mut self) {
        CALLS_HELD.store(false, Ordering::SeqCst);
    }
}

/// A call begins on this thread of C, in a program whose leaks are checked. It
/// says that it runs before it reads whether the calls are held, and who holds
/// them says so before it looks for one that runs (`foreign_calls`), all
/// sequentially consistent: one of the two sees the other. While it waits it does
/// not say that it runs, or it would look like a call under way, but that it waits
/// (`a_call_waits`), before it takes the other back.
pub(super) fn begins_unless_held(kept: &Kept) {
    kept.calling.store(true, Ordering::SeqCst);
    if !CALLS_HELD.load(Ordering::SeqCst) {
        return;
    }
    CALLS_THAT_WAIT.fetch_add(1, Ordering::SeqCst);
    while CALLS_HELD.load(Ordering::SeqCst) {
        kept.calling.store(false, Ordering::SeqCst);
        while CALLS_HELD.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        kept.calling.store(true, Ordering::SeqCst);
    }
    CALLS_THAT_WAIT.fetch_sub(1, Ordering::SeqCst);
}

/// `work` as a call of this thread of C, in a program whose leaks are checked.
#[cfg(test)]
pub(crate) fn a_call(work: impl FnOnce()) {
    let kept = kept();
    begins_unless_held(kept);
    work();
    kept.calling.store(false, Ordering::SeqCst);
}

/// Whether one of those calls has something to do: it computes, or is in a
/// call of C of its own, and does not wait for a task or an event.
pub(super) fn a_call_works() -> bool {
    let every = EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut kept = every.iter().map(|&kept| unsafe { &*(kept as *const Kept) });
    kept.any(|kept| kept.calling.load(Ordering::Acquire) && kept.waiting.load(Ordering::SeqCst) == 0)
}

/// The bounds of the stack of C's thread that `task`, a call of its
/// (`Task::native`), runs on, unless the system did not tell them or
/// another thread keeps the list, which a crash does not wait for.
pub(super) fn call_stack(task: *mut Task) -> Result<(usize, usize), Unseen> {
    let every = soon(&EVERY_KEPT).ok_or(Unseen::Threads)?;
    let mut kept = every.iter().map(|&kept| unsafe { &*(kept as *const Kept) });
    kept.find(|kept| kept.call.get() as *mut Task == task)
        .map(|kept| kept.own_stack.get())
        .filter(|bounds| bounds.1 != 0)
        .ok_or(Unseen::Bounds)
}

/// The next thread's shard of the registry.
static SHARD_TURN: AtomicUsize = AtomicUsize::new(0);

impl Kept {
    /// The number and the shard of the registry of a call on this thread's
    /// stack: numbers from a run of them this thread takes at a time, and
    /// its own shard, which few other threads share.
    pub(super) fn native(&self) -> (u64, u8) {
        const RUN: u64 = 1024;
        let (mut next, mut end) = self.ids.get();
        if next == end {
            next = TASK_IDS.fetch_add(RUN, Ordering::Relaxed);
            end = next + RUN;
        }
        self.ids.set((next + 1, end));
        (next, self.shard)
    }

    /// This thread waits for a task of its own: it cannot call back from
    /// now, until as many `may_call`.
    pub(super) fn cannot_call(&self) {
        if self.number.load(Ordering::Relaxed) == 0 {
            self.number.store(thread_id(), Ordering::Relaxed);
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
    }

    /// That task was notified or ended, on whichever thread.
    pub(super) fn may_call(&self) {
        self.waiting.fetch_sub(1, Ordering::SeqCst);
    }

    /// The number the system lists it under while it cannot call back, and
    /// 0 otherwise.
    fn cannot_call_as(&self) -> u64 {
        match self.waiting.load(Ordering::SeqCst) {
            0 => 0,
            _ => self.number.load(Ordering::Relaxed),
        }
    }

    /// This thread's block for a call of C's that runs on its stack, made
    /// once.
    pub(super) fn call_block(&self) -> *mut Task {
        if self.call.get().is_null() {
            self.call.set(Box::into_raw(Box::new(std::mem::MaybeUninit::uninit())));
        }
        self.call.get() as *mut Task
    }

    /// Looks up the bounds of this thread's own stack, where a call of C's
    /// runs (`Task::native`), once, before the call: the system's answer
    /// may allocate, which a signal's handler cannot.
    pub(super) fn find_stack(&self) {
        if self.own_stack.get().1 == 0
            && let Some(bounds) = unsafe { own_stack_bounds() }
        {
            self.own_stack.set(bounds);
        }
    }
}

/// A thread the runtime started, until it is joined: a library's end waits
/// for every one to be gone, its last steps too, which run the library's
/// code (toolchain 7.7). Those that ended are joined as others start.
pub(super) struct StartedThread {
    thread: libc::pthread_t,
    number: Arc<AtomicU64>,
}

/// The number of a thread the runtime started, which the system lists it
/// under, before it begins and once it ended: no thread has either.
const NOT_BEGUN: u64 = 0;
const ENDED: u64 = u64::MAX;

unsafe impl Send for StartedThread {}

pub(super) static STARTED_THREADS: Mutex<Vec<StartedThread>> = Mutex::new(Vec::new());

/// A thread the runtime started.
pub(crate) struct RuntimeThread {
    number: Arc<AtomicU64>,
}

impl RuntimeThread {
    /// Whether it ended.
    pub(crate) fn is_finished(&self) -> bool {
        self.number.load(Ordering::Acquire) == ENDED
    }

    /// Waits for it to end. Once it ended, another start may have joined it
    /// already, and a new thread may have its `pthread_t`: it is known by
    /// its `number`.
    pub(crate) fn join(self) {
        let mut started = STARTED_THREADS.lock().unwrap_or_else(|e| e.into_inner());
        let found = started.iter().position(|s| Arc::ptr_eq(&s.number, &self.number));
        let found = found.map(|at| started.swap_remove(at));
        drop(started);
        if let Some(found) = found {
            unsafe { libc::pthread_join(found.thread, std::ptr::null_mut()) };
        }
    }
}

/// Starts a runtime thread, counted while it runs. Refused one, as where its stack
/// finds no room, it asks once more when the garbage was collected, as a task's stack
/// does, unless this thread collects or no collector runs yet. One of a `ThreadSlot`
/// waits for that with `STARTING` held: a worker that comes to start another meanwhile
/// holds the collection back, and the program ends within the second. A recorded run starts
/// one alone (`turn::starts`), outside of what it records, and collects nothing for it:
/// its replay, which has the memory, would not.
pub(crate) fn spawn_thread(stack: Option<usize>, body: impl FnOnce() + Send + 'static) -> RuntimeThread {
    spawn(stack, None, Box::new(body), false)
}

/// `spawn_thread` with `stack`, or with `least`, if any, where the system refuses as
/// much: both are asked for before the garbage is collected, and once more after.
pub(super) fn spawn_with(
    stack: Option<usize>,
    least: Option<usize>,
    body: impl FnOnce() + Send + 'static,
) -> RuntimeThread {
    spawn(stack, least, Box::new(body), false)
}

fn spawn(stack: Option<usize>, least: Option<usize>, body: Body, quiet: bool) -> RuntimeThread {
    let started = start_with(stack, least, body, quiet).or_else(|refused| {
        match !crate::replay::on() && crate::cycles::collect_for_memory() {
            true => start_with(stack, least, refused.1, quiet),
            false => Err(refused),
        }
    });
    started.unwrap_or_else(|_| runtime_fault("cannot start a thread"))
}

/// `spawn_thread`, for a thread that never runs the program's code (`try_spawn_quiet`).
pub(crate) fn spawn_quiet(stack: Option<usize>, body: impl FnOnce() + Send + 'static) -> RuntimeThread {
    spawn(stack, None, Box::new(body), true)
}

/// `try_spawn_thread`, for a thread that never runs the program's code: a signal sent
/// to the process goes to one that does. A handler of the program's may call it, and
/// here it would find a lock of the runtime's taken by the thread that it stopped.
pub(crate) fn try_spawn_quiet(
    stack: Option<usize>,
    body: impl FnOnce() + Send + 'static,
) -> std::io::Result<RuntimeThread> {
    start_boxed(stack, Box::new(body), true).map_err(|(error, _)| error)
}

thread_local! {
    /// On a quiet thread, the signals that the program blocks, for the threads that
    /// it starts, as a worker that the monitor adds.
    static QUIET: Cell<Option<libc::sigset_t>> = const { Cell::new(None) };
}

/// The signals that the program blocks, on a quiet thread. Never inlined, as
/// `this_thread`.
#[inline(never)]
fn quiet_here() -> Option<libc::sigset_t> {
    QUIET.with(Cell::get)
}

/// Blocks `signals` alone on this thread.
fn blocks_only(signals: &libc::sigset_t) {
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, signals, std::ptr::null_mut()) };
}

/// Blocks `signals` beside those that this thread blocks, and gives these: one that the
/// program blocks, as to take it with `sigwait`, would end it where a thread did not.
fn blocks_too(signals: &libc::sigset_t) -> libc::sigset_t {
    unsafe {
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::pthread_sigmask(libc::SIG_BLOCK, signals, &mut before);
        before
    }
}

/// What a quiet thread blocks beside what the program does: all but the signals of a
/// fault, which are the thread's own, and the profiler's, which samples whichever
/// thread runs.
fn all_but_its_own() -> libc::sigset_t {
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut signals);
        for signal in crate::trace::FAULTS.into_iter().chain([libc::SIGSYS, libc::SIGPROF]) {
            libc::sigdelset(&mut signals, signal);
        }
        signals
    }
}

/// This thread, if quiet, runs the program's code from here on, as it ends the program.
pub(super) fn quiet_no_more() {
    if let Some(blocked) = QUIET.with(Cell::take) {
        blocks_only(&blocked);
    }
}

/// What a new thread runs.
struct Start {
    body: Box<dyn FnOnce() + Send>,
    number: Arc<AtomicU64>,
    /// The signals that the program blocks, where the new thread does not have them of
    /// the one that starts it, and whether it is to be quiet.
    blocked: Option<libc::sigset_t>,
    quiet: bool,
}

/// For the tests: while set, the system starts no thread, as at its limit.
#[cfg(test)]
pub(crate) static THREADS_REFUSED: AtomicBool = AtomicBool::new(false);
/// For the tests: how many starts `THREADS_REFUSED` refused, for a test to
/// see that one was asked for before it lets them through.
#[cfg(test)]
pub(crate) static THREADS_REFUSALS: AtomicUsize = AtomicUsize::new(0);
/// For the tests: how many threads the runtime started.
#[cfg(test)]
pub(crate) static THREADS_STARTED: AtomicUsize = AtomicUsize::new(0);
/// For the tests: how many of the next starts the system refuses, one each.
#[cfg(test)]
pub(crate) static THREADS_REFUSE_NEXT: AtomicUsize = AtomicUsize::new(0);
/// For the tests: the error of a refusal, `EAGAIN` unless a test says.
#[cfg(test)]
pub(crate) static THREADS_REFUSED_WITH: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(libc::EAGAIN);
/// For the tests: while set, a start waits before the system answers it,
/// counted in `THREADS_HOLDING` as it begins to wait.
#[cfg(test)]
pub(crate) static THREADS_HELD: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
pub(crate) static THREADS_HOLDING: AtomicUsize = AtomicUsize::new(0);

/// For the tests: the refusal of the system, if a test asks for one.
#[cfg(test)]
fn refused_in_test() -> Option<std::io::Error> {
    if THREADS_HELD.load(Ordering::SeqCst) {
        THREADS_HOLDING.fetch_add(1, Ordering::SeqCst);
        while THREADS_HELD.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
    }
    let once = THREADS_REFUSE_NEXT.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
    if !once && !THREADS_REFUSED.load(Ordering::SeqCst) {
        return None;
    }
    THREADS_REFUSALS.fetch_add(1, Ordering::SeqCst);
    Some(std::io::Error::from_raw_os_error(THREADS_REFUSED_WITH.load(Ordering::SeqCst)))
}

/// Starts a runtime thread, or says why the system would not. A thread of
/// POSIX's: std's `spawn` registers, on the thread that calls it, a
/// thread-local that drops, and in a library a thread of its host that
/// starts one would keep it loaded while it lives.
pub(crate) fn try_spawn_thread(
    stack: Option<usize>,
    body: impl FnOnce() + Send + 'static,
) -> std::io::Result<RuntimeThread> {
    start_boxed(stack, Box::new(body), false).map_err(|(error, _)| error)
}

/// `try_spawn_thread` with `stack`, or with `least` where the system refuses as much,
/// as at a limit of the process's addresses.
pub(super) fn try_spawn_with(
    stack: usize,
    least: usize,
    body: impl FnOnce() + Send + 'static,
) -> std::io::Result<RuntimeThread> {
    start_with(Some(stack), Some(least), Box::new(body), false).map_err(|(error, _)| error)
}

/// `start_boxed` with `stack`, or with `least`, if any, where that is refused.
fn start_with(stack: Option<usize>, least: Option<usize>, body: Body, quiet: bool) -> Result<RuntimeThread, Refused> {
    start_boxed(stack, body, quiet).or_else(|refused| match least {
        Some(_) => start_boxed(least, refused.1, quiet),
        None => Err(refused),
    })
}

/// How long a library's end asks the system again, a millisecond apart, for
/// a thread it refused as at its limit, on the monotonic clock: a second. A
/// limit that is not held for good passes as soon as a thread under it
/// ends, which takes milliseconds; held for a second, it is held by threads
/// that do not end, as the library's own that wait, and asking longer would
/// not free one. Counted in time, not in tries, which a machine under load
/// or an emulator stretches.
pub(crate) const END_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// The clock of a library's end's shortages of threads: the monotonic
/// clock, or in the tests one that a test holds and moves (`END_CLOCK`).
pub(crate) fn end_clock() -> std::time::Instant {
    #[cfg(test)]
    {
        let held = END_CLOCK.load(Ordering::SeqCst);
        if held != u64::MAX {
            return *END_CLOCK_BASE.get_or_init(std::time::Instant::now) + std::time::Duration::from_millis(held);
        }
    }
    std::time::Instant::now()
}

/// Whether a shortage of threads that began at `since`, a refusal of the
/// system before, has lasted `END_WAIT`: none that began not before does.
pub(crate) fn waited_at_end(since: Option<std::time::Instant>) -> bool {
    since.is_some_and(|since| end_clock().saturating_duration_since(since) >= END_WAIT)
}

/// For the tests: the end's clock held at this many milliseconds past the
/// moment of its first reading, or `u64::MAX` for the monotonic clock.
#[cfg(test)]
pub(crate) static END_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
#[cfg(test)]
static END_CLOCK_BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// For the tests: runs `end` on a thread of its own with the end's clock
/// held, checks that it asks the system for a thread again and again while
/// the clock stands, then moves the clock past `END_WAIT` and gives back
/// what `end` gave once it did without.
#[cfg(test)]
pub(crate) fn asks_again_until_the_end_waited<T: Send + 'static>(end: impl FnOnce() -> T + Send + 'static) -> T {
    let since = std::time::Instant::now();
    END_CLOCK.store(0, Ordering::SeqCst);
    let before = THREADS_REFUSALS.load(Ordering::SeqCst);
    let ending = std::thread::spawn(end);
    while THREADS_REFUSALS.load(Ordering::SeqCst) < before + 3 {
        assert!(since.elapsed() < std::time::Duration::from_secs(10), "the end did not ask three times within 10 s");
        std::thread::yield_now();
    }
    assert!(!ending.is_finished(), "the end did without while its clock stood");
    END_CLOCK.store(END_WAIT.as_millis() as u64, Ordering::SeqCst);
    let given = ending.join().unwrap();
    END_CLOCK.store(u64::MAX, Ordering::SeqCst);
    given
}

/// Whether the system may give later a thread it refused so: only at its
/// limit of threads (`EAGAIN`), which passes as threads under it end; a
/// lack of memory, a permission or an attribute it does not take would be
/// refused again.
pub(crate) fn refused_for_now(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::EAGAIN)
}

/// Starts a runtime thread at a library's end, where a refusal does not end
/// the host: asks again while the system refuses for now, for `END_WAIT`
/// from its first refusal, and past it, or at once for another refusal,
/// gives the body back with why, for the caller to run it on its own thread
/// after saying so (`said_at_end`).
pub(crate) fn start_at_end(stack: Option<usize>, mut body: Box<dyn FnOnce() + Send>) -> Result<RuntimeThread, Refused> {
    let mut refused_since = None;
    loop {
        match start_boxed(stack, body, false) {
            Ok(thread) => return Ok(thread),
            Err((error, back)) if refused_for_now(&error) && !waited_at_end(refused_since) => {
                refused_since.get_or_insert_with(end_clock);
                body = back;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(refused) => return Err(refused),
        }
    }
}

/// Says on the standard error, in one write and with no thread-local of
/// std's, what a library's end did otherwise as the system gave it no
/// thread, and why.
pub(crate) fn said_at_end(error: &std::io::Error, what: &str) {
    let asked = if refused_for_now(error) { " for a second" } else { "" };
    let line = format!("tondo: the end of the library had no thread from the system{asked} ({error}): {what}\n");
    unsafe { libc::write(2, line.as_ptr().cast(), line.len()) };
}

/// What a thread runs, boxed.
pub(crate) type Body = Box<dyn FnOnce() + Send>;
/// Why the system refused a thread, and the body it was to run.
pub(crate) type Refused = (std::io::Error, Body);

/// `try_spawn_thread` of a boxed body, or `try_spawn_quiet`, which a refusal gives back.
fn start_boxed(stack: Option<usize>, body: Box<dyn FnOnce() + Send>, quiet: bool) -> Result<RuntimeThread, Refused> {
    #[cfg(test)]
    if let Some(error) = refused_in_test() {
        return Err((error, body));
    }
    struct Running(Arc<AtomicU64>);
    impl Drop for Running {
        fn drop(&mut self) {
            super::stalls::here(super::stalls::Point::End);
            crate::diagnostics::retire_here();
            self.0.store(ENDED, Ordering::SeqCst);
        }
    }
    extern "C" fn begin(start: *mut libc::c_void) -> *mut libc::c_void {
        RUNTIME_THREAD.with(|runtime| runtime.set(true));
        let start = unsafe { Box::from_raw(start as *mut Start) };
        start.number.store(thread_id(), Ordering::SeqCst);
        match start.blocked {
            Some(blocked) if start.quiet => QUIET.with(|quiet| quiet.set(Some(blocked))),
            Some(blocked) => blocks_only(&blocked),
            None => {}
        }
        let _running = Running(start.number);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        crate::unloading::std_key::find();
        (start.body)();
        std::ptr::null_mut()
    }
    let number = Arc::new(AtomicU64::new(NOT_BEGUN));
    let by_a_quiet_one = quiet_here();
    // Blocked here while it starts: the new thread begins as this one is, and no signal
    // finds it before it could block them.
    let before = (quiet && by_a_quiet_one.is_none()).then(|| blocks_too(&all_but_its_own()));
    let blocked = by_a_quiet_one.or(before);
    let start = Box::into_raw(Box::new(Start { body, number: number.clone(), blocked, quiet }));
    let mut thread: libc::pthread_t = unsafe { std::mem::zeroed() };
    let status = unsafe {
        let mut attributes: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut attributes);
        // As std's, two megabytes unless said.
        let size = stack.unwrap_or(2 << 20).max(libc::PTHREAD_STACK_MIN);
        libc::pthread_attr_setstacksize(&mut attributes, size);
        let status = libc::pthread_create(&mut thread, &attributes, begin, start as *mut libc::c_void);
        libc::pthread_attr_destroy(&mut attributes);
        status
    };
    if let Some(before) = before {
        blocks_only(&before);
    }
    if status != 0 {
        let start = unsafe { Box::from_raw(start) };
        return Err((std::io::Error::from_raw_os_error(status), start.body));
    }
    let mut started = STARTED_THREADS.lock().unwrap_or_else(|e| e.into_inner());
    let mut at = 0;
    while at < started.len() {
        if started[at].number.load(Ordering::Acquire) == ENDED {
            let ended = started.swap_remove(at);
            unsafe { libc::pthread_join(ended.thread, std::ptr::null_mut()) };
        } else {
            at += 1;
        }
    }
    started.push(StartedThread { thread, number: number.clone() });
    #[cfg(test)]
    THREADS_STARTED.fetch_add(1, Ordering::SeqCst);
    Ok(RuntimeThread { number })
}

thread_local! {
    /// Set on the threads the runtime started.
    static RUNTIME_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether the runtime started this thread. Never inlined, as `this_thread`.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
#[inline(never)]
pub(crate) fn of_the_runtime() -> bool {
    RUNTIME_THREAD.with(Cell::get)
}

/// Moves the running task of a call from C, in a library, from the thread
/// of its host onto a worker, before it uses what keeps thread-locals that
/// drop, as tokio does: in glibc each would keep the library loaded while
/// that thread of the host lives. It goes on there as after a wait: the
/// caller reads no thread-local after this but through a function never
/// inlined, which finds the worker's.
#[inline(never)]
pub(crate) fn leave_host_thread() {
    if !crate::library() || RUNTIME_THREAD.with(Cell::get) || exploring().is_some() {
        return;
    }
    let task = current();
    // A task with C's frames on its stack goes on on this thread, as when
    // it waits (`park`).
    if task.is_null() || stays(task) {
        return;
    }
    unsafe {
        // Notified at once: the thread it leaves schedules it for a worker.
        // A task running here may be notified already, which is the same
        // state: a notifier leaves it so and wakes nothing. That notice is
        // for no wait of this call, which makes its waits after this, and a
        // wait that ended checks again what it waited for.
        (*task).state.swap(NOTIFIED, Ordering::AcqRel);
        switch(&mut (*task).sp, *home());
    }
}

/// Waits until every thread the runtime started is gone, once each was
/// told to end.
pub(crate) fn join_threads() {
    loop {
        let started = std::mem::take(&mut *STARTED_THREADS.lock().unwrap_or_else(|e| e.into_inner()));
        if started.is_empty() {
            return;
        }
        for thread in started {
            unsafe { libc::pthread_join(thread.thread, std::ptr::null_mut()) };
        }
    }
}

/// The number the system lists the calling thread under (`thread_ids`).
/// Read where the list is, as `/proc` numbers the threads by the PID
/// namespace that mounted it, and `gettid` by the process's own: in one of
/// its own under its parent's `/proc`, no thread would be known.
#[cfg(target_os = "linux")]
pub(super) fn thread_id() -> u64 {
    let _outside = crate::replay::Outside::enter();
    // `<process>/task/<thread>`, of two numbers of ten digits at most.
    let mut link = [0u8; 32];
    let length = unsafe { libc::readlink(c"/proc/thread-self".as_ptr(), link.as_mut_ptr().cast(), link.len()) };
    let read = link.get(..length.max(0) as usize).and_then(|link| link.rsplit(|&byte| byte == b'/').next());
    let number = read.and_then(|number| std::str::from_utf8(number).ok()?.parse().ok());
    number.unwrap_or_else(|| unsafe { libc::syscall(libc::SYS_gettid) } as u64)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn thread_id() -> u64 {
    let mut id = 0;
    unsafe { libc::pthread_threadid_np(0, &mut id) };
    id
}

/// Whether an emulator runs the program. qemu's answers for the program's
/// own executable at `/proc/self/exe`, and lets through the same link of the
/// calling thread's, which is of the emulator.
#[cfg(target_os = "linux")]
pub(crate) fn emulated() -> bool {
    let executable = |link: &std::ffi::CStr| {
        let mut path = [0u8; libc::PATH_MAX as usize];
        let length = unsafe { libc::readlink(link.as_ptr(), path.as_mut_ptr().cast(), path.len()) };
        (length > 0).then(|| path[..length as usize].to_vec())
    };
    let ran = executable(c"/proc/thread-self/exe");
    ran.is_some() && ran != executable(c"/proc/self/exe")
}

/// Whether Rosetta runs the program, which has a thread of its own in it.
#[cfg(not(target_os = "linux"))]
pub(crate) fn emulated() -> bool {
    let (mut translated, mut size) = (0i32, std::mem::size_of::<i32>());
    let name = c"sysctl.proc_translated".as_ptr();
    let read = unsafe { libc::sysctlbyname(name, (&raw mut translated).cast(), &mut size, std::ptr::null_mut(), 0) };
    read == 0 && translated == 1
}

/// The threads of the process.
#[cfg(target_os = "linux")]
pub(crate) fn thread_ids() -> std::io::Result<Vec<u64>> {
    Ok(crate::diagnostics::numbered(c"/proc/self/task")?.into_iter().map(|id| id as u64).collect())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn thread_ids() -> std::io::Result<Vec<u64>> {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_threads(task: u32, threads: *mut *mut u32, count: *mut u32) -> i32;
        fn thread_info(thread: u32, flavor: i32, info: *mut u64, count: *mut u32) -> i32;
        fn mach_port_deallocate(task: u32, port: u32) -> i32;
        fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
    }
    /// `thread_identifier_info`: the thread's number, then two addresses, in
    /// words of four bytes.
    const THREAD_IDENTIFIER_INFO: i32 = 4;
    unsafe {
        let task = mach_task_self_;
        let (mut threads, mut count) = (std::ptr::null_mut(), 0u32);
        let failed = task_threads(task, &mut threads, &mut count);
        if failed != 0 {
            return Err(std::io::Error::other(format!("task_threads gave {failed}")));
        }
        let mut ids = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            let (thread, mut info, mut words) = (*threads.add(index), [0u64; 3], 6u32);
            // One that gives none, as it ends, is 0, which is no thread's.
            thread_info(thread, THREAD_IDENTIFIER_INFO, info.as_mut_ptr(), &mut words);
            ids.push(info[0]);
            mach_port_deallocate(task, thread);
        }
        vm_deallocate(task, threads as usize, count as usize * 4);
        Ok(ids)
    }
}

/// A thread the runtime starts once, as the monitor, and again when a
/// library that ended is called again; it sleeps until woken, as std's
/// `park` does.
pub(crate) struct ThreadSlot {
    started: AtomicBool,
    woken: Mutex<bool>,
    wake: Condvar,
}

/// Held while a thread of a `ThreadSlot` starts, from its check to its
/// place among the runtime's threads.
static STARTING: Mutex<()> = Mutex::new(());

/// Once a library's end said it stops (`stopping`): waits for a thread of
/// a `ThreadSlot` that started before it did, so that `join_threads` finds
/// it among those it joins. One that checks after it starts none.
pub(crate) fn starts_settled() {
    #[cfg(test)]
    if STARTING.try_lock().is_err() {
        SETTLING_WAITED.store(true, Ordering::SeqCst);
    }
    drop(STARTING.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Set as `starts_settled` waits for a start in progress, for a test.
#[cfg(test)]
static SETTLING_WAITED: AtomicBool = AtomicBool::new(false);

impl ThreadSlot {
    pub(crate) const fn new() -> ThreadSlot {
        ThreadSlot { started: AtomicBool::new(false), woken: Mutex::new(false), wake: Condvar::new() }
    }

    /// Starts the thread with `start`, unless it was, or a library's
    /// runtime ends (`stopping`): it would watch what is gone, and, woken
    /// once the end joined the runtime's threads, as by a wake of the
    /// host's futures that the end of a runtime of HTTP makes, it would
    /// outlive the library, in code the system unmaps.
    pub(crate) fn start_once(&self, start: impl FnOnce() -> RuntimeThread) {
        if self.started.load(Ordering::Acquire) {
            return;
        }
        let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        if !self.started.load(Ordering::Acquire) && !stopping() {
            start();
            self.started.store(true, Ordering::Release);
        }
    }

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// On the thread: sleeps until woken since it last slept.
    pub(crate) fn park(&self) {
        let mut woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        while !*woken {
            woken = self.wake.wait(woken).unwrap_or_else(|e| e.into_inner());
        }
        *woken = false;
    }

    /// On the thread: sleeps until woken since it last slept, or until
    /// `at` if given.
    pub(crate) fn park_until(&self, at: Option<Instant>) {
        let Some(at) = at else { return self.park() };
        let mut woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        while !*woken {
            let Some(left) = at.checked_duration_since(Instant::now()) else { break };
            woken = self.wake.wait_timeout(woken, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        *woken = false;
    }

    /// For a test: runs `work` with its lock held.
    #[cfg(test)]
    pub(crate) fn while_held(&self, work: impl FnOnce()) {
        let _held = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        work();
    }

    pub(crate) fn unpark(&self) {
        *self.woken.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_one();
    }

    /// Forgets the thread, which ended.
    pub(super) fn clear(&self) {
        self.started.store(false, Ordering::Release);
        *self.woken.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
}

/// What the runtime keeps for a thread, given back when the thread ends:
/// its signal stack and its spare task stacks. Not in thread-locals that
/// drop: a destructor due holds a library loaded, in glibc, for as long as
/// the thread of its host that called it lives. A key of POSIX threads,
/// which a library's end deletes, holds them instead.
pub(crate) struct Kept {
    /// The thread's signal stack, when the runtime made it.
    pub(crate) signal: Cell<*mut libc::c_void>,
    /// Whether the thread's signal stack was looked at.
    pub(crate) guarded: Cell<bool>,
    /// Its spare task stacks (`own_stacks`), as `Worker::stacks`.
    pub(super) stacks: Cell<*mut Vec<Stack>>,
    /// Its spare blocks of spawned tasks (`spare_blocks`).
    pub(super) blocks: Cell<*mut Vec<*mut Spawned>>,
    /// Room for the blocks of a task that C calls into from outside, as the handler of
    /// a signal does, which may allocate nothing (`called_from_outside`).
    pub(super) room: Cell<Vec<Block>>,
    /// What other parts of the runtime keep for it, each with what frees
    /// it (`keep_until_end`).
    ends: Cell<Vec<(Free, *mut u8)>>,
    /// The key's number when it was put under it.
    generation: Cell<usize>,
    /// The bounds of the thread's own stack, once looked up.
    own_stack: Cell<(usize, usize)>,
    /// Its thread-locals that a handler of a signal reads.
    here: Here,
    /// The block a call of C's on its stack is a task in, from one call to
    /// the next (`Task::native`), and whether one runs now on this thread,
    /// there or as a task that leaves it if it waits, as a library's do.
    call: Cell<*mut std::mem::MaybeUninit<Task>>,
    pub(super) calling: AtomicBool,
    /// Where one thread at a time runs the program (`turn`): its number, and
    /// whether it runs the first stretch of a call, beside the owner.
    pub(super) turn: Cell<u64>,
    pub(super) beside: Cell<bool>,
    /// Whether a call of C that it is in holds the clock of an order (`orders`).
    pub(super) clock_held: Cell<bool>,
    /// The virtual clock of a writer on an I/O thread, restored after each
    /// job. The task itself may resume on a different worker.
    pub(crate) pool_clock: Cell<u32>,
    /// The numbers its calls take next, from a run the others do not.
    ids: Cell<(u64, u64)>,
    /// How many waits for a task of its own hold it, during which it cannot
    /// call back (`known`), and the number the system lists it under, once
    /// it waited. More than one in a drawn order or a recording, where a
    /// thread whose call waits runs the others: one of them may wait on it,
    /// inside C, as that call ends.
    waiting: AtomicU32,
    number: AtomicU64,
    /// Its shard of the registry (`native`).
    shard: u8,
    /// What its `Worker` was given as it ran Tondo code, which it gives
    /// back as it ends (`worker_ended`): read here, as its thread-locals
    /// may be gone by then, as on macOS.
    pub(super) runner: Cell<Option<&'static Runner>>,
    pub(super) in_c: Cell<*const InC>,
    pub(super) waits: Cell<*mut Vec<Arc<Wait>>>,
    pub(super) helds: Cell<*mut Vec<Vec<Held>>>,
    pub(super) turns: Cell<*mut Vec<Arc<dyn Turned>>>,
    pub(super) events: Cell<*mut crate::poll::Events>,
    /// The chunks of regions it keeps for its next ones, linked
    /// (`regions`), which go to the list the threads share as it ends.
    pub(crate) chunks: Cell<*mut u8>,
}

/// What frees a value a thread keeps (`keep_until_end`).
type Free = unsafe fn(*mut u8, bool);

thread_local! {
    static KEPT: Cell<*mut Kept> = const { Cell::new(std::ptr::null_mut()) };
}

/// The key, while a runtime runs, and its number, which a library's end
/// changes.
static KEY: Mutex<Option<libc::pthread_key_t>> = Mutex::new(None);
static GENERATION: AtomicUsize = AtomicUsize::new(1);
/// The key and one more, for a handler of a signal, or 0 with none.
static HANDLERS_KEY: AtomicUsize = AtomicUsize::new(0);
/// Every thread's, for a library's end, which frees their spare stacks, and
/// for a look for a deadlock (`known`).
pub(super) static EVERY_KEPT: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// What the runtime keeps for this thread. Never inlined: a task may
/// resume on another thread, and its caller must not keep this thread's.
#[inline(never)]
pub(crate) fn kept() -> &'static Kept {
    let mut kept = KEPT.with(Cell::get);
    if kept.is_null() {
        let new = Kept {
            signal: Cell::new(std::ptr::null_mut()),
            guarded: Cell::new(false),
            stacks: Cell::new(std::ptr::null_mut()),
            blocks: Cell::new(std::ptr::null_mut()),
            room: Cell::new(Vec::with_capacity(32)),
            ends: Cell::new(Vec::new()),
            generation: Cell::new(0),
            own_stack: Cell::new((0, 0)),
            here: Here::of_thread(),
            call: Cell::new(std::ptr::null_mut()),
            calling: AtomicBool::new(false),
            turn: Cell::new(0),
            beside: Cell::new(false),
            clock_held: Cell::new(false),
            pool_clock: Cell::new(0),
            ids: Cell::new((0, 0)),
            waiting: AtomicU32::new(0),
            number: AtomicU64::new(0),
            shard: (SHARD_TURN.fetch_add(1, Ordering::Relaxed) % SHARDS) as u8,
            // What the thread was given before this.
            runner: Cell::new(worker(|w| w.runner.get())),
            in_c: Cell::new(worker(|w| w.in_c.get())),
            waits: Cell::new(worker(|w| w.waits.get())),
            helds: Cell::new(worker(|w| w.helds.get())),
            turns: Cell::new(worker(|w| w.turns.get())),
            events: Cell::new(worker(|w| w.events.get())),
            chunks: Cell::new(std::ptr::null_mut()),
        };
        kept = Box::into_raw(Box::new(new));
        KEPT.with(|cell| cell.set(kept));
        EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(kept as usize);
    }
    let kept = unsafe { &*kept };
    let generation = GENERATION.load(Ordering::Acquire);
    if kept.generation.get() != generation {
        let mut key = KEY.lock().unwrap_or_else(|e| e.into_inner());
        let key = *key.get_or_insert_with(|| {
            let mut key = 0;
            unsafe { libc::pthread_key_create(&mut key, Some(thread_ended)) };
            HANDLERS_KEY.store(key as usize + 1, Ordering::Release);
            key
        });
        unsafe { libc::pthread_setspecific(key, kept as *const Kept as *const libc::c_void) };
        kept.generation.set(generation);
    }
    kept
}

/// What the runtime keeps for the thread, when it made it already and will
/// give it back as the thread ends; never made here, as a caller that
/// counts what a task allocates must not count the runtime's own.
pub(crate) fn kept_if_made() -> Option<&'static Kept> {
    let kept = unsafe { KEPT.with(Cell::get).as_ref() }?;
    (kept.generation.get() == GENERATION.load(Ordering::Acquire)).then_some(kept)
}

/// Frees `value` with `free` when the thread ends, or when a library ends
/// on it: what a part of the runtime keeps for the thread in a thread-local
/// that does not drop. `free(value, true)` runs on the thread and empties
/// the thread-local; at a library's end on another thread,
/// `free(value, false)` frees what `value` holds and leaves `value`, which
/// the thread-local still points to.
pub(crate) fn keep_until_end(free: Free, value: *mut u8) {
    let kept = kept();
    let mut ends = kept.ends.take();
    ends.push((free, value));
    kept.ends.set(ends);
}

/// The threads in the destructor of the key, which a library's end waits for: deleting
/// the key does not, and the library may be unloaded next.
static ENDING: AtomicUsize = AtomicUsize::new(0);

/// The destructor of the key, as a thread ends.
unsafe extern "C" fn thread_ended(kept: *mut libc::c_void) {
    ENDING.fetch_add(1, Ordering::SeqCst);
    // What the profiler's handler reads of the thread may be gone already,
    // as its thread-locals on macOS.
    crate::trace::block_profiler();
    KEPT.with(|cell| cell.set(std::ptr::null_mut()));
    worker_ended(unsafe { &*(kept as *const Kept) });
    give_back(kept as *mut Kept);
    ENDING.fetch_sub(1, Ordering::SeqCst);
}

fn give_back(kept: *mut Kept) {
    EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner()).retain(|&k| k != kept as usize);
    let kept = unsafe { Box::from_raw(kept) };
    worker(|w| {
        if w.stacks.get() == kept.stacks.get() {
            w.stacks.set(std::ptr::null_mut());
        }
    });
    give_back_stacks(kept.stacks.get());
    free_blocks(kept.blocks.get(), true);
    for (free, value) in kept.ends.take() {
        unsafe { free(value, true) };
    }
    if !kept.call.get().is_null() {
        drop(unsafe { Box::from_raw(kept.call.get()) });
    }
    crate::trace::free_signal_stack(kept.signal.get());
}

/// At a library's end: gives back what this thread kept, frees the spare
/// stacks of the others and the shared ones, and deletes the key. A
/// signal stack another thread has stays, as the system may still deliver
/// a signal on it, and that thread keeps it if it calls the library again.
/// Never inlined, so that the address of `KEPT` is taken here, after the
/// calls of `stop_runtime` that run tasks: those run on stacks of their own,
/// and this on the thread's, which stays the same one. The machine code does
/// not show it.
#[inline(never)]
pub(super) fn give_back_kept() {
    let own = KEPT.with(|cell| cell.replace(std::ptr::null_mut()));
    let key = KEY.lock().unwrap_or_else(|e| e.into_inner()).take();
    HANDLERS_KEY.store(0, Ordering::Release);
    if !own.is_null() {
        if let Some(key) = key {
            unsafe { libc::pthread_setspecific(key, std::ptr::null()) };
        }
        give_back(own);
    }
    for &kept in EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let kept = unsafe { &*(kept as *const Kept) };
        if let Some(stacks) = unsafe { kept.stacks.get().as_mut() } {
            stacks.clear();
        }
        free_blocks(kept.blocks.get(), false);
        let ends = kept.ends.take();
        for &(free, value) in &ends {
            unsafe { free(value, false) };
        }
        kept.ends.set(ends);
    }
    SPARE_STACKS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if let Some(key) = key {
        unsafe { libc::pthread_key_delete(key) };
        while ENDING.load(Ordering::SeqCst) != 0 {
            std::thread::sleep(std::time::Duration::from_micros(10));
        }
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// What a handler of a signal reads of the thread it runs on: its
/// thread-locals, by address. In a library, a handler reaches a thread-local
/// this way alone: glibc makes those of a library loaded with `dlopen` as each
/// thread first touches them, and lets go of an unloaded one's at a later
/// touch, with C's `malloc` and `free`, which the signal may have stopped in
/// the middle with their lock held
/// (`a_handler_of_a_library_allocates_nothing`).
#[derive(Clone, Copy)]
pub(crate) struct Here {
    worker: *const Worker,
    kept: *const Cell<*mut Kept>,
    serves_tools: *const Cell<*const crate::diagnostics::Block>,
    number: *const Cell<u32>,
}

impl Here {
    #[inline(never)]
    fn of_thread() -> Here {
        Here {
            worker: WORKER.with(std::ptr::from_ref),
            kept: KEPT.with(std::ptr::from_ref),
            serves_tools: crate::diagnostics::block_here(),
            number: recorder::number_here(),
        }
    }

    /// Those of the thread that a signal interrupted, for its handler. None,
    /// in a library, on a thread that never came into its runtime.
    pub(crate) fn interrupted() -> Option<Here> {
        if !crate::library() {
            return Some(Here::of_thread());
        }
        let key = HANDLERS_KEY.load(Ordering::Acquire).checked_sub(1)?;
        let kept = unsafe { libc::pthread_getspecific(key as libc::pthread_key_t) as *const Kept };
        unsafe { kept.as_ref() }.map(|kept| kept.here)
    }

    pub(crate) fn current(&self) -> *mut Task {
        unsafe { (*self.worker).current.get() }
    }

    pub(super) fn runner(&self) -> Option<&'static Runner> {
        unsafe { (*self.worker).runner.get() }
    }

    /// As `c_frame`.
    pub(crate) fn c_frame(&self) -> Option<(usize, usize)> {
        c_frame_of(self.runner(), self.in_c())
    }

    /// As `own_calls`, and none on a thread with no record.
    pub(crate) fn own_calls(
        here: Option<&Here>,
        bounds: (usize, usize),
    ) -> impl Iterator<Item = (usize, usize)> + Clone + use<> {
        calls_of(here.map_or(std::ptr::null(), Here::in_c), bounds)
    }

    fn in_c(&self) -> *const InC {
        unsafe { (*self.worker).in_c.get() }
    }

    /// As `stack_bounds`.
    pub(crate) fn stack_bounds(&self) -> Option<(usize, usize)> {
        stack_bounds_of(self.current(), || own_stack_of(unsafe { (*self.kept).get() }))
    }

    /// As `labels`.
    pub(crate) fn labels(&self) -> u32 {
        unsafe { self.current().as_ref() }.map_or(0, |task| task.labels.load(Ordering::Relaxed))
    }

    /// Whether it serves the tools (`diagnostics::serve_here`).
    pub(crate) fn serves_tools(&self) -> bool {
        crate::diagnostics::serves(unsafe { &*self.serves_tools })
    }

    /// As `recorder::thread`.
    pub(crate) fn thread(&self) -> u32 {
        recorder::number_of(unsafe { &*self.number })
    }
}

/// The bounds of this thread's own stack, as `Kept::find_stack` found
/// them, read without allocating, as in a signal's handler.
pub(super) fn thread_stack() -> Option<(usize, usize)> {
    own_stack_of(KEPT.with(Cell::get))
}

fn own_stack_of(kept: *mut Kept) -> Option<(usize, usize)> {
    Some(unsafe { kept.as_ref()? }.own_stack.get()).filter(|bounds| bounds.1 != 0)
}

/// Where the stack this code runs on ends: a signal's, the running task's or the
/// thread's own; 0 where it is not known. For `stack_left`, by code that goes as
/// deep as a value does. Never inlined, as it reads what is kept for the thread, whose
/// address its caller would hold as it runs the program's code.
#[inline(never)]
pub(crate) fn stack_floor() -> usize {
    let here = stack_left(0);
    let mut signal: libc::stack_t = unsafe { std::mem::zeroed() };
    unsafe { libc::sigaltstack(std::ptr::null(), &mut signal) };
    if signal.ss_flags & libc::SS_ONSTACK != 0 {
        return signal.ss_sp as usize;
    }
    let bounds = stack_bounds().or_else(|| unsafe { own_stack_bounds() });
    bounds.filter(|(low, high)| (low..high).contains(&&here)).map_or(0, |(low, _)| low)
}

/// How much is left of a stack that ends at `floor`.
pub(crate) fn stack_left(floor: usize) -> usize {
    let here = 0u8;
    (std::hint::black_box(&raw const here) as usize).saturating_sub(floor)
}

#[cfg(not(target_os = "macos"))]
unsafe fn own_stack_bounds() -> Option<(usize, usize)> {
    unsafe {
        let mut attributes: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attributes) != 0 {
            return None;
        }
        let (mut low, mut size) = (std::ptr::null_mut(), 0usize);
        let found = libc::pthread_attr_getstack(&attributes, &mut low, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attributes);
        found.then(|| (low as usize, low as usize + size))
    }
}

#[cfg(target_os = "macos")]
unsafe fn own_stack_bounds() -> Option<(usize, usize)> {
    unsafe {
        let this = libc::pthread_self();
        let top = libc::pthread_get_stackaddr_np(this) as usize;
        Some((top - libc::pthread_get_stacksize_np(this), top))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look says so, now or at a later one: none does while another test
    /// starts a thread.
    fn in_time(mut look: impl FnMut() -> bool) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !look() {
            assert!(std::time::Instant::now() < until, "no look said it");
            std::thread::yield_now();
        }
    }

    /// A look for a deadlock says that no thread of C's may call only when
    /// two lists agree and it knows everyone in them. Linux gives a list
    /// without a living thread when the one before it ends as it is read, so
    /// a list of threads all known says nothing alone.
    #[test]
    fn nobody_may_call_only_when_two_lists_agree_on_known_threads() {
        const OURS: [u64; 2] = [1 << 40, 1 << 41];
        const OF_C: u64 = 1 << 42;
        let started_with = |threads: &[u64]| {
            *super::STARTED_WITH.lock().unwrap_or_else(|e| e.into_inner()) = threads.to_vec();
        };
        started_with(&OURS);
        let looked = |lists: [&[u64]; 2]| {
            let mut lists = lists.into_iter();
            super::may_call_back(|| Ok(lists.next().expect("a third list").to_vec()))
        };
        in_time(|| !looked([&OURS, &OURS]));
        assert!(looked([&[OURS[0], OURS[1], OF_C], &OURS]));
        // Left out of the first, as the thread before it ended meanwhile.
        assert!(looked([&OURS, &[OURS[0], OF_C]]));
        assert!(looked([&OURS, &OURS[..1]]));
        started_with(&[]);
        assert!(looked([&OURS, &OURS]), "threads that left the list are known still");
    }

    /// A thread of the runtime that ends between the look's own list and the
    /// system's, or begins there, hides no thread of C's: counted, not named,
    /// the one that ended gave it its place.
    #[test]
    fn a_thread_that_ends_or_begins_during_a_look_hides_none() {
        let (tells, told) = std::sync::mpsc::channel::<()>();
        let (says, said) = std::sync::mpsc::channel();
        let ends = super::spawn_thread(None, move || {
            says.send(super::thread_id()).unwrap();
            let _ = told.recv();
        });
        let ours = said.recv().unwrap();
        let (stays, of_c) = std::sync::mpsc::channel::<()>();
        let (says, said) = std::sync::mpsc::channel();
        let calls = std::thread::spawn(move || {
            says.send(super::thread_id()).unwrap();
            let _ = of_c.recv();
        });
        let caller = said.recv().unwrap();
        let only = |threads: &[u64]| {
            let listed = super::thread_ids().unwrap();
            Ok(threads.iter().copied().filter(|thread| listed.contains(thread)).collect::<Vec<_>>())
        };
        // Alone, the thread of the runtime is known.
        in_time(|| !super::may_call_back(|| only(&[ours])));
        let mut ends = Some((ends, tells));
        assert!(super::may_call_back(|| {
            if let Some((thread, tells)) = ends.take() {
                drop(tells);
                thread.join();
            }
            only(&[ours, caller])
        }));
        let mut begun = Vec::new();
        assert!(super::may_call_back(|| {
            let (says, said) = std::sync::mpsc::channel();
            begun.push(super::spawn_thread(None, move || says.send(super::thread_id()).unwrap()));
            only(&[said.recv().unwrap(), caller])
        }));
        begun.into_iter().for_each(|thread| thread.join());
        drop(stays);
        calls.join().unwrap();
    }

    /// A list the system refuses says nobody only for a program that never
    /// called C.
    #[test]
    fn a_list_refused_is_not_a_list_of_nobody() {
        super::super::in_c().calls.fetch_add(2, Ordering::SeqCst);
        assert!(super::may_call_back(|| Err(std::io::Error::from_raw_os_error(libc::EMFILE))));
    }

    /// A thread of C whose call ended may call again from that moment, not
    /// from when it runs to do so.
    #[test]
    fn a_thread_of_c_may_call_as_soon_as_its_call_ended() {
        use super::super::{CALL_WAITED, ForeignCall};
        extern "C" fn nothing(_: *mut u8) {}
        let kept = super::kept();
        let call = ForeignCall {
            inner: crate::compiled::Run::new(nothing),
            frame: std::ptr::null_mut(),
            state: CALL_WAITED.into(),
            lock: Default::default(),
            finished: Default::default(),
            waits: Some(kept),
        };
        let look = || super::may_call_back(|| Ok(vec![super::thread_id()]));
        kept.cannot_call();
        in_time(|| !look());
        call.end();
        assert!(call.done() && look());
    }

    /// A thread that waits for its call runs the others in a drawn order,
    /// and one of them may wait on it inside C: it may call once both waits
    /// ended, whichever does first.
    #[test]
    fn a_thread_that_waits_twice_may_call_once_neither_does() {
        let kept = super::kept();
        let look = || super::may_call_back(|| Ok(vec![super::thread_id()]));
        kept.cannot_call();
        kept.cannot_call();
        kept.may_call();
        in_time(|| !look());
        kept.may_call();
        assert!(look());
    }

    /// What a thread gave back as it ended is not its own for a call of the
    /// program that a destructor of C's makes after: it used lists freed, or
    /// a state another thread had by then, and freed them again.
    #[test]
    fn a_call_as_a_thread_ends_finds_nothing_it_gave_back() {
        use std::sync::mpsc::{Sender, channel};
        static KEY: AtomicUsize = AtomicUsize::new(0);
        static FOUND: Mutex<Option<Sender<[bool; 6]>>> = Mutex::new(None);
        const FIRST: usize = 1;
        const SECOND: usize = 2;
        fn given() -> [bool; 6] {
            super::super::worker(|w| {
                [
                    w.runner.get().is_some(),
                    !w.in_c.get().is_null(),
                    !w.helds.get().is_null(),
                    !w.waits.get().is_null(),
                    !w.turns.get().is_null(),
                    !w.events.get().is_null(),
                ]
            })
        }
        // The destructors run again while one leaves a value: in the second
        // round the runtime's has run, whichever came first.
        extern "C" fn ends(round: *mut libc::c_void) {
            if round as usize == FIRST {
                let key = KEY.load(Ordering::SeqCst) as libc::pthread_key_t;
                unsafe { libc::pthread_setspecific(key, SECOND as *const libc::c_void) };
                return;
            }
            FOUND.lock().unwrap().take().unwrap().send(given()).unwrap();
        }
        let mut key = 0;
        assert_eq!(unsafe { libc::pthread_key_create(&mut key, Some(ends)) }, 0);
        KEY.store(key as usize, Ordering::SeqCst);
        let (sends, found) = channel();
        *FOUND.lock().unwrap() = Some(sends);
        let before = std::thread::spawn(move || {
            super::kept();
            super::enter_tondo();
            super::leave_tondo();
            super::super::in_c();
            super::super::held_room();
            unsafe { libc::pthread_setspecific(key, FIRST as *const libc::c_void) };
            given()
        })
        .join()
        .unwrap();
        assert_eq!(before[..3], [true; 3], "the thread was given nothing");
        assert_eq!(found.recv().unwrap(), [false; 6]);
        unsafe { libc::pthread_key_delete(key) };
    }

    /// A thread of a `ThreadSlot` whose start began before a library's end
    /// said it stops is among those the end joins: the end waits for the
    /// start, held until it waits, before it goes on. One that checks after
    /// starts none, and one starts again once the end is over, as at the
    /// library's next start. It says the whole runtime stops, so it runs
    /// alone in a process of its own.
    #[test]
    fn the_end_settles_a_start_in_progress_and_starts_none_after() {
        if !crate::passes_alone(
            "tasks::threads::tests::the_end_settles_a_start_in_progress_and_starts_none_after",
            None,
        ) {
            return;
        }
        use std::sync::mpsc::channel;
        static SLOT: ThreadSlot = ThreadSlot::new();
        static LATE: ThreadSlot = ThreadSlot::new();
        let bound = Duration::from_secs(10);
        let ended = || RuntimeThread { number: Arc::new(AtomicU64::new(ENDED)) };
        let ((began, beginning), (go, going)) = (channel(), channel::<()>());
        let starter = std::thread::spawn(move || {
            SLOT.start_once(|| {
                began.send(()).unwrap();
                going.recv().unwrap();
                ended()
            })
        });
        beginning.recv_timeout(bound).expect("the start did not begin within 10 s");
        super::super::unload::say_stopping(true);
        let (settled, settling) = channel();
        let settler = std::thread::spawn(move || {
            starts_settled();
            settled.send(SLOT.started.load(Ordering::Acquire)).unwrap();
        });
        let deadline = Instant::now() + bound;
        while !SETTLING_WAITED.load(Ordering::SeqCst) {
            assert!(settling.try_recv().is_err(), "the end went on before the start in progress ended");
            assert!(Instant::now() < deadline, "the end did not wait for the start in progress within 10 s");
            std::thread::yield_now();
        }
        go.send(()).unwrap();
        let started = settling.recv_timeout(bound).expect("the end did not go on within 10 s of the start");
        assert!(started, "the end went on before the start in progress was counted");
        LATE.start_once(|| panic!("a thread started after the end said it stops"));
        super::super::unload::say_stopping(false);
        let mut starts = 0;
        LATE.start_once(|| {
            starts += 1;
            ended()
        });
        LATE.start_once(|| unreachable!("started twice"));
        assert_eq!(starts, 1, "a thread did not start once the end was over");
        starter.join().unwrap();
        settler.join().unwrap();
    }

    /// A library's end asks the system again for a thread it refused as at
    /// its limit, for a second on the monotonic clock, and not at all for
    /// another refusal, which would come again; a start refused once then
    /// given runs its body. The system's threads are the process's, so it
    /// runs alone in a process of its own.
    #[test]
    fn the_end_asks_again_only_for_a_refusal_that_may_pass() {
        if !crate::passes_alone("tasks::threads::tests::the_end_asks_again_only_for_a_refusal_that_may_pass", None) {
            return;
        }
        let refusals = || THREADS_REFUSALS.load(Ordering::SeqCst);
        THREADS_REFUSED.store(true, Ordering::SeqCst);
        THREADS_REFUSED_WITH.store(libc::EPERM, Ordering::SeqCst);
        let refused = start_at_end(None, Box::new(|| {}));
        assert!(refused.is_err(), "a refused thread was started");
        assert_eq!(refusals(), 1, "the end asked again after a refusal that would come again");
        THREADS_REFUSED_WITH.store(libc::EAGAIN, Ordering::SeqCst);
        let refused = asks_again_until_the_end_waited(|| start_at_end(None, Box::new(|| {})).is_err());
        assert!(refused, "a refused thread was started");
        THREADS_REFUSED.store(false, Ordering::SeqCst);
        let before = refusals();
        THREADS_REFUSE_NEXT.store(1, Ordering::SeqCst);
        let ran = Arc::new(AtomicBool::new(false));
        let running = ran.clone();
        let started = start_at_end(None, Box::new(move || running.store(true, Ordering::SeqCst)));
        started.unwrap_or_else(|_| panic!("the end did not ask again")).join();
        assert_eq!(refusals() - before, 1, "the end asked past the start it was given");
        assert!(ran.load(Ordering::SeqCst), "the thread given did not run its body");
    }

    /// The end's second begins at the first refusal, not at the first ask:
    /// a start that the system refuses only after a stall of two seconds,
    /// on the end's clock, which the test holds and moves, is asked for
    /// again, and the end does without once a second has passed from it.
    #[test]
    fn the_end_asks_again_after_a_refusal_slow_to_come() {
        if !crate::passes_alone("tasks::threads::tests::the_end_asks_again_after_a_refusal_slow_to_come", None) {
            return;
        }
        let since = std::time::Instant::now();
        let waits = |what: &str, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(since.elapsed() < std::time::Duration::from_secs(10), "{what} within 10 s");
                std::thread::yield_now();
            }
        };
        let (holding, refusals) = (THREADS_HOLDING.load(Ordering::SeqCst), THREADS_REFUSALS.load(Ordering::SeqCst));
        THREADS_REFUSED.store(true, Ordering::SeqCst);
        THREADS_HELD.store(true, Ordering::SeqCst);
        END_CLOCK.store(0, Ordering::SeqCst);
        let ending = std::thread::spawn(|| start_at_end(None, Box::new(|| {})).is_err());
        waits("the start was not held", &|| THREADS_HOLDING.load(Ordering::SeqCst) > holding);
        END_CLOCK.store(2 * END_WAIT.as_millis() as u64, Ordering::SeqCst);
        THREADS_HELD.store(false, Ordering::SeqCst);
        waits("the end did not ask three times", &|| {
            ending.is_finished() || THREADS_REFUSALS.load(Ordering::SeqCst) >= refusals + 3
        });
        assert!(!ending.is_finished(), "the end did without at a refusal that came after a second");
        END_CLOCK.store(3 * END_WAIT.as_millis() as u64, Ordering::SeqCst);
        assert!(ending.join().unwrap(), "a refused thread was started");
        END_CLOCK.store(u64::MAX, Ordering::SeqCst);
        THREADS_REFUSED.store(false, Ordering::SeqCst);
    }
}
