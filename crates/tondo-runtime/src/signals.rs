//! Signals (language 20.10, standard library 19.2): `SIGINT` and `SIGTERM`
//! cancel a program as `job.cancel()` does, and a second one ends it at
//! once; `process.signals` delivers those it names to a channel instead. A
//! handler only leaves when the signal came in a table, and wakes the thread of
//! its own that takes it from there. Those of the terminal, a change of its size and Ctrl-Z, go to
//! `terminal`. A library's end gives back each handler it replaced and ends
//! that thread (toolchain 7.7); its next start catches them again.

use super::tasks::{ChannelObject, SenderObject, tondo_rt_channel_new, tondo_rt_sender_new, tondo_rt_sender_release};
use super::{ArrayHeader, element};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// The signals of `process.Signal`, in the order of its variants.
pub(crate) const SIGNALS: [i32; 7] =
    [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGQUIT, libc::SIGKILL];

/// The signals that came and the thread has not taken, by number: when each did, or 0.
/// Two equal ones are one, as the system's are.
static CAME: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
/// The thread that takes them, while there is one.
static TAKER: AtomicPtr<std::thread::Thread> = AtomicPtr::new(std::ptr::null_mut());
/// The process that has it. One that a `fork` made has its handlers and not the thread.
static HEARS: AtomicI32 = AtomicI32::new(0);
/// The signals the program asked for, as bits of their numbers.
static ROUTED: AtomicU32 = AtomicU32::new(0);
/// The channels `process.signals` gave.
static SUBSCRIBERS: Mutex<Vec<Subscriber>> = Mutex::new(Vec::new());
/// Whether there is one, which a signal may wake a task waiting on.
static LISTENING: AtomicBool = AtomicBool::new(false);

/// A channel's sender, the size of its values, the signals it takes and the
/// first it took; how long a server's (`tondo_rt_signals_asked`) drains, or
/// `None` where it is the program's; and whether that one's wait ended.
struct Subscriber {
    sender: *mut SenderObject,
    size: usize,
    wanted: u32,
    first: Option<i32>,
    server: Option<Duration>,
    ended: bool,
}

unsafe impl Send for Subscriber {}

/// A signal came that cancels the program: a second one ends it at once.
static ENDING: AtomicBool = AtomicBool::new(false);
/// When a server heard the signal it drains at (`gone`), or
/// 0, in nanoseconds of the monotonic clock.
static HEARD: AtomicU64 = AtomicU64::new(0);
/// How long after it another is still of the same request to end (decision
/// 515): `timeout` signals the program and then its group, which the program
/// is in, and a busy machine may stop it between the two. A person who asks
/// again takes longer, or asks once more.
const TOGETHER: u64 = 200_000_000;
/// When the last `SIGINT` or `SIGTERM` came, on the same clock; and the signal that
/// a recorded run began to end at, or 0.
static ASKED: AtomicU64 = AtomicU64::new(0);
static ENDED_AT: AtomicU64 = AtomicU64::new(0);
/// In a recorded run, when the signal came that a server drains at (`one_drains`).
static SERVED: AtomicU64 = AtomicU64::new(0);
/// In a recorded run, the signals that came, and when, that the worker has
/// not taken.
static PENDING: Mutex<Vec<(i32, u64)>> = Mutex::new(Vec::new());
/// Whether `PENDING` holds any, changed under its lock: read without it
/// where a worker's wake may have been sent for them (`pending`).
static PENDS: AtomicBool = AtomicBool::new(false);

/// In a recorded run, whether signals came that wait for a worker's turn,
/// whose wake (`wake_worker`) went to a worker as any other: one that
/// passes a wake on, or looks again at what a wake may have been for,
/// counts them (`anything_waits`). The wake comes after they are stored,
/// through the queue's lock, under which they are read.
pub(crate) fn pending() -> bool {
    PENDS.load(Ordering::SeqCst)
}

/// Whether another signal asked for the end of a recorded run after the one it
/// began to end at, or after `since` with none, and not together with it; and after
/// the write that is waited for began, at `writes`, as one before it asked for nothing
/// of that write. The thread that reads them may be the one that is held, and never
/// read it.
pub(crate) fn asked_again(since: u64, writes: u64) -> bool {
    let from = match ENDED_AT.load(Ordering::SeqCst) {
        0 => since,
        ended => ended.min(since),
    };
    ASKED.load(Ordering::SeqCst) > (from + TOGETHER).max(writes)
}

/// Keeps a signal of a recorded run for the worker's next turn, and says
/// that signals wait (`pending`) under the same lock.
pub(crate) fn keep(signal: i32, came: u64) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.push((signal, came));
    PENDS.store(true, Ordering::SeqCst);
}

/// The first signal kept for the worker's turn, which `taken` takes out once
/// what it does is done: until then one that comes finds it, or that it was.
pub(crate) fn first_kept() -> Option<(i32, u64)> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).first().copied()
}

pub(crate) fn taken() {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.remove(0);
    PENDS.store(!pending.is_empty(), Ordering::SeqCst);
}

/// Whether a signal kept for the worker's turn cancels the program.
fn one_cancels() -> bool {
    let kept = PENDING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    kept.into_iter().any(|(signal, came)| meant_for(signal, came, |signal| !cancels(signal)) == For::TheProgram)
}

