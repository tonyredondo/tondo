//! Stopping the world: the threads that run Tondo code, each stopped at a safe
//! point while the cycle collector, a dump or a logpoint needs them out, one
//! stop at a time, and the count of reasons compiled code checks after a call
//! that may wait (docs/refactor.md, phase 2).

use super::*;

/// Set while the cycle collector needs every thread out of Tondo code.
pub(super) static STOPPING: AtomicBool = AtomicBool::new(false);
/// The thread that ends the program once its time is over, or 0. From then on no
/// other goes back into Tondo code: a stop that ends leaves them where they are.
static OVER: AtomicUsize = AtomicUsize::new(0);
/// A stop starts and ends under this lock. The scan of the runners and
/// the work while the world stands still hold no lock on the turns.
static STOPPER: Mutex<Turns> = Mutex::new(Turns { taken: false, waiting: VecDeque::new() });

struct Turns {
    taken: bool,
    waiting: VecDeque<Arc<Stopper>>,
}

struct Stopper {
    deadline: Instant,
    ready: Condvar,
}

/// The thread that stops the world, by `this_thread`: the Tondo code it
/// runs while the others stand still, as a context's computed value that
/// a dump shows, does not wait for its own stop, which would never end.
static STOPPED_BY: AtomicUsize = AtomicUsize::new(0);

/// Whether the stop there is finds standing a thread that waits for memory
/// (`Runner::SHORT`): the collector's, which gives it that memory, and a fault's
/// dump, which saw before its stop that the locks it takes come (`come`).
static FINDS_SHORT: AtomicBool = AtomicBool::new(false);

/// Whether a thread still ran Tondo code when the time to stop was over, and
/// the stop there is goes on without it (`hold_still`).
static RAN_ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HERE: u8 = const { 0 };
}

/// This thread, by the address of a thread-local of its own, which a fork
/// keeps for the thread it copies. Never inlined, as a stop is asked for its
/// thread before and after what may switch the task.
#[inline(never)]
pub(crate) fn this_thread() -> usize {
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
/// it stands still in the middle of a task, for a stop or a wait on its
/// thread, that task and the frame it stands in: said before it leaves
/// Tondo code and taken back once it is in again, so that whoever stopped
/// the world finds the place of each task that did not switch out.
pub(super) struct Runner {
    /// `Runner::IN`, `Runner::OUT`, `Runner::IN_C` or `Runner::SHORT`.
    pub(super) running: AtomicU8,
    pub(super) task: std::sync::atomic::AtomicPtr<Task>,
    pub(super) frame: AtomicUsize,
    /// For a dump, a thread that runs on is asked where it is with a
    /// signal, and answers here. The thread's handle, a pointer with musl
    /// and on macOS, is another thread's once it ended (`runner_ended`).
    pub(super) thread: AtomicUsize,
    pub(super) asked: AtomicBool,
    /// The task it answers for, apart from the one it stands in.
    pub(super) answers_for: std::sync::atomic::AtomicPtr<Task>,
    pub(super) answer: [AtomicUsize; ANSWER],
    pub(super) answered: AtomicUsize,
    /// Whether it is a thread of C's, whose calls run on its own stack
    /// (`Task::native`), not a worker.
    pub(super) native: AtomicBool,
}

impl Runner {
    /// It runs no Tondo code, nor C for it: it waits, or its worker looks.
    pub(super) const OUT: u8 = 0;
    /// It runs Tondo code, or the runtime's for it.
    pub(super) const IN: u8 = 1;
    /// It runs a function of C that Tondo code called, and none that C called
    /// back: what a fault or a sample of a profile asks (`c_frame`).
    pub(super) const IN_C: u8 = 2;
    /// It waits for memory where it allocates, maybe with a lock of the runtime
    /// held: it stands for some stops (`FINDS_SHORT`), and any other waits for it as
    /// for one that runs.
    pub(super) const SHORT: u8 = 3;

    /// Whether it runs Tondo code, which a stop of the world waits for.
    pub(super) fn inside(&self) -> bool {
        match self.running.load(Ordering::SeqCst) {
            Self::IN => true,
            Self::SHORT => !FINDS_SHORT.load(Ordering::SeqCst),
            _ => false,
        }
    }

    /// Says where this thread's task stands, before it leaves Tondo code:
    /// the frame first, as the task is what a look finds it by.
    fn stands_at(&self, frame: usize) {
        self.frame.store(frame, Ordering::SeqCst);
        self.task.store(current(), Ordering::SeqCst);
    }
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
    super::foreign::in_c();
    let spare = SPARE_RUNNERS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let runner: &'static Runner = spare.unwrap_or_else(|| {
        Box::leak(Box::new(Runner {
            running: AtomicU8::new(Runner::OUT),
            task: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            frame: AtomicUsize::new(0),
            thread: AtomicUsize::new(0),
            asked: AtomicBool::new(false),
            answers_for: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            answer: [const { AtomicUsize::new(0) }; ANSWER],
            answered: AtomicUsize::new(0),
            native: AtomicBool::new(false),
        }))
    });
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
    enters(running_here());
}

/// Whether this thread stands rather than run Tondo code, as a stop goes on. The
/// stop for good lets two go on. The one that ends the program, as a handler of
/// `exit` may be the program's. And the one that collects, until its collection is
/// over, after which its task stands (`safe_point`, `cycles::collect_here`): a dump
/// waits for the lock that it holds. But neither in the stop of another thread, as
/// a collection's, which found this one out.
#[inline]
fn stands() -> bool {
    let goes_on = || STOPPED_BY.load(Ordering::SeqCst) == 0 && (ends_here() || over() && cycles::collects_here());
    STOPPING.load(Ordering::SeqCst) && !goes_on()
}

/// Whether this thread is the one that ends the program, its time over.
fn ends_here() -> bool {
    OVER.load(Ordering::SeqCst) == this_thread()
}

/// `enter_tondo`, given this thread's state.
#[inline]
pub(super) fn enters(runner: &'static Runner) {
    runner.running.store(Runner::IN, Ordering::SeqCst);
    if STOPPING.load(Ordering::SeqCst) {
        enters_once_resumed(runner, true);
    }
}

