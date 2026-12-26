//! Tasks (spec 11.11 to 11.14, 16.14): stackful coroutines that worker
//! threads run from one queue. A task that waits saves its registers on its
//! own stack and switches back to its worker, which runs another task; the
//! code it runs is ordinary compiled code that knows nothing of this.
//!
//! The process's main thread is the first worker and runs `main` as the
//! first task. More workers start, one per core, when the program first
//! spawns a task.
//!
//! Every wait goes through a `Wait`: the task registers it with the objects
//! it waits on (a join, a group, channels, a timer) and parks; whoever
//! completes one of those operations first claims the wait, under that
//! object's lock, and then notifies the task.

use super::cycles::{self, Kind, Taken, Visit, Visitor};
use super::recorder;
use super::trace::Origin;
use super::{LIVE_OBJECTS, Release, Str, flush_stdout, runtime_fault};
use std::cell::Cell;
use std::collections::BinaryHeap;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

mod domains;
mod workers;
pub(crate) use workers::*;

mod work;
use work::*;
pub(crate) use work::{Gate, Inside, Turned, poll_soon, stand_still};

mod park;
mod turn;
use park::*;
pub(crate) use turn::{beside_the_turn, copied};

mod stacks;
pub(crate) use stacks::*;

mod registry;
pub(crate) use registry::*;

mod ending;
mod graces;
pub(crate) use ending::*;

mod threads;
pub(crate) use threads::*;

mod unload;
pub(crate) use unload::*;

mod timers;
pub(crate) use timers::goes_on;
use timers::*;

mod stop;
pub(crate) use stop::*;

mod foreign;
pub(crate) use foreign::*;

mod checker;
#[cfg_attr(not(tondo_staticlib), allow(unused_imports))]
pub(crate) use checker::{checks, reported_first};
pub(crate) mod stalls;
pub(crate) mod views;

mod inspect;
pub(crate) use inspect::*;

mod orders;
pub(crate) use orders::*;

mod shares;
pub(crate) use shares::*;

mod cancel;
pub(crate) use cancel::*;

#[cfg(test)]
mod stops;

mod reload;
pub(crate) use reload::*;

mod waits;
pub(crate) use waits::*;

mod join;
pub(crate) use join::*;

mod group;
pub(crate) use group::*;

mod limits;
pub(crate) use limits::*;

mod channels;
pub(crate) use channels::*;

pub(crate) mod tools;
pub(crate) mod wakes;

// ---------------------------------------------------------------------------
// Tasks and the scheduler
// ---------------------------------------------------------------------------

/// A registered `defer` cleanup: its code and the closure it receives.
pub type Cleanup = super::compiled::Run;

/// How the body of a task returns its result, which the compiler knows from
/// the result's representation.
#[derive(Copy, Clone)]
#[repr(u8)]
pub enum ResultKind {
    Nothing = 0,
    Integer = 1,
    Float64 = 2,
    Float32 = 3,
    Memory = 4,
    /// A vector of 128 bits, in a vector register.
    Vector128 = 5,
    /// A vector of 256 bits, in a register of an x64 with AVX2.
    Vector256 = 6,
    /// An integer of 128 bits, in two registers: rax and rdx on x64, x0
    /// and x1 on arm64.
    Integer128 = 7,
}

/// The states of a task: it runs, it is switching out to wait, it waits,
/// or it was notified before it could wait; or it waits on its thread,
/// since C frames on its stack keep it there.
const TASK_MARK: u64 = u64::from_le_bytes(*b"TONDOTSK");
const RUNNING: u8 = 0;
const PARKING: u8 = 1;
const PARKED: u8 = 2;
const NOTIFIED: u8 = 3;
const PINNED: u8 = 4;

/// Where tasks that wait on their thread are woken.
static PINNED_LOCK: Mutex<()> = Mutex::new(());
static PINNED_WAKE: Condvar = Condvar::new();

