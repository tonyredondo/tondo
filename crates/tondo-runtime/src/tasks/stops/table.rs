//! Why a task stops, and up to where (language 11.15, 11.17 and 15.9): the rule,
//! written here apart from the runtime, against what the runtime does, over every
//! stack of up to four blocks, every set of up to three reasons, each there before
//! the task asks or come while it waits, and every place that asks. Whatever it
//! finds there, the function that asked returns and its caller asks once more, as
//! compiled code does: a mark that the first left behind shows in the second. Where
//! the panic of a task of a `recover` takes it there, that one stops it as well, and
//! says whether a cancel goes on. That of the task's own code is read, cancelled or not.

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
    /// The same, and the program ends: C holds nothing any more.
    End,
    Panic(usize),
    Deadline(usize),
}
use Why::{Cancel, Deadline, End, Panic};

/// Where the task is asked: before a call that brings something, after one that
/// did not wait, by what it does, and after the last of those that a cancelled
/// task goes on from (`PASSES`), at `checkpoint()`, in a wait that is not ready,
/// letting go of a job, at a wait for a task that ended with no value, after a call
/// that the next `defer` undoes, and after the last of those that leave a panic for
/// a later check (`PASSES`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    Before,
    Brought,
    BroughtLast,
    Gave,
    Other,
    Checkpoint,
    WaitBrings,
    WaitGives,
    Release,
    Nothing,
    Undone,
    UndoneLast,
}