/// Apart, so that a function that C calls saves no registers for it. One that may not
/// take a lock, unless it `waits`, asks at a pace instead.
#[cold]
#[inline(never)]
fn enters_once_resumed(runner: &Runner, waits: bool) {
    if !stands() {
        return;
    }
    loop {
        // The thread that stopped the world runs on, and stays out of what
        // this stop and the next wait for.
        if STOPPED_BY.load(Ordering::SeqCst) == this_thread() {
            runner.running.store(Runner::OUT, Ordering::SeqCst);
            return;
        }
        runner.stands_at(crate::trace::frame_pointer());
        runner.running.store(Runner::OUT, Ordering::SeqCst);
        let mut told = false;
        let mut resumed = waits.then(|| RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        while stands() {
            if !told && over() && !ends_here() {
                // What it runs for a tool never ends.
                told = match waits {
                    true => {
                        crate::diagnostics::none_comes();
                        true
                    }
                    false => crate::diagnostics::none_comes_if_free(),
                };
            }
            resumed = match resumed {
                Some(resumed) => Some(RESUMED.wait(resumed).unwrap_or_else(|e| e.into_inner())),
                None => {
                    std::thread::sleep(ASKS_AGAIN);
                    None
                }
            };
        }
        drop(resumed);
        super::stalls::here(super::stalls::Point::Gate);
        runner.running.store(Runner::IN, Ordering::SeqCst);
        if !stands() {
            // Only now, as the next stop waits for this thread: taken back
            // before, a stop that began between found it out of Tondo code
            // in the middle of a task, at no place.
            runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
            return;
        }
    }
}

pub(crate) fn leave_tondo() {
    running_here().running.store(Runner::OUT, Ordering::SeqCst);
}

/// Where C has a function of the program run outside of any call that Tondo code
/// made of it: how this thread was, and the place that a pause of its had said.
pub(super) struct Before {
    running: u8,
    task: *mut Task,
    pub(super) frame: usize,
}

/// How often a thread that may take no lock asks whether the world goes on.
const ASKS_AGAIN: Duration = Duration::from_millis(1);

/// `enter_tondo` there: the pause ends, or whoever stops the world would take for
/// standing what runs, until `back_to`. A signal's handler may have come as this thread
/// holds any lock. So it takes none, and stands only for a stop that found the thread
/// standing: any other waits for it, as for whoever holds one.
pub(super) fn enters_from_outside(runner: &'static Runner) -> Before {
    // Only this thread writes them.
    let running = runner.running.load(Ordering::SeqCst);
    let (task, frame) = (runner.task.load(Ordering::SeqCst), runner.frame.load(Ordering::SeqCst));
    runner.running.store(Runner::IN, Ordering::SeqCst);
    match running {
        Runner::IN => {}
        Runner::SHORT => {
            while FINDS_SHORT.load(Ordering::SeqCst) {
                runner.running.store(Runner::SHORT, Ordering::SeqCst);
                std::thread::sleep(ASKS_AGAIN);
                runner.running.store(Runner::IN, Ordering::SeqCst);
            }
        }
        _ if STOPPING.load(Ordering::SeqCst) => enters_once_resumed(runner, false),
        _ => {}
    }
    if runner.inside() {
        runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
    Before { running, task, frame: if task.is_null() { 0 } else { frame } }
}

/// The function returns, and this thread is again as it was.
pub(super) fn back_to(runner: &Runner, before: Before) {
    runner.frame.store(before.frame, Ordering::SeqCst);
    runner.task.store(before.task, Ordering::SeqCst);
    runner.running.store(before.running, Ordering::SeqCst);
}

/// From now on this thread runs C, called by Tondo code or gone back to from
/// a function it called back.
pub(super) fn leave_for_c() {
    running_here().running.store(Runner::IN_C, Ordering::SeqCst);
}

/// Takes this thread out of Tondo code where it is, as when it waits for its
/// debugger; whether it was in, to `go_on_here` again. Its task stands at
/// `frame`, a frame of its that lives until then, and not where it last switched
/// out: a dump, a profile and a stop of the debugger's find it there. Allocates
/// nothing. The task does not switch out until then (`none_paused`): what may run
/// the program's code, as letting go of what a collection freed, is not done in a
/// pause.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn pause_here(frame: usize) -> bool {
    pauses(frame).is_some()
}

/// Runs `wait`, which waits for a collection inside an allocation, in a pause of
/// its own (`Runner::SHORT`): whoever allocates may hold a lock that a dump or the
/// end of the program takes, and this thread goes on past their stops, to stand
/// once it holds none.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn short_of_memory<R>(wait: impl FnOnce() -> R) -> R {
    let runner = pauses_as(crate::trace::frame_pointer(), Runner::SHORT);
    let waited = wait();
    let Some(runner) = runner else { return waited };
    // It says that it is in, and then looks, as `enters`.
    runner.running.store(Runner::IN, Ordering::SeqCst);
    while FINDS_SHORT.load(Ordering::SeqCst) {
        runner.running.store(Runner::SHORT, Ordering::SeqCst);
        let mut resumed = RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        while FINDS_SHORT.load(Ordering::SeqCst) {
            resumed = RESUMED.wait(resumed).unwrap_or_else(|e| e.into_inner());
        }
        drop(resumed);
        runner.running.store(Runner::IN, Ordering::SeqCst);
    }
    runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    waited
}

/// `pause_here`, which gives this thread's state to go on with, as the task goes
/// on on the thread that it paused on.
#[inline]
fn pauses(frame: usize) -> Option<&'static Runner> {
    pauses_as(frame, Runner::OUT)
}

#[inline]
fn pauses_as(frame: usize, how: u8) -> Option<&'static Runner> {
    // Only this thread writes it. One out already keeps the place it said.
    let runner = worker(|w| w.runner.get()).filter(|runner| runner.inside())?;
    runner.stands_at(frame);
    runner.running.store(how, Ordering::SeqCst);
    Some(runner)
}

/// Where a task has switched out: its thread would keep the place of one that
/// did so in a pause, while the task goes on on another. None does, as no code
/// of the program runs in one: what a dump shows of the contexts and of the
/// errors nobody read is their structure, a value's `debug.View` runs in the
/// dump's copy, a task the debugger stopped is back in Tondo code for what
/// it is asked to run, so is one that collected itself as it lets the
/// garbage go, which waits for nothing (`cycles::assist`), and a function that C
/// calls there ends the pause for as long as it runs (`enters_from_outside`). A
/// runtime fault in debug builds and with the heap's checks; nothing in a release.
#[inline(always)]
pub(super) fn none_paused() {
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    if !running_here().task.load(Ordering::SeqCst).is_null() {
        runtime_fault("a task switches out in a pause of its thread");
    }
}

/// Back into Tondo code after `pause_here`. The thread that stopped the
/// world stays out, and its place said.
pub(crate) fn go_on_here() {
    goes_on(running_here());
}