/// A task, which `tondo_rt_spawn` makes in one block with its join and
/// its result: 640 bytes, all of one of the allocator's size classes, where
/// the next has 768 (`join::Spawned`, which holds it to them). A field more
/// costs a page's worth of blocks to a program with many live tasks: a new
/// one goes into the padding that the flags leave, or behind a pointer, as
/// `limits` does. The fields are laid out in this order, so that one wider
/// than those beside it may cost its padding too.
#[repr(C)]
pub(crate) struct Task {
    /// `TASK_MARK` while the task is alive: what finds it in a core, which
    /// knows the fields up to `blocked` (toolchain 7.5).
    mark: u64,
    /// The stack pointer saved when the task is not running.
    sp: *mut u8,
    /// Its number in a trace, from 1 for the main task.
    pub(crate) id: u64,
    state: AtomicU8,
    main: bool,
    /// Set by `cancel` (11.15): the task's waits end at once, and compiled
    /// code unwinds after them.
    cancelled: AtomicBool,
    /// What it is blocked on, for a debugger and a deadlock: the object,
    /// and whether a lock, a channel to receive from or send to, or a task
    /// to finish (`LOCK`…), 0 when it runs.
    blocked_kind: AtomicU8,
    /// How many functions that C called it is inside, one within another:
    /// each has frames of C under it, which nothing unwinds.
    pub(crate) callbacks: u32,
    blocked: AtomicUsize,
    /// Where the set of tasks alive keeps it.
    slot: usize,
    /// None before a spawned task first runs: one started and not run yet
    /// holds no stack, as when a loop starts thousands at once.
    stack: Option<Stack>,
    /// The closure the task runs: a `fn` object, released afterwards.
    body: *mut u8,
    code: *const u8,
    kind: ResultKind,
    join: *mut JoinObject,
    /// Its `defer` cleanups, innermost last (13.7).
    cleanups: Vec<(Cleanup, usize)>,
    /// In the `defer`s it runs, a wait ended at once because the task is
    /// cancelled: the code unwinds to the `defer` that runs. A bit for each,
    /// the innermost the lowest, as one cut short runs others on its way out.
    /// Past 64, one inside another, the outermost lose theirs until the
    /// function that runs them returns (`tondo_rt_cancel_return`): the block
    /// of a `recover` left before that, under the grace of a `within`, is
    /// left as if nothing cancelled its task.
    pub(crate) cut: u64,
    /// The `defer`s it runs, nested: in them a cancelled task still does
    /// what needs no wait (11.15).
    pub(crate) deferring: u32,
    /// Its own panic ends the program: its cleanups have the time that the end
    /// gives them, and only a signal cancels it (`cancel_task`).
    pub(crate) ends: AtomicBool,
    /// Its word says a time for its cleanups (`graces`), which it takes out
    /// as it lets go of its slot.
    pub(crate) says: AtomicBool,
    /// What it shows (`shows`): the task's, not the thread's, as the code that
    /// shows it may wait meanwhile.
    showing: u8,
    /// Set by a live build's reload: the wait ends, and the statement it is
    /// in starts again (toolchain 7.10).
    pub(crate) again: AtomicBool,
    /// The wait the task is blocked in, which a cancellation claims;
    /// guarded by `waiting_lock`.
    waiting: *const Wait,
    waiting_lock: AtomicBool,
    finished: bool,
    /// How far the end of the program was when it started (`ending::END`), and
    /// `ending::NEVER` if it does not run.
    pub(super) late: AtomicU8,
    /// The wait it waited with last, which its next takes again when
    /// nothing else holds it (`Wait::new`).
    kept_wait: Option<Arc<Wait>>,
    /// Under `tondo test`, what it goes by in the orders of a test, from
    /// who started it, and how many it started.
    name: u64,
    started: u64,
    /// The `std.sync` locks it holds to read, in a list made at its first,
    /// and the cell it took last to change and holds, the first of a chain
    /// through those cells (`sync::locks_of`).
    pub(crate) held: Vec<Held>,
    pub(crate) locked: AtomicUsize,
    /// When it blocked there, in milliseconds of `inspect::millis`.
    blocked_since: AtomicU64,
    /// For a task that runs a callback for a thread of C, the call.
    foreign: *const ForeignCall,
    /// Whether it runs on the stack of the thread of C that called, not on
    /// one of its own: it stays on that thread, and waits there.
    pub(super) native: bool,
    /// The shard of the registry it is in (`registry::register`).
    shard: u8,
    /// A `defer` started it, or a task that one started did: all it runs is
    /// part of a cleanup.
    cleaning: bool,
    /// The number of the test's virtual clock that is its own, or 0 for the
    /// host's (testing 7.9).
    pub(crate) clock: u32,
    /// Where it was started, for stack traces.
    origin: Option<&'static Origin>,
    /// The set of labels of `profile.withLabels` it carries, `0` for none,
    /// which its samples record and the tasks it starts inherit.
    labels: std::sync::atomic::AtomicU32,
    /// Those of them `profile.withLabels` gives, without its contexts'.
    own_labels: std::sync::atomic::AtomicU32,
    /// The allocations it made while `testing.allocations` counts them, on
    /// the heap and in regions.
    allocations: std::sync::atomic::AtomicU64,
    region_allocations: std::sync::atomic::AtomicU64,
    /// Its contexts (language 11.16), shared with the task that spawned it
    /// until a `with` changes them.
    pub(crate) context: super::contexts::Held,
    /// The deadlines of the `within` blocks it runs (language 11.17),
    /// innermost last.
    pub(crate) withins: Vec<Within>,
    /// The limits of tasks it runs within and the places it holds (11.17),
    /// a box of them or null: one word, which a program that made no
    /// limit never looks at, and which needs nothing to drop.
    pub(crate) limits: *mut Limits,
    /// The `within` entered in the innermost `defer` that entered one, whose
    /// waits go on until its deadline if the task is cancelled (11.15): its
    /// level among `withins`.
    pub(crate) grace: Option<usize>,
    /// The deadline of the block that spawned it, which it reads and does
    /// not keep (`contexts::deadline_nanos`).
    pub(crate) inherited: AtomicU64,
    /// The `recover` blocks it is running, innermost last (language 15.9),
    /// with the tasks of each once it starts one.
    pub(crate) recovers: Vec<super::panics::Recovering>,
    /// The `recover` it belongs to: started without `detached` inside one,
    /// or by a task that belongs to one.
    pub(crate) owner: Option<Arc<super::panics::Owner>>,
    /// Its deadline passed in a wait: it unwinds to the block of it. Beside
    /// the other flags, where it takes no word of its own.
    pub(crate) expired: bool,
    /// Detached since, or the program ends in it: it belongs to no `recover`
    /// but its own.
    pub(crate) free: AtomicBool,
    /// The next task it spawns starts detached (11.11).
    detaching: bool,
    /// A task of one of its `recover`s ended with a panic, which stops it
    /// as a cancellation would, without cancelling it.
    pub(crate) alarm: AtomicBool,
    /// The panic of a task of one of its `recover`s ended a wait, or what may
    /// wait, since the last check: it gave nothing (`ends_early`).
    pub(crate) ended_early: bool,
    /// It waits for a task that it lets go of (`join::finish_owned`).
    lets_go: bool,
    /// The panic it unwinds from: compiled code returns until a `recover`
    /// stops it.
    pub(crate) unwinding: Option<Box<super::panics::Record>>,
    /// Panics whose unwinding waits while the cleanups of a frame run,
    /// innermost last.
    pub(crate) paused: Vec<Option<Box<super::panics::Record>>>,
    /// The panic the last `recover` stopped, which the standard library
    /// reads into a `Panic`.
    pub(crate) caught: Option<Box<super::panics::Record>>,
    /// While exploring orders, its priority: the highest that can run runs.
    priority: u64,
    /// The request it works for, by its number in a timeline, as the task
    /// that started it; 0 for none.
    flight: u64,
    /// A panic that held it goes up to the frame that calls the function
    /// again.
    pub(crate) retrying: bool,
    /// It serves the standard library itself, as `App.client`'s server, or
    /// a task that does started it: a test that ends while it runs leaves
    /// no task of its own (`tondo_rt_task_service`).
    pub(crate) service: bool,
    /// Where its live frames were last, while panics wait for a fix: each
    /// frame with its site and the addresses of its bindings.
    probes: Vec<Probe>,
}

