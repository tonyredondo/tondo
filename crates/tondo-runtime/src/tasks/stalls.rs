//! `TONDO_RT_STALLS`, a seed, with `TONDO_CHECK_SCHEDULER` (toolchain 7.17):
//! one thread at a time stops where the seed says, as a busy machine
//! deschedules one thread while the others run, where the cases' runner
//! stops every thread at once (`TONDO_CASES_STALLS`). Seven places, none on
//! the path a task's wake takes: the monitor before it looks, the monitor
//! between reading a held worker's count and marking it, a worker that
//! took a task from the queue every worker takes from, or from another
//! worker, before it runs it, a worker another stood in for, back from its
//! call of C before it gives that one back, a job of the host that ended,
//! before it gives its result to the task that waits for it, a task that
//! ended a process's stages, before it looks whether they were reaped, and
//! a worker that claimed the network's wait at a pick, before it polls.
//! Each thread stops three times at most.
//!
//! With `TONDO_RT_STALLS_NOTE`, a directory, the monitor leaves there an
//! empty file, `marking`, as it stops before a mark, and another,
//! `refused`, when under the lock it marks nothing: a test then ends a
//! hold inside that stop, and knows the race opened, with no guess of
//! when the stop comes.

use super::*;
use std::cell::Cell;
use std::path::PathBuf;

/// Where a thread may stop.
#[derive(Clone, Copy)]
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
}

impl Point {
    /// The passes over which a thread makes its stops at this point, about
    /// three: the monitor looks once a millisecond, marks a worker seldom,
    /// a worker takes from the shared queue now and then, one comes back
    /// from a call another stood in for seldom, a job of the host ends now
    /// and then, a task ends a process's stages seldom, and a worker looks
    /// at the network at a pick now and then.
    fn passes(self) -> u64 {
        match self {
            Point::Look => 1000,
            Point::Mark => 4,
            Point::Take => 32,
            Point::Leave => 4,
            Point::Give => 8,
            Point::Kill => 8,
            Point::Pick => 8,
        }
    }
}

static ON: AtomicBool = AtomicBool::new(false);
static SEED: AtomicU64 = AtomicU64::new(0);
/// The directory of `TONDO_RT_STALLS_NOTE`, if one was given with a seed.
static NOTES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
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

/// Turns the stops on when the checker starts, with a seed given.
pub(super) fn start() {
    let given = crate::config::config().stalls.as_deref().and_then(|seed| seed.to_str()?.trim().parse::<u64>().ok());
    if let Some(seed) = given {
        if let Some(dir) = &crate::config::config().stalls_note {
            let _ = NOTES.set(PathBuf::from(dir));
        }
        SEED.store(seed, Ordering::Relaxed);
        ON.store(true, Ordering::Relaxed);
    }
}

/// Leaves an empty file named `what` in the directory of
/// `TONDO_RT_STALLS_NOTE`, if one was given with the stops.
#[inline]
pub(crate) fn note(what: &str) {
    if ON.load(Ordering::Relaxed)
        && let Some(dir) = NOTES.get()
    {
        // By a thread of its own: a busy disk may hold the one that makes a
        // file for longer than the checker lets the monitor go without a look.
        let file = dir.join(what);
        let _ = try_spawn_thread(Some(64 * 1024), move || drop(std::fs::File::create(file)));
    }
}

/// Stops this thread here, if the seed says so.
#[inline]
pub(crate) fn here(point: Point) {
    if ON.load(Ordering::Relaxed) {
        stop(point);
    }
}

thread_local! {
    /// This thread's passes at each point, and the stops it has made.
    static PASSES: Cell<[u64; 7]> = const { Cell::new([0; 7]) };
    static STOPPED: Cell<u32> = const { Cell::new(0) };
}

#[inline(never)]
fn stop(point: Point) {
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
    use super::{LONGEST_MS, MONITOR, Point, SHORTEST_MS, drawn};

    /// A seed gives each thread about three stops at each point, and each
    /// lasts from 5 to 50 ms.
    #[test]
    fn a_seed_gives_a_few_stops_of_a_bounded_length() {
        for point in [Point::Look, Point::Mark, Point::Take, Point::Leave, Point::Give, Point::Kill, Point::Pick] {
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
