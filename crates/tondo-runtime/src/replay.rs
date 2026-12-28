//! Recording a run and replaying it (toolchain 7.6): with
//! `TONDO_RT_RECORD=<file>` the runtime writes what each call of the C
//! library the program's thread makes gave it, and with
//! `TONDO_RT_REPLAY=<file>` gives those results back instead of making the
//! calls, so that the run happens again, the same, without touching the
//! world. The tasks run on that one thread in an order a seed gives
//! (`tasks::exploring`), and `tondo` links these wrappers in place of the C
//! library's functions (`link::elf`, `tondo_rr_<name>` for `<name>`); each
//! calls the real one as `tondo_real_<name>`.
//!
//! A call another thread makes is the world's, as the debugger's own. The
//! threads of C the program starts run again in a replay, for real, and
//! what they do besides calling the program is not recorded. When one calls
//! the program it takes the baton (`Baton`), and a replay holds it back
//! until the recording says.

#![cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};

const OFF: u8 = 0;
const RECORD: u8 = 1;
const REPLAY: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(OFF);
/// The process that records or replays (`is_the_program`).
static PROCESS: AtomicI32 = AtomicI32::new(0);
/// The linker gave the program the wrappers: `tondo_rr_getpid` ran.
static WRAPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The probes the program's thread passed, which place each call.
static TICKS: AtomicU64 = AtomicU64::new(0);
/// A replay shows what the program writes from this probe on: the debugger
/// that goes back runs it again from the start, and has shown the rest.
static SHOWN_FROM: AtomicU64 = AtomicU64::new(0);
/// The debugger that started the replay: its checkpoints end when it does.
static DEBUGGER: AtomicI32 = AtomicI32::new(0);

thread_local! {
    /// This is the program's thread, whose calls are recorded.
    static PROGRAM: Cell<bool> = const { Cell::new(false) };
    /// A wrapper runs here: the calls the real function makes are its own.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a wrapper, or the runtime's own call, runs on this thread. Never
/// inlined, as every use of `INSIDE`: a task that waited since may be on
/// another thread, and an address of it taken before would be the old
/// thread's.
#[inline(never)]
fn inside_now() -> bool {
    INSIDE.get()
}

/// Sets whether a wrapper runs on this thread, and gives what it was.
#[inline(never)]
fn set_inside(inside: bool) -> bool {
    INSIDE.replace(inside)
}

/// Whether this is the program's thread, read as `inside_now` is: a wrapper
/// that took the baton may have stopped for the debugger, which runs the
/// program's code, and gone on on another thread.
#[inline(never)]
fn program() -> bool {
    PROGRAM.get()
}

/// Sets whether this is the program's thread, and gives what it was.
#[inline(never)]
fn set_program(program: bool) -> bool {
    PROGRAM.replace(program)
}

const MAGIC: &[u8; 8] = b"TONDORR4";

/// What a recording holds, as it is written: the calls, each with its
/// function, the probe it came after, its result, `errno` and the bytes it
/// wrote where its arguments point. The file has them in blocks, each after
/// how long it is and how long it is stored, compressed unless these are
/// the same.
struct Log {
    file: Option<Kept>,
    buffer: Vec<u8>,
    /// Its end is in it (`cut`), after which it holds nothing.
    cut: bool,
    /// The program ended by itself, but for what the C library does last.
    finished: bool,
    /// The writes to the standard output or error made or being made that it
    /// does not have yet, and in a replay those that it gave and that do not
    /// show yet (`Printing`).
    printing: u32,
    /// While replaying, the recording and where the next call is.
    recorded: Vec<u8>,
    at: usize,
    /// The worker's turns since the last entry, made or read: they are no
    /// entries, and a move of the baton comes at one of them.
    turns: u32,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    file: None,
    buffer: Vec::new(),
    cut: false,
    finished: false,
    printing: 0,
    recorded: Vec::new(),
    at: 0,
    turns: 0,
});
/// Those of `Log::printing`, to each of the two, that nothing but their output
/// keeps from ending. Apart from the log, whose lock the thread that watches
/// for the end of a replay does not take: a copy of the process, as a
/// checkpoint is, may be made meanwhile, and would have it locked for good.
static GOING: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

fn log() -> std::sync::MutexGuard<'static, Log> {
    LOG.lock().unwrap_or_else(|e| e.into_inner())
}

/// One thread at a time runs the program's code, as one worker does in a
/// recorded run, and a thread of C that calls the program waits for its
/// turn: the baton says whose it is. The thread that has it lets go where
/// the program waits, in C or for its tasks, and at a turn of the worker
/// when another waits; each time it changes hands the recording says so,
/// and a replay moves it at the same places, whenever the threads of C get
/// there. Tickets keep the order the threads asked in.
struct Baton {
    /// The thread that had it last, by the order they first took it.
    owner: u32,
    held: bool,
    known: u32,
    tickets: u64,
    serving: u64,
    /// How the last thread let go, which a move of the baton keeps: at one
    /// place of the program a call of C and the end of a callback may come
    /// one after the other.
    how: u8,
}

/// In a call of C, at a turn, in a wait, at the end of a call from C; in a
/// replay, where a thread reads the recording and any move is due; and in a
/// wait for the turn of the program (`tasks/turn.rs`), to which the thread that
/// gives it comes from another wait with nothing recorded between the two.
const IN_C: u8 = 0;
const AT_TURN: u8 = 1;
const WAITS: u8 = 2;
const CALL_ENDS: u8 = 3;
const ANY: u8 = 4;
const FOR_THE_TURN: u8 = 5;

