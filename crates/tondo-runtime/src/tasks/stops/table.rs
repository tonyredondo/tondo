//! Why a task stops, and up to where (language 11.15, 11.17 and 15.9): the rule,
//! written here apart from the runtime, against what the runtime does, over every
//! stack of up to four blocks, every set of up to three reasons, each there before
//! the task asks or come while it waits, and every place that asks.
//!
//! What the runtime does another way is in `WAYS`, each with its name: the rule
//! with all of them is what it does, and a mend takes its own out.

use super::Blocks;
use crate::panics::table;
use crate::tasks::*;
use std::fmt::Debug;

/// What a task is inside of: a `within`, a `recover`, a `defer` on a way where
/// nothing unwinds, one that the unwinding of a panic or of a deadline runs, and
/// a function that C called.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Layer {
    Within,
    Recover,
    Defer,
    Unwinding,
    C,
}
use Layer::*;

/// Why it would stop, each of those that come from a block with its place in the
/// stack.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Why {
    Cancel,
    Panic(usize),
    Deadline(usize),
}
use Why::{Cancel, Deadline, Panic};

/// Where the task is asked: before a call that brings something, after one that
/// did not wait, by what it does, at `checkpoint()`, in a wait that is not ready,
/// letting go of a job, at a wait for a task that ended with no value, and after a
/// call that the next `defer` undoes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    Before,
    Brought,
    Gave,
    Other,
    Checkpoint,
    WaitBrings,
    WaitGives,
    Release,
    Nothing,
    Undone,
}

const PLACES: [At; 10] = [
    At::Before,
    At::Brought,
    At::Gave,
    At::Other,
    At::Checkpoint,
    At::WaitBrings,
    At::WaitGives,
    At::Release,
    At::Nothing,
    At::Undone,
];

/// Where the task goes: on; up to a `defer` that runs, a `recover` or a `within`,
/// by its place in the stack; to its end; or the program ends, as nothing unwinds
/// through C. `Cuts` is of a job let go of, which is cancelled, and `Lost` a wait
/// that ended with nothing and nothing to say why.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Goes {
    On,
    Defer(usize),
    To(usize),
    End,
    Program,
    Cuts,
    Lost,
}

/// What the runtime does another way than the rule.
const WAYS: [&str; 6] = [
    "a passed deadline does not keep a call that needs no wait from beginning",
    "`checkpoint()` leaves a cleanup at a passed deadline",
    "a cleanup's own time does not hold a passed deadline",
    "a cleanup that an unwinding runs cancels its jobs at once, whatever its own time",
    "in a cleanup a call that would bring something begins whatever happened",
    "a function that C called does not hold a cancel nor a deadline",
];
const TODAY: u32 = (1 << WAYS.len()) - 1;

fn cleanup(block: &Layer) -> bool {
    matches!(block, Defer | Unwinding)
}

/// The time that a cleanup gives itself: the outermost `within` of the innermost
/// cleanup that has one. It holds what comes from outside it.
fn own_time(stack: &[Layer]) -> Option<usize> {
    let (mut found, mut of, mut depth) = (None, 0, 0);
    for (at, block) in stack.iter().enumerate() {
        depth += usize::from(cleanup(block));
        if *block == Within && depth > of {
            (found, of) = (Some(at), depth);
        }
    }
    found
}