/// Whether a signal cancels the program, or ends it, as it comes: it is not
/// the terminal's, and no channel whose receivers the program still has takes
/// it. Those it let go stay for the worker to let go (`routed`).
fn cancels(signal: i32) -> bool {
    let asked = |s: &Subscriber| s.wanted & (1 << signal) != 0 && unsafe { !super::tasks::unheard(s.sender) };
    ![OTHERS_END, libc::SIGWINCH, libc::SIGCONT].contains(&signal) && !lock().iter().any(asked)
}

/// Who a signal is for.
#[derive(PartialEq)]
enum For {
    /// A channel, or the terminal.
    Others,
    /// Nobody: it came with the one a server drains at, and asks for nothing
    /// more.
    Nobody,
    /// The program, which it cancels or ends.
    TheProgram,
}

/// Who `signal` is for, which came at `came`, as its handler ran: what asks
/// may be late, and others may have come since. `others` says whether a
/// channel or the terminal takes it, which is asked first: a server says that
/// it heard as its channel stops taking them (`gone`), so where no channel
/// takes it any more, that shows. Asked the other way around, the second of
/// two that came together found neither when the server heard the first
/// between the two questions, and ended the program at once. A replay has
/// only the signals that did something, at times of its own.
fn meant_for(signal: i32, came: u64, others: impl FnOnce(i32) -> bool) -> For {
    let others = others(signal);
    #[cfg(test)]
    tests::between_the_questions();
    let heard = HEARD.load(Ordering::SeqCst);
    let together = heard != 0 && came < heard + TOGETHER;
    match (others, together && !super::replay::replaying()) {
        (true, _) => For::Others,
        (false, true) => For::Nobody,
        (false, false) => For::TheProgram,
    }
}

/// A signal of a recorded run waits for the worker's next turn, where the
/// recording numbers it. But its one thread may be held in a call that takes
/// time, or in a task that computes, and never come to its turn: a second
/// signal that cancels the program ends it here, at once (language 20.10), and
/// a first one that is not taken does in the time of any end.
///
/// Nor may the wait of a server that takes the first have its turn, where any
/// other run has a worker for it: the program ends all the same as that one
/// would, once the server's `grace` and the time of the cleanups went by, and
/// at once at the next signal, but for one that a channel of the program's takes,
/// which hears it as in any run.
fn came_recorded(signal: i32, came: u64) {
    let who = meant_for(signal, came, |signal| !cancels(signal));
    if who == For::Nobody {
        return;
    }
    let cancels = who == For::TheProgram;
    let grace = drains(signal);
    let draining = one_drains();
    let again = draining && (cancels || grace.is_some() && !program_listens(signal));
    if again && came < SERVED.load(Ordering::SeqCst) + TOGETHER {
        return;
    }
    // In this order: one is taken out once `ENDING` says it.
    if again || cancels && (one_cancels() || ENDING.load(Ordering::SeqCst)) {
        ENDED_AT.store(came, Ordering::SeqCst);
        if !super::replay::cut(128 + signal, false) {
            super::replay::ends_already(super::replay::SOON);
        }
        super::terminal::give_back();
        unsafe { libc::_exit(128 + signal) };
    }
    let grace = grace.filter(|_| !draining);
    if grace.is_some() {
        SERVED.store(came, Ordering::SeqCst);
    }
    keep(signal, came);
    super::tasks::wake_worker();
    super::tasks::stalls::note_now("kept");
    if let Some(grace) = grace {
        super::tasks::ends_untaken(128 + signal, grace, || super::tasks::counts_down() || !ends_at_one());
    } else if one_cancels() {
        super::tasks::ends_untaken(128 + signal, Duration::ZERO, || !one_cancels());
    }
}

/// How long the servers whose waits take `signal` drain at it, the longest of
/// them; `None` where none takes it.
fn drains(signal: i32) -> Option<Duration> {
    lock().iter().filter(|s| s.wanted & (1 << signal) != 0).filter_map(|s| s.server).max()
}

/// Whether a channel of the program's takes `signal`.
fn program_listens(signal: i32) -> bool {
    let takes = |s: &Subscriber| s.wanted & (1 << signal) != 0 && unsafe { !super::tasks::unheard(s.sender) };
    lock().iter().any(|s| s.server.is_none() && takes(s))
}

/// Whether a signal came to a server's wait, which drains at it or will once it
/// hears it: one it was sent, or one kept that it takes.
fn one_drains() -> bool {
    let kept = PENDING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    kept.into_iter().any(|(signal, _)| drains(signal).is_some())
        || lock().iter().any(|s| s.server.is_some() && s.first.is_some())
}

/// Whether a signal that came ends the program: a server drains at it, or it
/// cancels the program at the worker's turn, as where the server's wait ended
/// before it. Not where only a channel of the program's is left to take it.
fn ends_at_one() -> bool {
    one_drains() || one_cancels()
}

/// What the end of a program asks of the worker of a recorded run, kept and
/// recorded as a signal, of which none is 0: the tasks other than the one
/// whose panic ends it are cancelled at the worker's next turn.
const OTHERS_END: i32 = 0;

