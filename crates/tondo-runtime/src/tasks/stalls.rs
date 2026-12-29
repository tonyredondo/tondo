//! `TONDO_RT_STALLS`, a seed, with `TONDO_CHECK_SCHEDULER` (toolchain 7.17):
//! one thread at a time stops where the seed says, as a busy machine
//! deschedules one thread while the others run, where the cases' runner
//! stops every thread at once (`TONDO_CASES_STALLS`). Thirty-four places, none on
//! the path a task's wake takes: the monitor before it looks, the monitor
//! between reading a held worker's count and marking it, a worker that
//! took a task from the queue every worker takes from, or from another
//! worker, before it runs it, a worker another stood in for, back from its
//! call of C before it gives that one back, a job of the host that ended,
//! before it gives its result to the task that waits for it, a task that
//! ended a process's stages, before it looks whether they were reaped, a
//! worker that claimed the network's wait at a pick, before it polls, a
//! task that starts another under limits, once it took their places, one
//! woken for such a place, before it tries again, a task that stops at a
//! breakpoint, once its tool heard of it, before it waits to be told, a
//! thread of the runtime that did its work, before it leaves their list, one
//! whose statement SQLite ran, before it asks whether that ended the
//! transaction, the main thread, once every task of a program that ends
//! early ran its cleanups, before it says so, the worker of a recorded run,
//! once it took the signals that came, before it takes the queue, a task
//! that asks a query of SQLite to stop, before it interrupts it, a worker
//! that puts a task of its own in the queue every worker takes from, one turn
//! in 61, before it does, a task that lets go of a lock others wait for,
//! before it wakes them, the main task, before it registers a context, a
//! thread that waited for the end of a stop, before it goes into Tondo code,
//! the job that copies a body of HTTP over a file, before its first byte, a
//! collection that let go of the last join of a task, before it gives it to
//! that task, a reload that found the values it converts in place, before
//! it converts the first, the thread that serves the tools, with a dump made
//! or a patch in, before it answers, a task that writes out what its file
//! gathered, before the write, the thread that ends the program, before it
//! deletes the socket of the tools, a task that starts a process, before the
//! list of them has it, the main thread, once the program's socket is open,
//! before anything of the program runs, a task whose read or write found
//! that it has to wait, before it asks what it waits for, the first that
//! needs the runtime of the host's futures, before it builds it, a patch,
//! before each function that it leads the program to, whoever sets a timer,
//! before it takes the lock that the timers are under, the monitor, once
//! it said what it waits until, before it does, the task that reads the
//! terminal's keys, once it saw some, before it reads them, and a task that
//! has something to stop for under a debugger, before it looks whether
//! another stopped.
//! Each thread stops three times at most.
//!
//! With `TONDO_RT_STALLS_NOTE`, a directory, the monitor leaves there an
//! empty file, `marking`, as it stops before a mark, and another,
//! `refused`, when under the lock it marks nothing: a test then ends a
//! hold inside that stop, and knows the race opened, with no guess of
//! when the stop comes.
//!
//! With `TONDO_RT_STALLS_HOLD`, a point's name and a pass, as `place 3`,
//! and that directory, the thread that makes that pass over the point, the
//! passes of every thread counted, leaves there an empty file named for the
//! point and stands still until a test takes the file away, its task aside
//! as one a tool holds, so that the others run: a window held open for as
//! long as the test needs to act in it, with no time guessed, and no stop
//! drawn but those of a seed given too. A recorded run, which has no checker,
//! has its hold all the same.
//!
//! With or without a seed, a library's end leaves `draining-first` or
//! `draining-last` as its first or last drain first waits for the pool's
//! jobs, and `drained-first` or `drained-last` as that drain returns, with
//! none left (`io::drain`). So does the end of a program that waits for a dump
//! or for an answer to a tool: `end-waits` (`diagnostics::Writing`). So does a task
//! that stops at a statement for a reload: `parked` (`live::park`).

use super::*;
use std::cell::Cell;
use std::path::PathBuf;