/// The rule, with those of `WAYS` whose bit is set. The deadlines of `reasons` come
/// in the order in which they passed.
fn rule(stack: &[Layer], reasons: &[Why], place: At, ways: u32) -> Goes {
    let way = |at: u32| ways >> at & 1 != 0;
    let last_cleanup = |from: usize| (from..stack.len()).rev().find(|&at| cleanup(&stack[at]));
    if place == At::Nothing {
        // It has nothing to go on with, whatever holds a cancel.
        return last_cleanup(0).map_or(Goes::End, Goes::Defer);
    }
    if place == At::Undone {
        // Whatever comes waits for the next check, once that `defer` is there.
        return Goes::On;
    }
    if way(4) && place == At::Before && stack.iter().any(cleanup) {
        return Goes::On;
    }
    let own_time = own_time(stack);
    // What a cleanup lets go of as something unwinds is let go of by that, unless
    // the cleanup has time of its own.
    if place == At::Release
        && let Some(at) = stack.iter().rposition(|block| *block == Unwinding)
        && (way(3) || own_time.is_none_or(|within| within < at))
    {
        return Goes::Cuts;
    }
    let waits = matches!(place, At::WaitBrings | At::WaitGives | At::Release);
    // The cancel, the innermost panic, and the deadline that passed first.
    let mut asked: Vec<(usize, usize, Why)> = Vec::new();
    for (order, &reason) in reasons.iter().enumerate() {
        asked.push(match reason {
            Cancel => (0, 0, reason),
            Panic(at) => (1, stack.len() - at, reason),
            Deadline(_) => (2, order, reason),
        });
    }
    asked.sort();
    for (_, _, reason) in asked {
        let (from, panic, deadline) = match reason {
            Cancel => (None, false, false),
            Panic(at) => (Some(at), true, false),
            Deadline(at) => (Some(at), false, true),
        };
        let inside = from.map_or(0, |at| at + 1);
        // A deadline that `checkpoint()` reads by the clock, and leaves with.
        let read = way(1) && deadline && place == At::Checkpoint;
        let unheld = read || way(2) && deadline && waits;
        if !unheld && own_time.is_some_and(|within| from.is_none_or(|at| at < within)) {
            continue;
        }
        let cleanup = last_cleanup(inside);
        if stack[inside..].contains(&C) && (panic || !way(5)) {
            // The function goes on until C has it back, but for a wait that the
            // panic of another task ends, which gives it nothing to go on with.
            let asks = place == At::Checkpoint && cleanup.is_none();
            if panic && (asks || matches!(place, At::WaitBrings | At::WaitGives)) {
                return Goes::Program;
            }
            continue;
        }
        let stops = waits
            || read
            || cleanup.is_none()
                && match place {
                    At::Before => !(way(0) && deadline),
                    At::Brought => !deadline,
                    At::Checkpoint => true,
                    _ => panic,
                };
        if stops {
            return match (place, cleanup, from) {
                (At::Release, ..) => Goes::Cuts,
                (_, Some(at), _) => Goes::Defer(at),
                (_, None, Some(at)) => Goes::To(at),
                (_, None, None) => Goes::End,
            };
        }
    }
    Goes::On
}

/// One case: the reasons there before the task asks, one that comes once it
/// waits, and whether the deadlines passed as the task entered their blocks or
/// after it entered them all.
struct Case<'a> {
    stack: &'a [Layer],
    before: Vec<Why>,
    during: Option<Why>,
    early: bool,
    place: At,
}

/// What brings a reason to the task that waits, from another thread.
struct Brings {
    task: usize,
    reason: Option<Why>,
    /// The `recover`s that the task runs, each with its place in the stack.
    owners: Vec<(usize, Arc<crate::panics::Owner>)>,
    /// The places of its `within`s.
    levels: Vec<usize>,
}

/// For the other thread, and for the job that the task lets go of.
static BRINGS: Mutex<Option<Brings>> = Mutex::new(None);
static TO_JOB: Mutex<Option<Brings>> = Mutex::new(None);
/// Whether the wait of the case is over, and whether the other thread is done with
/// it.
static OVER: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
/// Whether the job of the case was cancelled.
static JOB_CANCELLED: AtomicBool = AtomicBool::new(false);
/// What a wait gives that what it waited for ended.
const CAME: usize = 7;

fn me<'a>() -> &'a mut Task {
    unsafe { &mut *current() }
}

/// Whether the task waits, parked: it has looked at what came before. All of it
/// under the lock, without which it may leave this wait and be parked in another.
fn waits(task: &Task) -> bool {
    lock_unseen(&task.waiting_lock);
    let waits = !task.waiting.is_null() && unsafe { (*task.waiting).index() == NONE };
    let waits = waits && task.state.load(Ordering::SeqCst) == PARKED;
    unlock(&task.waiting_lock);
    waits
}