pub(crate) fn ask_for_the_end() {
    keep(OTHERS_END, 0);
    super::tasks::wake_worker();
}

/// Who a signal is for, which has reached the channels that take it: where
/// they stopped taking it between the question and the sending, it is asked
/// again, and is the program's.
fn given(signal: i32, came: u64) -> For {
    loop {
        let who = meant_for(signal, came, routed);
        if who != For::Others || deliver(signal) {
            return who;
        }
    }
}

/// In a library, whether a signal that no channel takes, or no longer, is the host's: one
/// that it handles or ignores by itself. Its handler comes back in the place of the
/// runtime's, as at the library's end, and the signal comes again, to it; the next go
/// there at once, until a channel asks for that signal again. Under a handler that
/// somebody put over the runtime's, which called it, the runtime's stays and passes on
/// those that follow: this one does not come again, as that handler took it already.
fn hosts(signal: i32, came: u64) -> bool {
    if !super::library() {
        return false;
    }
    let catching = CATCHING.lock().unwrap_or_else(|e| e.into_inner());
    // One that asked meanwhile finds its handler, or waits to put it.
    if routed(signal) {
        drop(catching);
        handle(signal, came);
        return true;
    }
    let ours = caught as *const () as usize;
    let kept = unsafe { &mut (&mut *REPLACED.0.get())[signal as usize] };
    match kept {
        Some(before) if before.sa_sigaction == libc::SIG_DFL => return false,
        Some(before) => {
            if !super::handlers::leave(signal, ours, before) {
                return true;
            }
            *kept = None;
        }
        // It came as the handler was given back.
        None if super::handlers::in_place(signal) == ours => return false,
        None => {}
    }
    drop(catching);
    unsafe { libc::kill(libc::getpid(), signal) };
    true
}

/// What a signal does: goes to the channels that take it, or cancels the
/// program, or ends it.
fn handle(signal: i32, came: u64) {
    if signal == OTHERS_END {
        super::tasks::end_others(super::PANIC_EXIT_CODE);
        return;
    }
    // The terminal changed its size, or the program is back from a stop.
    if signal == libc::SIGWINCH || signal == libc::SIGCONT {
        super::terminal::redraw();
        return;
    }
    match given(signal, came) {
        For::Others | For::Nobody => {}
        For::TheProgram if hosts(signal, came) => {}
        For::TheProgram if ENDING.swap(true, Ordering::SeqCst) => {
            super::replay::ending();
            super::terminal::give_back();
            unsafe { libc::_exit(128 + signal) };
        }
        For::TheProgram => super::tasks::abandon(128 + signal),
    }
}

/// The worker's turn, in a recorded run, by its number.
pub(crate) fn next_turn() -> u64 {
    static TURNS: AtomicU64 = AtomicU64::new(0);
    super::replay::turn();
    TURNS.fetch_add(1, Ordering::Relaxed)
}

/// The signals that came since arrive here, where the recording keeps them,
/// and a replay gives them at the same turn (toolchain 7.6).
pub(crate) fn come(turn: u64) {
    if super::replay::replaying() {
        while let Some(signal) = super::replay::signal_at(turn) {
            handle(signal, 0);
        }
        return;
    }
    while let Some((signal, came)) = first_kept() {
        // Kept while the server's channel took it, which has gone since: it
        // does nothing here, and the recording has only those that do. The
        // server hears in a task, which this turn is not, so `handle` finds
        // the same.
        if meant_for(signal, came, |signal| !cancels(signal)) != For::Nobody {
            super::replay::signal_came(turn, signal);
            handle(signal, came);
        }
        taken();
    }
}

/// Whether more came at this turn since `come`, asked under the queue's lock,
/// which the worker holds from then until it sleeps: the wake of one kept
/// before found nobody asleep, and nothing else would tell the worker of it.
pub(crate) fn more_come(turn: u64) -> bool {
    match super::replay::replaying() {
        true => super::replay::signal_waits(turn),
        false => pending(),
    }
}

/// Handlers of a signal of the runtime's that run now: a library's end,
/// once it gave back those it replaced, waits until none runs, as their
/// code is the library's (`handlers_out`).
static HANDLING: AtomicUsize = AtomicUsize::new(0);

/// A handler that runs, counted from its first statement to its last.
pub(crate) struct Handling;

impl Handling {
    #[inline(always)]
    pub(crate) fn begin() -> Handling {
        HANDLING.fetch_add(1, Ordering::SeqCst);
        Handling
    }
}