fn goes_on(runner: &'static Runner) {
    enters(runner);
    if runner.inside() {
        runner.task.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
}

/// Runs `work`, which may wait in the kernel, as a write that waits for its
/// reader, out of Tondo code, so that a dump, a tool's stop and the
/// collector do not wait for it. The locks it needs it takes itself, as who
/// holds one may wait there too, and it lets go of them all: this thread
/// waits for the end of a stop with none that a thread in Tondo code waits
/// for. It neither runs code of the program nor lets the task switch. A task
/// that the world stopped for stands before it: once the program's time is over,
/// one that computes writes nothing more. In line, as each line printed comes
/// through here, and in an order of the tasks each short call to the host.
#[inline(always)]
pub(crate) fn out_of_tondo<R>(work: impl FnOnce() -> R) -> R {
    stop_point();
    let paused = pauses(crate::trace::frame_pointer());
    let result = work();
    if let Some(runner) = paused {
        goes_on(runner);
    }
    result
}

/// What becomes of the tasks there are as the program leaves (`leave`).
#[derive(PartialEq)]
pub(crate) enum Leaves {
    /// They stay where they are, with no cleanup, as `process.exit`, a deadlock and
    /// a worker of `tondo test` leave them: what their files have pending is written,
    /// and they stop before the children end.
    AsTheyAre,
    /// They ran their cleanups, which closed their files, or nothing of theirs
    /// is to be trusted, as where the scheduler broke a rule.
    Ended,
    /// Their time is over: none goes on (but for `goes_on_if_late`), and the output is
    /// delivered only while somebody takes it. With who was left, to be said after it.
    Cut(Option<String>),
}

/// Every end of the program by itself that runs what is registered for the
/// process's: here is all that such an end owes, in its order. The output goes
/// before the children end, as one of them may be reading it. Out of Tondo code
/// for good, as each step waits for others, one of which may wait for the world
/// to stop: a reader, a disk, a dump being written, the tools' lock.
pub(crate) fn leave(status: i32, tasks: Leaves) -> ! {
    pause_here(crate::trace::frame_pointer());
    if let Leaves::Cut(left) = &tasks {
        stop_for_good();
        // On a thread of its own, as what the live region last showed may wait
        // for a reader too; the terminal itself is given back in any case.
        super::ending::while_it_goes(crate::console::writes, || {
            crate::terminal::give_back();
            crate::console::flush_by_parts();
        });
        crate::terminal::give_back();
        // Its dump is written while this goes on, so it may count no child.
        if let Some(left) = left {
            super::ending::tells(left.clone());
        }
    } else {
        crate::terminal::give_back();
        flush_stdout();
    }
    if tasks == Leaves::AsTheyAre {
        crate::io::write_open_files();
    }
    // One that goes on would tell of a child that this end is about to kill as of a
    // failure. With no child there is nothing that it could take for one, and in a
    // recorded run this thread, which runs them all, runs none again.
    if crate::process::none_starts() && tasks == Leaves::AsTheyAre && !crate::replay::on() {
        stop_for_good();
    }
    crate::process::end_live();
    super::checker::reported_first();
    if over() {
        goes_on_if_late();
    }
    // A handler on this thread is already inside exit. musl 1.2.6
    // faults on a recursive exit, and Rust may abort even before it.
    // Finish our handlers as for a deadlock in one, then flush C's
    // buffers without calling any of its remaining handlers.
    #[cfg(target_env = "musl")]
    if exits_here() {
        crate::run_at_exit();
        crate::replay::finishes(std::ptr::null_mut());
        unsafe {
            libc::fflush(std::ptr::null_mut());
            libc::_exit(status)
        }
    }
    exits_alone();
    std::process::exit(status)
}

/// The thread that ends the process (`exits_alone`), or 0.
static EXITS: AtomicUsize = AtomicUsize::new(0);

/// Whether this thread ends the process, in a handler of `exit`: nothing ends it if
/// this one stands.
pub(crate) fn exits_here() -> bool {
    EXITS.load(Ordering::SeqCst) == this_thread()
}

/// Whether some thread ends it.
pub(super) fn exits_already() -> bool {
    EXITS.load(Ordering::SeqCst) != 0
}

/// The last step before every `exit` of the runtime's, and before `main` returns to C,
/// which calls it: one thread goes on, whose status is the process's, and any other
/// that comes here stands for good. Two may, as the main thread and the one that counts
/// the time of its cleanups. Rust's `exit` sees to it on Linux alone. Elsewhere C's
/// skips the handler that the first is in, as the one that waits for a dump, and ends
/// the process under it. What comes before may wait for a reader, and then the
/// other ends the program. Out of Tondo code and with no lock, as the handlers take
/// theirs, and with no answer to a tool begun, which `exit` waits for.
pub(crate) fn exits_alone() {
    let me = this_thread();
    // One of C's handlers may call the program, which ends again on this thread.
    if EXITS.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst).is_err_and(|first| first != me) {
        crate::diagnostics::none_comes();
        loop {
            unsafe { libc::pause() };
        }
    }
}

/// Whether the program's time is over, and no task goes on.
pub(crate) fn over() -> bool {
    OVER.load(Ordering::SeqCst) != 0
}

/// The program's time is over: its tasks stop at their next safe point, for
/// good, or until `goes_on_if_late`. It takes no turn (`take_turn`), so that a
/// dump that began before still has its own, and stops the world as ever. One that
/// collects stops once its collection is over (`stands`).
pub(crate) fn stop_for_good() {
    {
        // Under the lock with which a stop ends, or that one would let them go.
        let _turns = STOPPER.lock().unwrap_or_else(|e| e.into_inner());
        if OVER.swap(this_thread(), Ordering::SeqCst) == 0 {
            attend(true);
        }
        STOPPING.store(true, Ordering::SeqCst);
    }
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    {
        // Who holds one of these lets it go in a moment, or stands with it, and
        // then the program would not end.
        let by = Instant::now() + Duration::from_secs(20);
        let held = [crate::process::live_free(by), crate::diagnostics::free(by), crate::debugger::free(by)];
        if held.contains(&false) {
            runtime_fault("a task stands with a lock that the end of the program takes");
        }
    }
}

/// Where `exit` takes too long, the tasks go on: one may stand with a lock of C's that
/// `exit` takes, as glibc's does that of every `FILE`, or that a handler of it takes.
/// Nothing here knows of those, and the process would never end. Nothing waits for
/// the thread that lets them go on.
fn goes_on_if_late() {
    let stopped_by = OVER.load(Ordering::SeqCst);
    let late = move || {
        the_end_is_late();
        goes_on_again(stopped_by);
    };
    if try_spawn_thread(Some(64 * 1024), late).is_err() {
        goes_on_again(stopped_by);
    }
}

/// Takes back the `stop_for_good` of the thread `of`, if no other came after.
pub(crate) fn goes_on_again(of: usize) {
    // Under the lock of the turns, as whoever has one keeps the world stopped.
    let turns = STOPPER.lock().unwrap_or_else(|e| e.into_inner());
    if OVER.compare_exchange(of, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
        attend(false);
        STOPPING.store(turns.taken, Ordering::SeqCst);
        let _resumed = RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        RESUMED.notify_all();
    }
}