static BATON: Mutex<Baton> = Mutex::new(Baton { owner: 1, held: true, known: 1, tickets: 1, serving: 0, how: WAITS });
static MOVED: std::sync::Condvar = std::sync::Condvar::new();
/// The calls of C the program made, which with the probes it passed place
/// a move of the baton.
static C_CALLS: AtomicU64 = AtomicU64::new(0);
/// Threads of C run in this replay, which a fork would lose.
static THREADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long a replay waits with no thread running the program and nothing
/// of the recording used: then it says so and ends, rather than hang. And how
/// long the end of a run waits for a write that no reader holds (`cut`), and for
/// the recording to be written (`log_at_the_end`), and how much of the time that
/// this takes it leaves out of its cleanups' (`tasks::ending`).
pub(crate) const STUCK: std::time::Duration = std::time::Duration::from_secs(30);
/// A move of the baton in a recording, among the calls: the program's calls
/// of C in the place of a result, how it was let go in that of `errno`, and
/// the thread it went to, the function that thread called and the worker's
/// turns since the entry before (`Log::turns`).
const HAND: u32 = 0x4841_4e44;

/// The end of a run that another thread than the program's ended, the last of
/// its recording: the probe it came after, the exit status in the place of a
/// result, and in that of `errno` whether the output that was left was
/// delivered.
const END: u32 = 0x454e_4421;
/// The probe the run ended at: in a replay, once nothing else of its recording
/// is left, and in a recorded run, from when `cut` begins. The program passes
/// no other.
static END_AT: AtomicU64 = AtomicU64::new(u64::MAX);
/// The exit status of that end, and whether it delivers the output.
static END_STATUS: AtomicI32 = AtomicI32::new(0);
static END_DELIVERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How many looks, ten milliseconds apart, find a replay at the end of its
/// recording, with no probe passed and no call made, as in a query of SQLite,
/// before a thread ends it. Looks and not a time, which passes too while a
/// machine that is busy runs none of its threads.
const STAYS: u32 = 100;

thread_local! {
    /// This thread, as `Baton::owner` says; the first one is the program's.
    static NUMBER: Cell<u32> = const { Cell::new(0) };
    static HOLDS: Cell<bool> = const { Cell::new(false) };
    /// What tells a thread of C from the others in a replay, where they get
    /// to the program in another order: which `pthread_create` of the
    /// program made it, or what it calls for one the C library started.
    static CALLED: Cell<u64> = const { Cell::new(0) };
    static MADE: Cell<u64> = const { Cell::new(0) };
}

/// Whether this thread has the baton, read as `inside_now` is: the loop of a
/// worker asks as its turn begins, after calls that may switch a task.
#[inline(never)]
fn holds() -> bool {
    HOLDS.get()
}

/// Sets whether this thread has the baton, and gives what it was.
#[inline(never)]
fn set_holds(holds: bool) -> bool {
    HOLDS.replace(holds)
}

fn baton() -> std::sync::MutexGuard<'static, Baton> {
    BATON.lock().unwrap_or_else(|e| e.into_inner())
}

/// A move of the baton: to which thread, for which function, how it was
/// let go, at which turn since the entry before, and how long its entry is.
struct Hand {
    to: u32,
    called: u64,
    how: u8,
    turns: u32,
    size: usize,
}

/// The move of the baton that comes next in the recording, if the program
/// got to it: until then the thread that has the baton may let go, in C,
/// and takes it again. One made at a turn comes at that turn and not at one
/// before it: between the two the program may have run a task that passed no
/// probe.
fn next_hand(log: &Log) -> Option<Hand> {
    coming_hand(log).filter(|hand| hand.how != AT_TURN || log.turns >= hand.turns)
}

/// `next_hand`, for a thread that has the baton and lets it go only for that:
/// one that comes as a thread waits for the turn comes there and not before.
fn hand_due() -> bool {
    next_hand(&log()).is_some_and(|hand| hand.how != FOR_THE_TURN)
}

/// `next_hand`, whether its turn came or not.
fn coming_hand(log: &Log) -> Option<Hand> {
    let head = log.recorded.get(log.at..log.at + 25 + 4 + 16)?;
    let tick = u64::from_le_bytes(head[4..12].try_into().expect("8 bytes"));
    let calls = u64::from_le_bytes(head[12..20].try_into().expect("8 bytes"));
    let here = tick == TICKS.load(Ordering::Relaxed) && calls == C_CALLS.load(Ordering::Relaxed);
    if u32::from_le_bytes(head[0..4].try_into().expect("4 bytes")) != HAND || !here {
        return None;
    }
    Some(Hand {
        to: u32::from_le_bytes(head[29..33].try_into().expect("4 bytes")),
        called: u64::from_le_bytes(head[33..41].try_into().expect("8 bytes")),
        how: head[20],
        turns: u32::from_le_bytes(head[41..45].try_into().expect("4 bytes")),
        size: head.len(),
    })
}