impl Drop for Handling {
    #[inline(always)]
    fn drop(&mut self) {
        HANDLING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits until no handler of the runtime's runs, once a library's end gave
/// back the handlers they replaced: one that the system began before and
/// that has not reached its count yet, a few instructions, is not waited
/// for.
pub(crate) fn handlers_out() {
    while HANDLING.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The handlers `catch` replaced, by signal, which a library's end gives
/// back: written and read under `CATCHING`.
struct Replaced(std::cell::UnsafeCell<[Option<libc::sigaction>; 32]>);

unsafe impl Sync for Replaced {}

static REPLACED: Replaced = Replaced(std::cell::UnsafeCell::new([None; 32]));
static CATCHING: Mutex<()> = Mutex::new(());
/// Set once a library's end gave the handlers back, until its next start:
/// a handler that runs late, for a signal that came before, raises it again
/// for the one given back, which gets it once this one returns.
static GIVEN_BACK: AtomicBool = AtomicBool::new(false);

pub(crate) extern "C" fn caught(signal: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    if unsafe { super::handlers::passed(signal, caught as *const () as usize, info, context) } {
        return;
    }
    let _handling = Handling::begin();
    // It may interrupt the program's thread: what it calls is not the
    // program's.
    let _outside = super::replay::Outside::enter();
    if GIVEN_BACK.load(Ordering::SeqCst) {
        // Blocked while this runs, it comes to the handler given back,
        // after this one, which calls none of the host's code.
        unsafe { libc::raise(signal) };
        return;
    }
    let came = super::tasks::nanos();
    // Not `SIGQUIT`, which may only ask for a dump.
    if [libc::SIGINT, libc::SIGTERM].contains(&signal) {
        ASKED.store(came, Ordering::SeqCst);
    }
    send(signal, came);
}

/// Leaves a signal for the thread that takes them, and wakes it, as a handler may: std's
/// `unpark` changes an atomic and wakes by a futex, or on macOS by a semaphore, with no
/// lock and no memory. Nor does it have a descriptor, which the program could close, as a
/// daemon does, and take its number for a file. In a process that a `fork` made nobody
/// hears it: on macOS a wake there ends the process, which has not the semaphore, and one
/// that shares the memory until its `exec` has not the signal of the program.
fn send(signal: i32, came: u64) {
    if unsafe { libc::getpid() } != HEARS.load(Ordering::SeqCst) {
        return;
    }
    CAME[signal as usize].store(came.max(1), Ordering::SeqCst);
    if let Some(taker) = unsafe { TAKER.load(Ordering::SeqCst).as_ref() } {
        taker.unpark();
    }
}

/// Waits for the next signal, the first that came, and gives it with when it did.
fn next() -> (i32, u64) {
    loop {
        let came = CAME.iter().enumerate().map(|(signal, came)| (came.load(Ordering::SeqCst), signal));
        if let Some((_, signal)) = came.filter(|(came, _)| *came != 0).min() {
            return (signal as i32, CAME[signal].swap(0, Ordering::SeqCst));
        }
        std::thread::park();
    }
}

/// Puts the runtime's handler on `signal`, and keeps the handler it
/// replaces the first time in a library's life, for its end to give back.
pub(crate) fn catch(signal: i32) {
    let _catching = CATCHING.lock().unwrap_or_else(|e| e.into_inner());
    // Caught again, as in a library's next life, it is its own: from before
    // one comes to this thread, which would raise it for good.
    GIVEN_BACK.store(false, Ordering::SeqCst);
    let put = unsafe { (&*REPLACED.0.get())[signal as usize].is_some() };
    if super::library() && super::handlers::serves_again(signal, put) {
        return;
    }
    // As `signal` does: a call the signal interrupts goes on.
    let mut handler: libc::sigaction = unsafe { std::mem::zeroed() };
    handler.sa_sigaction = caught as *const () as libc::sighandler_t;
    handler.sa_flags = libc::SA_RESTART | libc::SA_SIGINFO;
    let mut replaced: libc::sigaction = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut handler.sa_mask);
        libc::sigaction(signal, &handler, &mut replaced);
    }
    let kept = unsafe { (*REPLACED.0.get()).get_mut(signal as usize) };
    if let Some(kept) = kept.filter(|kept| kept.is_none())
        && replaced.sa_sigaction != handler.sa_sigaction
    {
        *kept = Some(replaced);
    }
}

/// What was started, until a library's end.
struct Started {
    /// The thread that takes the signals.
    watches: bool,
    /// The catching of `SIGINT` and `SIGTERM`.
    catches: bool,
}

static STARTED: Mutex<Started> = Mutex::new(Started { watches: false, catches: false });

/// Catches `SIGINT` and `SIGTERM` from now on, once in a library's life:
/// what they cancel is the program's tasks, so before it they end the process
/// at once, as nothing of the program has run. An executable calls it before
/// it opens its socket, whose sight may bring one, and which a debugger holds
/// before `main`: the task of `main` then starts cancelled. One that waits for
/// the tool that traces it calls it only after that wait, which a signal ends
/// with the process (`diagnostics::start`).
pub(crate) fn start() {
    if !watch() {
        return;
    }
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::replace(&mut started.catches, true) {
        catch(libc::SIGINT);
        catch(libc::SIGTERM);
    }
}

/// Starts the thread that takes the signals and catches `SIGQUIT`, once in
/// a library's life; whether signals can be caught. An executable calls it
/// before it starts any thread or socket of the tools: a dump on disk or the
/// program's socket tells whoever looks that it is up, and a `kill -QUIT`
/// sent at the sight of it asks for a dump, not for the program's end. What
/// it reads then, of a program whose tools have not started, is there or
/// says it is empty.
pub(crate) fn watch() -> bool {
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    // A replay takes the signals its recording has, and a recorded run
    // catches them with calls that are not the program's.
    if started.watches || super::replay::replaying() {
        return started.watches;
    }
    let _outside = super::replay::Outside::enter();
    HEARS.store(unsafe { libc::getpid() }, Ordering::SeqCst);
    // A thread of the runtime, which a library's end joins.
    let watching = super::tasks::try_spawn_thread(Some(64 * 1024), move || {
        // On macOS the first wait makes the semaphore, or the first wake where it comes
        // before, which a handler may not do: none has the thread until it has waited.
        std::thread::park_timeout(std::time::Duration::ZERO);
        TAKER.store(Box::into_raw(Box::new(std::thread::current())), Ordering::SeqCst);
        loop {
            let (signal, came) = next();
            // No signal is 0: a library's end sends it.
            if signal == 0 {
                break;
            }
            // No copy of a recorded run is taken meanwhile.
            let _working = super::debugger::Working::enter();
            // Ctrl-Z, and `fg`: the terminal goes back as it was and is
            // taken again, here, whether the run is recorded or not.
            if signal == libc::SIGTSTP {
                super::terminal::suspend();
                continue;
            }
            if signal == libc::SIGCONT {
                super::terminal::resume();
            }
            // `kill -QUIT` asks a program that dumps for one, and it
            // goes on; another says where its tasks are, and ends.
            let quits = || if super::replay::on() { cancels(signal) } else { !routed(signal) };
            if signal == libc::SIGQUIT && quits() {
                if super::diagnostics::asked_dump().is_some() {
                    super::diagnostics::dump_on_signal();
                    continue;
                }
                if hosts(signal, came) {
                    continue;
                }
                if super::replay::on() {
                    // This thread may be held as it writes the recording.
                    ENDED_AT.store(came, Ordering::SeqCst);
                    super::tasks::ends_if_held(128 + signal);
                }
                if !super::replay::cut(128 + signal, true) {
                    super::replay::ends_already(super::replay::SOON);
                }
                super::diagnostics::tasks_to_stderr();
                super::terminal::give_back();
                super::tasks::flush_what_goes();
                unsafe {
                    libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                    libc::raise(libc::SIGQUIT);
                }
                continue;
            }
            // A recorded run takes it at the worker's next turn; a
            // replay, where its recording does.
            if super::replay::on() {
                if !super::replay::replaying() {
                    came_recorded(signal, came);
                }
                continue;
            }
            handle(signal, came);
        }
    });
    if watching.is_ok() {
        started.watches = true;
        catch(libc::SIGQUIT);
    }
    started.watches
}

/// Whether a handler of the program's C takes `signal`: not the system's action, nor one
/// of the runtime's.
#[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
pub(crate) fn by_c(signal: i32) -> bool {
    let ours = [caught as *const () as usize, crate::trace::fault as *const () as usize];
    let handler = super::handlers::in_place(signal);
    ![libc::SIG_DFL, libc::SIG_IGN].contains(&handler) && !ours.contains(&handler)
}

/// Runs `change` on the handler that `signal` had before `catch`, if it is
/// caught and no other thread changes them.
pub(crate) fn kept(signal: i32, change: impl FnOnce(&mut libc::sigaction) -> i32) -> Option<i32> {
    let _catching = super::handlers::unless_busy(&CATCHING)?;
    unsafe { (&mut *REPLACED.0.get())[signal as usize].as_mut() }.map(change)
}

/// At a library's end, before the runtime's threads are joined: each
/// handler it replaced is given back (`handlers::leave`), and once none of
/// the runtime's runs, the thread that takes the signals ends, and the channels
/// are let go. A signal after it is the host's.
pub(crate) fn stop() {
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    {
        let _catching = CATCHING.lock().unwrap_or_else(|e| e.into_inner());
        let replaced = unsafe { &mut *REPLACED.0.get() };
        for (signal, kept) in replaced.iter_mut().enumerate() {
            if let Some(previous) = kept
                && super::handlers::leave(signal as i32, caught as *const () as usize, previous)
            {
                *kept = None;
            }
        }
        GIVEN_BACK.store(true, Ordering::SeqCst);
    }
    handlers_out();
    started.catches = false;
    if std::mem::take(&mut started.watches) {
        // After those that came before it.
        send(0, u64::MAX);
    }
    end();
    ROUTED.store(0, Ordering::SeqCst);
    LISTENING.store(false, Ordering::SeqCst);
    ENDING.store(false, Ordering::SeqCst);
    HEARD.store(0, Ordering::SeqCst);
    SERVED.store(0, Ordering::SeqCst);
}

/// Once a library's end has joined the thread that takes the signals: lets go of what
/// wakes it, which no handler has any more, as `stop` waited for them.
pub(crate) fn joined() {
    let taker = TAKER.swap(std::ptr::null_mut(), Ordering::SeqCst);
    if !taker.is_null() {
        drop(unsafe { Box::from_raw(taker) });
    }
}

/// Whether a channel still takes the signal: those whose receivers the
/// program let go are let go first, and a signal only they took cancels
/// the program again.
fn routed(signal: i32) -> bool {
    let mut subscribers = lock();
    subscribers.retain(|subscriber| {
        let heard = unsafe { !super::tasks::unheard(subscriber.sender) };
        if !heard {
            unsafe { tondo_rt_sender_release(subscriber.sender) };
        }
        heard
    });
    let mask = subscribers.iter().fold(0, |mask, subscriber| mask | subscriber.wanted);
    ROUTED.store(mask, Ordering::SeqCst);
    LISTENING.store(!subscribers.is_empty(), Ordering::SeqCst);
    mask & (1 << signal) != 0
}

/// Sends the signal to each channel that takes it and whose receivers the
/// program still has, and says whether there is one.
fn deliver(signal: i32) -> bool {
    let Some(tag) = SIGNALS.iter().position(|&s| s == signal) else { return false };
    let mut taken = false;
    let takes = |s: &&mut Subscriber| s.wanted & (1 << signal) != 0 && unsafe { !super::tasks::unheard(s.sender) };
    for subscriber in lock().iter_mut().filter(takes) {
        subscriber.first.get_or_insert(signal);
        let mut value = vec![0u8; subscriber.size.max(1)];
        value[0] = tag as u8;
        unsafe { super::tasks::offer_new(subscriber.sender, value.as_mut_ptr()) };
        taken = true;
    }
    taken
}

fn lock() -> std::sync::MutexGuard<'static, Vec<Subscriber>> {
    SUBSCRIBERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `process.signals(wanted)`: a channel of the signals of the array, each
/// `stride` bytes, whose values are `size` bytes aligned to `align`. They
/// no longer cancel or end the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_signals(
    wanted: *mut ArrayHeader,
    stride: i64,
    size: i64,
    align: i64,
) -> *mut ChannelObject {
    if crate::panics::alone_cannot("asks for signals") {
        let channel =
            unsafe { tondo_rt_channel_new(16, 1, size as usize, align as usize, None, None, std::ptr::null(), 0) };
        unsafe { tondo_rt_sender_release(tondo_rt_sender_new(channel)) };
        return channel;
    }
    start();
    let count = if wanted.is_null() { 0 } else { unsafe { (*wanted).len } };
    let mut mask = 0u32;
    for index in 0..count {
        let tag = unsafe { *element(wanted, stride as usize, index) } as usize;
        // `Kill` ends a process before it can answer: it is never received.
        if let Some(&signal) = SIGNALS.get(tag).filter(|&&signal| signal != libc::SIGKILL) {
            mask |= 1 << signal;
        }
    }
    subscribed(mask, size as usize, align as usize, None)
}