/// What a task shows, a bit each: its contexts for a log, where a `Display` of
/// theirs that logs too shows none, and what a tool has it run, which passes the
/// debugger's probes (`debugger::Showing`).
pub(crate) const ITS_CONTEXTS: u8 = 1;
pub(crate) const FOR_A_TOOL: u8 = 2;
/// A breakpoint's condition in a run that is recorded or replayed, which no other
/// task may run beside: its calls are not the program's, and theirs are.
pub(crate) const ALONE: u8 = 4;
/// Code of a tool, a condition or a `call`: what fails there is the tool's, and
/// leaves the task as it was (`panics::evaluated`).
pub(crate) const EVALUATES: u8 = 8;
/// A text of which a `Display` gave nothing, as one that panicked or whose wait a
/// cancel ended: until the text ends, no other of its `Display`s runs
/// (`builder::tondo_rt_sb_shown`).
pub(crate) const WITHOUT_A_PART: u8 = 16;

impl Task {
    pub(crate) fn is_showing(&self, what: u8) -> bool {
        self.showing & what != 0
    }

    /// Says whether it shows `what` from now on, and gives whether it did.
    pub(crate) fn shows(&mut self, what: u8, now: bool) -> bool {
        let was = self.is_showing(what);
        self.showing = if now { self.showing | what } else { self.showing & !what };
        was
    }
}

/// A frame at a probe: its pointer, its site, and where its bindings are.
#[derive(Clone, Copy)]
pub(crate) struct Probe {
    pub frame: usize,
    pub site: usize,
    pub addresses: usize,
    pub alive: usize,
}

/// A callback a thread of C makes, which a task runs while the thread
/// waits for it.
struct ForeignCall {
    inner: super::compiled::Run,
    frame: *mut u8,
    /// `CALL_RUNS`, `CALL_DONE`, or `CALL_WAITED` once the thread of C
    /// waits for it: only then does its end take the lock and wake it.
    state: AtomicU8,
    lock: Mutex<()>,
    finished: Condvar,
    /// The thread of C's, which cannot call back while it waits: in a drawn
    /// order or a recording, and not in a library, which judges no deadlock.
    waits: Option<&'static Kept>,
}

const CALL_RUNS: u8 = 0;
const CALL_DONE: u8 = 1;
const CALL_WAITED: u8 = 2;

impl ForeignCall {
    /// The callback ended: the thread of C goes on. One that does not wait
    /// yet sees it done when it looks, and may free the call at once, so
    /// nothing here touches it after that.
    fn end(&self) {
        if self.state.compare_exchange(CALL_RUNS, CALL_DONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return;
        }
        let _locked = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // From here on it may call again, before it runs to do so: when it
        // said so itself as it ran, a look before that called a deadlock.
        if let Some(kept) = self.waits {
            kept.may_call();
        }
        self.state.store(CALL_DONE, Ordering::Release);
        self.finished.notify_one();
    }

    fn done(&self) -> bool {
        self.state.load(Ordering::Acquire) == CALL_DONE
    }
}

/// Notifies `wait` with operation `index` at `at`, unless another operation
/// claimed it first.
struct Timer {
    at: Instant,
    sequence: u64,
    wait: Arc<Wait>,
    index: usize,
}

impl PartialEq for Timer {
    fn eq(&self, other: &Timer) -> bool {
        (self.at, self.sequence) == (other.at, other.sequence)
    }
}

impl Eq for Timer {}