const PLACES: [At; 12] = [
    At::Before,
    At::Brought,
    At::BroughtLast,
    At::Gave,
    At::Other,
    At::Checkpoint,
    At::WaitBrings,
    At::WaitGives,
    At::Release,
    At::Nothing,
    At::Undone,
    At::UndoneLast,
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

/// The deadlines in `reasons` come in the order in which they passed.
fn rule(stack: &[Layer], reasons: &[Why], place: At) -> Goes {
    if place == At::Undone {
        // Whatever comes waits for the next check, once that `defer` is there.
        return Goes::On;
    }
    // Compiled code asks for a panic first, and for a cancel if there was none: the
    // cancel goes on from the `recover` (`caught`).
    let panic = if place != At::Release { panics_first(stack, reasons) } else { Goes::On };
    if panic != Goes::On {
        return panic;
    }
    if place == At::Nothing {
        // It has nothing to go on with, whatever holds a cancel.
        return stack.iter().rposition(cleanup).map_or(Goes::End, Goes::Defer);
    }
    match lands(stack, reasons, place) {
        _ if place == At::Release && drops(stack) => Goes::Cuts,
        Goes::On => Goes::On,
        _ if place == At::Release => Goes::Cuts,
        goes => goes,
    }
}

/// Where the check for a panic, after any call, takes the task.
fn panics_first(stack: &[Layer], reasons: &[Why]) -> Goes {
    let panics: Vec<Why> = reasons.iter().copied().filter(|reason| matches!(reason, Panic(_))).collect();
    lands(stack, &panics, At::Other)
}

/// Whether what a cleanup lets go of here is let go of by what unwinds, which it is
/// unless the cleanup has time of its own, or C called what lets go of it.
fn drops(stack: &[Layer]) -> bool {
    let unwinds = stack.iter().rposition(|block| *block == Unwinding);
    unwinds.is_some_and(|at| own_time(stack).is_none_or(|within| within < at) && !stack[at..].contains(&C))
}

/// Where the caller of the function that asked finds that the task goes, once that
/// one returned with `first`.
fn again(stack: &[Layer], reasons: &[Why], place: At, first: Goes) -> Goes {
    match first {
        // It asks for itself, after a call.
        Goes::On => rule(stack, reasons, At::Brought),
        Goes::Cuts if drops(stack) => rule(stack, reasons, At::Brought),
        // What cut the wait for the job takes the task with it.
        Goes::Cuts => match panics_first(stack, reasons) {
            Goes::On => lands(stack, reasons, place),
            panic => panic,
        },
        goes => goes,
    }
}

/// Where the task goes from the `recover` at `at`, which stops the panic of a task of
/// its: a cancel that stops the task there, as after a call, goes on, and so does one
/// that ended the wait, which had nothing to give. A deadline waits for the next wait.
fn caught(stack: &[Layer], reasons: &[Why], place: At, at: usize) -> Goes {
    let cancel: Vec<Why> = reasons.iter().copied().filter(|reason| matches!(reason, Cancel | End)).collect();
    let around = &stack[..at];
    let cut = match place {
        At::WaitBrings | At::WaitGives => lands(stack, &cancel, place) != Goes::On,
        At::Release => !drops(stack) && lands(stack, &cancel, place) != Goes::On,
        // That wait cancels the task that made it.
        At::Nothing => true,
        _ => false,
    };
    if cut {
        return around.iter().rposition(cleanup).map_or(Goes::End, Goes::Defer);
    }
    lands(around, &cancel, At::BroughtLast)
}

/// Where the first of `reasons` that acts at `place` takes the task.
fn lands(stack: &[Layer], reasons: &[Why], place: At) -> Goes {
    let last_cleanup = |from: usize| (from..stack.len()).rev().find(|&at| cleanup(&stack[at]));
    let own_time = own_time(stack);
    let waits = matches!(place, At::WaitBrings | At::WaitGives | At::Release);
    // The cancel, the innermost panic, and the deadline that passed first.
    let mut asked: Vec<(usize, usize, Why)> = Vec::new();
    for (order, &reason) in reasons.iter().enumerate() {
        asked.push(match reason {
            Cancel | End => (0, 0, reason),
            Panic(at) => (1, stack.len() - at, reason),
            Deadline(_) => (2, order, reason),
        });
    }
    asked.sort();
    for (_, _, reason) in asked {
        let (from, panic, deadline) = match reason {
            Cancel | End => (None, false, false),
            Panic(at) => (Some(at), true, false),
            Deadline(at) => (Some(at), false, true),
        };
        let inside = from.map_or(0, |at| at + 1);
        if own_time.is_some_and(|within| from.is_none_or(|at| at < within)) {
            continue;
        }
        let cleanup = last_cleanup(inside);
        let over = !panic && reasons.contains(&End);
        if stack[inside..].contains(&C) && !over {
            // The function goes on until C has it back, but for a wait that the
            // panic of another task ends, which gives it nothing to go on with.
            let asks = place == At::Checkpoint && cleanup.is_none();
            if panic && (asks || matches!(place, At::WaitBrings | At::WaitGives)) {
                return Goes::Program;
            }
            continue;
        }
        let stops = waits
            || cleanup.is_none()
                && match place {
                    At::Before | At::Checkpoint => true,
                    // What the call gave stays with a cancelled task, until the program ends.
                    At::Brought => panic || reason == End,
                    At::BroughtLast => !deadline,
                    _ => panic,
                };
        if stops {
            return match (cleanup, from) {
                (Some(at), _) => Goes::Defer(at),
                (None, Some(at)) => Goes::To(at),
                (None, None) => Goes::End,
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

/// What the threads of a case hand each other. Who waits for it sleeps until it is
/// there: on a machine with fewer processors than threads one that polls takes the
/// processor from the one that has the work, on macOS though it yields.
struct Handed {
    /// For the other thread, and for the job that the task lets go of.
    other: Option<Brings>,
    job: Option<Brings>,
    /// Whether the wait of the case is over, and whether the other thread is done
    /// with it.
    over: bool,
    done: bool,
}
static HANDED: Mutex<Handed> = Mutex::new(Handed { other: None, job: None, over: false, done: false });
static CHANGED: std::sync::Condvar = std::sync::Condvar::new();

/// Hands something over, and wakes who waits for it.
fn hands(change: impl FnOnce(&mut Handed)) {
    change(&mut HANDED.lock().unwrap());
    CHANGED.notify_all();
}

/// Waits for what `look` finds there.
fn takes<T>(mut look: impl FnMut(&mut Handed) -> Option<T>) -> T {
    let mut handed = HANDED.lock().unwrap();
    loop {
        if let Some(found) = look(&mut handed) {
            return found;
        }
        handed = CHANGED.wait(handed).unwrap();
    }
}

/// Sleeps between two looks at what is the runtime's own, which wakes nobody here,
/// unless `look` finds what was handed. Says whether it does.
fn naps(look: impl Fn(&Handed) -> bool) -> bool {
    let handed = HANDED.lock().unwrap();
    look(&handed) || look(&CHANGED.wait_timeout(handed, Duration::from_micros(50)).unwrap().0)
}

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
    task.withins.iter_mut().skip(level).take(1).for_each(|within| within.at = past);
}

impl Brings {
    fn bring(&self) {
        let task = unsafe { &mut *(self.task as *mut Task) };
        match self.reason {
            None => {}
            Some(Cancel) => unsafe { cancel_task(task) },
            Some(End) => {
                unsafe { cancel_task(task) };
                ending::is_over(true);
                unsafe { free_from_c(task) };
            }
            Some(Panic(at)) => table::panics(&self.owners.iter().find(|(place, _)| *place == at).unwrap().1),
            Some(Deadline(at)) => {
                passes(task, self.levels.iter().position(|&place| place == at).unwrap());
                // Its timer comes, as its time has.
                if task.nearest_to_stop().is_some_and(|level| task.withins[level].at <= Instant::now()) {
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
        let brings = takes(|handed| handed.other.take());
        if brings.task == 0 {
            return;
        }
        let task = unsafe { &*(brings.task as *const Task) };
        while !waits(task) && !naps(|handed| handed.over) {}
        if !HANDED.lock().unwrap().over {
            brings.bring();
            ends_wait(task, CAME);
        }
        drop(brings);
        // The task goes on to its next case once nothing of this one is used.
        hands(|handed| handed.done = true);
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
            brings = HANDED.lock().unwrap().job.take();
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
        naps(|handed| handed.job.is_some());
    }
}

/// The task enters a block, a `within` of so many hours; the owner of a `recover`'s tasks.
fn enters(block: &Layer, hours: i64) -> Option<Arc<crate::panics::Owner>> {
    match block {
        Within => crate::contexts::tondo_rt_within_enter(hours * 3_600_000_000_000),
        Recover => return Some(table::enters()),
        Defer => defer_starts(),
        Unwinding => {
            table::unwinds_frame();
            defer_starts();
        }
        C => me().blocks.enter(super::Block::C),
    }
    None
}

/// Whether the `recover` inside of `stack` gives the panic of the task's own code, which
/// is cancelled, and by a wait that it cut in a `defer` which ran as it unwound.
fn reads_its_own(stack: &[Layer], cut: bool) -> bool {
    stack.iter().for_each(|block| drop(enters(block, 100)));
    enters(&Recover, 0);
    Brings { task: current() as usize, reason: Some(Cancel), owners: Vec::new(), levels: Vec::new() }.bring();
    table::panics_itself();
    if cut {
        me().is_cut_short();
    }
    stops_at_its_recover(&[]);
    let read = crate::panics::tondo_rt_recover_unread() == 0 && me().caught.take().is_some();
    leaves();
    read
}

/// Runs a case with the runtime's own functions, as compiled code calls them: where
/// the task goes, where its caller finds that it goes, and from a `recover` that this
/// takes it to, where that one lets it go on.
fn today(case: &Case) -> (Goes, Goes, Option<Goes>) {
    let &Case { stack, ref before, during, early, place } = case;
    let (mut owners, mut levels) = (Vec::new(), Vec::new());
    for (at, block) in stack.iter().enumerate() {
        match block {
            Within => {
                // Those that pass, in their order; the others, long after.
                let order = before.iter().copied().chain(during).position(|reason| reason == Deadline(at));
                enters(block, order.map_or(100, |order| order as i64 + 1));
                levels.push(at);
                if early && before.contains(&Deadline(at)) {
                    passes(me(), levels.len() - 1);
                }
            }
            _ => owners.extend(enters(block, 0).map(|owner| (at, owner))),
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
        hands(|handed| (handed.other, handed.over, handed.done) = (Some(asks()), false, false));
        let fired = wait.block();
        hands(|handed| handed.over = true);
        takes(|handed| handed.done.then_some(()));
        nothing = fired == CANCELLED;
        if nothing {
            crate::panics::start_noted();
        }
    };
    let mut goes = None;
    // What the call does, and then what compiled code asks after it: whether the task
    // unwinds, and only if it does not, whether it is cancelled.
    let unwinds = || crate::panics::tondo_rt_unwinding() == 1;
    let brought = || !unwinds() && tondo_rt_cancelled() == 1;
    let gave = || !unwinds() && tondo_rt_cancelled_in_wait() == 1;
    let cancelled = match place {
        // As `stops` says, where nothing is done.
        At::Before => refused() && brought(),
        At::Brought => brought(),
        At::BroughtLast => {
            me().passed = super::PASSES - 1;
            brought()
        }
        At::Gave => gave(),
        At::Other => {
            unwinds();
            false
        }
        At::Checkpoint => {
            tondo_rt_tasks_checkpoint();
            brought()
        }
        At::WaitBrings => {
            cut_short();
            brought()
        }
        At::WaitGives => {
            cut_short();
            gave()
        }
        At::Release => {
            hands(|handed| handed.job = Some(asks()));
            unsafe {
                finish_owned(join);
                tondo_rt_join_release(join);
            }
            hands(|handed| handed.job = None);
            goes = Some(if JOB_CANCELLED.load(Ordering::SeqCst) { Goes::Cuts } else { Goes::On });
            false
        }
        At::Nothing => {
            given_nothing();
            brought()
        }
        At::Undone | At::UndoneLast => {
            table::were_put_off(if place == At::Undone { 0 } else { super::PASSES - 1 });
            goes = (crate::panics::tondo_rt_unwinding_later() == 0).then_some(Goes::On);
            false
        }
    };
    let last_cleanup = |from: usize| (from..stack.len()).rev().find(|&at| cleanup(&stack[at]));
    let finds = |cancelled: bool| {
        if cancelled {
            return last_cleanup(0).map_or(Goes::End, Goes::Defer);
        }
        match table::unwinds_to() {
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
    };
    let goes = goes.unwrap_or_else(|| match finds(cancelled) {
        Goes::On if nothing => Goes::Lost,
        goes => goes,
    });
    if cancelled {
        tondo_rt_cancel_return();
    }
    let again = finds(brought());
    let stopped = match again {
        Goes::To(at) if stack[at] == Recover => {
            stops_at_its_recover(&stack[at + 1..]);
            let unread = crate::panics::tondo_rt_recover_unread() == 1;
            assert_eq!(unread, tondo_rt_cancelled_in_wait() == 1 && me().caught.is_none(), "{stack:?}");
            Some(if unread { stack[..at].iter().rposition(cleanup).map_or(Goes::End, Goes::Defer) } else { Goes::On })
        }
        _ => None,
    };
    leaves();
    (goes, again, stopped)
}

/// What unwinds passes the blocks `inside` of its `recover`, which then stops it, each
/// with what compiled code calls there.
fn stops_at_its_recover(inside: &[Layer]) {
    use crate::panics::*;
    for block in inside.iter().rev() {
        tondo_rt_unwind_hold();
        let stops = match block {
            Within => tondo_rt_within_catch(),
            _ => tondo_rt_recover_catch(),
        };
        assert_eq!(stops, 0, "a {block:?} stops what is not its own");
        tondo_rt_unwind_resume();
    }
    tondo_rt_unwind_hold();
    assert_eq!(tondo_rt_recover_catch(), 1, "its `recover` does not stop it");
}

/// The task is as it was before the case.
fn leaves() {
    table::over();
    let task = me();
    task.withins.clear();
    (task.blocks, task.cut, task.passed) = (Blocks::NONE, false, 0);
    task.take_told();
    if task.cancelled.swap(false, Ordering::SeqCst) {
        attend(false);
    }
    ending::is_over(false);
}

/// Every set of at most three of the reasons that a stack may have, with two
/// deadlines in either order, and where C holds a cancel, that of the program's end.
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
        if sets[at].contains(&Cancel) && stack.contains(&C) {
            sets.push(sets[at].iter().map(|&reason| if reason == Cancel { End } else { reason }).collect());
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
            if rule(stack, &rest, place) == Goes::On {
                cases.push(case(rest, Some(last), false));
            }
        }
    }
    cases
}

unsafe extern "C" fn compares() -> i32 {
    start_workers();
    let other = std::thread::spawn(brings);
    let (mut total, mut wrong) = (0, Vec::new());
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
                    let (goes, after, stopped) = today(&case);
                    total += 1;
                    let said = rule(&stack, &order, place);
                    let then = again(&stack, &order, place, said);
                    let from = match then {
                        Goes::To(at) if stack[at] == Recover => Some(caught(&stack, &order, place, at)),
                        _ => None,
                    };
                    if (goes, after, stopped) != (said, then, from) {
                        let Case { before, during, early, .. } = &case;
                        wrong.push(format!(
                            "{stack:?} at {place:?}, before {before:?}, during {during:?}, early {early}: \
                             the runtime {goes:?}, then {after:?} and {stopped:?}, the rule {said:?}, then {then:?} and {from:?}"
                        ));
                    }
                }
            }
            for cut in [false, true] {
                total += 1;
                if !reads_its_own(&stack, cut) {
                    wrong.push(format!("its own panic in a `recover` in {stack:?}, cut {cut}: nobody reads it"));
                }
            }
        }
    }
    let none = Brings { task: 0, reason: None, owners: Vec::new(), levels: Vec::new() };
    hands(|handed| handed.other = Some(none));
    other.join().unwrap();
    let shown = wrong.iter().take(20).map(|case| format!("\n  {case}")).collect::<String>();
    assert!(wrong.is_empty(), "{} of {total} cases go another way:{shown}", wrong.len());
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

/// A compressor or a multiWriter has taken the bytes already. Neither a
/// cancellation nor a deadline can interrupt its handoff to a child until
/// shutdown. A panic in a sibling still reaches the waiting task.
#[test]
fn a_write_to_a_child_holds_the_deadline_until_the_program_ends() {
    use super::{Block, Place, Reason, stop_for};
    let mut blocks = Blocks(vec![Block::Recover, Block::Within, Block::ChildInput]);
    let stops = |b: &Blocks, reason, over| stop_for(&b.0, [reason], Place::Wait, over).is_some();
    assert!(blocks.held_until_end());
    assert_eq!(blocks.holds(false), Some(2));
    assert_eq!(blocks.holds(true), None);
    assert!(stops(&blocks, Reason::Panic(0), false));
    for why in [Reason::Cancel, Reason::Deadline(1)] {
        assert!(!stops(&blocks, why, false));
        assert!(stops(&blocks, why, true));
    }
    blocks.leave(Block::ChildInput);
    assert!(stops(&blocks, Reason::Cancel, false));
    assert!(stops(&blocks, Reason::Deadline(1), false));
}

/// Once the program ends nothing holds a task that waits without a bound, whatever it
/// is inside of: its cancel stops it, or the deadline that has the next timer will, the
/// time that its cleanup gave itself.
#[test]
fn nothing_holds_a_task_once_the_program_ends() {
    use super::{Block, Place, Reason, stop_for};
    let kinds = [
        Block::Within,
        Block::Recover,
        Block::Defer(false),
        Block::Defer(true),
        Block::Unwinding,
        Block::C,
        Block::ChildInput,
    ];
    for length in 0..=6u32 {
        for code in 0..kinds.len().pow(length) {
            let blocks: Vec<Block> = (0..length).map(|at| kinds[code / kinds.len().pow(at) % kinds.len()]).collect();
            for place in [Place::Wait, Place::Release] {
                let stops = |reasons: &[Reason]| stop_for(&blocks, reasons.iter().copied(), place, true).is_some();
                // Any of those that `nearest_to_stop` may have a timer for.
                let first = Blocks(blocks.clone()).holds(true).unwrap_or(0);
                let mut withins = (first..blocks.len()).filter(|&at| blocks[at] == Block::Within).peekable();
                let bounded = withins.peek().is_some() && withins.all(|at| stops(&[Reason::Deadline(at as u32)]));
                assert!(stops(&[Reason::Cancel]) || bounded, "{blocks:?} at {place:?}");
            }
        }
    }
}

/// After a call that did not wait, each who asks gives only the reasons that may act
/// there, so no case above tells what the function says of the others.
#[test]
fn a_call_that_did_not_wait_is_stopped_by_few() {
    use super::{Block, Place, Reason, stop_for};
    let blocks = [Block::Within, Block::Recover];
    let stops = |reason, place| stop_for(&blocks, [reason], place, false).is_some();
    let of = |place| [Reason::Cancel, Reason::Panic(1), Reason::Deadline(0)].map(|reason| stops(reason, place));
    assert_eq!(of(Place::Brought), [true, true, false]);
    assert_eq!(of(Place::Other), [false, true, false]);
}

/// What a tool ends in a `recover` of its own stops as at the panic of a task of that
/// one, also in the time that it gives itself, but not in a function that C called,
/// until the program ends.
#[test]
fn what_a_tool_ends_waits_for_c() {
    use super::{Block, Place, Reason, Stop, stop_for};
    let inside = [Block::Recover, Block::Defer(false), Block::Unwinding, Block::C];
    for (block, place) in inside.into_iter().flat_map(|block| {
        [Place::Before, Place::Brought, Place::Other, Place::Checkpoint, Place::Wait, Place::Release]
            .map(|place| (block, place))
    }) {
        let blocks = [Block::Defer(false), Block::Recover, block];
        let stops = |reason, over| stop_for(&blocks, [reason], place, over).map(|stop| stop.cleanup);
        let panics = stops(Reason::Panic(1), false);
        let expected = if block == Block::C { None } else { panics };
        assert_eq!(stops(Reason::Ended(1), false), expected, "{block:?} at {place:?}");
        assert!(stops(Reason::Ended(1), true).is_some() || panics.is_none(), "{block:?} at {place:?}");
    }
    let within = [Block::Defer(false), Block::Recover, Block::Within];
    let cleans = [Block::Defer(false), Block::Recover, Block::Defer(false), Block::Within];
    for (blocks, cleanup) in [(&within[..], None), (&cleans[..], Some(2))] {
        let stops = |reason| stop_for(blocks, [reason], Place::Wait, false);
        assert_eq!(stops(Reason::Ended(1)), Some(Stop { reason: Reason::Ended(1), cleanup }), "{blocks:?}");
        assert_eq!(stops(Reason::Panic(1)), None, "{blocks:?}");
    }
}