/// A channel that takes the signals of `mask` from now on, of values of
/// `size` bytes aligned to `align`, and is of a `server` that drains for so
/// long, or of none. A server's takes none once one came that ends the program:
/// the next is the second, which ends it at once.
fn subscribed(mask: u32, size: usize, align: usize, server: Option<Duration>) -> *mut ChannelObject {
    let channel = unsafe { tondo_rt_channel_new(16, 1, size, align, None, None, std::ptr::null(), 0) };
    let sender = unsafe { tondo_rt_sender_new(channel) };
    let mut subscribers = lock();
    let wanted = if server.is_some() && ENDING.load(Ordering::SeqCst) { 0 } else { mask };
    subscribers.push(Subscriber { sender, size, wanted, first: None, server, ended: false });
    LISTENING.store(true, Ordering::SeqCst);
    // With the lock, or `routed` could say of another signal's that these are caught.
    let before = ROUTED.fetch_or(mask, Ordering::SeqCst);
    drop(subscribers);
    for signal in SIGNALS {
        if mask & !before & (1 << signal) != 0 {
            catch(signal);
        }
    }
    channel
}

/// The channel of a server's wait, whose `Interrupt` and `Terminate` ask it to
/// drain, for `grace` milliseconds: that one came is all it says.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_signals_asked(grace: i64) -> *mut ChannelObject {
    start();
    subscribed(1 << libc::SIGINT | 1 << libc::SIGTERM, 0, 1, Some(Duration::from_millis(grace.max(0) as u64)))
}