impl PartialOrd for Timer {
    fn partial_cmp(&self, other: &Timer) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The earliest timer is the greatest, for `BinaryHeap`.
impl Ord for Timer {
    fn cmp(&self, other: &Timer) -> std::cmp::Ordering {
        (other.at, other.sequence).cmp(&(self.at, self.sequence))
    }
}

struct Queue {
    runnable: VecDeque<*mut Task>,
    fairness: Fairness,
    /// Those of waits that ended another way stay until they are most
    /// (`timers::timers_ended`).
    timers: BinaryHeap<Timer>,
    sequence: u64,
    /// Workers started, and how many wait for a task.
    workers: usize,
    idle: usize,
    /// A worker waits for the network's events instead (`poll`).
    polling: bool,
    /// That worker is one the runtime added, which may pay a retirement
    /// owed (`claim`).
    poller_added: bool,
    /// How many of those wait in each domain of cores (`domains`).
    idle_in: [usize; domains::MOST],
    /// Of those, the workers the runtime added, which sleep apart
    /// (`READY_ADDED`).
    added_in: [usize; domains::MOST],
    /// A worker of the domain was woken for the tasks scheduled and has not
    /// looked at the queue yet: the first of the domain that looks takes
    /// over its `SEEKING`.
    waking: [bool; domains::MOST],
    /// Of the workers asleep in each domain, given and added, how many a
    /// wake was sent to that are not back, and whether one was sent to the
    /// worker in the network's wait: only the checker reads them, to tell a
    /// worker called and late from one nobody called.
    called_in: [[usize; 2]; domains::MOST],
    poller_called: bool,
    /// Waits for the network's events, which the watcher counts.
    polls: u64,
    /// Events of the network came while every worker was held, and no worker
    /// has looked at them since (`watch`).
    unheard: bool,
    /// Tasks taken from the queue, to look at the network now and then.
    picks: u32,
    /// Workers started for others that were long in C, which retire once
    /// those return.
    surplus: usize,
    /// Of the workers asleep or in the network's wait, those the runtime
    /// added, which are the ones that retire: the checker's ninth rule
    /// reads it beside `surplus`.
    resting_added: usize,
    /// The end each worker at rest, asleep or in the network's wait, waits
    /// until, if it has one, in no order: a timer is kept while one of them
    /// is no later than its end (`timer_unkept`). An end stays here from the
    /// start of its worker's wait until that worker holds the lock again
    /// after it, and answers then for what it kept (`back_from_wait`).
    ends: Vec<Instant>,
    /// The end the monitor parks until if it parks after its last look,
    /// which read the timers under this lock: none if it parks with no end,
    /// or has not looked. A worker back from the network's wait reads it to
    /// tell the monitor of a timer before it (`timer_unwatched`).
    monitor_until: Option<Instant>,
    /// The tasks that wait inside a function C called, each on its thread.
    pinned: Vec<Pinned>,
    /// Those that wait for the turn, where one thread at a time has it.
    asks: turn::Asks,
}

/// A task that waits on its thread, with C's frames on its stack.
#[derive(Clone, Copy)]
struct Pinned {
    task: *mut Task,
    /// The frame it waits in.
    frame: usize,
    /// Its thread is a worker, or counts as one (`at_rest`).
    works: bool,
    /// Its thread's number, where one thread at a time has the turn (`turn`).
    thread: u64,
}

unsafe impl Send for Queue {}

impl Queue {
    /// A queue with no task, no timer and the one worker of `main`.
    const fn new() -> Queue {
        Queue {
            runnable: VecDeque::new(),
            fairness: Fairness::new(),
            timers: BinaryHeap::new(),
            sequence: 0,
            workers: 1,
            idle: 0,
            idle_in: [0; domains::MOST],
            added_in: [0; domains::MOST],
            polling: false,
            poller_added: false,
            waking: [false; domains::MOST],
            called_in: [[0; 2]; domains::MOST],
            poller_called: false,
            polls: 0,
            unheard: false,
            picks: 0,
            surplus: 0,
            resting_added: 0,
            ends: Vec::new(),
            monitor_until: None,
            pinned: Vec::new(),
            asks: turn::Asks::new(),
        }
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
/// Where the idle workers of each domain sleep: those the program was
/// given here, those the runtime added in `READY_ADDED`, so that a
/// retirement owed wakes only workers that may pay it
/// (`wake_for_retirement`).
static READY: [Condvar; domains::MOST] = [const { Condvar::new() }; domains::MOST];
static READY_ADDED: [Condvar; domains::MOST] = [const { Condvar::new() }; domains::MOST];
static STARTED: AtomicBool = AtomicBool::new(false);
static MAIN_STATUS: AtomicUsize = AtomicUsize::new(0);
static MAIN_DONE: AtomicBool = AtomicBool::new(false);
/// Host operations in progress for parked tasks: while any runs, idle
/// workers are not a deadlock.
pub(crate) static HOST_WORK: AtomicUsize = AtomicUsize::new(0);

/// What a thread that runs tasks keeps for itself (docs/refactor.md, phase
/// 1). A task may resume on another thread, so this is reached through
/// `worker`, which never inlines, and asked for again after anything
/// a task may switch at: no caller keeps its address, or that of a field.
/// Nothing in it drops, so that reading it costs a load, as the old
/// `CURRENT` did.
struct Worker {
    /// The task it runs.
    current: Cell<*mut Task>,
    /// Where its own stack pointer is saved while a task runs.
    home: Cell<*mut u8>,
    /// The tasks it started, which wait next to it; and how many turns it
    /// gave them since it last looked at the shared queue.
    own_next: Cell<Option<&'static Next>>,
    next_turns: Cell<u32>,
    /// It looks at the queue next and finds nothing before the first task
    /// it schedules, which wakes no other worker.
    looks_next: Cell<bool>,
    /// Task stacks kept for reuse, made when first needed (`own_stacks`).
    stacks: Cell<*mut Vec<Stack>>,
    /// Its state for stopping the world, once it ran Tondo code.
    runner: Cell<Option<&'static Runner>>,
    /// Its calls of C, once it made one.
    in_c: Cell<*const InC>,
    /// The task it ran gave it away at a checkpoint (11.15), to run again
    /// behind the tasks that wait.
    yielded: Cell<bool>,
    /// It is a worker the runtime added, beside a held one or in the place
    /// of one long in C or held by a tool: only such a worker retires for a
    /// retirement owed, whichever owes it, so that those left are the
    /// workers given. Each adds one as it comes to owe a retirement. Its
    /// own, not its slot's, as a worker past the last slot has none.
    added: Cell<bool>,
    /// The futures of the host it polls at a turn, whose room it keeps;
    /// made when first needed, as `stacks` is, so that a worker needs no
    /// destructor, which a signal handler that reads it first would have to
    /// register, as it may not.
    turns: Cell<*mut Vec<Arc<dyn Turned>>>,
    /// The sockets its waits for the network's events find ready, whose
    /// room it keeps, made when first needed, as `turns` is.
    events: Cell<*mut crate::poll::Events>,
    /// The waits of tasks that ended here, for the next to wait with
    /// (`Wait::new`), made when first needed, as `turns` is.
    waits: Cell<*mut Vec<Arc<Wait>>>,
    /// The room of the lists of held locks of tasks that ended here, for
    /// the next tasks here that take a lock, made as `waits` is.
    helds: Cell<*mut Vec<Vec<Held>>>,
}

/// A `std.sync` lock a task holds: the cell, whether exclusively, and
/// where it took it.
pub(crate) type Held = (usize, bool, *const Str);

/// How many lists of held locks a worker keeps.
const SPARE_HELDS: usize = 16;

/// As a thread that ran Tondo code ends, a worker that retires or a thread
/// of C: what it kept for that, which nothing else gives back, as `kept`
/// says, without its thread-locals.
pub(super) fn worker_ended(kept: &Kept) {
    fn free<T: ?Sized>(given: &Cell<*mut T>) {
        let given = given.get();
        if !given.is_null() {
            drop(unsafe { Box::from_raw(given) });
        }
    }
    // A destructor of C's that runs after this may call the program from this
    // thread, which is given all of it anew: what is freed or serves another
    // thread from now on is no longer its own.
    worker(|w| {
        w.runner.set(None);
        w.in_c.set(std::ptr::null());
        w.waits.set(std::ptr::null_mut());
        w.helds.set(std::ptr::null_mut());
        w.turns.set(std::ptr::null_mut());
        w.events.set(std::ptr::null_mut());
    });
    runner_ended(kept);
    in_c_ended(kept);
    crate::regions::thread_ended(kept.chunks.replace(std::ptr::null_mut()));
    free(&kept.waits);
    free(&kept.helds);
    free(&kept.turns);
    free(&kept.events);
}

fn spare_helds() -> &'static mut Vec<Vec<Held>> {
    let helds = worker(|w| {
        if w.helds.get().is_null() {
            w.helds.set(Box::into_raw(Box::default()));
            kept().helds.set(w.helds.get());
        }
        w.helds.get()
    });
    unsafe { &mut *helds }
}

/// Room for the locks a task takes, from one that ended on this thread:
/// each new task's first lock made a list.
pub(crate) fn held_room() -> Vec<Held> {
    spare_helds().pop().unwrap_or_default()
}

/// What a task that ended leaves: the room of its list of held locks.
fn left_held(task: &mut Task) {
    let mut held = std::mem::take(&mut task.held);
    if held.capacity() == 0 {
        return;
    }
    let spare = spare_helds();
    if spare.len() < SPARE_HELDS {
        held.clear();
        spare.push(held);
    }
}

thread_local! {
    static WORKER: Worker = const {
        Worker {
            current: Cell::new(std::ptr::null_mut()),
            home: Cell::new(std::ptr::null_mut()),
            own_next: Cell::new(None),
            next_turns: Cell::new(0),
            looks_next: Cell::new(false),
            stacks: Cell::new(std::ptr::null_mut()),
            runner: Cell::new(None),
            in_c: Cell::new(std::ptr::null()),
            yielded: Cell::new(false),
            added: Cell::new(false),
            turns: Cell::new(std::ptr::null_mut()),
            events: Cell::new(std::ptr::null_mut()),
            waits: Cell::new(std::ptr::null_mut()),
            helds: Cell::new(std::ptr::null_mut()),
        }
    };
}

/// This thread's `Worker`, lent to `f`, which reads or writes it. Never
/// inlined, so that the compiler cannot keep the thread-local's address
/// across a switch of a task between threads; and nothing hands that address
/// out, or a function that only computed it would read no memory, which the
/// compiler takes for one whose result never changes, merging its calls
/// across a switch.
#[inline(never)]
fn worker<R>(f: impl FnOnce(&Worker) -> R) -> R {
    WORKER.with(f)
}

pub(crate) fn current() -> *mut Task {
    worker(|w| w.current.get())
}

/// One more allocation of the running task, while `testing.allocations`
/// counts them.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn count_allocation() {
    if let Some(task) = unsafe { current().as_ref() } {
        task.allocations.fetch_add(1, Ordering::Relaxed);
    }
}

/// One more value the running task made in a region, while
/// `testing.allocations` counts them.
pub(crate) fn count_region_allocation() {
    if let Some(task) = unsafe { current().as_ref() } {
        task.region_allocations.fetch_add(1, Ordering::Relaxed);
    }
}

/// The allocations the running task made while they were counted: on the
/// heap, and in regions.
pub(crate) fn allocations_made() -> (u64, u64) {
    unsafe { current().as_ref() }.map_or((0, 0), |task| {
        (task.allocations.load(Ordering::Relaxed), task.region_allocations.load(Ordering::Relaxed))
    })
}

/// The labels of the running task.
pub(crate) fn labels() -> u32 {
    unsafe { current().as_ref() }.map_or(0, |task| task.labels.load(Ordering::Relaxed))
}

/// Gives the running task the labels `set`; the ones it had.
pub(crate) fn set_labels(set: u32) -> u32 {
    unsafe { current().as_ref() }.map_or(0, |task| task.labels.swap(set, Ordering::Relaxed))
}

/// The labels `profile.withLabels` gives the running task, without those of
/// its contexts.
pub(crate) fn own_labels() -> u32 {
    unsafe { current().as_ref() }.map_or(0, |task| task.own_labels.load(Ordering::Relaxed))
}

pub(crate) fn set_own_labels(set: u32) {
    if let Some(task) = unsafe { current().as_ref() } {
        task.own_labels.store(set, Ordering::Relaxed);
    }
}

/// The bounds of the running task's stack, above its guard: the thread's
/// own for a call of C's that runs there.
pub(crate) fn stack_bounds() -> Option<(usize, usize)> {
    stack_bounds_of(current(), thread_stack)
}

/// Those of `task`, or of its thread, which `own` gives.
fn stack_bounds_of(task: *mut Task, own: impl FnOnce() -> Option<(usize, usize)>) -> Option<(usize, usize)> {
    let task = unsafe { task.as_ref()? };
    if task.native {
        return own();
    }
    let stack = task.stack.as_ref()?;
    Some((stack.base as usize + GUARD, stack.top() as usize))
}

/// The bounds of the stack that allocates: the running task's, and outside
/// a task, as where the host's futures are polled, the thread's own, if
/// `find_thread_stack` found them. Read without allocating, as the
/// allocator's sampler reads them.
pub(crate) fn allocating_stack_bounds() -> Option<(usize, usize)> {
    match current().is_null() {
        true => thread_stack(),
        false => stack_bounds(),
    }
}

/// Looks up the bounds of this thread's own stack, once, while what the
/// program allocates is sampled: before the futures of the host are polled
/// here, as the sampler cannot look them up in the allocator, where the
/// system's answer may allocate (glibc's `pthread_getattr_np`). Only then,
/// as glibc reads the main thread's from `/proc/self/maps`, in some 35 µs.
pub(crate) fn find_thread_stack() {
    if crate::diagnostics::enabled() {
        kept().find_stack();
    }
}

/// Whether the running task stays on its thread: C's frames are on its
/// stack, or it runs on the thread's own.
pub(super) fn stays(task: *mut Task) -> bool {
    let in_c = in_c_here();
    (!in_c.is_null() && unsafe { (*in_c).depth.load(Ordering::SeqCst) } > 0)
        || unsafe { task.as_ref() }.is_some_and(|task| task.native)
}

/// Where the running task was started.
pub(crate) fn origin() -> Option<&'static Origin> {
    unsafe { origin_of(current()) }
}