/// Where a thread may stop.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Point {
    /// The monitor, before a look.
    Look,
    /// The monitor, between reading a held worker's count and marking it:
    /// the task may end meanwhile, and the mark land on a worker gone idle.
    Mark,
    /// A worker that took a task from the shared queue or another's, before
    /// it runs it.
    Take,
    /// A worker back from a call of C in which another stood in for it,
    /// before it gives that one back: as many as return together stop there.
    Leave,
    /// A job of the host that ended, before it claims the wait of the task
    /// that waits for it: a deadline or a cancel may end the wait meanwhile,
    /// and the job then drops its result (`io::host_cancellable`).
    Give,
    /// A task that ended the stages of a process at a cancel, a deadline or
    /// an alarm, before it looks whether the job that waits for them reaped
    /// them: they may end meanwhile, and it then goes on without a wait
    /// (`process::Reaped`).
    Kill,
    /// A worker that claimed the network's wait at a pick, with tasks
    /// queued, the lock let go, before it polls: a retirement may become
    /// owed meanwhile, whose wake that poll takes (`work_loop`).
    Pick,
    /// A task that starts another under limits, once it took a place of
    /// each: a cancel or a deadline may come meanwhile, which it must see
    /// before the new task starts (`limits::taken`).
    Place,
    /// A task woken by the place it waited for, before it tries again: a
    /// cancel or a deadline may come meanwhile, which it must see before it
    /// takes a place, passing the wake on to the next task that waits
    /// (`limits::taken`).
    Woken,
    /// A task that stops at a breakpoint of a build without probes, once the
    /// tool heard of it, before it waits to be told: the tool may answer
    /// meanwhile, and must find it standing (`logpoints::hit`).
    Told,
    /// A thread of the runtime that did its work, before it leaves the list
    /// of those a look for a deadlock knows: the look may list the system's
    /// threads as this one ends (`threads::may_call_back`).
    End,
    /// A task whose statement SQLite ran in a transaction, in the `defer`
    /// that notes how it went, before it asks whether the transaction ended:
    /// a panic may reach a `recover` of the task meanwhile, or a cancel come
    /// (`tondo_rt_sqlite_ended`).
    Ended,
    /// The worker of a recorded run, once it took the signals kept for its
    /// turn, before it takes the queue's lock, under which it may sleep: one
    /// kept meanwhile finds nobody asleep to wake (`signals::more_come`).
    Turn,
    /// The main thread, once it saw every task of a program that a panic or a
    /// signal ends gone, before it says so (`ending::CLEANED`): the thread
    /// that ends such a program looks meanwhile.
    Cleaned,
    /// A task that asks a run of SQLite to stop, between seeing that it is
    /// on and the interrupt, which stops whatever runs: the run may be about
    /// to end, and must not until then (`sqlite::Stop`).
    Ask,
    /// A worker with a task of its own in hand, one turn in 61, before it
    /// puts it in the shared queue, where it looks next with nobody told:
    /// the others may look and sleep meanwhile, and the program end.
    Own,
    /// A task that lets go of a lock another waits for, before it takes the
    /// lock of those that wait: one that comes meanwhile must not find the
    /// value changed and join those whom this change wakes
    /// (`sync::wake_after`), nor find free a lock that is handed to the first
    /// of them (`sync::TaskLock`).
    Unlock,
    /// The main task, before it registers a context of the program: a tool
    /// that looks at the program meanwhile must not keep a list that lacks it
    /// (`contexts::entries`).
    Contexts,
    /// A thread that waited for a stop to end, told that it did, before it
    /// goes into Tondo code: a dump whose stop was given up may look
    /// meanwhile, and finds a worker with a task that it has not run
    /// (`stop::enter_tondo`).
    Gate,
    /// The job that copies a body over a file that no other can take the
    /// place of, before its first byte: the program may end meanwhile, or
    /// become another's (`server::Copying`).
    Copy,
    /// A collection that let go of the last count of a task's join, before
    /// it looks whether the task still runs and gives it the join: the task
    /// may end meanwhile, or a `within` it was started in
    /// (`join::leave_to_task`).
    Handed,
    /// A reload that found the values with identity whose type changed shape,
    /// before it converts the first: a task that waited may go on meanwhile and
    /// let go of the last use of one (`live::apply`).
    Convert,
    /// The thread that serves the tools, once it made a dump or put a patch in,
    /// or that ran an expression for one, before it sends the answer: the
    /// program may end meanwhile (`diagnostics::Writing`).
    Answer,
    /// A task that writes out what its file gathered, with the file held, before
    /// the write: the program may end meanwhile (`io::write_open_files`).
    Write,
    /// The thread that ends the program, in a handler of `exit`, before it deletes
    /// the socket of the tools, for which it waits as long as the disk takes: a
    /// task whose time is over must not go on meanwhile (`stop::leave`).
    Socket,
    /// A task that starts a process, once it runs and before the list of them has
    /// it: the program may end meanwhile (`process::end_live`).
    Child,
    /// The main thread, once the tools' socket is open, before the program
    /// starts: who saw it may signal the program meanwhile (`listened`). Before
    /// a seed is read, it has only its hold.
    Listened,
    /// A task whose read or write would wait, before it first asks what it
    /// waits for: that may come meanwhile, and a cancel, which it must see
    /// before it takes what came (`io::ready`).
    Tried,
    /// The first that needs the runtime of the host's futures, before it builds
    /// it, which takes time: a cancel may come meanwhile, which a task must see
    /// before it takes a connection or a datagram (`io::bring`).
    Build,
    /// A patch, before each slot that it sets: the program's tasks run meanwhile, some
    /// of them the functions that it set already (`live::apply`).
    Slot,
    /// Whoever sets a timer, before it takes the queue's lock: the monitor may
    /// fall asleep meanwhile, and what it waits until is read after
    /// (`timers::add_timer`).
    Sets,
    /// The monitor with nothing to watch, once it said what it waits until and
    /// let the lock go, before it parks: a timer may be set meanwhile, which
    /// ends that park at once (`foreign::waits`).
    Parks,
    /// The task that reads the terminal's keys, once it saw that there are some,
    /// before it reads them, with the lock of the terminal's modes: a Ctrl-Z may
    /// discard them meanwhile (`terminal::take_bytes`).
    Typed,
    /// A task that has something to stop for under a debugger, a line of a breakpoint,
    /// a panic, an error or an event, before it takes the lock of the stops: another
    /// may stop meanwhile, whose stop is the one told (`debugger::stopping`).
    Stops,
    /// The monitor with a thread for a worker more, before it tells it what it is: that
    /// thread waits meanwhile, for nothing that a task may hold (`work::Spare`).
    Spare,
}