/// The wait of a server whose channel is `channel`.
fn wait_of(subscribers: &mut [Subscriber], channel: *mut ChannelObject) -> Option<&mut Subscriber> {
    subscribers.iter_mut().find(|s| unsafe { super::tasks::channel_of(s.sender) } == channel)
}

/// The channel of a server's wait takes no more signals. If one came, read or
/// not, it was the program's first, and another ends the program at once
/// (language 11.11), unless it came with that one (`TOGETHER`), before this,
/// when the channel took it, or after. Under the lock with which `deliver`
/// sends: a signal is the channel's, or the program's.
fn gone(wait: &mut Subscriber) {
    if std::mem::take(&mut wait.wanted) != 0 && wait.first.is_some() {
        HEARD.store(super::tasks::nanos(), Ordering::SeqCst);
        ENDING.store(true, Ordering::SeqCst);
    }
}

/// The wait of a server ends: the signal that came to its channel, if one
/// did, and whether it is the last to end of the waits to which one came,
/// none of whose servers drains any more. Its channel is empty from then on,
/// until the last ends (`tondo_rt_signals_end`).
fn ended(channel: *mut ChannelObject) -> Option<(i32, bool)> {
    let mut subscribers = lock();
    let wait = wait_of(&mut subscribers, channel)?;
    gone(wait);
    let signal = wait.first?;
    wait.ended = true;
    unsafe { super::tasks::empty(wait.sender) };
    Some((signal, subscribers.iter().all(|s| s.server.is_none() || s.first.is_none() || s.ended)))
}