/// Where a task was started.
pub(crate) unsafe fn origin_of(task: *mut Task) -> Option<&'static Origin> {
    unsafe { task.as_ref()?.origin }
}

/// The request the task `id` works for, in words.
pub(crate) fn request_of(id: u64) -> Option<String> {
    super::diagnostics::flight_text(with_id(id, |task| task.flight)?)
}

/// A frame of the running task is at a probe: those below it returned.
pub(crate) fn note_probe(probe: Probe) {
    if let Some(task) = unsafe { current().as_mut() } {
        while task.probes.last().is_some_and(|last| last.frame < probe.frame) {
            task.probes.pop();
        }
        match task.probes.last_mut().filter(|last| last.frame == probe.frame) {
            Some(last) => *last = probe,
            None => task.probes.push(probe),
        }
    }
}

/// Where a frame of the running task was last.
pub(crate) fn probe_of(frame: usize) -> Option<Probe> {
    let task = unsafe { current().as_ref()? };
    task.probes.iter().rev().find(|probe| probe.frame == frame).copied()
}

/// The running task works for a request, from now on.
pub(crate) fn join_flight(flight: u64) {
    if let Some(task) = unsafe { current().as_mut() } {
        task.flight = flight;
    }
}

/// Adds what the running task did to the timeline of its request, if it has
/// one.
pub(crate) fn flight_step(did: impl FnOnce() -> super::diagnostics::Did) {
    if let Some(task) = unsafe { current().as_ref() }.filter(|task| task.flight != 0) {
        let here = super::trace::own(super::trace::frame_pointer(), stack_bounds().unwrap_or((0, 0)));
        super::diagnostics::step(task.flight, task.id, did(), super::diagnostics::At::here(here));
    }
}