/// The time of the `within` at `level` came, and so that of those it holds.
fn passes(task: &mut Task, level: usize) {
    let past = Instant::now() - Duration::from_secs(1);
    task.withins.iter_mut().filter(|within| within.setter == level).for_each(|within| within.at = past);
}

impl Brings {
    fn bring(&self) {
        let task = unsafe { &mut *(self.task as *mut Task) };
        match self.reason {
            None => {}
            Some(Cancel) => unsafe { cancel_task(task) },
            Some(Panic(at)) => table::panics(&self.owners.iter().find(|(place, _)| *place == at).unwrap().1),
            Some(Deadline(at)) => {
                passes(task, self.levels.iter().position(|&place| place == at).unwrap());
                // Its timer comes, as its time has.
                if task.withins.last().is_some_and(|within| within.at <= Instant::now()) {
                    ends_wait(task, DEADLINE);
                }
            }
        }
    }
}

/// What the task waits for comes, unless something else came first.
fn ends_wait(task: &Task, index: usize) {
    lock_unseen(&task.waiting_lock);
    let claim = match task.waiting.is_null() {
        true => None,
        false => unsafe { (*task.waiting).claim(index) },
    };
    unlock(&task.waiting_lock);
    deliver_all(claim);
}

/// The other thread: it brings each reason once the task waits, and ends the
/// waits that it did not. The first `Brings` with no task ends it.
fn brings() {
    loop {
        let Some(brings) = BRINGS.lock().unwrap().take() else {
            std::hint::spin_loop();
            continue;
        };
        if brings.task == 0 {
            return;
        }
        let task = unsafe { &*(brings.task as *const Task) };
        while !waits(task) && !OVER.load(Ordering::SeqCst) {
            std::hint::spin_loop();
        }
        if !OVER.load(Ordering::SeqCst) {
            brings.bring();
            ends_wait(task, CAME);
        }
        drop(brings);
        // The task goes on to its next case once nothing of this one is used.
        DONE.store(true, Ordering::SeqCst);
    }
}

/// The job of a case that lets go of one: it brings the reason once the task
/// waits for it, and ends by itself if that did not cancel it.
unsafe extern "C" fn job(_: *mut u8) {
    let mut brings = None;
    loop {
        if me().cancelled.load(Ordering::SeqCst) {
            return JOB_CANCELLED.store(true, Ordering::SeqCst);
        }
        if brings.is_none() {
            brings = TO_JOB.lock().unwrap().take();
        }
        let owner = brings.as_ref().map(|brings: &Brings| unsafe { &*(brings.task as *const Task) });
        if owner.is_some_and(waits) {
            match brings.as_mut().filter(|brings| brings.reason.is_some()) {
                Some(asked) => {
                    asked.bring();
                    asked.reason = None;
                }
                None => return,
            }
        }
        std::hint::spin_loop();
    }
}