/// A server heard the signal it drains at: its channel takes no more.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_signals_gone(channel: *mut ChannelObject) {
    if let Some(wait) = wait_of(&mut lock(), channel) {
        gone(wait);
    }
}

/// A server's wait ends, and says whether a signal came to its channel, which
/// the wait may not have heard. The last to end of those to which one came
/// ends the program, as where nothing listens for it: its tasks are cancelled,
/// the caller's too, and it ends with 128 + the signal. Then a value comes to
/// the channel of each, which waits for it, as it is not to come back
/// (decision 520). Asked again it answers the same.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_signals_end(channel: *mut ChannelObject) -> i8 {
    let Some((signal, last)) = ended(channel) else { return 0 };
    if last {
        super::tasks::abandon_all(128 + signal);
        for wait in lock().iter().filter(|s| s.ended) {
            unsafe { super::tasks::offer_new(wait.sender, [0u8; 1].as_mut_ptr()) };
        }
    }
    1
}

/// Whether a channel of signals exists: then every task waiting is not a
/// deadlock, as a signal may come.
pub(crate) fn listening() -> bool {
    LISTENING.load(Ordering::SeqCst)
}

/// Whether the channel is one of the program's for signals, which only the machine
/// brings: not that of a server's wait, which is for whoever may end it.
pub(crate) fn brings(channel: *mut ChannelObject) -> bool {
    let of = |s: &Subscriber| s.server.is_none() && unsafe { super::tasks::channel_of(s.sender) } == channel;
    listening() && lock().iter().any(of)
}