/// The running task's number in a trace, or 0 outside any task.
pub(crate) fn current_id() -> u64 {
    unsafe { current().as_ref().map_or(0, |task| task.id) }
}

pub(crate) unsafe fn is_main(task: *mut Task) -> bool {
    unsafe { (*task).main }
}

fn home() -> *mut *mut u8 {
    // An address alone reads no memory: opaque, as `worker` says.
    worker(|w| std::hint::black_box(w.home.as_ptr()))
}

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A task that ends lets go of its contexts: those it started with, and one of
/// a `with` that a panic left. What they hold is the program's, as its captures
/// are, and once its thread is out of Tondo code no stop of the tasks waits for
/// what it frees.
fn leave_contexts(task: &mut Task) {
    // Out of the task first: what they hold may wait as it is let go of, and a
    // tool reads the contexts of a task that waits.
    drop(std::mem::replace(&mut task.context, super::contexts::Held::NONE));
}

/// Where every task starts: runs its body, completes its `Join` and
/// switches back to its worker for good.
pub(crate) extern "C" fn trampoline() -> ! {
    unsafe {
        let task = current();
        let (body, code, kind, join) = ((*task).body, (*task).code, (*task).kind, (*task).join);
        if !(*task).foreign.is_null() {
            let call = &*(*task).foreign;
            call.inner.call(call.frame);
            leave_contexts(&mut *task);
            call.end();
        } else if (*task).main {
            MAIN_STATUS.store(super::compiled::main(code as usize) as usize, Ordering::SeqCst);
            super::panics::unheld(&mut *task);
            leave_contexts(&mut *task);
            end_detached();
        } else {
            let starts = (*task).late.load(Ordering::SeqCst) & ending::NEVER == 0;
            if starts {
                let captures = body.add(super::FN_HEADER);
                super::compiled::body(kind, code as usize, captures, (*join).result, (*join).size);
            } else {
                join::left_out(&mut *join);
            }
            super::tondo_rt_fn_release(body as *mut super::FnObject);
            super::panics::unheld(&mut *task);
            leave_contexts(&mut *task);
            // Before whoever waits for it hears: the request may end then.
            if (*task).flight != 0 {
                super::diagnostics::step(
                    (*task).flight,
                    (*task).id,
                    super::diagnostics::Did::Ended,
                    super::diagnostics::At::NOWHERE,
                );
            }
            // A panic it ended with goes to its `recover`, or to whoever
            // waits for it.
            if let Some(panic) = (*task).unwinding.take() {
                attend(false);
                let (panic, delivered) = super::panics::deliver(&*task, panic);
                (*join).keep_panic(panic, delivered);
            }
            if (*join).failed >= 0 && starts {
                join::note_failure(join, &*task);
            }
            // Its places, before whoever waits for it hears that it ended.
            give_places(&mut *task);
            if complete(join) {
                DETACHED.lock().unwrap_or_else(|e| e.into_inner()).ended(join);
                tondo_rt_join_release(join);
            }
        }
        (*task).finished = true;
        switch(&mut (*task).sp, *home());
    }
    runtime_fault("a finished task resumed")
}