/// Runs a case with the runtime's own functions, as compiled code calls them.
fn today(case: &Case) -> Goes {
    let &Case { stack, ref before, during, early, place } = case;
    let (mut owners, mut levels) = (Vec::new(), Vec::new());
    for (at, block) in stack.iter().enumerate() {
        match block {
            Within => {
                // Those that pass, in their order; the others, long after.
                let order = before.iter().copied().chain(during).position(|reason| reason == Deadline(at));
                let hours = order.map_or(100, |order| order as i64 + 1);
                crate::contexts::tondo_rt_within_enter(hours * 3_600_000_000_000);
                levels.push(at);
                if early && before.contains(&Deadline(at)) {
                    passes(me(), levels.len() - 1);
                }
            }
            Recover => owners.push((at, table::enters())),
            Defer => defer_starts(),
            Unwinding => {
                table::unwinds_frame();
                defer_starts();
            }
            C => me().blocks.enter(super::Block::C),
        }
    }
    let task = current() as usize;
    let mut join = std::ptr::null_mut();
    if place == At::Release {
        JOB_CANCELLED.store(false, Ordering::SeqCst);
        let body = crate::tondo_rt_fn_new(job as *const u8, 0, None, None);
        join = unsafe { tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) };
    }
    for &reason in before {
        if let Deadline(at) = reason {
            if !early {
                passes(me(), levels.iter().position(|&place| place == at).unwrap());
            }
        } else {
            Brings { task, reason: Some(reason), owners: owners.clone(), levels: Vec::new() }.bring();
        }
    }
    let asks = || Brings { task, reason: during, owners: owners.clone(), levels: levels.clone() };
    let mut nothing = false;
    let mut cut_short = || {
        let wait = Wait::new();
        OVER.store(false, Ordering::SeqCst);
        DONE.store(false, Ordering::SeqCst);
        *BRINGS.lock().unwrap() = Some(asks());
        let fired = wait.block();
        OVER.store(true, Ordering::SeqCst);
        while !DONE.load(Ordering::SeqCst) {
            std::hint::spin_loop();
        }
        nothing = fired == CANCELLED;
        if nothing {
            crate::panics::start_noted();
        }
    };
    let mut goes = None;
    let cancelled = match place {
        // As `stops` says, where nothing is done.
        At::Before => refused() && tondo_rt_cancelled() == 1,
        At::Brought => tondo_rt_cancelled() == 1,
        At::Gave => tondo_rt_cancelled_in_wait() == 1,
        At::Other => false,
        At::Checkpoint => {
            tondo_rt_tasks_checkpoint();
            tondo_rt_cancelled() == 1
        }
        At::WaitBrings => {
            cut_short();
            tondo_rt_cancelled() == 1
        }
        At::WaitGives => {
            cut_short();
            tondo_rt_cancelled_in_wait() == 1
        }
        At::Release => {
            *TO_JOB.lock().unwrap() = Some(asks());
            unsafe {
                finish_owned(join);
                tondo_rt_join_release(join);
            }
            *TO_JOB.lock().unwrap() = None;
            goes = Some(if JOB_CANCELLED.load(Ordering::SeqCst) { Goes::Cuts } else { Goes::On });
            false
        }
        At::Nothing => {
            given_nothing();
            tondo_rt_cancelled() == 1
        }
        At::Undone => {
            goes = (crate::panics::tondo_rt_unwinding_own() == 0).then_some(Goes::On);
            false
        }
    };
    let last_cleanup = |from: usize| (from..stack.len()).rev().find(|&at| cleanup(&stack[at]));
    let goes = goes.unwrap_or_else(|| {
        if cancelled {
            return last_cleanup(0).map_or(Goes::End, Goes::Defer);
        }
        // The check before the call took it already where it was not begun.
        if place != At::Before || me().unwinding.is_some() {
            crate::panics::tondo_rt_unwinding();
        }
        match table::unwinds_to() {
            None if nothing => Goes::Lost,
            None => Goes::On,
            Some(target) => {
                let (at, panic) = match target {
                    Ok(level) => (levels[level], false),
                    Err(owner) => (owners.iter().find(|(_, of)| Arc::ptr_eq(of, &owner)).unwrap().0, true),
                };
                match panic && stack[at..].contains(&C) {
                    true => Goes::Program,
                    false => last_cleanup(at + 1).map_or(Goes::To(at), Goes::Defer),
                }
            }
        }
    });
    leaves();
    goes
}

/// The task is as it was before the case.
fn leaves() {
    table::over();
    let task = me();
    task.withins.clear();
    (task.blocks, task.cut) = (Blocks::NONE, false);
    task.take_told();
    if task.cancelled.swap(false, Ordering::SeqCst) {
        attend(false);
    }
}

/// Every set of at most three of the reasons that a stack may have, with two
/// deadlines in either order.
fn sets(stack: &[Layer]) -> Vec<Vec<Why>> {
    let mut all = vec![Cancel];
    for (at, block) in stack.iter().enumerate() {
        match block {
            Within => all.push(Deadline(at)),
            Recover => all.push(Panic(at)),
            _ => {}
        }
    }
    let mut sets = vec![Vec::new()];
    for reason in all {
        for at in 0..sets.len() {
            if sets[at].len() < 3 {
                sets.push(sets[at].iter().copied().chain([reason]).collect());
            }
        }
    }
    for at in 0..sets.len() {
        if sets[at].iter().filter(|reason| matches!(reason, Deadline(_))).count() > 1 {
            sets.push(sets[at].iter().rev().copied().collect());
        }
    }
    sets
}