/// Lets go of the channels, when the program ends.
pub(crate) fn end() {
    for subscriber in lock().drain(..) {
        unsafe { tondo_rt_sender_release(subscriber.sender) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What happens once between the two questions of `meant_for`.
    static BETWEEN: Mutex<Option<fn()>> = Mutex::new(None);

    pub(super) fn between_the_questions() {
        let happens = BETWEEN.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(happens) = happens {
            happens();
        }
    }

    static CHANNEL: AtomicUsize = AtomicUsize::new(0);
    /// A `grace` that no test waits for.
    const HOUR: Duration = Duration::from_secs(3600);

    /// A server that waits for its first `SIGTERM`.
    fn listens() {
        HEARD.store(0, Ordering::SeqCst);
        ENDING.store(false, Ordering::SeqCst);
        SERVED.store(0, Ordering::SeqCst);
        CHANNEL.store(subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR)) as usize, Ordering::SeqCst);
        assert!(deliver(libc::SIGTERM), "its channel takes the first");
    }

    /// The server hears it, and its channel goes.
    fn hears() {
        let channel = CHANNEL.swap(0, Ordering::SeqCst) as *mut ChannelObject;
        tondo_rt_signals_gone(channel);
        // And then its wait ends, which it may say again.
        assert_eq!(ended(channel), Some((libc::SIGTERM, true)));
        assert_eq!(ended(channel), Some((libc::SIGTERM, true)));
        unsafe { super::super::tasks::tondo_rt_receiver_release(channel) };
    }

    /// The second of two signals that came together does nothing wherever the
    /// server hears the first: before it is looked at, after it, or between
    /// its two questions, in a run as in one recorded, and between its
    /// keeping there and the worker's turn. One that ended the program would
    /// end the process this runs in.
    #[test]
    fn a_signal_that_came_with_the_first_never_ends_the_program() {
        if !crate::passes_alone(
            "signals::tests::a_signal_that_came_with_the_first_never_ends_the_program",
            Some("it goes on"),
        ) {
            return;
        }
        for takes in [handle as fn(i32, u64), came_recorded] {
            for heard_between in [true, false] {
                listens();
                let came = crate::tasks::nanos();
                match heard_between {
                    true => *BETWEEN.lock().unwrap() = Some(hears),
                    false => hears(),
                }
                takes(libc::SIGTERM, came);
                assert!(BETWEEN.lock().unwrap().is_none(), "nothing asked who the signal is for");
                come(0);
                assert!(!pending() && meant_for(libc::SIGTERM, came, |signal| !cancels(signal)) == For::Nobody);
            }
        }
        // Later, it ends the program.
        let later = HEARD.load(Ordering::SeqCst) + TOGETHER;
        assert!(meant_for(libc::SIGTERM, later, |signal| !cancels(signal)) == For::TheProgram);
        eprintln!("it goes on");
    }

    /// One kept for a server and for the program ends the program while the server's
    /// wait is there, or where nothing hears it. Once that wait ended without it, it is
    /// the program's channel's, as it was before the turn: nothing is to be cut.
    #[test]
    fn a_signal_kept_ends_the_program_while_a_server_would() {
        if !crate::passes_alone(
            "signals::tests::a_signal_kept_ends_the_program_while_a_server_would",
            Some("it goes on"),
        ) {
            return;
        }
        let server = subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR));
        let own = subscribed(1 << libc::SIGTERM, 1, 1, None);
        assert!(!ends_at_one() && program_listens(libc::SIGTERM));
        came_recorded(libc::SIGTERM, crate::tasks::nanos());
        assert!(pending() && ends_at_one());
        // Another is the program's to hear, however soon it comes.
        came_recorded(libc::SIGTERM, crate::tasks::nanos());
        assert_eq!(PENDING.lock().unwrap().len(), 2);
        assert_eq!(ended(server), None);
        assert!(!ends_at_one(), "the program's channel takes both");
        come(0);
        assert!(!pending() && !ends_at_one() && !ENDING.load(Ordering::SeqCst));
        // With that channel gone too, one kept is the program's.
        keep(libc::SIGTERM, crate::tasks::nanos());
        assert!(!ends_at_one());
        unsafe { super::super::tasks::tondo_rt_receiver_release(own) };
        assert!(ends_at_one());
        eprintln!("it goes on");
    }

    /// A server's wait ends as a signal comes: its channel took it and the wait
    /// is told, or it is the program's, also where the channel stopped taking
    /// them once it had been asked, or the program let it go.
    #[test]
    fn a_signal_as_a_wait_ends_is_not_lost() {
        if !crate::passes_alone("signals::tests::a_signal_as_a_wait_ends_is_not_lost", Some("it goes on")) {
            return;
        }
        fn ends_untold() {
            assert_eq!(ended(CHANNEL.load(Ordering::SeqCst) as *mut ChannelObject), None);
        }
        fn is_let_go() {
            let channel = CHANNEL.load(Ordering::SeqCst) as *mut ChannelObject;
            unsafe { super::super::tasks::tondo_rt_receiver_release(channel) };
        }
        for (between, happens) in [(false, ends_untold as fn()), (true, ends_untold), (true, is_let_go)] {
            CHANNEL.store(subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR)) as usize, Ordering::SeqCst);
            match between {
                true => *BETWEEN.lock().unwrap() = Some(happens),
                false => happens(),
            }
            assert!(given(libc::SIGTERM, crate::tasks::nanos()) == For::TheProgram);
            assert!(!ENDING.load(Ordering::SeqCst), "no signal had come");
        }
        // The one it took, that nobody received.
        let channel = subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR));
        let came = crate::tasks::nanos();
        assert!(given(libc::SIGTERM, came) == For::Others);
        assert_eq!(ended(channel), Some((libc::SIGTERM, true)));
        assert!(given(libc::SIGTERM, came) == For::Nobody, "it came with the first");
        eprintln!("it goes on");
    }

    /// Of two servers that a signal came to, the last whose wait ends ends the
    /// program; one that none came to is not waited for.
    #[test]
    fn the_last_wait_to_end_ends_the_program() {
        if !crate::passes_alone("signals::tests::the_last_wait_to_end_ends_the_program", Some("it goes on")) {
            return;
        }
        let [first, last] = [0, 1].map(|_| subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR)));
        assert!(deliver(libc::SIGTERM));
        let later = subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR));
        assert_eq!(ended(first), Some((libc::SIGTERM, false)));
        // Heard, it still drains.
        tondo_rt_signals_gone(last);
        assert_eq!(ended(first), Some((libc::SIGTERM, false)));
        assert_eq!(ended(last), Some((libc::SIGTERM, true)));
        assert_eq!(ended(first), Some((libc::SIGTERM, true)));
        assert_eq!(ended(later), None);
        // A wait that begins now does not take the second signal.
        subscribed(1 << libc::SIGTERM, 0, 1, Some(HOUR));
        assert!(!deliver(libc::SIGTERM));
        eprintln!("it goes on");
    }

    /// Let go once the last signal is asked about.
    static LAST_TAKEN: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);

    /// While the thread that takes the signals is held at one, the second of the
    /// server's comes, the server hears the first, and later another comes.
    fn held_while_others_come() {
        unsafe { libc::raise(libc::SIGTERM) };
        hears();
        // Time is what is under test: past `TOGETHER`, what comes, or is read, is
        // not of the server's request.
        std::thread::sleep(std::time::Duration::from_nanos(TOGETHER));
        unsafe { libc::raise(libc::SIGUSR1) };
        // The second of the server's is asked about next, and then the other.
        *BETWEEN.lock().unwrap() = Some(|| *BETWEEN.lock().unwrap() = Some(|| drop(LAST_TAKEN.lock().unwrap().take())));
    }

    /// A signal is judged by when it came, not by when it is read, nor by when
    /// another came since: the second of two that came together, read late and
    /// with another behind it, does nothing.
    #[test]
    fn a_signal_is_judged_by_its_own_time() {
        if !crate::passes_alone("signals::tests::a_signal_is_judged_by_its_own_time", Some("it goes on")) {
            return;
        }
        assert!(watch());
        catch(libc::SIGTERM);
        catch(libc::SIGUSR1);
        // Something else takes the other signal.
        subscribed(1 << libc::SIGUSR1, 1, 1, None);
        listens();
        let (taken, last) = std::sync::mpsc::channel();
        *LAST_TAKEN.lock().unwrap() = Some(taken);
        *BETWEEN.lock().unwrap() = Some(held_while_others_come);
        unsafe { libc::raise(libc::SIGUSR1) };
        // One that ended the program would end the process this runs in.
        assert!(last.recv().is_err());
        eprintln!("it goes on");
    }
}