/// This thread takes the baton, when it is its turn.
fn take() {
    if holds() {
        return;
    }
    crate::tasks::none_undelivered("a thread waits for the baton");
    crate::shared::none_pinned("a thread waits for the baton");
    // Its waits read the clock, which is not the program's.
    let _outside = Outside::enter();
    let mut ends = false;
    let mut baton = baton();
    if MODE.load(Ordering::Relaxed) == RECORD {
        let ticket = baton.tickets;
        baton.tickets += 1;
        while baton.serving != ticket {
            baton = MOVED.wait(baton).unwrap_or_else(|e| e.into_inner());
        }
        if NUMBER.get() == 0 {
            baton.known += 1;
            NUMBER.set(baton.known);
        }
        let mut log = log();
        if baton.owner != NUMBER.get() && !log.cut {
            baton.owner = NUMBER.get();
            let turns = std::mem::take(&mut log.turns);
            let buffer = &mut log.buffer;
            buffer.extend_from_slice(&HAND.to_le_bytes());
            buffer.extend_from_slice(&TICKS.load(Ordering::Relaxed).to_le_bytes());
            buffer.extend_from_slice(&C_CALLS.load(Ordering::Relaxed).to_le_bytes());
            buffer.extend_from_slice(&i32::from(baton.how).to_le_bytes());
            buffer.push(1);
            buffer.extend_from_slice(&16u32.to_le_bytes());
            buffer.extend_from_slice(&baton.owner.to_le_bytes());
            buffer.extend_from_slice(&CALLED.get().to_le_bytes());
            buffer.extend_from_slice(&turns.to_le_bytes());
        }
    } else {
        let (mut seen, mut since) = (None, std::time::Instant::now());
        loop {
            if !baton.held {
                let mut log = log();
                let now = Some((log.at, TICKS.load(Ordering::Relaxed)));
                if now != seen {
                    (seen, since) = (now, std::time::Instant::now());
                }
                let next = next_hand(&log);
                let number = NUMBER.get();
                let how = baton.how;
                match next.filter(|hand| hand.how == how || how == ANY) {
                    Some(hand) if hand.to == number => {
                        (log.at, log.turns) = (log.at + hand.size, 0);
                        ends = end_comes(&log);
                        baton.owner = number;
                        break;
                    }
                    Some(hand) if number == 0 && hand.to > baton.known && hand.called == CALLED.get() => {
                        (log.at, log.turns) = (log.at + hand.size, 0);
                        ends = end_comes(&log);
                        NUMBER.set(hand.to);
                        baton.known = hand.to;
                        baton.owner = hand.to;
                        break;
                    }
                    None if baton.owner == number => break,
                    _ => {}
                }
                if since.elapsed() > STUCK {
                    drop(log);
                    drop(baton);
                    set_inside(true);
                    crate::debugger::stop_for_good(
                        "the replay ends here: the threads of C and the program wait for each other, \
                         in an order the recording does not have: a thread of C may have called the \
                         program at another place, or not at all"
                            .into(),
                    );
                }
            } else {
                since = std::time::Instant::now();
            }
            let waited = MOVED.wait_timeout(baton, std::time::Duration::from_millis(10));
            baton = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    baton.held = true;
    set_holds(true);
    MOVED.notify_all();
    drop(baton);
    if ends {
        watch_the_end();
    }
}

/// This thread lets go of the baton, if it has it.
fn let_go(how: u8) {
    if set_holds(false) {
        let mut baton = baton();
        baton.held = false;
        baton.serving += 1;
        baton.how = how;
        MOVED.notify_all();
    }
}

/// While it lives this thread has the baton: what it records or replays
/// comes in its place among the program's.
pub(crate) struct Held(bool);

impl Drop for Held {
    fn drop(&mut self) {
        if self.0 {
            let_go(WAITS);
        }
    }
}

/// The baton for this thread. In a replay one that has it lets go first
/// where the recording moves it.
pub(crate) fn held() -> Held {
    if !on() {
        return Held(false);
    }
    let had = holds();
    if had && replaying() && hand_due() {
        let_go(ANY);
    }
    take();
    Held(!had)
}

/// The program calls C, which may take long.
pub(crate) fn calls_c() {
    if on() {
        C_CALLS.fetch_add(1, Ordering::Relaxed);
        let_go(IN_C);
    }
}

/// The program waits for what comes: another thread may run it.
pub(crate) fn waits() {
    if on() {
        let_go(WAITS);
    }
}

/// This thread waits for the turn, which it may have given to another.
pub(crate) fn waits_for_the_turn() {
    if on() {
        let_go(FOR_THE_TURN);
    }
}

/// The thread whose program ended, once it did.
static OVER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The program ended by itself, and this thread, `main`'s, goes on to end the
/// process. Never inlined: the address that `this_thread` takes is not kept
/// past what the end calls next, which may switch a task.
#[inline(never)]
pub(crate) fn over() {
    OVER.store(crate::tasks::this_thread(), Ordering::SeqCst);
    waits();
}

/// Whether this thread, one of C's, runs the program past the end of its
/// recording, which the run wrote as it ended: until the process ends, its
/// calls are made here as they were there.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
fn past_the_run() -> bool {
    let over = OVER.load(Ordering::SeqCst);
    if over == 0 || over == crate::tasks::this_thread() || !replaying() {
        return false;
    }
    let _outside = Outside::enter();
    let log = log();
    log.at >= log.recorded.len()
}

/// The wait ended.
pub(crate) fn waited() {
    if on() {
        take();
    }
}

/// Whether the recording has another thread run the program from here on: a
/// replay asks before it looks for what the recording may not have yet, with
/// a lock that thread waits for.
pub(crate) fn hands_over() -> bool {
    replaying() && coming_hand(&log()).is_some()
}

/// A turn of the worker: another thread that waits for the baton has it
/// now, or where the recording says.
pub(crate) fn turn() {
    if !on() {
        return;
    }
    let given = {
        let mut log = log();
        log.turns += 1;
        next_hand(&log).is_some_and(|hand| hand.how == AT_TURN)
    };
    let moves = match replaying() {
        true => given,
        false => {
            let baton = baton();
            baton.tickets > baton.serving + 1
        }
    };
    if moves {
        let_go(AT_TURN);
        take();
    }
}

/// A thread of C calls `function` of the program, which it runs when it
/// has the baton, as a thread of the program, until `left`.
pub(crate) fn entered(function: usize) {
    if on() {
        THREADED.store(true, Ordering::Relaxed);
        CALLED.set(match MADE.get() {
            0 => function as u64,
            made => made | 1 << 63,
        });
        take();
        let first = !set_program(true);
        // The keys of its hash maps, as in `begin`.
        if first {
            let _ = std::collections::hash_map::RandomState::new();
        }
    }
}

pub(crate) fn left() {
    if on() {
        set_program(false);
        let_go(CALL_ENDS);
    }
}

/// Threads of C run here: a replay cannot be forked and go on.
pub(crate) fn threaded() -> bool {
    THREADED.load(Ordering::Relaxed)
}

/// The recorded run mapped a file, or memory that processes share. A copy of the
/// process would have the map itself: its replay would read what is there then,
/// and write in it.
static MAPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the runtime records or replays the program.
#[inline]
pub(crate) fn on() -> bool {
    MODE.load(Ordering::Relaxed) != OFF
}

/// A replay goes on in a copy of its process, from a checkpoint, and shows
/// what the program writes from the probe `tick` on. The thread that watches
/// for the end stayed in the other.
pub(crate) fn goes_on_from(tick: u64) {
    // The checkpoint made another copy of itself for it.
    is_the_program();
    SHOWN_FROM.store(tick, Ordering::Relaxed);
    if replaying() {
        keeps_its_own();
        if END_AT.load(Ordering::Relaxed) != u64::MAX {
            watch_the_end();
        }
    }
}

/// What this replay is given as its output and error stays its own, whatever the program
/// makes of 1 and 2.
fn keeps_its_own() {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    calls::keeps_its_own();
}

/// Where the runtime says what is of the replay and not of the program: its own error.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
pub(crate) fn own_error() -> i32 {
    own(2)
}

/// The number of what is the process's own output, 1, or its error, 2.
fn own(output: i32) -> i32 {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    return calls::own(output);
    #[cfg(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))))]
    output
}

/// Whether what the runtime says for itself shows, as what the program writes
/// does: a replay that goes back passes again what it showed already.
pub(crate) fn shows() -> bool {
    TICKS.load(Ordering::Relaxed) >= SHOWN_FROM.load(Ordering::Relaxed)
}

/// Whether it replays a recording.
pub(crate) fn replaying() -> bool {
    MODE.load(Ordering::Relaxed) == REPLAY
}

/// A probe the program's thread passed.
#[inline]
pub(crate) fn tick() {
    if program() {
        if ticks() >= END_AT.load(Ordering::Relaxed) {
            past_the_end();
        }
        TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// The program passed the last probe of its run, which another thread ended:
/// a replay ends as the run did, and in the run it stays here until then, so
/// that it does nothing its replay would not.
#[cold]
#[inline(never)]
fn past_the_end() -> ! {
    if replaying() {
        ends_here()
    }
    let _outside = Outside::enter();
    // A handler of `exit` that calls the program: this thread ends the process, once
    // the recording has the run's end and its status.
    if crate::tasks::exits_here() {
        crate::tasks::pause_here(crate::trace::frame_pointer());
        if cut_by_another() {
            stands_cut();
        }
    }
    loop {
        // The report of a `kill -QUIT` says where it is.
        crate::tasks::stop_point();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Whether what comes next in the recording is the end of a run that another
/// thread ended, which is kept where a probe reads it.
fn end_comes(log: &Log) -> bool {
    let Some(head) = log.recorded.get(log.at..log.at + 25) else { return false };
    if u32::from_le_bytes(head[0..4].try_into().expect("4 bytes")) != END {
        return false;
    }
    END_STATUS.store(i64::from_le_bytes(head[12..20].try_into().expect("8 bytes")) as i32, Ordering::Relaxed);
    END_DELIVERS.store(head[20] != 0, Ordering::Relaxed);
    END_AT.store(u64::from_le_bytes(head[4..12].try_into().expect("8 bytes")), Ordering::Release);
    true
}

/// Nothing but the end of the run is left of the recording: a thread ends the
/// replay if the program neither passes a probe nor makes a call past it, as
/// in a query of SQLite, which runs again here. Not while a debugger holds it.
fn watch_the_end() {
    let _outside = Outside::enter();
    let _ = crate::tasks::try_spawn_thread(Some(64 * 1024), || {
        loop {
            let mut looks = 0;
            while looks < STAYS {
                std::thread::sleep(std::time::Duration::from_millis(10));
                // The last of what the run printed may not be out yet.
                let goes = || ticks() < END_AT.load(Ordering::Acquire) || print_goes();
                looks = if crate::debugger::holding() || goes() { 0 } else { looks + 1 };
            }
            if STANDS.swap(true, Ordering::SeqCst) {
                // The program's own thread came to the end, and ends it.
                return;
            }
            // In a call of C the debugger stops the program where it called.
            // C may come back meanwhile: then the program ends by itself.
            if !crate::debugger::stops_in_c(&why_it_ends()) {
                break;
            }
            STANDS.store(false, Ordering::SeqCst);
        }
        crate::debugger::says(&why_it_ends());
        end_as_the_run()
    });
}

/// Whether a thread stands at the end of the recording, for the debugger to
/// show it or to end the replay: the program's, or the one that watches.
static STANDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A replay is where its run was as another thread ended it: with a debugger
/// the program stops there, and otherwise it ends the same.
fn ends_here() -> ! {
    set_inside(true);
    while STANDS.swap(true, Ordering::SeqCst) {
        // The debugger shows the call of C this thread came back from.
        crate::tasks::stop_point();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    tells_the_end(&why_it_ends());
    end_as_the_run()
}

/// The program became another in its run (`calls::becomes`), whose status
/// nobody here knows: its replay ends well, with 0. The run had no handler of C's
/// for its end, so neither has this; the runtime's own tell the tools.
fn became_another() -> ! {
    set_inside(true);
    tells_the_end("the replay ends here: the recorded program became another here, with `exec`");
    crate::tasks::pause_here(crate::trace::frame_pointer());
    crate::run_at_exit();
    crate::terminal::give_back();
    unsafe { libc::_exit(0) }
}

fn tells_the_end(why: &str) {
    crate::debugger::stops_for_good(why);
    // C that the program called made the call that has no more recording.
    while crate::debugger::stops_in_c(why) {}
    crate::debugger::says(why);
}

fn why_it_ends() -> String {
    let status = END_STATUS.load(Ordering::Relaxed);
    format!(
        "the replay ends here: a signal, or the end of the time its cleanups had, \
         ended the recorded run here, with exit status {status}"
    )
}

fn end_as_the_run() -> ! {
    static ENDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    // Out of Tondo code for good, as `tasks::leave`: it may wait for whoever
    // reads the output.
    crate::tasks::pause_here(crate::trace::frame_pointer());
    if ENDS.swap(true, Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    if END_DELIVERS.load(Ordering::Relaxed) && shows() {
        crate::tasks::flush_what_goes();
    }
    // The program may be in `exit` already, in a handler of C's that does not
    // return, and another call of it would wait for that one.
    let _ = crate::tasks::try_spawn_thread(Some(64 * 1024), || ends_already(SOON * 5));
    // As `stop_for_good` ends.
    let status = END_STATUS.load(Ordering::Relaxed);
    ends_with_its_status(status);
    crate::tasks::exits_alone();
    unsafe { libc::exit(status) }
}

/// Another thread ends the program, with `END_STATUS`: it does in a moment,
/// unless what it waits for never comes, as a handler of C's in `exit`, and
/// then the program ends here `after` that, with the same status.
pub(crate) fn ends_already(after: std::time::Duration) -> ! {
    let _outside = Outside::enter();
    std::thread::sleep(after);
    crate::terminal::give_back();
    unsafe { libc::_exit(END_STATUS.load(Ordering::Relaxed)) }
}

/// The thread that calls `exit` with the status the process is to have,
/// whatever the recording says (`finishes`), and that status.
static ENDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ENDS_WITH: AtomicI32 = AtomicI32::new(0);
/// The thread that runs what is left of `exit` once a replay's program ended by itself.
static FINISHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Whether this process is to replay a run, once the runtime reads what is asked of it: 1,
/// or 2 where it is not. Before that only C's constructors ran.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
static TO_REPLAY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// This thread calls `exit` with `status` next.
pub(crate) fn ends_with_its_status(status: i32) {
    ENDS_WITH.store(status, Ordering::Relaxed);
    ENDER.store(crate::tasks::this_thread(), Ordering::SeqCst);
    only_c_is_left();
}

/// From here on a replay's thread runs C's handlers of `exit`, whose calls no recording
/// has: they are neither the program's nor the runtime's, which marks its own
/// (`Outside::as_it_ends`).
fn only_c_is_left() {
    if replaying() {
        set_program(false);
        set_inside(false);
    }
}

/// The process ends, the handlers of `exit` run. Unless `ENDER` ends it, the
/// program did by itself. Its recording is written, or has an end already:
/// then another thread ends the run. A replay where the recording says that
/// another thread ended the run, as a signal that came this late did, ends
/// with the run's status. A child that the program forked is not the program: what
/// its memory has of the recording, its parent writes.
pub(crate) extern "C" fn finishes(_: *mut u8) {
    if !on() {
        return;
    }
    if ENDER.load(Ordering::SeqCst) == crate::tasks::this_thread() {
        return;
    }
    if replaying() {
        if END_AT.load(Ordering::Relaxed) != u64::MAX {
            unsafe { libc::_exit(END_STATUS.load(Ordering::Relaxed)) }
        }
        FINISHES.store(crate::tasks::this_thread(), Ordering::SeqCst);
        only_c_is_left();
        return;
    }
    let Some(mut log) = log_at_the_end() else { return };
    if log.cut {
        drop(log);
        ends_already(SOON);
    }
    store_in(&mut log, true);
    busy_to_the_end();
    log.finished = true;
    // What the handlers left do, no recording has.
    set_inside(true);
}

/// Another thread than the program's ends the run now, with `status`, and
/// `delivers` the output that is left or not: the recording says so and is
/// written, and holds nothing after it. The first that ends it does; to
/// another it says false.
pub(crate) fn cut(status: i32, delivers: bool) -> bool {
    if !on() || replaying() {
        return true;
    }
    let _outside = Outside::enter();
    let Some(mut log) = log_at_the_end() else { return true };
    let from = std::time::Instant::now();
    if !log.cut {
        // The program goes no further than its next probe, and what it prints
        // now is in the recording first, unless nobody reads it. One that
        // ended by itself ends the process meanwhile, with its own status.
        END_AT.store(ticks(), Ordering::Relaxed);
    }
    while !log.cut && (log.printing > 0 || log.finished) {
        // Longer for a write that waits for no reader: it was made, or will
        // be, by a thread that a busy machine does not run or a slow disk
        // holds, and what it prints would be missing in the replay.
        let most = if print_goes() { STUCK } else { SOON };
        if from.elapsed() >= most {
            break;
        }
        drop(log);
        std::thread::sleep(std::time::Duration::from_millis(10));
        // Another that ends the run may have begun to write it, for good.
        let Some(again) = log_at_the_end() else { return true };
        log = again;
    }
    if log.cut {
        return false;
    }
    let at = ticks();
    let buffer = &mut log.buffer;
    buffer.extend_from_slice(&END.to_le_bytes());
    buffer.extend_from_slice(&at.to_le_bytes());
    buffer.extend_from_slice(&i64::from(status).to_le_bytes());
    buffer.extend_from_slice(&i32::from(delivers).to_le_bytes());
    buffer.push(0);
    log.cut = true;
    END_STATUS.store(status, Ordering::Relaxed);
    END_AT.store(at, Ordering::Relaxed);
    store_in(&mut log, false);
    busy_to_the_end();
    true
}

/// Waits for the thread that ends the run to write its recording, and says false if
/// it is held as it does.
pub(crate) fn cut_by_another() -> bool {
    loop {
        match log_at_the_end() {
            Some(log) if log.cut => return true,
            Some(_) => {}
            None => return false,
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// When the write of the recording that is under way began, as `tasks::nanos` says; past
/// every moment while there is none.
static STORES: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether the one thread that runs the tasks writes the recording, so that none
/// runs meanwhile: not once the end of the run writes the last of it (`cut`).
pub(crate) fn writes() -> bool {
    STORES.load(Ordering::SeqCst) != u64::MAX && END_AT.load(Ordering::SeqCst) == u64::MAX
}

/// How long the end of a run waits for what another thread does in a moment.
pub(crate) const SOON: std::time::Duration = std::time::Duration::from_secs(1);

/// The recording, for the end of the run. Another thread may be writing it to
/// its file, which the end of the process would cut: it waits for a slow disk or
/// a busy machine as for a write of the program's, but not once another signal
/// asks for the end while it is written. Without it, says that the recording is not
/// whole, once.
fn log_at_the_end() -> Option<std::sync::MutexGuard<'static, Log>> {
    // It reads the clock, which is not the program's.
    let _outside = Outside::enter();
    let (from, since) = (std::time::Instant::now(), crate::tasks::nanos());
    loop {
        let log = crate::tasks::soon_until(&LOG, std::time::Instant::now() + SOON / 10);
        if log.is_some() {
            return log;
        }
        if from.elapsed() >= STUCK || crate::signals::asked_again(since, STORES.load(Ordering::SeqCst)) {
            break;
        }
    }
    static TOLD: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut told = crate::tasks::soon_until(&TOLD, std::time::Instant::now() + SOON)?;
    if std::mem::replace(&mut *told, true) {
        return None;
    }
    const SAID: &[u8] = b"tondo: the run ended before its recording was written, and a replay of it ends sooner\n";
    // Not to a reader that takes nothing, nor to one that is gone, whose
    // `SIGPIPE` would end the program; and a file may be on the same disk.
    if crate::console::polled(own(2)) == libc::POLLOUT {
        let says = crate::tasks::try_spawn_thread(Some(64 * 1024), || {
            unsafe { libc::write(own(2), SAID.as_ptr().cast(), SAID.len()) };
        });
        let from = std::time::Instant::now();
        while says.as_ref().is_ok_and(|says| !says.is_finished()) && from.elapsed() < SOON {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    None
}

/// Whether one of `GOING` waits for no reader: its output takes more, or fails
/// at once.
fn print_goes() -> bool {
    (0..2).any(|at| GOING[at].load(Ordering::SeqCst) > 0 && crate::console::polled(own(at as i32 + 1)) != 0)
}

impl Log {
    /// Counts a write to `fd`, which is `going` or may wait for more than its
    /// output.
    fn prints(&mut self, fd: i64, going: bool) -> Printing {
        let at = usize::from(fd == 2);
        self.printing += 1;
        GOING[at].fetch_add(u32::from(going), Ordering::SeqCst);
        Printing { at, going }
    }
}

/// A write of the program's to its standard output or error, from before it is
/// made until the recording has it: the end of the run waits for it, as its
/// replay prints what the recording has, and none begins after that end. In a
/// replay, from when the recording gives it until it is made.
struct Printing {
    at: usize,
    going: bool,
}

/// The run ended as a thread was to write to the standard output, which it
/// keeps for good.
static KEEPS_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn keeps_the_output() -> bool {
    KEEPS_OUTPUT.load(Ordering::SeqCst)
}

/// Another thread ended the run and wrote its recording: this one goes no further. That
/// one ends the process, unless this did already, in a handler of `exit`: then it
/// ends here, as in `finishes`.
fn stands_cut() -> ! {
    if crate::tasks::exits_here() {
        ends_already(SOON);
    }
    loop {
        std::thread::park();
    }
}

impl Printing {
    fn begin(fd: i64) -> Printing {
        let _outside = Outside::enter();
        let mut log = log();
        if log.cut {
            drop(log);
            KEEPS_OUTPUT.fetch_or(fd == 1, Ordering::SeqCst);
            stands_cut();
        }
        // One without the baton, as C's own while the program calls it, is
        // recorded once its thread has it, and whoever has it may keep it.
        log.prints(fd, holds())
    }
}

impl Drop for Printing {
    fn drop(&mut self) {
        let _outside = Outside::enter();
        GOING[self.at].fetch_sub(u32::from(self.going), Ordering::SeqCst);
        log().printing -= 1;
    }
}

/// The probes the program's thread passed so far.
pub(crate) fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Whether `every` probes passed since this last said so, in `next`. A
/// loop's probes may never fall on a multiple of it.
#[inline]
pub(crate) fn look_at(next: &AtomicU64, every: u64) -> bool {
    let ticks = TICKS.load(Ordering::Relaxed);
    let due = ticks >= next.load(Ordering::Relaxed);
    if due {
        next.store(ticks + every, Ordering::Relaxed);
    }
    due
}

/// While it lives, the calls of the program's thread are not the
/// program's but the debugger's, or the runtime's own, which a replay makes
/// again. With nothing recorded or replayed, as the mode is set before the
/// program's first call, it leaves `INSIDE` alone: only a recording or a
/// replay reads it, and each wait would pay two calls for nothing.
pub(crate) struct Outside(Option<bool>);

impl Outside {
    pub(crate) fn enter() -> Outside {
        Outside(on().then(|| set_inside(true)))
    }

    /// For what the runtime does in `exit`, once a replay runs C's handlers there too.
    pub(crate) fn as_it_ends() -> Outside {
        let me = crate::tasks::this_thread();
        let ends = replaying() && [&ENDER, &FINISHES].iter().any(|ends| ends.load(Ordering::SeqCst) == me);
        Outside(ends.then(|| set_inside(true)))
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        if let Some(was) = self.0 {
            set_inside(was);
        }
    }
}

/// The time for what the runtime tells the tools alone, as when an event
/// came or how long a request took: whether it is told is of each run, by
/// its environment, so a recording holds no such reading.
pub(crate) fn clock() -> std::time::Instant {
    let _outside = Outside::enter();
    std::time::Instant::now()
}

/// Says that this process is the one that records or replays: the program's, or a copy
/// of it that may go on in its place.
pub(crate) fn is_the_program() {
    let was = set_inside(true);
    PROCESS.store(unsafe { libc::getpid() }, Ordering::Relaxed);
    set_inside(was);
}

/// Reads the settings, before the program's first call: the file to record
/// to, or the recording to replay. Gives whether either is on.
pub(crate) fn start() -> bool {
    let config = super::config::config();
    TO_REPLAY.store(if config.replay.is_some() { 1 } else { 2 }, Ordering::SeqCst);
    // What this thread does until the program starts is the runtime's own: a thread that a
    // constructor started may act meanwhile, and is told by it.
    let was = set_inside(config.replay.is_some());
    let asked = config.record.is_some() || config.replay.is_some();
    if asked && !cfg!(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))) {
        super::runtime_fault("a run is recorded and replayed on Linux and macOS");
    }
    is_the_program();
    let able = WRAPPED.load(Ordering::Relaxed);
    if asked && !able {
        super::runtime_fault("this executable cannot record its runs: it is not a debug build that tondo linked");
    }
    // A child of a recorded run records its own, when it can, among its
    // parent's recording.
    let parent = config.record_children.clone();
    if parent.is_some() {
        unsafe { std::env::remove_var("TONDO_RT_RECORD_CHILDREN") };
    }
    let child = parent.filter(|_| !asked && able).and_then(|dir| recording_of_child(Path::new(&dir)));
    // What the Rust library learns of the system the first time it asks,
    // as whether `statx` exists, it learns here, the same way in a run and
    // in its replay, whose runtime does more before the program starts.
    if asked || child.is_some() {
        let _ = std::fs::metadata("/");
    }
    if let Some(path) = config.record.clone().map(PathBuf::from).or(child) {
        unsafe { std::env::remove_var("TONDO_RT_RECORD") };
        directory_of(&path);
        let cannot = |e: std::io::Error| -> ! {
            super::runtime_fault(&format!("cannot record to {}: {e}", std::path::Path::new(&path).display()))
        };
        let file = Kept::made(&path).unwrap_or_else(|e| cannot(e));
        file.open().and_then(|mut file| std::io::Write::write_all(&mut *file, MAGIC)).unwrap_or_else(|e| cannot(e));
        let mut log = log();
        log.file = Some(file);
        MODE.store(RECORD, Ordering::Relaxed);
        // Each allocation is counted (`short_here`).
        super::diagnostics::hook(super::diagnostics::SHORT);
        let last = config.record_last.as_deref().and_then(|ms| ms.parse().ok()).unwrap_or(0);
        unsafe { std::env::remove_var("TONDO_RT_RECORD_LAST") };
        LAST.store(last, Ordering::Relaxed);
        if last > 0 {
            let _ = Kept::made(&path.with_file_name("busy")).map(|file| BUSY.set(file));
        }
        let hold = config.record_hold.as_deref().and_then(|ms| ms.parse().ok());
        unsafe { std::env::remove_var("TONDO_RT_RECORD_HOLD") };
        HOLD_FOR.store(hold.unwrap_or(HOUR), Ordering::Relaxed);
    } else if let Some(path) = config.replay.clone().map(PathBuf::from) {
        unsafe { std::env::remove_var("TONDO_RT_REPLAY") };
        directory_of(&path);
        let recorded = calls_from(&path, 0).unwrap_or_else(|message| super::runtime_fault(&message));
        let mut log = log();
        log.recorded = recorded;
        log.at = 0;
        MODE.store(REPLAY, Ordering::Relaxed);
        keeps_its_own();
        look_for_shortages(&log);
        let from = config.shown_from.as_deref().and_then(|t| t.parse().ok()).unwrap_or(0);
        SHOWN_FROM.store(from, Ordering::Relaxed);
        unsafe { std::env::remove_var("TONDO_RT_SHOWN_FROM") };
        DEBUGGER.store(unsafe { libc::getppid() }, Ordering::Relaxed);
    }
    if on() {
        unsafe extern "C" {
            fn __cxa_atexit(function: extern "C" fn(*mut u8), argument: *mut u8, object: *mut u8) -> i32;
        }
        unsafe { __cxa_atexit(finishes, std::ptr::null_mut(), std::ptr::null_mut()) };
        // How many workers the program has, which it may ask for, as a tool
        // does: a call the recording has, made here, before any tool can ask,
        // and not where the first of them does. This thread is the first, which
        // has the baton (`begin`): with no number it would be another's as it
        // takes it again after a call that lets go of it. A recording that has
        // no call, of a run killed as it started, ends once its debugger is
        // there to say so.
        if !(replaying() && log().recorded.is_empty()) {
            set_inside(false);
            set_program(true);
            NUMBER.set(1);
            set_holds(true);
            let _ = super::config::workers();
            set_holds(false);
            set_program(false);
        }
        // What the runtime does until `begin` is its own.
        set_inside(true);
    } else {
        set_inside(was);
    }
    on()
}

/// From here on, this thread's calls are the program's. Never inlined, so that
/// `NUMBER` and the keys of the hash maps have their addresses taken here,
/// after the calls of `tondo_rt_main` that start the tools, which the machine
/// code shows as calls that may switch a task.
#[inline(never)]
pub(crate) fn begin() {
    if on() {
        if replaying() && end_comes(&log()) {
            watch_the_end();
        }
        set_inside(false);
        set_program(true);
        NUMBER.set(1);
        set_holds(true);
        // The keys of the thread's hash maps, which the Rust library draws
        // from the system the first time it makes one: here, a call the
        // recording has, and not where the program, or the debugger at its
        // probes, first makes one.
        let _ = std::collections::hash_map::RandomState::new();
        if !replaying() {
            super::tasks::stalls::start_hold();
        }
    }
}

/// As the main task ends: whether this thread made as many hash maps as its
/// run did. The Rust library numbers the keys of each thread's maps, and
/// Tokio takes from them which branch of a `select!` goes first, so a map
/// that a tool makes here, in the run or in the replay alone, as each has
/// tools of its own, moves the calls of every server after it. A tool keeps
/// what it knows in ordered maps instead.
pub(crate) fn same_keys() {
    use std::hash::BuildHasher;
    if !on() {
        return;
    }
    let next = std::collections::hash_map::RandomState::new().hash_one(0u8).to_le_bytes();
    if kept(|| next.to_vec()) != next && super::config::config().check_leaks.is_some() {
        let _outside = Outside::enter();
        eprintln!("tondo runtime: a tool made a hash map on the program's thread, in the run or in its replay alone");
    }
}

/// What the runtime gives the program of what a recording cannot follow,
/// as a profile, made of where the run's code and allocations were and of
/// samples a signal takes, or says of it, as where the dump of a crash is,
/// or decides by it, as which threads began: a recorded run keeps the bytes
/// `make` gives, and its replay gives them back without making them.
pub(crate) fn kept(make: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    return calls::kept(make);
    #[cfg(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))))]
    make()
}

/// An allocation of the program's found no memory for `size` bytes: whether a collection ended
/// for it, and whether it had its block then. How long a collection takes, and
/// how much memory there is, are of each run, so a recording keeps both.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn ran_short(size: usize, collected: bool, came: bool) {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    calls::ran_short(size, collected, came);
    let _ = (size, collected, came);
}

/// What `ran_short` kept, if the recorded run found no memory for the
/// allocation that a replay makes now. The program may look, between two
/// allocations of one size and with no probe, at what the first one's
/// collection did, so a recording and its replay both count here those that the
/// program's thread makes since each probe, and the entry says which it was.
/// The runtime's own are not counted (`Outside`), as a replay makes others; one
/// that is, in one of the two alone, ends the replay, which cannot tell then.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn short_here(size: usize) -> Option<(bool, bool)> {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    return calls::short_here(size);
    #[cfg(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = size;
        None
    }
}

/// Has the allocations of a replay ask for the shortages that its recording has
/// from here on, if any.
fn look_for_shortages(log: &Log) {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    calls::look_for_shortages(log);
    let _ = log;
}

/// The worker would wait for a task to run: a replay has nothing to wait
/// for once its recording ends.
pub(crate) fn waiting() {
    // Another thread comes first, which may have ended what this one waits
    // for: the worker looks again.
    if hand_due() {
        drop(held());
    } else {
        #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
        calls::waiting();
    }
}

/// A signal the worker takes at its turn `turn`, in the recording.
pub(crate) fn signal_came(turn: u64, signal: i32) {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    calls::signal_came(turn, signal);
    let _ = (turn, signal);
}

/// The signal the recording has at the worker's turn `turn`, if any.
pub(crate) fn signal_at(turn: u64) -> Option<i32> {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    return calls::signal_at(turn);
    #[cfg(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = turn;
        None
    }
}

/// Whether the recording has another signal at the worker's turn `turn`.
pub(crate) fn signal_waits(turn: u64) -> bool {
    #[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
    return calls::signal_waits(turn);
    #[cfg(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = turn;
        false
    }
}

/// The process ends on a fault, its exit handlers not run: the recording
/// is written, unless the fault came while it was being added to.
pub(crate) fn ending() {
    if MODE.load(Ordering::Relaxed) == RECORD
        && let Ok(mut log) = LOG.try_lock()
    {
        store_in(&mut log, false);
    }
}

/// The wrappers, in what `tondo` links on Linux, where the linker gives
/// them the C library's calls.
#[cfg(all(tondo_staticlib, any(target_os = "linux", target_os = "macos")))]
mod calls;
mod recording;
pub(crate) use recording::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// The end of a recorded run does not wait for an output that a thread
    /// keeps for good, stopped by that end as it was to write to it.
    #[test]
    fn the_end_of_a_run_leaves_an_output_kept_for_good() {
        let path = "replay::tests::the_end_of_a_run_leaves_an_output_kept_for_good";
        if !crate::alone_in_process(path, |status, out, err| assert!(status.success(), "{status}: {out}{err}")) {
            return;
        }
        MODE.store(RECORD, Ordering::Relaxed);
        log().cut = true;
        std::thread::spawn(|| {
            let _kept = crate::console::turn();
            Printing::begin(1);
        });
        while !keeps_the_output() {
            std::thread::yield_now();
        }
        crate::console::flush_by_parts();
    }

    /// A recorded run whose end another thread wrote while a handler of `exit` ran
    /// ends though the handler writes then: nothing else would end it.
    #[test]
    fn a_handler_of_exit_that_writes_after_the_end_of_the_run_ends_it() {
        extern "C" fn writes(_: *mut u8) {
            END_STATUS.store(9, Ordering::Relaxed);
            log().cut = true;
            Printing::begin(2);
        }
        let path = "replay::tests::a_handler_of_exit_that_writes_after_the_end_of_the_run_ends_it";
        ends_in(path, writes);
    }

    /// And though it calls the program, which passes a probe: once the recording has
    /// that end.
    #[test]
    fn a_handler_of_exit_that_calls_the_program_after_the_end_of_the_run_ends_it() {
        extern "C" fn calls(_: *mut u8) {
            set_program(true);
            END_AT.store(ticks(), Ordering::Relaxed);
            std::thread::spawn(|| {
                let mut log = log();
                END_STATUS.store(9, Ordering::Relaxed);
                log.cut = true;
            });
            tick();
        }
        let path = "replay::tests::a_handler_of_exit_that_calls_the_program_after_the_end_of_the_run_ends_it";
        ends_in(path, calls);
    }

    /// The process that leaves with `handler` among those of `exit` ends with 9.
    fn ends_in(path: &str, handler: extern "C" fn(*mut u8)) {
        let read = |status: std::process::ExitStatus, out: &str, err: &str| {
            assert_eq!(status.code(), Some(9), "{status}: {out}{err}");
        };
        if !crate::alone_in_process(path, read) {
            return;
        }
        crate::at_exit(handler);
        crate::tasks::leave(0, crate::tasks::Leaves::Ended)
    }
}