/// The cases of a stack and a set of reasons at a place.
fn cases<'a>(stack: &'a [Layer], reasons: &[Why], place: At) -> Vec<Case<'a>> {
    let case = |before: Vec<Why>, during, early| Case { stack, before, during, early, place };
    let mut cases = vec![case(reasons.to_vec(), None, false)];
    if reasons.iter().any(|reason| matches!(reason, Deadline(_))) {
        cases.push(case(reasons.to_vec(), None, true));
    }
    if matches!(place, At::WaitBrings | At::WaitGives | At::Release) {
        // Each of them comes last, where the others do not end the wait before.
        for &last in reasons {
            let rest: Vec<Why> = reasons.iter().copied().filter(|&reason| reason != last).collect();
            if rule(stack, &rest, place, TODAY) == Goes::On {
                cases.push(case(rest, Some(last), false));
            }
        }
    }
    cases
}

unsafe extern "C" fn compares() -> i32 {
    start_workers();
    let other = std::thread::spawn(brings);
    let (mut total, mut told, mut wrong) = (0, [0; WAYS.len()], Vec::new());
    for length in 0..=4u32 {
        for code in 0..5usize.pow(length) {
            let kind = |at| [Within, Recover, Defer, Unwinding, C][code / 5usize.pow(at) % 5];
            let stack: Vec<Layer> = (0..length).map(kind).collect();
            for (reasons, place) in sets(&stack).iter().flat_map(|set| PLACES.map(|place| (set, place))) {
                for case in cases(&stack, reasons, place) {
                    let mut order: Vec<Why> = case.before.iter().copied().chain(case.during).collect();
                    // Passed as each was entered: the outer one first.
                    if case.early {
                        order.sort();
                    }
                    let goes = today(&case);
                    total += 1;
                    let said = rule(&stack, &order, place, TODAY);
                    if goes != said {
                        let Case { before, during, early, .. } = &case;
                        wrong.push(format!(
                            "{stack:?} at {place:?}, before {before:?}, during {during:?}, early {early}: \
                             the runtime {goes:?}, the rule {said:?}"
                        ));
                    }
                    // A way that no case tells is one the runtime has no more.
                    for (at, told) in told.iter_mut().enumerate() {
                        *told += usize::from(rule(&stack, &order, place, TODAY & !(1 << at)) != goes);
                    }
                }
            }
        }
    }
    *BRINGS.lock().unwrap() = Some(Brings { task: 0, reason: None, owners: Vec::new(), levels: Vec::new() });
    other.join().unwrap();
    let shown = wrong.iter().take(20).map(|case| format!("\n  {case}")).collect::<String>();
    assert!(wrong.is_empty(), "{} of {total} cases go another way:{shown}", wrong.len());
    for (way, told) in WAYS.iter().zip(told) {
        assert!(told > 0, "no case tells this way of the runtime, which is a mend to take out: {way}");
        eprintln!("{told} cases: {way}");
    }
    eprintln!("{total} cases as the rule says");
    0
}

#[test]
fn a_task_stops_where_the_rule_says() {
    let path = "tasks::stops::table::a_task_stops_where_the_rule_says";
    if !crate::passes_alone(path, Some("cases as the rule says")) {
        return;
    }
    // One is the task's, which waits for the job on the other. Read once, by the
    // first that asks for it, which is below.
    unsafe { std::env::set_var("TONDO_WORKERS", "2") };
    assert_eq!(run_main(compares), 0);
}

/// After a call that did not wait, each who asks gives only the reasons that may act
/// there, so no case above tells what the function says of the others.
#[test]
fn a_call_that_did_not_wait_is_stopped_by_few() {
    use super::{Block, Place, Reason, stop_for};
    let blocks = [Block::Within, Block::Recover];
    let stops = |reason, place| stop_for(&blocks, [reason], place).is_some();
    let of = |place| [Reason::Cancel, Reason::Panic(1), Reason::Deadline(0)].map(|reason| stops(reason, place));
    assert_eq!(of(Place::Brought), [true, true, false]);
    assert_eq!(of(Place::Other), [false, true, false]);
}