/// Every point, in order.
const POINTS: [Point; 35] = [
    Point::Look,
    Point::Mark,
    Point::Take,
    Point::Leave,
    Point::Give,
    Point::Kill,
    Point::Pick,
    Point::Place,
    Point::Woken,
    Point::Told,
    Point::End,
    Point::Ended,
    Point::Turn,
    Point::Cleaned,
    Point::Ask,
    Point::Own,
    Point::Unlock,
    Point::Contexts,
    Point::Gate,
    Point::Copy,
    Point::Handed,
    Point::Convert,
    Point::Answer,
    Point::Write,
    Point::Socket,
    Point::Child,
    Point::Listened,
    Point::Tried,
    Point::Build,
    Point::Slot,
    Point::Sets,
    Point::Parks,
    Point::Typed,
    Point::Stops,
    Point::Spare,
];

impl Point {
    /// The passes over which a thread makes its stops at this point, about
    /// three: the monitor looks once a millisecond, marks a worker seldom,
    /// a worker takes from the shared queue now and then, one comes back
    /// from a call another stood in for seldom, a job of the host ends now
    /// and then, a task ends a process's stages seldom, a worker looks at
    /// the network at a pick now and then, a task takes a place of a limit
    /// now and then, one is woken for a place now and then, one stops at a
    /// breakpoint seldom, a thread ends once, a statement ends in a
    /// transaction now and then, a recorded run, whose turns are many, draws
    /// no stop, a program ends once, a query of SQLite is asked to stop
    /// seldom, a worker puts a task of its own in the shared queue one turn in
    /// 61 at most, a lock others wait for is let go of often, the main task
    /// registers a few contexts once, a stop ends seldom, a body is copied over
    /// a file seldom, a collection finds a join seldom, a reload converts
    /// values seldom, a tool asks for a dump or brings a patch seldom, a file writes
    /// out what it gathered or a process starts now and then, a program opens its
    /// socket, builds the runtime of the host's futures and ends once, a
    /// read or a write waits now and then, a patch sets a few functions, a task
    /// sets a timer often, the monitor falls asleep with nothing to watch now
    /// and then, keys are typed now and then, and a worker is added now and then.
    fn passes(self) -> u64 {
        match self {
            Point::Look => 1000,
            Point::Mark => 4,
            Point::Take => 32,
            Point::Leave => 4,
            Point::Give => 8,
            Point::Kill => 8,
            Point::Pick => 8,
            Point::Place => 8,
            Point::Woken => 8,
            Point::Told => 4,
            Point::End => 4,
            Point::Ended => 8,
            Point::Turn => 8,
            Point::Cleaned => 4,
            Point::Ask => 4,
            Point::Own => 8,
            Point::Unlock => 32,
            Point::Contexts => 4,
            Point::Gate => 8,
            Point::Copy => 8,
            Point::Handed => 4,
            Point::Convert => 4,
            Point::Answer => 4,
            Point::Write => 8,
            Point::Socket => 4,
            Point::Child => 8,
            Point::Listened => 4,
            Point::Tried => 8,
            Point::Build => 4,
            Point::Slot => 8,
            Point::Sets => 32,
            Point::Parks => 8,
            Point::Typed => 8,
            Point::Stops => 8,
            Point::Spare => 8,
        }
    }