/// The numbers of tasks, the next to give.
pub(super) static TASK_IDS: AtomicU64 = AtomicU64::new(1);

/// A new task that `parent` starts, or none, in `place` or in a block of
/// its own when that is null; one `native` runs on its thread's stack
/// (`Task::native`), its number and its shard its thread's, so that calls of
/// C on several threads share nothing. Inlined, what a task without a parent
/// inherits folds away.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn new_task(
    parent: *mut Task,
    stack: Option<Stack>,
    body: *mut u8,
    code: *const u8,
    kind: ResultKind,
    join: *mut JoinObject,
    place: *mut Task,
    native: Option<(u64, u8)>,
) -> *mut Task {
    super::diagnostics::TASKS_SPAWNED.add(1);
    let sp = stack.as_ref().map_or(std::ptr::null_mut(), |stack| unsafe { initial_stack(stack.top()) });
    // `spawn detached` said so just before (11.11).
    let detached = unsafe { parent.as_mut() }.is_some_and(|parent| std::mem::take(&mut parent.detaching));
    let id = native.map_or_else(|| TASK_IDS.fetch_add(1, Ordering::Relaxed), |(id, _)| id);
    let name = match unsafe { parent.as_mut() }.filter(|_| tools::listens(tools::RACES) && noting()) {
        Some(parent) => {
            parent.started += 1;
            let name = parent.name.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(parent.started);
            noted(format!("n {name}\n"));
            name
        }
        None => id,
    };
    // A debugger that stops tasks as they start stops this one, but the
    // main task.
    if !join.is_null() {
        tools::began(id);
    }
    // What a task inherits from the one that starts it; one that a thread of
    // C starts inherits nothing.
    let (labels, own_labels, context, inherited, owner) = match parent.is_null() {
        true => (0, 0, super::contexts::Held::NONE, u64::MAX, None),
        false => (
            labels(),
            own_labels(),
            super::contexts::inherited(),
            if detached { u64::MAX } else { super::contexts::deadline_nanos() },
            if detached { None } else { super::panics::owner_of_new() },
        ),
    };
    let task = Task {
        mark: TASK_MARK,
        sp,
        id,
        slot: 0,
        stack,
        body,
        code,
        kind,
        join,
        cleanups: Vec::new(),
        state: AtomicU8::new(RUNNING),
        cancelled: AtomicBool::new(false),
        deferring: 0,
        cleaning: cancel::in_cleanup(unsafe { parent.as_ref() }),
        cut: 0,
        ends: AtomicBool::new(false),
        says: AtomicBool::new(false),
        showing: 0,
        again: AtomicBool::new(false),
        waiting: std::ptr::null(),
        waiting_lock: AtomicBool::new(false),
        kept_wait: None,
        name,
        started: 0,
        held: Vec::new(),
        locked: AtomicUsize::new(0),
        blocked: AtomicUsize::new(0),
        blocked_kind: AtomicU8::new(0),
        blocked_since: AtomicU64::new(0),
        flight: 0,
        retrying: false,
        service: unsafe { parent.as_ref() }.is_some_and(|parent| parent.service),
        probes: Vec::new(),
        finished: false,
        late: AtomicU8::new(0),
        main: join.is_null(),
        foreign: std::ptr::null(),
        native: native.is_some(),
        shard: 0,
        // A task started on a virtual clock keeps it, and its labels.
        clock: unsafe { parent.as_ref() }.map_or(0, |parent| parent.clock),
        origin: None,
        labels: std::sync::atomic::AtomicU32::new(labels),
        own_labels: std::sync::atomic::AtomicU32::new(own_labels),
        allocations: std::sync::atomic::AtomicU64::new(0),
        region_allocations: std::sync::atomic::AtomicU64::new(0),
        context,
        withins: Vec::new(),
        limits: std::ptr::null_mut(),
        grace: None,
        expired: false,
        inherited: AtomicU64::new(inherited),
        recovers: Vec::new(),
        callbacks: 0,
        ended_early: false,
        lets_go: false,
        // A task started inside a `recover` belongs to it, until detached.
        owner,
        free: AtomicBool::new(detached),
        detaching: false,
        alarm: AtomicBool::new(false),
        unwinding: None,
        paused: Vec::new(),
        caught: None,
        priority: exploring().map_or(0, first_priority),
    };
    let task = match place.is_null() {
        true => Box::into_raw(Box::new(task)),
        false => unsafe {
            place.write(task);
            place
        },
    };
    unsafe { (*task).shard = native.map_or(((task as usize >> 6) % SHARDS) as u8, |(_, shard)| shard) };
    register(task, detached);
    super::clock::woke(task);
    task
}