/// Waits as long as `exit` has before the tasks go on all the same. A test that holds
/// the end holds this too.
fn the_end_is_late() {
    while !super::stalls::none_held(|| std::thread::sleep(super::PANIC_GRACE)) {}
}

/// This task asked for what is not to be had as the program leaves. It stands, out of
/// Tondo code, until the end is late: an error now would be told of as a failure.
pub(crate) fn stands_as_it_ends() {
    let paused = pause_here(crate::trace::frame_pointer());
    crate::diagnostics::none_comes();
    the_end_is_late();
    if paused {
        go_on_here();
    }
}

/// Where a line of a debug build lets a stop of the world, as a dump's or
/// the collector's, take its thread: a loop that calls nothing stops at
/// its next line. In any build, where a task asks something of the system
/// (`out_of_tondo`, `io::host`) or is to tell of its panic.
#[inline(always)]
pub(crate) fn stop_point() {
    if STOPPING.load(Ordering::Relaxed) {
        stops_here(crate::trace::frame_pointer());
    }
}

/// A thread that is out of Tondo code already, as one of the pool that writes
/// what is printed before it reads a line, stays out: taken in, it would be one
/// that every later stop waits for.
#[cold]
#[inline(never)]
fn stops_here(from: usize) {
    if pause_here(from) {
        go_on_here();
    }
}

/// Where a running task lets a collection run: between two steps.
pub(super) fn safe_point() {
    stop_point();
    if cycles::owed() {
        // With one worker this thread collects itself, and is back in Tondo
        // code before it lets the garbage go.
        pause_here(crate::trace::frame_pointer());
        cycles::assist();
        go_on_here();
    }
}

impl Turns {
    /// Once the owner leaves, only the first waiter still in time can
    /// take the turn. Even a waiter still off its processor can expire.
    fn take(&mut self, who: Option<&Arc<Stopper>>, now: Instant) -> bool {
        self.waiting.retain(|w| w.deadline > now);
        if self.taken {
            return false;
        }
        match (self.waiting.front(), who) {
            (None, None) => {}
            (Some(first), Some(me)) if Arc::ptr_eq(first, me) => {
                self.waiting.pop_front();
            }
            _ => return false,
        }
        self.taken = true;
        true
    }

    /// The owner wakes everyone on release. If the first waiter then
    /// stalls, the others look again when its turn expires.
    fn until(&self, deadline: Instant) -> Instant {
        if !self.taken
            && let Some(first) = self.waiting.front()
        {
            return deadline.min(first.deadline);
        }
        deadline
    }
}