    /// Its name in `TONDO_RT_STALLS_HOLD`, and the file a hold leaves.
    fn name(self) -> &'static str {
        match self {
            Point::Look => "look",
            Point::Mark => "mark",
            Point::Take => "take",
            Point::Leave => "leave",
            Point::Give => "give",
            Point::Kill => "kill",
            Point::Pick => "pick",
            Point::Place => "place",
            Point::Woken => "woken",
            Point::Told => "told",
            Point::End => "end",
            Point::Ended => "ended",
            Point::Turn => "turn",
            Point::Cleaned => "cleaned",
            Point::Ask => "ask",
            Point::Own => "own",
            Point::Unlock => "unlock",
            Point::Contexts => "contexts",
            Point::Gate => "gate",
            Point::Copy => "copy",
            Point::Handed => "handed",
            Point::Convert => "convert",
            Point::Answer => "answer",
            Point::Write => "write",
            Point::Socket => "socket",
            Point::Child => "child",
            Point::Listened => "listened",
            Point::Tried => "tried",
            Point::Build => "build",
            Point::Slot => "slot",
            Point::Sets => "sets",
            Point::Parks => "parks",
            Point::Typed => "typed",
            Point::Stops => "stops",
            Point::Spare => "spare",
        }
    }
}

/// Whether a seed or a hold was given: until then a point costs a load.
static ON: AtomicBool = AtomicBool::new(false);
/// Whether a seed was given, and which.
static SEEDED: AtomicBool = AtomicBool::new(false);
static SEED: AtomicU64 = AtomicU64::new(0);
/// The point and the pass of `TONDO_RT_STALLS_HOLD`, and how many passes
/// every thread made over that point.
static HOLD: std::sync::OnceLock<(Point, u64)> = std::sync::OnceLock::new();
static HOLD_PASSES: AtomicU64 = AtomicU64::new(0);
/// How many times a hold has begun or ended, but at `Cleaned`: odd while one stands.
static HOLDS: AtomicU64 = AtomicU64::new(0);
/// How long a hold waits at most for its file to go: only the bound of a
/// test that hangs.
const HOLD_CAP: Duration = Duration::from_secs(60);
/// The directory of `TONDO_RT_STALLS_NOTE`, if one was given.
static NOTES: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
/// The thread a draw takes the monitor for, as it has no slot.
const MONITOR: u64 = u64::MAX;

/// How long a stop lasts, from 5 to 50 ms. A stopped monitor delays what it
/// does by that much, and the checker's rules that wait for it leave five
/// hundred looks (`checker`): a stop must stay far under that, or the
/// checker would judge the stop.
const SHORTEST_MS: u64 = 5;
const LONGEST_MS: u64 = 50;
/// The stops a thread makes at most.
const STOPS: u32 = 3;

/// Turns the stops on when the checker starts, or before the main task runs
/// where one will, with a seed given, and the hold (`start_hold`).
pub(super) fn start() {
    let config = crate::config::config();
    let given = config.stalls.as_deref().and_then(|seed| seed.to_str()?.trim().parse::<u64>().ok());
    if let Some(seed) = given {
        SEED.store(seed, Ordering::Relaxed);
        SEEDED.store(true, Ordering::Relaxed);
        ON.store(true, Ordering::Relaxed);
    }
    start_hold();
}