/// Runs `tondo_main` as the first task on the calling thread, which becomes
/// a worker; returns the program's exit status.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub fn run_main(code: unsafe extern "C" fn() -> i32) -> i32 {
    // Before any compiled code reads `ATTENTION`.
    exploring();
    // The checker starts with the workers, at the first task `main` starts;
    // its stops, before `main`, which they may open too.
    if checker::asked() {
        stalls::start();
    }
    if exploring().is_some() {
        turn::begins();
    }
    let task = new_task(
        std::ptr::null_mut(),
        Some(Stack::new(MAIN_STACK)),
        std::ptr::null_mut(),
        code as *const u8,
        ResultKind::Integer,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        None,
    );
    // A signal that came before cancelled every task there was. Either it
    // finds this one, or its mark is read here: it marks the end first, and
    // both take the lock of the tasks after.
    if ENDING.load(Ordering::SeqCst) != usize::MAX {
        unsafe {
            // It is one of those that the end cancels, not one started since.
            (*task).late.store(0, Ordering::SeqCst);
            cancel_task(task);
        }
    }
    schedule(task);
    let status = work(true);
    tell_untaken();
    // After a panic, the other tasks' cleanups, which no other worker runs
    // when this is the only one: on one core, or with the turn, where one
    // thread at a time runs the program.
    if ENDING.load(Ordering::SeqCst) != usize::MAX && (exploring().is_some() || queue().workers == 1) {
        turn::works_again(work_until_none);
    }
    // A thread of C that waits for the program finishes its call, as the
    // end of the program waits for it.
    super::replay::over();
    status
}

// ---------------------------------------------------------------------------
// Cleanups
// ---------------------------------------------------------------------------

fn with_cleanups<R>(f: impl FnOnce(&mut Vec<(Cleanup, usize)>) -> R) -> R {
    let task = current();
    if task.is_null() { with_loose_cleanups(f) } else { f(unsafe { &mut (*task).cleanups }) }
}

/// The cleanups registered outside any task, as in unit tests. Never
/// inlined: a cleanup that `run_cleanups` ran may have waited, and its task
/// gone on on another thread, where an address taken before is the old
/// thread's.
#[inline(never)]
fn with_loose_cleanups<R>(f: impl FnOnce(&mut Vec<(Cleanup, usize)>) -> R) -> R {
    thread_local! {
        static LOOSE_CLEANUPS: std::cell::RefCell<Vec<(Cleanup, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    LOOSE_CLEANUPS.with(|c| f(&mut c.borrow_mut()))
}

pub fn push_cleanup(code: Cleanup, closure: *mut u8) {
    with_cleanups(|c| c.push((code, closure as usize)));
}

pub fn pop_cleanup() {
    with_cleanups(|c| c.pop());
}

/// Runs the current task's cleanups in LIFO order, each removed first so
/// that a panic inside one never runs it twice. Each runs as a `defer`
/// does: in a task that is cancelled it does what needs no wait, and has
/// the time of a `within` it enters (11.15), and no `within` that it was
/// registered outside of holds it any more.
pub fn run_cleanups() {
    while let Some((code, closure)) = with_cleanups(|c| c.pop()) {
        withins_left();
        defer_starts();
        unsafe { code.call(closure as *mut u8) };
        defer_ends();
        super::panics::cleanup_ran();
    }
}

// ---------------------------------------------------------------------------
/// The task of an id, for one that does not run until it is read
/// (`Shot::still`): any other may end, and be freed, as this returns.
pub(crate) fn by_id(id: u64) -> Option<*mut Task> {
    with_id(id, |task| task as *const Task as *mut Task)
}

/// What `read` says of the task of an id, if it lives, which stays while it
/// reads it.
fn with_id<R>(id: u64, read: impl FnOnce(&Task) -> R) -> Option<R> {
    let all = tasks();
    all.iter().map(|&task| unsafe { &*(task as *const Task) }).find(|task| task.id == id).map(read)
}