/// Register once, with the same deadline the scanner will use. A free
/// turn can be taken immediately, even for a caller unwilling to wait. One
/// that had to wait for the lock may get it only once its deadline passed,
/// and then takes no turn: registered, it would have been passed over.
fn take_turn(deadline: Instant, #[cfg(test)] registered: Option<&dyn Fn()>) -> bool {
    let (mut turns, waited) = match STOPPER.try_lock() {
        Ok(turns) => (turns, false),
        Err(std::sync::TryLockError::Poisoned(turns)) => (turns.into_inner(), false),
        Err(std::sync::TryLockError::WouldBlock) => {
            let Some(turns) = held_within(&STOPPER, Waiting::Until(deadline)) else { return false };
            (turns, true)
        }
    };
    let now = Instant::now();
    if waited && now >= deadline {
        return false;
    }
    if !turns.take(None, now) {
        if now >= deadline {
            return false;
        }
        let me = Arc::new(Stopper { deadline, ready: Condvar::new() });
        turns.waiting.push_back(me.clone());
        #[cfg(test)]
        if let Some(registered) = registered {
            drop(turns);
            registered();
            turns = STOPPER.lock().unwrap_or_else(|e| e.into_inner());
        }
        loop {
            let now = Instant::now();
            if turns.take(Some(&me), now) {
                break;
            }
            if now >= deadline {
                return false;
            }
            let left = turns.until(deadline) - now;
            turns = me.ready.wait_timeout(turns, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    // A fork must see both the stop and its count of attention or
    // neither. Publish and end them under the same lock as the turn.
    STOPPED_BY.store(this_thread(), Ordering::SeqCst);
    RAN_ON.store(false, Ordering::SeqCst);
    attend(true);
    STOPPING.store(true, Ordering::SeqCst);
    true
}

/// Let the first collection stop and resume the world without a first
/// allocation for these locks, even on a thread with no memory left.
#[cfg(target_vendor = "apple")]
pub(crate) fn prepare_collection_stop() {
    drop(STOPPER.try_lock());
    drop(IN_TONDO.try_lock());
    drop(RESUMED_LOCK.try_lock());
    RESUMED.notify_all();
}

/// Stops every thread at its next safe point. Waiting for the previous
/// stopper and waiting for the threads share one deadline.
pub(crate) fn stop_world(timeout: Duration) -> bool {
    whole_until_resumed(hold_still(timeout))
}

/// `stop_world` for the collector.
pub(crate) fn stop_world_to_collect(timeout: Duration) -> bool {
    whole_until_resumed(hold_still_even_short(timeout))
}

fn whole_until_resumed(still: Still) -> bool {
    let whole = still.whole();
    if whole {
        // Until `resume_world`.
        std::mem::forget(still);
    }
    whole
}

/// The threads that are out of Tondo code stay out while this lives, for a
/// reader of the tasks: it may read whole those that none of the others runs.
pub(crate) struct Still {
    held: bool,
}

impl Still {
    /// Whether every thread stopped.
    pub(crate) fn whole(&self) -> bool {
        self.held && stopped_here()
    }

    /// Whether any is held, and not another stop's or none's.
    pub(crate) fn held(&self) -> bool {
        self.held
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        if self.held {
            resume_world();
        }
    }
}

/// Stops every thread at its next safe point, as `stop_world`, and keeps
/// standing those that stopped when another did not in time. A thread stands
/// with no lock that whoever stopped it may need, so this waits for none of
/// them, and holds none when another stop does not end in time. One that waits
/// for memory may have such a lock: the collection that it waits for comes first.
pub(crate) fn hold_still(timeout: Duration) -> Still {
    // It reads the clock for as long as the others take, which is of each run:
    // a profile and a collection come here on the program's own thread.
    let _outside = crate::replay::Outside::enter();
    let mut deadline = Instant::now() + timeout;
    loop {
        if let Some(still) = holds(deadline, false) {
            return still;
        }
        // A dump keeps the collections away, and would wait here for what waits
        // for it: it gives way, and has its time again.
        if cycles::gives_way(deadline) {
            deadline = Instant::now() + timeout;
        } else if Instant::now() >= deadline {
            return Still { held: false };
        }
    }
}

/// `hold_still` for the collector and the dump of a fault: a thread that waits for
/// memory stands for it (`FINDS_SHORT`).
pub(crate) fn hold_still_even_short(timeout: Duration) -> Still {
    let _outside = crate::replay::Outside::enter();
    holds(Instant::now() + timeout, true).unwrap_or(Still { held: false })
}

/// One stop, by `deadline`: none where a thread waits for memory, unless this stop
/// finds it standing.
fn holds(deadline: Instant, finds_short: bool) -> Option<Still> {
    if !take_turn(
        deadline,
        #[cfg(test)]
        None,
    ) {
        return Some(Still { held: false });
    }
    let still = Still { held: true };
    // Before the threads are looked at, as one that goes on looks after it says so.
    FINDS_SHORT.store(finds_short, Ordering::SeqCst);
    loop {
        // Looked at in place, as a collection for a shortage of memory has none for a copy.
        // A thread that comes meanwhile sees the stop.
        let runs = IN_TONDO.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|runner| runner.inside());
        if !finds_short && cycles::any_short() {
            return None;
        }
        if !runs {
            break;
        }
        if Instant::now() >= deadline {
            RAN_ON.store(true, Ordering::SeqCst);
            break;
        }
        std::thread::yield_now();
    }
    Some(still)
}

/// Whether this thread stopped the world, which stands still until it lets
/// it go on.
pub(super) fn stopped_here() -> bool {
    held_here() && !RAN_ON.load(Ordering::SeqCst)
}

/// Whether this thread keeps the others out of Tondo code, but those that ran
/// on past its stop.
pub(super) fn held_here() -> bool {
    STOPPING.load(Ordering::SeqCst) && STOPPED_BY.load(Ordering::SeqCst) == this_thread()
}

/// A lock if it comes soon: another thread may be in what it guards, and
/// a fork does not wait for long.
pub(crate) fn soon<T>(lock: &'static Mutex<T>) -> Option<MutexGuard<'static, T>> {
    held_within(lock, Waiting::Each)
}

/// A lock, unless another thread keeps it until `until`.
pub(crate) fn soon_until<T>(lock: &'static Mutex<T>, until: Instant) -> Option<MutexGuard<'static, T>> {
    held_within(lock, Waiting::Until(until))
}

/// `soon_until` for what a fault's dump reads, which has a deadline, and the
/// program and its tools too, which have none.
pub(crate) fn lock_until<T>(lock: &'static Mutex<T>, until: Option<Instant>) -> Option<MutexGuard<'static, T>> {
    match until {
        Some(until) => soon_until(lock, until),
        None => Some(lock.lock().unwrap_or_else(|e| e.into_inner())),
    }
}

/// How long a fork waits for the locks another thread may keep: fifty
/// tries a millisecond apart for each; or, until a deadline, a stopper for
/// its turn and the copy of a dump or a logpoint for its locks
/// (`inspect::copy_locks`).
#[derive(Clone, Copy)]
pub(crate) enum Waiting {
    Each,
    Until(Instant),
}

/// The tries a wait until a deadline gives its thread up between, before
/// it sleeps: the stoppers' turns are held for a few microseconds at a
/// time. The copy's locks may be held longer, and the naps that follow,
/// none longer than what is left, wait for those.
const YIELDS: u32 = 64;

/// Those naps: short, as a lock that many threads take in turns is busy at
/// most looks, and comes only to one who looks often.
const NAP: Duration = Duration::from_micros(100);

impl Waiting {
    /// After the `tries`-th try that failed: whether to try again, having
    /// let the holder go on. A wait until a deadline looks at it first, so
    /// one with none left does not wait, and sleeps no longer than what is
    /// left.
    pub(crate) fn again(self, tries: u32) -> bool {
        let more = match self {
            Waiting::Each => {
                nap(Duration::from_millis(1));
                tries < 50
            }
            Waiting::Until(until) => {
                let left = until.saturating_duration_since(now());
                match (left.is_zero(), tries <= YIELDS) {
                    (true, _) => return false,
                    (false, true) => std::thread::yield_now(),
                    (false, false) => nap(left.min(NAP)),
                }
                true
            }
        };
        #[cfg(test)]
        AFTER_WAIT.with(|after| {
            if let Some(after) = after.borrow_mut().as_mut() {
                after();
            }
        });
        more
    }
}

/// The time that a wait until a deadline looks at: a test of this thread may
/// give one that no stall of the machine moves.
fn now() -> Instant {
    #[cfg(test)]
    if let Some(now) = GIVEN_NOW.get() {
        return now;
    }
    Instant::now()
}

/// Sleeps for `length`, which a test of this thread reads back.
fn nap(length: Duration) {
    #[cfg(test)]
    {
        NAPS.with(|naps| naps.borrow_mut().push(length));
    }
    std::thread::sleep(length);
}

#[cfg(test)]
thread_local! {
    static NAPS: std::cell::RefCell<Vec<Duration>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What a test of this thread runs after each wait for a lock until a
    /// deadline, before the next try: where it holds that try.
    static AFTER_WAIT: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    /// What time it is for those waits, where a test of this thread says
    /// (`once_waited`).
    static GIVEN_NOW: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Gives this thread's waits for a lock until a deadline a clock of their own,
/// by which each lasts a millisecond, and runs `then` once they lasted `most`
/// in all, where that clock stops: how long the machine takes counts for
/// nothing. With no `most`, after the first wait, of `soon` too.
#[cfg(test)]
pub(crate) fn once_waited(most: Duration, then: impl FnOnce() + 'static) {
    let (mut now, mut then) = (Instant::now(), Some(then));
    let end = now + most;
    GIVEN_NOW.set(Some(now));
    let after = move || {
        if now < end {
            now += Duration::from_millis(1);
            GIVEN_NOW.set(Some(now));
        } else if let Some(then) = then.take() {
            then();
        }
    };
    AFTER_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(after)));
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
/// one to end it: the scheduler's locks, those of the threads it knows, those
/// of the list of open files, of the positions of long texts, of the objects a
/// tool may follow and of the chunks regions share, are held across the fork,
/// so that the copy has them free, and a stop of the world ends there.
/// When another thread keeps one of them longer than a fork waits, as on a
/// machine too busy to run it, there is no copy, which would wait for it
/// forever.
pub(crate) fn fork_copy() -> std::io::Result<i32> {
    // In order, and none after one that does not come.
    let held = (|| {
        Some((
            soon(&STOPPER)?,
            soon(&RESUMED_LOCK)?,
            soon(&QUEUE)?,
            soon(&STARTED_THREADS)?,
            soon(&EVERY_KEPT)?,
            soon(&IN_TONDO)?,
            soon(crate::cycles::wanted())?,
            crate::io::files_held()?,
            // Any other lock comes before these. On some systems, as macOS, a
            // `Mutex` allocates the first time it is taken, which a debug
            // build follows in a shard of the objects: held already, this
            // thread would wait for itself forever.
            crate::strings::positions_held(Waiting::Each).ok()?,
            crate::heap::objects_held(Waiting::Each).ok()?,
            crate::regions::shared_held(Waiting::Each).ok()?,
        ))
    })();
    let Some(mut held) = held else {
        let why = "another thread holds the scheduler, which a copy could never have: try again";
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, why));
    };
    let pid = unsafe { libc::fork() };
    let mut stops = 0;
    if pid == 0 {
        // Each counted once: the stop of who has the turn, and the one for good.
        stops = u32::from(held.0.taken) + u32::from(OVER.swap(0, Ordering::SeqCst) != 0);
        // The owner and the waiters belong to the parent. Each waiter
        // holds its own reference, so clearing the list frees none here.
        held.0.taken = false;
        held.0.waiting.clear();
    }
    drop(held);
    if pid < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if pid == 0 {
        crate::replay::is_the_program();
        // With the locks let go, as the memory it takes may need that of
        // the objects.
        started_as_a_copy();
        #[cfg(test)]
        FORKED_ATTENTION.store(ATTENTION.load(Ordering::SeqCst), Ordering::SeqCst);
        STOPPING.store(false, Ordering::SeqCst);
        (0..stops).for_each(|_| attend(false));
        STOPPED_BY.store(0, Ordering::SeqCst);
        FINDS_SHORT.store(false, Ordering::SeqCst);
        crate::cycles::forked();
    }
    Ok(pid)
}

pub(crate) fn resume_world() {
    let mut turns = STOPPER.lock().unwrap_or_else(|e| e.into_inner());
    FINDS_SHORT.store(false, Ordering::SeqCst);
    STOPPING.store(over(), Ordering::SeqCst);
    // Before those that wait look, as one that collects asks whose stop it is.
    STOPPED_BY.store(0, Ordering::SeqCst);
    attend(false);
    let resumed = RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    RESUMED.notify_all();
    drop(resumed);
    turns.taken = false;
    for waiter in &turns.waiting {
        waiter.ready.notify_one();
    }
}

/// The tests that keep a lock a copy takes, or take them all: one at a
/// time, as one's copy would wait for what another keeps, or fail on it and
/// name a lock that is not the one it kept. Those that stop the world
/// against a timeout also take these locks.
#[cfg(test)]
pub(crate) static COPY_TESTS: Mutex<()> = Mutex::new(());

/// The count of attention a copy had as it was made, before it let go of
/// the stop it inherited, which a test reads in the copy.
#[cfg(test)]
static FORKED_ATTENTION: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// musl refuses a second exit from a handler. Finish the runtime's
    /// work once, flush C's output and leave the remaining C handlers alone.
    #[cfg(target_env = "musl")]
    #[test]
    fn an_exit_in_a_handler_finishes_the_runtime_once() {
        extern "C" fn pending(_: *mut u8) {
            eprintln!("runtime cleanup");
        }
        extern "C" fn later() {
            eprintln!("another C handler");
        }
        extern "C" fn leaves(_: *mut u8) {
            unsafe { libc::putchar(b'Z' as i32) };
            super::leave(4, super::Leaves::Ended)
        }
        let path = "tasks::stop::tests::an_exit_in_a_handler_finishes_the_runtime_once";
        if !crate::alone_in_process(path, |status, out, err| {
            assert_eq!(status.code(), Some(4), "{status}: {out}{err}");
            assert!(out.ends_with('Z'), "{out}");
            assert_eq!(err, "runtime cleanup\n");
        }) {
            return;
        }
        crate::at_exit(pending);
        assert_eq!(unsafe { libc::atexit(later) }, 0);
        crate::at_exit(leaves);
        super::leave(0, super::Leaves::Ended)
    }

    /// A second thread that ends the program while the first is in a handler of
    /// `exit` waits: the handler runs to its end, and the status is the first's.
    /// On Linux Rust's `exit` holds it too.
    #[test]
    fn a_second_end_waits_for_the_first() {
        extern "C" fn waits(_: *mut u8) {
            let (tells, comes) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tells.send(());
                super::leave(8, super::Leaves::Ended)
            });
            let _ = comes.recv();
            // Time is what is under test: nothing ends the process meanwhile.
            std::thread::sleep(Duration::from_millis(500));
            eprintln!("the handler ran to its end");
        }
        let read = |status: std::process::ExitStatus, _: &str, err: &str| {
            assert_eq!(status.code(), Some(7), "{err}");
            assert!(err.contains("the handler ran to its end"), "{err}");
        };
        if !crate::alone_in_process("tasks::stop::tests::a_second_end_waits_for_the_first", read) {
            return;
        }
        crate::at_exit(waits);
        super::leave(7, super::Leaves::Ended)
    }

    /// The thread that ends the program is in Tondo code while a handler of `exit` runs
    /// it, past the stop for good, and stands for the stop of another, as a
    /// collection's. It was out of it, and the collector walked what it changed.
    #[test]
    fn the_thread_that_ends_the_program_stands_for_a_stop() {
        let path = "tasks::stop::tests::the_thread_that_ends_the_program_stands_for_a_stop";
        if !crate::alone_in_process(path, |status, out, err| assert!(status.success(), "{out}\n{err}")) {
            return;
        }
        static STEPS: AtomicUsize = AtomicUsize::new(0);
        super::super::kept();
        super::stop_for_good();
        super::enter_tondo();
        assert!(super::running_here().inside(), "it is out of the code that it runs");
        let stops = std::thread::spawn(|| {
            // The cap of a hang.
            let still = super::hold_still(Duration::from_secs(20));
            let from = STEPS.load(Ordering::SeqCst);
            for _ in 0..1000 {
                std::thread::yield_now();
            }
            (still.whole(), STEPS.load(Ordering::SeqCst) - from)
        });
        while !stops.is_finished() {
            super::stop_point();
            STEPS.fetch_add(1, Ordering::SeqCst);
        }
        super::leave_tondo();
        super::goes_on_again(super::this_thread());
        assert_eq!(stops.join().unwrap(), (true, 0));
    }

    /// A fork while another thread keeps the scheduler's queue longer than it
    /// waits makes no copy: the copy would wait for that lock forever, as a
    /// held copy of a recording once did on a busy machine.
    #[test]
    fn a_fork_makes_no_copy_while_the_scheduler_is_held() {
        no_copy_while(|| super::super::QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// The same while another thread starts one or ends, with a list that a
    /// look for a deadlock in the copy reads.
    #[test]
    fn a_fork_makes_no_copy_while_the_lists_of_threads_are_held() {
        no_copy_while(|| super::super::STARTED_THREADS.lock().unwrap_or_else(|e| e.into_inner()));
        no_copy_while(|| super::super::EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner()));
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

    /// The same while another thread opens or closes a file, whose list the
    /// fork waits for with the objects free: what it allocates to take that
    /// lock, as macOS does the first time, goes in a shard of them.
    #[test]
    fn a_fork_makes_no_copy_while_the_list_of_files_is_held() {
        let (says, said) = std::sync::mpsc::channel();
        super::once_waited(Duration::ZERO, move || says.send(crate::heap::objects_free()).unwrap());
        no_copy_while(|| crate::io::files_held().expect("the list of the open files"));
        assert_eq!(said.try_recv(), Ok(true), "the fork waits for the list with the objects held");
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

    /// A thread that pauses in the middle of its task says the task and the
    /// frame, keeps them if it pauses again while it is out, and takes them
    /// back as it goes on.
    #[test]
    fn a_pause_keeps_its_place_until_it_goes_on() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::spawn(|| {
            // Never read as a task: only its address is.
            let task = std::ptr::without_provenance_mut::<super::Task>(0x1000);
            super::super::kept();
            super::enter_tondo();
            super::worker(|w| w.current.set(task));
            let runner = super::running_here();
            let said = || (runner.task.load(Ordering::SeqCst), runner.frame.load(Ordering::SeqCst));
            assert!(super::pause_here(0x10));
            assert!(!super::pause_here(0x20), "a pause of one out already");
            assert_eq!(said(), (task, 0x10));
            // The thread that stopped the world stays out, at its place.
            assert!(super::stop_world(Duration::from_secs(60)));
            super::go_on_here();
            assert!(!runner.inside());
            assert_eq!(said(), (task, 0x10));
            super::resume_world();
            super::go_on_here();
            assert!(runner.inside() && said().0.is_null());
            super::worker(|w| w.current.set(std::ptr::null_mut()));
            super::leave_tondo();
        })
        .join()
        .unwrap();
    }

    /// A thread out of Tondo code, one that never ran any or one in a pause, does
    /// what it does past a stop, and stays out: the next stop waits for neither.
    #[test]
    fn a_thread_out_of_tondo_stays_out_past_a_stop() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(super::stop_world(Duration::from_secs(60)));
        let (says, done) = std::sync::mpsc::channel();
        let threads = [false, true].map(|pauses| {
            let says = says.clone();
            let (ends, waits) = std::sync::mpsc::channel::<()>();
            let thread = std::thread::spawn(move || {
                super::super::kept();
                if pauses {
                    // In and out at once, as a stop may not wait for it.
                    super::running_here().running.store(super::Runner::IN, Ordering::SeqCst);
                    assert!(super::pause_here(0x10));
                }
                super::out_of_tondo(|| ());
                says.send(()).unwrap();
                let _ = waits.recv();
            });
            (thread, ends)
        });
        // The cap of one that stands instead, until the end of the stop.
        let past = [(); 2].map(|()| done.recv_timeout(Duration::from_secs(20)).is_ok());
        super::resume_world();
        let stops = super::stop_world(Duration::from_secs(20));
        if stops {
            super::resume_world();
        }
        for (thread, ends) in threads {
            drop(ends);
            thread.join().unwrap();
        }
        assert_eq!((past, stops), ([true; 2], true));
    }

    /// A thread that ran Tondo code and called C, as a thread of C that
    /// calls a program does, leaves neither list as it ends: no signal goes
    /// to a thread that is gone, and the lists do not grow with every thread.
    /// One that ends inside a call of C leaves no call to the next. In a
    /// process of its own, as what it leaves serves the next thread, which
    /// another test's may be.
    #[test]
    fn a_thread_that_ends_leaves_the_lists() {
        let path = "tasks::stop::tests::a_thread_that_ends_leaves_the_lists";
        if !crate::alone_in_process(path, |status, out, err| assert!(status.success(), "{out}\n{err}")) {
            return;
        }
        let (runner, in_c) = std::thread::spawn(|| {
            super::super::kept();
            super::enter_tondo();
            super::leave_tondo();
            let in_c = super::super::in_c();
            in_c.depth.store(1, Ordering::SeqCst);
            (super::running_here() as *const super::Runner as usize, in_c)
        })
        .join()
        .unwrap();
        let runners = super::IN_TONDO.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!runners.iter().any(|&r| r as *const super::Runner as usize == runner));
        drop(runners);
        let callers = super::super::CALLERS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!callers.iter().any(|&c| std::ptr::eq(c, in_c)));
        assert_eq!(in_c.depth.load(Ordering::SeqCst), 0);
    }

    /// Pause two waiters as soon as each finds the turn taken. Let the
    /// owner retry first, then let the waiters run in reverse order.
    #[test]
    fn a_stopper_cannot_pass_a_registered_waiter() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let until = super::Instant::now() + Duration::from_secs(60);
        let (taken, order) = std::sync::mpsc::channel();
        assert!(super::take_turn(super::Instant::now(), None));
        let waiters = [0, 1].map(|i| {
            let (registered, ready) = std::sync::mpsc::channel();
            let (proceed, waiting) = std::sync::mpsc::channel();
            let taken = taken.clone();
            let waiter = std::thread::spawn(move || {
                let got = super::take_turn(
                    until,
                    Some(&|| {
                        registered.send(()).unwrap();
                        waiting.recv().unwrap();
                    }),
                );
                if got {
                    taken.send(i).unwrap();
                    super::resume_world();
                }
            });
            ready.recv().unwrap();
            (proceed, waiter)
        });
        super::resume_world();
        let passed = super::take_turn(super::Instant::now(), None);
        if passed {
            super::resume_world();
        }
        for (proceed, _) in waiters.iter().rev() {
            proceed.send(()).unwrap();
        }
        for (_, waiter) in waiters {
            waiter.join().unwrap();
        }
        assert!(!passed, "a later stopper passed a registered waiter");
        assert_eq!(order.try_iter().collect::<Vec<_>>(), [0, 1]);
    }

    /// With a clock in our hands, queue two stoppers and let the owner
    /// retry. All three must take their turns in registration order,
    /// skipping exactly those that ran out of time.
    #[test]
    fn stoppers_take_turns_until_their_deadlines() {
        use super::{Arc, Condvar, Instant, Stopper, Turns, VecDeque};

        let now = Instant::now();
        let short = now + Duration::from_secs(1);
        let long = short + Duration::from_secs(1);
        for expires in [None, Some(0), Some(1)] {
            let mut turns = Turns { taken: true, waiting: VecDeque::new() };
            let waiters = [0, 1, 2].map(|i| {
                let deadline = if Some(i) == expires { short } else { long };
                let waiter = Arc::new(Stopper { deadline, ready: Condvar::new() });
                turns.waiting.push_back(waiter.clone());
                waiter
            });
            assert!(!turns.take(Some(&waiters[0]), now));
            turns.taken = false;
            assert_eq!(turns.until(long), waiters[0].deadline);
            assert!(!turns.take(None, now));
            assert!(!turns.take(Some(&waiters[1]), now));
            for (i, waiter) in waiters.iter().enumerate() {
                if Some(i) == expires {
                    continue;
                }
                assert!(turns.take(Some(waiter), short));
                assert!(!turns.take(None, short));
                turns.taken = false;
            }
            if let Some(i) = expires {
                assert!(!turns.take(Some(&waiters[i]), short));
            }
            assert!(turns.take(None, short));
        }
    }

    /// The scanner itself is a runner that cannot leave until the scan
    /// returns. Its timeout must let both workers and the next stopper in.
    #[test]
    fn giving_up_the_scan_gives_back_the_turn() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        super::enter_tondo();
        assert!(!super::stop_world(Duration::ZERO));
        super::leave_tondo();
        assert!(!super::STOPPING.load(Ordering::SeqCst));
        assert_eq!(super::STOPPED_BY.load(Ordering::SeqCst), 0);
        assert!(super::stop_world(Duration::from_secs(60)));
        super::resume_world();
    }

    #[test]
    fn a_fork_makes_no_copy_while_the_turns_are_held() {
        no_copy_while(|| super::STOPPER.lock().unwrap_or_else(|e| e.into_inner()));
        no_copy_while(|| super::RESUMED_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Neither the parent holding a turn nor its next stopper may keep a
    /// copy from stopping its own world. The parent still owes that turn.
    #[test]
    fn a_copy_keeps_neither_the_stopper_nor_its_waiters() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (registered, ready) = std::sync::mpsc::channel();
        assert!(super::stop_world(Duration::from_secs(60)));
        let waiter = std::thread::spawn(move || {
            let until = super::Instant::now() + Duration::from_secs(60);
            let got = super::take_turn(until, Some(&|| registered.send(()).unwrap()));
            if got {
                super::resume_world();
            }
            got
        });
        ready.recv().unwrap();
        let forked = super::fork_copy();
        if let Ok(0) = forked {
            if super::STOPPING.load(Ordering::SeqCst) || super::STOPPED_BY.load(Ordering::SeqCst) != 0 {
                unsafe { libc::_exit(1) };
            }
            // The stop it inherited counted once, and counts no more.
            let inherited = super::FORKED_ATTENTION.load(Ordering::SeqCst);
            if super::ATTENTION.load(Ordering::SeqCst) + 1 != inherited {
                unsafe { libc::_exit(4) };
            }
            // Only here, alone, can we compare the count across a stop.
            let before = super::ATTENTION.load(Ordering::SeqCst);
            if !super::take_turn(super::Instant::now(), None) {
                unsafe { libc::_exit(2) };
            }
            super::resume_world();
            let balanced = super::ATTENTION.load(Ordering::SeqCst) == before;
            unsafe { libc::_exit(if balanced { 0 } else { 3 }) };
        }
        super::resume_world();
        let pid = forked.expect("a copy while a stopper waits");
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0, "the copy inherited a stop");
        assert!(waiter.join().unwrap());
    }

    /// A stopper that finds the turns held gives its thread up for the
    /// holder, and sleeps no longer than its deadline leaves: with no time
    /// left, not at all.
    #[test]
    fn a_stopper_waits_for_the_turns_no_longer_than_its_deadline() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let held = super::STOPPER.lock().unwrap_or_else(|e| e.into_inner());
        let naps = || super::NAPS.with(|naps| std::mem::take(&mut *naps.borrow_mut()));
        naps();
        assert!(super::held_within(&super::STOPPER, super::Waiting::Until(super::Instant::now())).is_none());
        assert_eq!(naps(), Vec::<Duration>::new(), "a stopper with no time left slept");
        let budget = Duration::from_millis(3);
        let from = super::Instant::now();
        assert!(super::held_within(&super::STOPPER, super::Waiting::Until(from + budget)).is_none());
        let slept: Duration = naps().iter().sum();
        assert!(slept <= budget, "slept {slept:?} of a budget of {budget:?}");
        drop(held);
    }

    /// A stopper that waited for the turns' lock, and got it only once its
    /// deadline had passed, takes no turn, though the turn is free: a
    /// registered one with that deadline would have been passed over. The
    /// try after its first wait is held until the deadline passed, and the
    /// lock is let go before it.
    #[test]
    fn a_stopper_that_gets_the_lock_too_late_takes_no_turn() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let held = super::STOPPER.lock().unwrap_or_else(|e| e.into_inner());
        let (ask, asked) = std::sync::mpsc::channel::<()>();
        let (let_go, gone) = std::sync::mpsc::channel::<()>();
        let stopper = std::thread::spawn(move || {
            let deadline = super::Instant::now() + Duration::from_millis(100);
            let mut first = true;
            let hold = move || {
                if std::mem::take(&mut first) {
                    // Time is what is under test: the deadline passes before
                    // the lock comes.
                    while super::Instant::now() <= deadline {
                        std::thread::yield_now();
                    }
                    ask.send(()).unwrap();
                    gone.recv().unwrap();
                }
            };
            super::AFTER_WAIT.with(|after| *after.borrow_mut() = Some(Box::new(hold)));
            let got = super::take_turn(deadline, None);
            super::AFTER_WAIT.with(|after| *after.borrow_mut() = None);
            if got {
                super::resume_world();
            }
            got
        });
        asked.recv().expect("the stopper waited for the lock before its deadline");
        drop(held);
        let_go.send(()).unwrap();
        assert!(!stopper.join().unwrap(), "a stopper took a turn after its deadline");
    }

    /// The cycle collector, a dump and a logpoint each stop the world, and
    /// the first to end must not let it go on under another
    /// (testing/models/Stop.tla).
    #[test]
    fn one_stops_the_world_at_a_time() {
        let _one = super::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        // Each turn gives up the processor once, which a busy macOS gives back
        // some milliseconds later: fewer turns there.
        let end = super::Instant::now() + Duration::from_secs(5);
        let stoppers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in (0..2000).take_while(|_| super::Instant::now() < end) {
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