/// Turns the hold on, with a point, a pass and a directory given: with the
/// checker, or as a recorded run begins.
pub(crate) fn start_hold() {
    let config = crate::config::config();
    if let Some(held) = config.stalls_hold.as_deref().and_then(|hold| held(hold.to_str()?))
        && notes().is_some()
    {
        let _ = HOLD.set(held);
        ON.store(true, Ordering::Relaxed);
    }
}

/// The program's socket is open. The hold of this point is turned on here, as
/// the others are only later, with the checker or a recorded run: their passes
/// count from there.
pub(crate) fn listened() {
    let hold = crate::config::config().stalls_hold.as_deref();
    if hold.and_then(|hold| held(hold.to_str()?)).is_some_and(|(point, _)| point == Point::Listened) {
        start_hold();
    }
    here(Point::Listened);
}

/// The point and the pass that `TONDO_RT_STALLS_HOLD` names, as `place 3`.
fn held(hold: &str) -> Option<(Point, u64)> {
    let (name, pass) = hold.trim().split_once(' ')?;
    let point = POINTS.into_iter().find(|point| point.name() == name)?;
    Some((point, pass.trim().parse().ok().filter(|&pass| pass > 0)?))
}

/// Leaves an empty file named `what` in the directory of
/// `TONDO_RT_STALLS_NOTE`, if one was given with a seed.
#[inline]
pub(crate) fn note(what: &str) {
    if SEEDED.load(Ordering::Relaxed)
        && let Some(dir) = notes()
    {
        // By a thread of its own: a busy disk may hold the one that makes a
        // file for longer than the checker lets the monitor go without a look.
        let file = dir.join(what);
        let _ = try_spawn_thread(Some(64 * 1024), move || drop(std::fs::File::create(file)));
    }
}

/// The same with or without a seed, and the file is there as it returns:
/// for a library's end, which may come before another thread writes it.
pub(crate) fn note_now(what: &str) {
    if let Some(dir) = notes() {
        let _ = std::fs::File::create(dir.join(what));
    }
}

/// Whether notes are left (`TONDO_RT_STALLS_NOTE`), for a note whose name
/// costs a format to make only then.
pub(crate) fn noting() -> bool {
    notes().is_some()
}

fn notes() -> Option<&'static PathBuf> {
    NOTES.get_or_init(|| crate::config::config().stalls_note.as_ref().map(PathBuf::from)).as_ref()
}

/// Stops this thread here, if the seed says so, or holds it, if the hold
/// does.
#[inline]
pub(crate) fn here(point: Point) {
    if ON.load(Ordering::Relaxed) {
        stop(point);
    }
}

thread_local! {
    /// This thread's passes at each point, and the stops it has made.
    static PASSES: Cell<[u64; POINTS.len()]> = const { Cell::new([0; POINTS.len()]) };
    static STOPPED: Cell<u32> = const { Cell::new(0) };
}

#[inline(never)]
fn stop(point: Point) {
    if let Some(&(held, pass)) = HOLD.get()
        && held == point
        && HOLD_PASSES.fetch_add(1, Ordering::SeqCst) + 1 == pass
    {
        match point {
            // It stands there, as one that waits for memory to register one, or
            // no dump would read the contexts of its task.
            Point::Contexts => super::out_of_tondo(|| hold(point)),
            _ => hold(point),
        }
    }
    if !SEEDED.load(Ordering::Relaxed) {
        return;
    }
    let at = point as usize;
    let pass = PASSES.with(|passes| {
        let mut all = passes.get();
        all[at] += 1;
        passes.set(all);
        all[at]
    });
    if pass > point.passes() || STOPPED.with(Cell::get) >= STOPS {
        return;
    }
    // A worker by its slot, the monitor apart: the same in every run.
    let thread = own_next().map_or(MONITOR, |next| {
        (next as *const Next as usize - NEXTS.as_ptr() as usize) as u64 / std::mem::size_of::<Next>() as u64
    });
    let Some(lasting) = drawn(SEED.load(Ordering::Relaxed), point, thread, pass) else { return };
    STOPPED.with(|stopped| stopped.set(stopped.get() + 1));
    if matches!(point, Point::Mark) {
        note("marking");
    }
    std::thread::sleep(Duration::from_millis(lasting));
}

/// Stands here until the test takes away the file this leaves, its task
/// aside, as one a tool holds, while another worker runs the others.
/// Nothing tells it the file is gone, so it asks at a pace, with a cap that
/// only bounds a test that hangs. Under an order a seed gives the tasks
/// (`TONDO_RT_SCHEDULE`) a task does not step aside, and no other runs
/// meanwhile: no test holds a window under one.
/// It holds from before the file is there, as a busy disk may take long to make it.
/// The time of an end goes on where `Cleaned` is held, as its test is of that.
#[cold]
fn hold(point: Point) {
    let holds = |by| _ = HOLDS.fetch_add(by, Ordering::SeqCst);
    let stops_time = !matches!(point, Point::Cleaned) as u64;
    holds(stops_time);
    stands(point);
    holds(stops_time);
}

fn stands(point: Point) {
    let Some(dir) = notes() else { return };
    // None of it is the program's, for a recorded run.
    let _outside = crate::replay::Outside::enter();
    let file = dir.join(point.name());
    if std::fs::File::create(&file).is_err() {
        return;
    }
    let aside = !current().is_null();
    if aside {
        step_aside();
    }
    let since = Instant::now();
    while file.exists() && since.elapsed() < HOLD_CAP {
        std::thread::sleep(Duration::from_millis(1));
    }
    if aside {
        step_back();
    }
}

/// Whether no test held a point at any time of `meanwhile`, but `Cleaned`.
pub(crate) fn none_held(meanwhile: impl FnOnce()) -> bool {
    let before = HOLDS.load(Ordering::SeqCst);
    meanwhile();
    before.is_multiple_of(2) && HOLDS.load(Ordering::SeqCst) == before
}

/// The stop a seed gives a thread at its `pass` over a point, as its
/// length in milliseconds, or none: about three of a point's passes stop.
fn drawn(seed: u64, point: Point, thread: u64, pass: u64) -> Option<u64> {
    let drawn = mix(seed ^ (point as u64) << 56 ^ thread << 32 ^ pass);
    (drawn % point.passes() < 3).then(|| SHORTEST_MS + mix(drawn) % (LONGEST_MS - SHORTEST_MS + 1))
}

/// SplitMix64's mix of one number.
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::{LONGEST_MS, MONITOR, Point, SHORTEST_MS, drawn, held};

    /// A hold names a point and a pass from one, or nothing.
    #[test]
    fn a_hold_names_a_point_and_a_pass() {
        assert!(matches!(held("place 3"), Some((Point::Place, 3))));
        assert!(matches!(held("woken 1"), Some((Point::Woken, 1))));
        assert!(matches!(held(" mark 1 "), Some((Point::Mark, 1))));
        assert!(held("place 0").is_none());
        assert!(held("place").is_none());
        assert!(held("nowhere 2").is_none());
    }

    /// A seed gives each thread about three stops at each point, and each
    /// lasts from 5 to 50 ms.
    #[test]
    fn a_seed_gives_a_few_stops_of_a_bounded_length() {
        for point in super::POINTS {
            let mut total = 0;
            for seed in 0..100u64 {
                for lasting in (1..=point.passes()).filter_map(|pass| drawn(seed, point, 3, pass)) {
                    total += 1;
                    assert!((SHORTEST_MS..=LONGEST_MS).contains(&lasting), "a stop of {lasting} ms");
                }
            }
            // About three in a hundred seeds' worth of passes each.
            assert!((150..=450).contains(&total), "{total} stops over 100 seeds at a point");
        }
    }

    /// The seed of the scheduler's test of a mark on a worker gone free
    /// (`MARK_SEED` in crates/tondo/tests/scheduler.rs): the monitor's
    /// first pass at `Point::Mark` stops it for 50 ms, the longest, and
    /// none of its first five hundred looks stops it before.
    #[test]
    fn the_seed_of_the_test_of_a_mark_stops_the_monitor_at_its_first_mark() {
        assert_eq!(drawn(114, Point::Mark, MONITOR, 1), Some(LONGEST_MS));
        assert!((1..=500).all(|pass| drawn(114, Point::Look, MONITOR, pass).is_none()));
    }
}
