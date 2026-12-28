//! What the tools ask of the tasks: where each stands, for a dump, a trace and
//! the debugger, its stack and the registers a switch left, and what it waits in
//! and who holds what it waits for (docs/refactor.md, phase 2).

use super::*;
use crate::trace::Caller;

/// A task as a dump shows it.
pub(crate) struct Shot {
    pub id: u64,
    pub main: bool,
    /// Whether it is a call from a thread of C's (`Task::native`).
    pub native: bool,
    /// `waits`, `ready`, `runs` or `in C`.
    pub state: &'static str,
    /// The address of the state for stopping the world of the thread it was
    /// found running on, which a worker's slot names (`views`), or 0.
    pub runner: usize,
    /// Where it is, innermost first: empty for one that runs and did not
    /// stop.
    pub stack: Vec<usize>,
    /// Why frames of its may be missing from `stack` in a stopped world.
    pub unseen: Option<Unseen>,
    /// Where it was spawned.
    pub spawned: Vec<usize>,
    /// Where it took each `std.sync` lock it holds.
    pub locks: Vec<String>,
    pub cancelled: bool,
    /// Whether it runs a cleanup, or is part of one.
    pub cleans: bool,
    /// The request it works for.
    pub request: Option<String>,
    /// Whether it does not run while whoever took this holds the others
    /// (`hold_still`): of one that may, its locks and what it waits for are
    /// not read, as they change, and may go, meanwhile.
    pub still: bool,
    /// What it waits for, in words; the tasks that can end that wait; the
    /// object, which tasks that wait for the same one share; and for how
    /// many milliseconds.
    pub wait: Option<(String, Vec<u64>, usize, u64)>,
    /// For a task parked in a wait, whether an operation claimed it to wake
    /// the task: one that waits so has lost its wake.
    pub woken: Option<bool>,
    /// Its last waits and wakes, under `TONDO_WAKES=1` (`wakes.rs`).
    pub wakes: Vec<(u64, super::wakes::Did)>,
}

impl Shot {
    /// Whether it runs on a thread that was asked where it is and did not say.
    pub(crate) fn unsaid(&self) -> bool {
        let asked = !(cfg!(target_os = "macos") && self.native);
        self.state == "runs" && self.stack.is_empty() && self.unseen.is_none() && asked
    }
}

/// In the handler of `SIGPROF`: answers a dump that asked this thread where
/// it is, from the instruction and frame the signal interrupted.
pub(crate) fn answer_where(here: &Here, pc: usize, fp: usize) {
    let Some(runner) = here.runner() else { return };
    if !runner.asked.load(Ordering::Acquire) {
        return;
    }
    runner.answers_for.store(here.current(), Ordering::Relaxed);
    let mut count = 0;
    // The place it runs at is kept one past it, as a return address is.
    for (slot, address) in
        runner.answer.iter().zip(std::iter::once(pc + 1).chain(crate::trace::interrupted_at(Some(here), pc, fp)))
    {
        slot.store(address, Ordering::Relaxed);
        count += 1;
    }
    runner.answered.store(count, Ordering::Relaxed);
    runner.asked.store(false, Ordering::Release);
}

/// Whether a runner is a thread of C's (`Task::native`), which macOS does
/// not signal: one may get the signal just after its call, as it ends, when
/// macOS freed its thread-locals already, and the handler that reads them
/// then allocates inside the signal, as an Intel Mac of CI showed. Its calls
/// are not sampled there, nor asked where they are by a dump.
fn of_c(runner: &Runner) -> bool {
    runner.native.load(Ordering::SeqCst)
}

/// Sends `signal` to every thread that has run Tondo code, but the threads
/// of C (`of_c`).
pub(crate) fn signal_workers(signal: i32) {
    // Under the lock, which a thread that ends takes to leave the list.
    let runners = IN_TONDO.lock().unwrap_or_else(|e| e.into_inner());
    for runner in runners.iter().filter(|runner| !of_c(runner)) {
        unsafe { libc::pthread_kill(runner.thread.load(Ordering::SeqCst) as libc::pthread_t, signal) };
    }
}

/// Where a thread that was asked says that it is: its task, the stack and it.
type Answer = (*mut Task, Vec<usize>, &'static Runner);

/// Asks the threads that still run Tondo code where they are, a while: what they
/// answer, and whether one did not in that time. One that came into Tondo code
/// meanwhile was not asked, and is not such a one.
pub(super) fn ask_where(runners: &[&'static Runner]) -> (Vec<Answer>, bool) {
    crate::recorder::install();
    // Only threads still in the list, under its lock, which a thread that
    // ends takes to leave it.
    let present = IN_TONDO.lock().unwrap_or_else(|e| e.into_inner());
    let asked: Vec<&&'static Runner> = runners
        .iter()
        .filter(|&&r| {
            r.inside() && present.iter().any(|&p| std::ptr::eq(p, r)) && !(cfg!(target_os = "macos") && of_c(r))
        })
        .collect();
    for runner in &asked {
        runner.answered.store(0, Ordering::Relaxed);
        runner.asked.store(true, Ordering::Release);
        unsafe { libc::pthread_kill(runner.thread.load(Ordering::SeqCst) as libc::pthread_t, libc::SIGPROF) };
    }
    drop(present);
    let deadline = Instant::now() + Duration::from_millis(100);
    while asked.iter().any(|r| r.asked.load(Ordering::Acquire)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut out = Vec::new();
    let mut silent = false;
    for runner in asked {
        if runner.asked.swap(false, Ordering::AcqRel) {
            silent = true;
            continue;
        }
        let count = runner.answered.load(Ordering::Relaxed);
        let stack = runner.answer[..count].iter().map(|a| a.load(Ordering::Relaxed)).collect();
        out.push((runner.answers_for.load(Ordering::Relaxed), stack, *runner));
    }
    (out, silent)
}

/// Why a stopped world does not say every frame of a task.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Unseen {
    /// It is a call from a thread of C, whose stack's bounds the system did
    /// not tell.
    Bounds,
    /// It is one too, and another thread kept the list that says them.
    Threads,
    /// It is inside more calls of C than are kept.
    Deep,
}

/// The bounds of the stack a task runs on, above its guard: the thread's own
/// for a call of C's that runs there. None for one that never ran.
pub(super) fn bounds_of(task: *mut Task) -> Result<Option<(usize, usize)>, Unseen> {
    let shown = unsafe { &*task };
    match &shown.stack {
        _ if shown.native => call_stack(task).map(Some),
        Some(stack) => Ok(Some((stack.base as usize + GUARD, stack.top() as usize))),
        None => Ok(None),
    }
}

/// Whether the frame at `frame` lies on the stack of those bounds.
pub(super) fn within(frame: usize, (low, high): (usize, usize)) -> bool {
    (low..high).contains(&frame)
}

/// The tasks of `all` that have not ended, by their numbers. One that ended is
/// freed by its worker, in a stopped world too, as it left Tondo code by then:
/// it is told apart while the set is locked, before it leaves it. Where a
/// thread may run, one that has not may end too, and stays only as long as the
/// set is locked.
fn living(all: &All) -> Vec<*mut Task> {
    let mut all: Vec<*mut Task> = all.iter().map(|&t| t as *mut Task).filter(|&t| unsafe { !(*t).finished }).collect();
    all.sort_by_key(|&t| unsafe { (*t).id });
    all
}

/// What says where a task is that did not switch out: the threads that
/// stand still in the middle of one, the calls of C in progress, and the
/// tasks that wait on their thread, each with its frame.
struct Places {
    runners: Vec<&'static Runner>,
    callers: Vec<&'static InC>,
    pinned: Vec<super::Pinned>,
    /// Whether this thread stopped the world. Then the places are all there
    /// are, and a task at none of them has switched out: a thread says its
    /// task's place before it leaves Tondo code (`Runner::task`,
    /// `tondo_rt_foreign_enter`, `wait_pinned`).
    stopped: bool,
}

/// Where a task is that did not switch out.
#[derive(Clone, Copy)]
enum Place {
    /// Its thread stands still in it, at this frame.
    Stands(usize),
    /// In a call of C made in this frame, from this place of its.
    InC(usize, usize),
    /// Waiting on its thread, at this frame.
    Waits(usize),
}

impl Place {
    fn frame(self) -> usize {
        match self {
            Place::Stands(frame) | Place::InC(frame, _) | Place::Waits(frame) => frame,
        }
    }
}

impl Places {
    fn now() -> Places {
        // One lock at a time: the queue's holders take the lists.
        let runners = IN_TONDO.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let callers = CALLERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let pinned = queue().pinned.clone();
        Places { runners, callers, pinned, stopped: stopped_here() }
    }

    /// The thread that stands still with `task`: in the middle of it, or as
    /// it was about to run it, on its own stack.
    fn runner(&self, task: *mut Task) -> Option<&'static Runner> {
        let stands = |r: &&Runner| self.stopped || !r.inside();
        self.runners.iter().copied().find(|r| r.task.load(Ordering::SeqCst) == task && stands(r))
    }

    /// Where `task` is, whose stack has these bounds. It may be at more than
    /// one place, as when it waits or stands still inside a function that C
    /// called back: the innermost, the lowest on its stack, is where it is.
    fn of(&self, task: *mut Task, bounds: (usize, usize)) -> Option<Place> {
        let stands = self.runner(task).map(|runner| Place::Stands(runner.frame.load(Ordering::SeqCst)));
        let called = self.callers.iter().find_map(|caller| caller.calls_on(bounds).next());
        let waits = |pinned: &&super::Pinned| {
            pinned.task == task && (self.stopped || unsafe { (*task).state.load(Ordering::Acquire) } == PINNED)
        };
        let waits = self.pinned.iter().find(waits).map(|pinned| Place::Waits(pinned.frame));
        [stands, called.map(|(frame, from)| Place::InC(frame, from)), waits]
            .into_iter()
            .flatten()
            .filter(|place| within(place.frame(), bounds))
            .min_by_key(|place| place.frame())
    }

    /// Whether a task whose stack has these bounds is inside more calls of C
    /// than are kept.
    fn deep(&self, bounds: (usize, usize)) -> bool {
        self.callers.iter().any(|caller| caller.deeper() && caller.calls_on(bounds).next().is_some())
    }
}

/// The callers on a task's stack from the frame `fp` on, innermost first, as
/// `trace::callers` gives them, through the functions of C that called the
/// program back: C built without frame pointers ends that walk, or takes it
/// past the function that called C, which its thread keeps. A copy that shows
/// values may be made with the threads' list held, which it does not wait
/// for.
pub(crate) fn callers(fp: usize, bounds: (usize, usize)) -> Vec<Caller> {
    let threads = soon(&CALLERS).map_or(Vec::new(), |threads| threads.clone());
    callers_through(&threads, fp, bounds)
}

fn callers_through(threads: &[&InC], fp: usize, bounds: (usize, usize)) -> Vec<Caller> {
    let calls = threads.iter().flat_map(|thread| thread.calls_on(bounds));
    crate::trace::callers(fp, bounds, calls).collect()
}

/// What keeps the other threads from changing the tasks as a snapshot reads
/// them.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Others {
    /// Whoever takes it asked them to stand (`hold_still`), or did not: of a
    /// task that may go on, only what the set's lock keeps is read.
    Asked,
    /// A debugger stopped them all.
    Halted,
    /// Nothing, as at a crash, which waits for nobody: what a parked task holds
    /// and waits for is read as it is, which is better than none.
    Free,
}

/// Every task and where it is, for a dump: best while the world stands
/// still, when each is at a known place; one that runs on is asked with a
/// signal. The running task of this thread, if any, is where `here` says.
pub(crate) fn snapshot(here: Option<Vec<usize>>, others: Others) -> Vec<Shot> {
    // While the others run, a task a worker took off the queue and has not
    // yet run, or one that is parking, is where no runner, queue or wait
    // says, for microseconds unless a busy machine leaves the worker unrun:
    // the snapshot is taken again until no other task is so, a thousand
    // times at most. Counted in tries, not by the clock: a process the
    // system stops meanwhile loses no try, where it would lose the time. In
    // a world this thread stopped no task is so (`Places::stopped`), however
    // late its worker comes.
    let me = unsafe { current().as_ref() }.map(|task| task.id);
    // How long it waits for them is not the program's either.
    let _outside = crate::replay::Outside::enter();
    let mut tries = 0;
    // A thread that does not answer, as one that C keeps from the signal, has a
    // task with no frame in every try, each after the time an answer has, and
    // the others may stand meanwhile. A few times in a row are for one that a
    // busy machine did not run: half a second, and what reading takes.
    const SILENT: u32 = 5;
    let mut silent = 0;
    // Whether the list of the threads may come: a crash waits for it once, and
    // not for each call of C's at each try, as its own thread may hold it.
    let mut comes = true;
    loop {
        let (shots, unanswered) = snapshot_once(here.clone(), others, &mut comes);
        // Bounds that the system does not tell are told at no other try, nor at a
        // crash those in a list that did not come.
        let untold = |shot: &Shot| match shot.unseen {
            Some(Unseen::Bounds) => true,
            Some(Unseen::Threads) => others == Others::Free,
            Some(Unseen::Deep) | None => false,
        };
        let nowhere =
            |shot: &&Shot| shot.state == "runs" && shot.stack.is_empty() && Some(shot.id) != me && !untold(shot);
        let between = shots.iter().any(|shot| nowhere(&shot));
        // macOS asks no thread of C where it is: one of them is waited for as one
        // that does not answer, and only when no other task is left.
        let of_c = cfg!(target_os = "macos") && shots.iter().filter(nowhere).all(|shot| shot.native);
        silent = if unanswered || of_c { silent + 1 } else { 0 };
        tries += 1;
        if !between || tries >= 1000 || silent >= SILENT || stopped_here() {
            return shots;
        }
        std::thread::sleep(std::time::Duration::from_micros(100));
    }
}

/// Every task and where it is, once; and whether a thread did not say where it
/// is when it was asked. `comes` as in `snapshot`.
fn snapshot_once(here: Option<Vec<usize>>, kept: Others, comes: &mut bool) -> (Vec<Shot>, bool) {
    let places = Places::now();
    let held = held_here();
    let me_runner = worker(|w| w.runner.get());
    // In a stopped world none runs to be asked.
    let others: Vec<&Runner> = places
        .runners
        .iter()
        .copied()
        .filter(|r| !places.stopped && Some(*r).map(|r| r as *const Runner) != me_runner.map(|r| r as *const Runner))
        .collect();
    let (answers, unanswered) = ask_where(&others);
    // Whether one runs a task that is not known, asked or come since.
    let unsaid = others.iter().any(|&r| r.inside() && !answers.iter().any(|&(_, _, it)| std::ptr::eq(it, r)));
    let ready: std::collections::BTreeSet<usize> =
        queue().runnable.iter().copied().chain(waiting_next()).chain(waiting_local()).map(|t| t as usize).collect();
    let me = current();
    let mut here = here;
    // While the set is locked no task in it is freed, nor is its stack. What a
    // task waits for takes the set again, and is read after, of those that
    // stay.
    let all = tasks();
    let shots: Vec<(Shot, Option<Blocked>)> = living(&all)
        .into_iter()
        .filter_map(|task| unsafe {
            let known = if (*task).native && !*comes { Err(Unseen::Threads) } else { bounds_of(task) };
            *comes &= kept != Others::Free || known != Err(Unseen::Threads);
            let bounds = known.ok().flatten().unwrap_or((0, 0));
            let place = places.of(task, bounds);
            // A call of C's on its thread's stack that is nowhere there has
            // not begun, or has ended and is being freed.
            if places.stopped && place.is_none() && (*task).native && known.is_ok() && task != me {
                return None;
            }
            let unseen = known.err().or(places.deep(bounds).then_some(Unseen::Deep));
            let walk = |frame| callers_through(&places.callers, frame, bounds).into_iter().map(|caller| caller.address);
            let shown = &*task;
            let answered = answers.iter().find(|(t, ..)| *t == task);
            let runner = match task == me {
                true => worker(|w| w.runner.get()),
                false => places.runner(task).or(answered.map(|&(_, _, runner)| runner)),
            };
            let taken = task != me && runner.is_some() && answered.is_none();
            let runner = runner.map_or(0, |runner| runner as *const Runner as usize);
            let (state, stack): (&str, Vec<usize>) = if task == me {
                ("runs", here.take().unwrap_or_default())
            } else if let Some(Place::Stands(frame)) = place {
                ("runs", walk(frame).collect())
            } else if let Some((_, stack, _)) = answered {
                ("runs", stack.clone())
            } else if let Some(Place::InC(frame, from)) = place {
                ("in C", std::iter::once(from).chain(walk(frame)).collect())
            } else if let Some(Place::Waits(frame)) = place {
                ("waits", walk(frame).collect())
            } else {
                match shown.state.load(Ordering::Acquire) {
                    // A call of C's whose stack's bounds the system did not
                    // tell.
                    _ if shown.native => ("runs", Vec::new()),
                    PARKED => ("waits", parked_walk(task).collect()),
                    // Its worker has not said yet that it waits.
                    PARKING if places.stopped => ("waits", parked_walk(task).collect()),
                    // Where it switched out, or nowhere yet if it never ran:
                    // in a queue, or taken from one by a worker that has not
                    // run it yet.
                    _ if places.stopped || taken || ready.contains(&(task as usize)) => {
                        ("ready", parked_walk(task).collect())
                    }
                    _ => ("runs", Vec::new()),
                }
            };
            // What says that no thread runs it, nor will while the others are
            // held: one that calls C may be back in Tondo, in a function that
            // C called, on a thread that did not say so.
            let out = || {
                shown.state.load(Ordering::Acquire) == PARKED
                    || ready.contains(&(task as usize))
                    || places.runner(task).is_some()
                    || match place {
                        Some(Place::Stands(_) | Place::Waits(_)) => true,
                        Some(Place::InC(..)) => answered.is_none() && !unsaid,
                        None => false,
                    }
            };
            let still = task == me
                || places.stopped
                || match kept {
                    Others::Asked => held && out(),
                    Others::Halted => true,
                    Others::Free => out(),
                };
            let locks = match still {
                true => crate::sync::locks_of(shown),
                false => Vec::new(),
            };
            let locks =
                locks.iter().map(|&(_, _, at)| String::from_utf8_lossy(crate::str_bytes(&at)).into_owned()).collect();
            let shot = Shot {
                id: shown.id,
                main: shown.main,
                native: shown.native,
                state,
                runner,
                stack,
                unseen,
                spawned: shown.origin.map(|o| o.frames().to_vec()).unwrap_or_default(),
                locks,
                cancelled: shown.cancelled.load(Ordering::Relaxed),
                cleans: cancel::in_cleanup(Some(shown)),
                request: crate::diagnostics::flight_text(shown.flight),
                still,
                wait: None,
                woken: woken(shown),
                wakes: if tools::listens(tools::WAKES) { super::wakes::of(shown.id) } else { Vec::new() },
            };
            Some((shot, blocked_on(shown).filter(|_| still)))
        })
        .collect();
    drop(all);
    let waits = |id: u64, (kind, object, since): Blocked| {
        let (text, on) = crate::debugger::waits_on(kind, object)?;
        // With nobody held, as at a crash, it may have gone on meanwhile, and
        // this is of no wait of its.
        let same = held || with_id(id, blocked_on).flatten() == Some((kind, object, since));
        same.then(|| (text, on, object, millis().saturating_sub(since)))
    };
    let waited = |(shot, on): (Shot, Option<_>)| Shot { wait: on.and_then(|on| waits(shot.id, on)), ..shot };
    (shots.into_iter().map(waited).collect(), unanswered)
}

/// What a task is blocked on, its kind and the object, and since when.
type Blocked = (u8, usize, u64);

fn blocked_on(task: &Task) -> Option<Blocked> {
    let kind = task.blocked_kind.load(Ordering::Acquire);
    (kind != 0).then(|| (kind, task.blocked.load(Ordering::Relaxed), task.blocked_since.load(Ordering::Relaxed)))
}

/// Whether an operation claimed the wait `task` is parked in, when it is.
fn woken(task: &Task) -> Option<bool> {
    // A dump of a crash may come while this thread holds the lock: it then
    // says nothing of the wait, rather than wait for itself.
    let mut tries = 0;
    while task.waiting_lock.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        tries += 1;
        if tries == 10_000 {
            return None;
        }
        std::hint::spin_loop();
    }
    // The task holds its wait until it clears this, under the same lock.
    let woken = unsafe { task.waiting.as_ref() }.map(|wait| wait.index() != NONE);
    unlock(&task.waiting_lock);
    woken
}

/// Each task's number and the part of its stack in use, for a dump that
/// looks for the objects it points to: from where a task that switched
/// out saved its registers, or all of it for one that runs.
pub(crate) fn stacks() -> Vec<(u64, usize, usize)> {
    let mut out = Vec::new();
    let all = tasks();
    for task in living(&all) {
        unsafe {
            let Some(stack) = (*task).stack.as_ref() else { continue };
            let (low, high) = (stack.base as usize + GUARD, stack.top() as usize);
            let parked = (*task).state.load(Ordering::Acquire) == PARKED;
            let low = if parked { ((*task).sp as usize).clamp(low, high) } else { low };
            out.push(((*task).id, low, high));
        }
    }
    out
}

/// The stack of a task that switched out, from the frame pointer it saved.
pub(super) unsafe fn parked_walk(task: *mut Task) -> crate::trace::Walk {
    match unsafe { switched_out(task) } {
        Some((fp, bounds)) => crate::trace::walk(fp, bounds),
        None => crate::trace::walk(0, (0, 0)),
    }
}

/// The frame pointer a task that switched out saved, and its stack's
/// bounds.
pub(super) unsafe fn switched_out(task: *mut Task) -> Option<(usize, (usize, usize))> {
    unsafe {
        let stack = (*task).stack.as_ref()?;
        let bounds = (stack.base as usize + GUARD, stack.top() as usize);
        let sp = (*task).sp as *const usize;
        #[cfg(target_arch = "x86_64")]
        let fp = *sp.add(5);
        #[cfg(target_arch = "aarch64")]
        let fp = *sp.add(10);
        Some((fp, bounds))
    }
}

/// The callee-saved registers `switch` left on the stack of a task, and
/// where it will go on.
pub(super) unsafe fn switched_registers(task: *mut Task) -> crate::unwinding::Switched {
    let mut registers = [None; 32];
    unsafe {
        let sp = (*task).sp as *const usize;
        #[cfg(target_arch = "x86_64")]
        {
            for (slot, register) in [15, 14, 13, 12, 3].into_iter().enumerate() {
                registers[register] = Some(*sp.add(slot));
            }
            (registers, *sp.add(6))
        }
        #[cfg(target_arch = "aarch64")]
        {
            for slot in 0..10 {
                registers[19 + slot] = Some(*sp.add(slot));
            }
            (registers, *sp.add(11))
        }
    }
}

/// A task's id, its frame pointer, its stack, and what `switch` left.
pub(crate) type Standing = (u64, usize, (usize, usize), Option<crate::unwinding::Switched>);

/// The tasks that are not running on this thread, each where it stands:
/// its id, the frame pointer of the place it stopped in, its stack, and
/// for one switched out, its registers and where it goes on.
pub(crate) fn standing() -> Vec<Standing> {
    let places = Places::now();
    let me = current();
    let mut out = Vec::new();
    let all = tasks();
    for task in living(&all).into_iter().filter(|&task| task != me && unsafe { !(*task).native }) {
        let Ok(Some(bounds)) = bounds_of(task) else { continue };
        let (frame, saved) = match places.of(task, bounds) {
            Some(place) => (place.frame(), None),
            None => match unsafe { switched_out(task) } {
                Some((frame, _)) => (frame, Some(unsafe { switched_registers(task) })),
                None => continue,
            },
        };
        out.push((unsafe { (*task).id }, frame, bounds, saved));
    }
    out
}

/// Where the task `id` was spawned, the return addresses of each spawn,
/// innermost first, then where its spawner was, and on.
pub(crate) fn spawned_at(id: u64) -> Vec<usize> {
    let mut out = Vec::new();
    let mut origin = with_id(id, |task| task.origin).flatten();
    while let Some(Origin::Spawned { parent, .. }) = origin {
        out.extend_from_slice(origin.map_or(&[][..], |o| o.frames()));
        origin = *parent;
    }
    out
}

/// What a task is blocked on (`Task::blocked_kind`).
pub(crate) const LOCK: u8 = 1;
pub(crate) const RECEIVING: u8 = 2;
pub(crate) const SENDING: u8 = 3;
pub(crate) const JOIN: u8 = 4;
pub(crate) const PLACE: u8 = 5;
/// The first of several operations, which its object counts by kind
/// (`channels::counted`).
pub(crate) const SELECT: u8 = 6;
/// Every task of a group, and the next of one to end.
pub(crate) const GROUP: u8 = 7;
pub(crate) const GROUP_NEXT: u8 = 8;
pub(crate) const PERMIT: u8 = 9;
pub(crate) const BARRIER: u8 = 10;
/// A change of a cell's value, in `updateWhen`.
pub(crate) const CHANGE: u8 = 11;
/// The initial value of a field of a context, which another task computes.
pub(crate) const INITIAL: u8 = 12;
/// A turn at a reader or a writer of a format (`sync::TaskLock`).
pub(crate) const TURN: u8 = 13;
/// Work on a thread of the host that ends with the wait, as a process's
/// (`io::host_cancellable`): nothing of the program's, so it is shown as a
/// wait for time or input, and only a live build's reload asks for it.
pub(super) const HOST: u8 = 14;

/// Waits with `wait`, by `block`, for what `HOST` is.
pub(crate) fn blocked_on_host(wait: &Wait, block: impl FnOnce() -> usize) -> usize {
    // The task may go on on another thread, whose current one is not asked.
    let task = unsafe { &*wait.task };
    task.blocked_kind.store(HOST, Ordering::Release);
    let fired = block();
    task.blocked_kind.store(0, Ordering::Release);
    fired
}

/// Blocks the running task as `block` does, on `object` of the kind
/// `kind`, which the debugger shows while it waits.
pub(crate) fn blocked_in(kind: u8, object: usize, block: impl FnOnce() -> usize) -> usize {
    let task = current();
    let since = tools::waiting();
    if let Some(task) = unsafe { task.as_ref() } {
        task.blocked_since.store(millis(), Ordering::Relaxed);
        task.blocked.store(object, Ordering::Relaxed);
        task.blocked_kind.store(kind, Ordering::Release);
    }
    let fired = block();
    if let Some(task) = unsafe { task.as_ref() } {
        tools::waited(task.id, since);
        task.blocked_kind.store(0, Ordering::Release);
    }
    fired
}

/// The milliseconds from which a dump's events keep a wait.
pub(super) const LONG_WAIT: u128 = 100;

/// Milliseconds of a clock the system advances a tick at a time, which
/// costs less to read than the exact one: enough to say how long a task has
/// been blocked, read at every wait.
pub(super) fn millis() -> u64 {
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW_APPROX;
    #[cfg(not(target_os = "macos"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_COARSE;
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(CLOCK, &mut time) };
    time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000
}

/// How long the task `id` has been blocked, in milliseconds.
pub(crate) fn blocked_for(id: u64) -> u64 {
    let since = with_id(id, |task| task.blocked_since.load(Ordering::Relaxed));
    since.map_or(0, |since| millis().saturating_sub(since))
}

/// What the task `id` is blocked on: its kind and the object.
pub(crate) fn blocked_of(id: u64) -> Option<(u8, usize)> {
    with_id(id, blocked_on).flatten().map(|(kind, object, _)| (kind, object))
}

/// The tasks that hold the lock `object`, whether exclusively, and where
/// they took it. The lock does not say who reads it: their own lists do, which
/// change as they run, so with `readers` those are given that wait or stand
/// still, where nothing lets them go on meanwhile.
pub(crate) fn holders(object: usize, readers: bool) -> Vec<(u64, bool, String)> {
    let (owner, taken) = crate::sync::owner(object);
    let places = Places::now();
    let (me, stopped) = (current(), stopped_here());
    let mut out = Vec::new();
    let mut holds = |task: &Task, exclusive, at: *const crate::Str| {
        out.push((task.id, exclusive, String::from_utf8_lossy(unsafe { crate::str_bytes(&at) }).into_owned()));
    };
    // While the set is locked no task in it is freed.
    let all = tasks();
    for task in all.iter().map(|&t| t as *mut Task) {
        let shown = unsafe { &*task };
        let waits = || matches!(shown.state.load(Ordering::Acquire), PARKED | PINNED) || places.runner(task).is_some();
        if task as usize == owner {
            holds(shown, true, taken);
        } else if task == me || readers && (stopped || waits()) {
            for &(_, exclusive, at) in shown.held.iter().filter(|&&(held, ..)| held == object) {
                holds(shown, exclusive, at);
            }
        }
    }
    out
}

/// The task whose end the join `object` waits for.
pub(crate) fn joined(object: usize) -> Option<u64> {
    // While the set is locked no task in it is freed.
    let all = tasks();
    all.iter().map(|&t| unsafe { &*(t as *const Task) }).find(|t| t.join as usize == object).map(|t| t.id)
}

/// The tasks of the group `object` that have not ended.
pub(crate) fn grouped(object: usize) -> Vec<u64> {
    // A task holds its join for as long as it is among these.
    let all = tasks();
    let joins = all.iter().map(|&t| unsafe { ((*(t as *mut Task)).id, (*(t as *mut Task)).join.as_ref()) });
    let mut out: Vec<u64> = joins
        .filter(|(_, join)| join.is_some_and(|j| j.group as usize == object && !j.done))
        .map(|(id, _)| id)
        .collect();
    out.sort_unstable();
    out
}

/// How many values the channel `object` holds, and how many it takes,
/// `None` when unbounded.
pub(crate) fn channel_fill(object: usize) -> (usize, Option<usize>) {
    let channel = unsafe { &*(object as *const ChannelObject) };
    (channel.count, (channel.capacity != usize::MAX).then_some(channel.capacity))
}

/// A task that stays on its thread: its number, `in a call of C` or `waits`,
/// its frame, where in it it called C or 0, and its stack's bounds.
pub(crate) type Staying = (u64, &'static str, usize, usize, (usize, usize));

/// The tasks that stay on their thread and run no line of Tondo, for the
/// debugger to show where each is: inside a call of C until it returns, or
/// waiting in a function C called back.
pub(crate) fn staying() -> Vec<Staying> {
    let places = Places::now();
    // While the set is locked no task in it is freed.
    let all = tasks();
    let mut out = Vec::new();
    for task in all.iter().map(|&t| t as *mut Task) {
        let Some(stack) = (unsafe { (*task).stack.as_ref() }) else { continue };
        let bounds = (stack.base as usize + GUARD, stack.top() as usize);
        let (why, frame, called) = match places.of(task, bounds) {
            Some(Place::InC(frame, called)) => ("in a call of C", frame, called),
            Some(Place::Waits(frame)) => ("waits", frame, 0),
            Some(Place::Stands(_)) | None => continue,
        };
        out.push((unsafe { (*task).id }, why, frame, called, bounds));
    }
    out.sort_by_key(|(id, ..)| *id);
    out
}

/// The tasks switched out that wait, or are ready to run again: each
/// one's number, which of the two, the frame pointer it saved and its
/// stack's bounds, for the debugger to show where each is.
pub(crate) fn waiting() -> Vec<(u64, &'static str, usize, (usize, usize))> {
    let ready: std::collections::BTreeSet<usize> =
        queue().runnable.iter().copied().chain(waiting_next()).chain(waiting_local()).map(|t| t as usize).collect();
    // While the set is locked no task in it is freed.
    let all = tasks();
    let mut out = Vec::new();
    for task in all.iter().map(|&t| t as *mut Task) {
        let state = match unsafe { (*task).state.load(Ordering::Acquire) } {
            PARKED => "waits",
            _ if ready.contains(&(task as usize)) => "ready",
            _ => continue,
        };
        if let Some((fp, bounds)) = unsafe { switched_out(task) } {
            out.push((unsafe { (*task).id }, state, fp, bounds));
        }
    }
    out.sort_by_key(|(id, ..)| *id);
    out
}

/// What a dump calls the lock at `address` that `copy_locks` did not get.
pub(crate) fn lock_name(address: usize) -> String {
    lock_named(address).unwrap_or_else(|| format!("the lock at {address:#x}"))
}

/// The scheduler's queue held, as by a thread that faults with it.
#[cfg(test)]
pub(crate) fn hold_queue() -> impl Sized {
    queue()
}

/// The list of what each thread keeps held, as by a thread that faults with it.
#[cfg(test)]
pub(crate) fn hold_threads() -> impl Sized {
    super::threads::EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// A task that no thread, queue nor wait has at any look, as each is for a
/// moment between two of them, for a test in a process of its own.
#[cfg(test)]
pub(crate) fn a_task_in_no_place() -> usize {
    use std::ptr::{null, null_mut};
    super::new_task(null_mut(), None, null_mut(), null(), super::ResultKind::Nothing, null_mut(), null_mut(), None)
        as usize
}

/// That task ended.
#[cfg(test)]
pub(crate) fn it_ended(task: usize) {
    super::registry::unregister(task as *mut super::Task);
    drop(unsafe { Box::from_raw(task as *mut super::Task) });
}

/// The runtime's lock at `address`, of those a copy of the process may wait
/// for (`crate::debugger::copy`): those `copy_locks` takes.
pub(crate) fn lock_named(address: usize) -> Option<String> {
    fn at<T>(lock: &'static T, address: usize) -> bool {
        let start = lock as *const T as usize;
        (start..start + std::mem::size_of::<T>()).contains(&address)
    }
    if at(&IN_TONDO, address) {
        return Some("the list of the threads that run Tondo code (IN_TONDO)".to_string());
    }
    if at(&CALLERS, address) {
        return Some("the list of the threads in calls of C (CALLERS)".to_string());
    }
    if at(&QUEUE, address) {
        return Some("the scheduler's queue (QUEUE)".to_string());
    }
    if let Some(shard) = TASKS.iter().position(|shard| at(shard, address)) {
        return Some(format!("shard {shard} of the list of the tasks (TASKS)"));
    }
    if let Some(slot) = crate::strings::POSITIONS.iter().position(|slot| at(slot, address)) {
        return Some(format!("slot {slot} of the positions of long texts (POSITIONS)"));
    }
    if let Some(shard) = crate::heap::objects_shard_at(address) {
        return Some(format!("shard {shard} of the objects a debug build follows (OBJECTS)"));
    }
    (address == crate::regions::shared_lock())
        .then(|| "the list of the chunks the threads share for regions (FREE)".to_string())
}

/// The locks the copy that reads a dump's values may take, held across
/// its making so that it finds them free, as `fork_copy` holds its own:
/// the lists and the scheduler's queue, which `standing` takes before the
/// copy's first line, and what a free or an allocation of the copy takes,
/// the positions of long texts, the objects a debug build follows and the
/// chunks the threads share for regions. Each is let go on both sides. All come within one wait,
/// `within`, as nothing on a crash's path waits for a lock without a
/// deadline; one that another thread keeps past it makes no copy, which
/// would wait for it forever, and its address says which, to be named
/// once all are let go.
///
/// In the order the runtime takes them elsewhere, so that holding some
/// while waiting for the next closes no ring with another thread: the
/// tasks' shards first, which `cancel_by_id` and `abandon` hold as they
/// take the scheduler's queue; then the queue; then the lists of the threads
/// that run Tondo code and of those in calls of C, which the queue's holders
/// take (`fork_copy`, the checker's look), and whose own holders take neither
/// a shard nor the queue; then what a free or an allocation takes, which a
/// holder of any of those may do. In arrays, as an allocation while a
/// shard of the objects is held could want to track itself in it.
///
/// The lists and the queue only with `lists`: a logpoint's copy shows its own
/// frame alone, and takes what a free or an allocation takes, not those.
pub(crate) fn copy_locks(within: Duration, lists: bool) -> Result<impl Sized, usize> {
    // A `Mutex` that makes its lock the first time it is taken, as on
    // macOS, allocates at its first try here, and the heap of a debug build
    // would follow that allocation in a shard of the objects, which it
    // takes with no deadline while the lists are held: it follows nothing
    // this thread allocates meanwhile, which is one line where taking each
    // lock once before the first would be a loop over all of them.
    let _quiet = crate::heap::Quiet::enter();
    let waiting = Waiting::Until(Instant::now() + within);
    let lists = if lists { Some(tasks_held(waiting)?) } else { None };
    let positions = crate::strings::positions_held(waiting)?;
    let objects = match crate::heap::tracks_objects() {
        true => Some(crate::heap::objects_held(waiting)?),
        false => None,
    };
    let chunks = crate::regions::shared_held(waiting)?;
    Ok((lists, positions, objects, chunks))
}

/// The locks the tasks are read with, in `copy_locks`'s order, or the
/// address of the one that did not come within `waiting`.
fn tasks_held(waiting: Waiting) -> Result<impl Sized, usize> {
    fn held<T>(lock: &'static Mutex<T>, waiting: Waiting) -> Result<MutexGuard<'static, T>, usize> {
        held_within(lock, waiting).ok_or(lock as *const Mutex<T> as usize)
    }
    let mut shards: [Option<MutexGuard<'static, Tasks>>; SHARDS] = [const { None }; SHARDS];
    for (slot, shard) in shards.iter_mut().zip(&TASKS) {
        *slot = Some(held(&shard.0, waiting)?);
    }
    Ok((shards, held(&QUEUE, waiting)?, held(&IN_TONDO, waiting)?, held(&CALLERS, waiting)?))
}

/// Whether the locks the tasks are read with, or else those of the objects a
/// debug build follows, come `within` that time: the address of the one that
/// did not. A thread that faulted asks before it takes them with no deadline,
/// as it may hold one itself. Such a lock is busy at every look, and one that
/// others take in turns, however many they are, is free at some.
pub(crate) fn come(within: Duration, objects: bool) -> Result<(), usize> {
    let _quiet = crate::heap::Quiet::enter();
    let waiting = Waiting::Until(Instant::now() + within);
    match objects {
        true => crate::heap::objects_held(waiting).map(drop),
        false => tasks_held(waiting).map(drop),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `copy` names while another thread keeps a lock it takes late:
    /// another test may keep one of `earlier`, those the copy takes before
    /// it, a moment longer than so short a wait, as a thread that keeps
    /// IN_TONDO and is put off its processor on a busy machine, and a copy
    /// that names one of them is made again, for up to ten seconds. Any
    /// other it names is wrong at once: the copy never reaches a lock after
    /// the one it waited for in vain.
    fn named_while_kept(
        copy: impl Fn() -> Result<(), Option<String>>,
        earlier: &[String],
    ) -> Result<(), Option<String>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let named = copy();
            if !matches!(&named, Err(Some(other)) if earlier.contains(other)) || Instant::now() >= deadline {
                return named;
            }
        }
    }

    /// The names a copy gives `locks`.
    fn names<T: 'static>(locks: impl IntoIterator<Item = &'static T>) -> Vec<String> {
        locks.into_iter().filter_map(|lock| lock_named(lock as *const T as usize)).collect()
    }

    /// The locks a dump's copy takes wait for one another thread keeps, and
    /// come once it lets go; one kept past their wait makes no copy, and is
    /// named; and what was taken before it is let go. The one kept to be
    /// named is the first the copy takes, so that no other test of the
    /// runtime, which take the others too, can be named instead.
    #[test]
    fn a_lock_kept_past_the_copys_wait_is_named() {
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // Whether the copy's locks come within `within` while another thread
        // keeps the first, which it lets go once they came or not when
        // `after`, and otherwise once the copy's thread is seen waiting for
        // it: what they gave, with whether they answered after it let go.
        // Only Linux says a thread waits, as asleep between its tries, as
        // nothing else on its way sleeps: elsewhere the lock is let go at
        // once, and the half holds only that the copy's locks come after.
        fn kept(within: Duration, after: bool) -> (Result<(), usize>, bool) {
            let (taken, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
            let holder = std::thread::spawn(move || {
                let held = TASKS[0].0.lock().unwrap_or_else(|e| e.into_inner());
                taken.0.send(()).unwrap();
                let _ = go.1.recv();
                let at = Instant::now();
                drop(held);
                at
            });
            taken.1.recv().unwrap();
            let running = std::sync::mpsc::channel();
            let copier = std::thread::spawn(move || {
                #[cfg(target_os = "linux")]
                running.0.send(unsafe { libc::syscall(libc::SYS_gettid) } as i32).unwrap();
                #[cfg(not(target_os = "linux"))]
                running.0.send(0).unwrap();
                let got = copy_locks(within, true);
                (Instant::now(), got.map(drop))
            });
            let thread = running.1.recv().unwrap();
            if !after {
                let deadline = Instant::now() + Duration::from_secs(10);
                while cfg!(target_os = "linux")
                    && crate::diagnostics::copy_state(thread).0 != Some('S')
                    && Instant::now() < deadline
                {
                    std::thread::yield_now();
                }
                go.0.send(()).unwrap();
            }
            let (answered, got) = copier.join().unwrap();
            let _ = go.0.send(());
            let let_go = holder.join().unwrap();
            (got, answered >= let_go)
        }
        assert_eq!(kept(Duration::from_secs(10), false), (Ok(()), true));
        let (got, _) = kept(Duration::from_millis(50), true);
        assert_eq!(got.map_err(lock_named), Err(Some("shard 0 of the list of the tasks (TASKS)".to_string())));
        // Kept past their wait, a lock the copy takes late: those taken
        // before it are let go, which a wait longer than any other test
        // keeps them shows, as one held for ever would not come.
        let late = &crate::strings::POSITIONS[crate::strings::POSITION_SLOTS - 1];
        let (taken, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let holder = std::thread::spawn(move || {
            let _held = late.lock().unwrap_or_else(|e| e.into_inner());
            taken.0.send(()).unwrap();
            let _ = go.1.recv();
        });
        taken.1.recv().unwrap();
        let last = crate::strings::POSITION_SLOTS - 1;
        let named = format!("slot {last} of the positions of long texts (POSITIONS)");
        let copy = || copy_locks(Duration::from_millis(50), true).map(drop).map_err(lock_named);
        let positions = &crate::strings::POSITIONS[..last];
        let earlier =
            [names(&TASKS), names([&QUEUE]), names([&IN_TONDO]), names([&CALLERS]), names(positions)].concat();
        assert_eq!(named_while_kept(copy, &earlier), Err(Some(named.clone())));
        let waiting = Waiting::Until(Instant::now() + Duration::from_secs(10));
        for shard in &TASKS {
            assert!(held_within(&shard.0, waiting).is_some(), "a shard of the tasks stayed held");
        }
        assert!(held_within(&QUEUE, waiting).is_some(), "QUEUE stayed held");
        assert!(held_within(&IN_TONDO, waiting).is_some(), "IN_TONDO stayed held");
        assert!(held_within(&CALLERS, waiting).is_some(), "CALLERS stayed held");
        for slot in &crate::strings::POSITIONS[..crate::strings::POSITION_SLOTS - 1] {
            assert!(held_within(slot, waiting).is_some(), "a slot of the positions stayed held");
        }
        go.0.send(()).unwrap();
        holder.join().unwrap();
    }

    /// `standing` takes the scheduler's queue in a dump's copy, as programs
    /// hold it at every moment: held by another thread as the copy is made, it
    /// would stay so in the copy, with nobody to let it go.
    #[test]
    fn a_dumps_copy_holds_the_scheduler_s_queue() {
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (taken, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let holder = std::thread::spawn(move || {
            let _held = queue();
            taken.0.send(()).unwrap();
            let _ = go.1.recv();
        });
        taken.1.recv().unwrap();
        let copy = || copy_locks(Duration::from_millis(50), true).map(drop).map_err(lock_named);
        let named = named_while_kept(copy, &names(&TASKS));
        go.0.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(named, Err(Some("the scheduler's queue (QUEUE)".to_string())));
    }

    /// A call of a thread of C whose stack is not known says why: the system
    /// did not tell, or another thread kept the list, which is over soon.
    #[test]
    fn a_stack_not_known_says_why() {
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // Never read as a task: only its address is.
        let call = std::ptr::without_provenance_mut::<Task>(0x1000);
        assert_eq!(call_stack(call), Err(Unseen::Bounds));
        let _held = super::super::threads::EVERY_KEPT.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(call_stack(call), Err(Unseen::Threads));
    }

    /// A logpoint's copy takes none of the lists, which another thread may
    /// keep the while, and what a free takes as a dump's copy does: one of
    /// those kept past the wait makes no copy, rather than a copy that would
    /// wait for it, and the program's thread with it, until its deadline.
    /// The objects' shards are taken only where a debug build follows the
    /// objects, which no test of this binary does, as it would change what
    /// every other test allocates: `every_object_of_a_debug_build`, of
    /// tondo's tests of `observe`, dumps such a build, whose copy takes them.
    #[test]
    fn a_logpoints_copy_takes_what_a_free_takes_and_none_of_the_lists() {
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // What the locks of a logpoint's copy give within `within` while
        // another thread keeps what `hold` takes throughout: the name of the
        // one that did not come, with `earlier`, those the copy takes before
        // it, when the wait is short.
        fn while_kept<G>(
            hold: impl FnOnce() -> G + Send + 'static,
            within: Duration,
            earlier: Option<&[String]>,
        ) -> Result<(), Option<String>> {
            let (taken, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
            let holder = std::thread::spawn(move || {
                let _held = hold();
                taken.0.send(()).unwrap();
                let _ = go.1.recv();
            });
            taken.1.recv().unwrap();
            let copy = || copy_locks(within, false).map(drop).map_err(lock_named);
            let got = earlier.map_or_else(copy, |earlier| named_while_kept(copy, earlier));
            go.0.send(()).unwrap();
            holder.join().unwrap();
            got
        }
        let long = Duration::from_secs(10);
        let in_tondo = || IN_TONDO.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(while_kept(in_tondo, long, None), Ok(()), "a logpoint's copy waited for IN_TONDO");
        let callers = || CALLERS.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(while_kept(callers, long, None), Ok(()), "a logpoint's copy waited for CALLERS");
        let shard = || TASKS[1].0.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(while_kept(shard, long, None), Ok(()), "a logpoint's copy waited for a shard of the tasks");
        let short = Duration::from_millis(50);
        let slot = crate::strings::POSITION_SLOTS - 2;
        let named = format!("slot {slot} of the positions of long texts (POSITIONS)");
        let position = move || crate::strings::POSITIONS[slot].lock().unwrap_or_else(|e| e.into_inner());
        let earlier = names(&crate::strings::POSITIONS[..slot]);
        assert_eq!(while_kept(position, short, Some(&earlier)), Err(Some(named.clone())));
        // Before the chunks, every slot of the positions; and the objects'
        // shards, which no copy of this binary takes.
        let named = "the list of the chunks the threads share for regions (FREE)";
        let chunks = || crate::regions::shared_held(Waiting::Each).expect("the chunks' lock");
        let earlier = names(&crate::strings::POSITIONS);
        assert_eq!(while_kept(chunks, short, Some(&earlier)), Err(Some(named.to_string())));
    }

    /// The system's word for a wait on one of the runtime's locks names it,
    /// at whatever place inside the lock its word lies.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_wait_on_a_lock_of_the_runtime_names_it() {
        let line = |at: usize| format!("{} {at:#x} 0x80 0x2 0x0 0x0 0x0 0x7ffc 0x7f00", libc::SYS_futex);
        let said = |at: usize| crate::diagnostics::waited_on(&line(at)).unwrap_or_default();
        // The first place of a lock and its last.
        fn ends<T>(lock: &T) -> [usize; 2] {
            let start = lock as *const T as usize;
            [start, start + std::mem::size_of::<T>() - 1]
        }
        for at in ends(&QUEUE) {
            assert!(said(at).starts_with("the scheduler's queue (QUEUE), which another thread held"), "{at:#x}");
        }
        for at in ends(&IN_TONDO) {
            assert!(said(at).contains("(IN_TONDO)"), "{at:#x}");
        }
        for at in ends(&TASKS[3]) {
            assert!(said(at).starts_with("shard 3 of the list of the tasks (TASKS)"), "{at:#x}");
        }
        for at in ends(&crate::strings::POSITIONS[2]) {
            assert!(said(at).starts_with("slot 2 of the positions of long texts (POSITIONS)"), "{at:#x}");
        }
        // The chunks' lock spins, and is waited for as one that runs.
        assert_eq!(
            lock_named(crate::regions::shared_lock()).as_deref(),
            Some("the list of the chunks the threads share for regions (FREE)")
        );
    }

    /// A copy of the process made while another thread held one of the
    /// runtime's locks waits for it forever, as a dump's copy can: what
    /// the parent reads of it names that lock.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_that_waits_for_a_lock_held_as_it_was_made_names_it() {
        // Ended and reaped however the test ends: a child left behind stays
        // where the tests run as the first process, as in CI's musl job.
        // Never a pid of 0 or less, which `kill` takes for a whole group of
        // processes, or for every process of the user.
        struct Copy(i32);
        impl Drop for Copy {
            fn drop(&mut self) {
                if self.0 > 0 {
                    unsafe {
                        libc::kill(self.0, libc::SIGKILL);
                        libc::waitpid(self.0, &mut 0, 0);
                    }
                }
            }
        }
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (taken, held) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let holder = std::thread::spawn(move || {
            let _held = CALLERS.lock().unwrap_or_else(|e| e.into_inner());
            taken.0.send(()).unwrap();
            let _ = held.1.recv();
        });
        taken.1.recv().unwrap();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            drop(CALLERS.lock());
            unsafe { libc::_exit(0) };
        }
        assert!(pid > 0, "no copy was made: {}", std::io::Error::last_os_error());
        let copy = Copy(pid);
        // The system tells the call it waits in only to a process allowed
        // to trace it, which a container's rules may refuse; and under an
        // emulator, as qemu's in the Nightly, it tells the emulator's calls.
        let told = std::fs::read_to_string(format!("/proc/{pid}/syscall")).is_ok()
            && std::fs::read_link(format!("/proc/{pid}/exe"))
                .is_ok_and(|exe| std::env::current_exe().is_ok_and(|this| exe == this));
        let named = |state: &crate::diagnostics::CopyState| {
            state
                .2
                .as_deref()
                .is_some_and(|waiting| waiting.starts_with("the list of the threads in calls of C (CALLERS), which"))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut state = crate::diagnostics::copy_state(pid);
        while !(state.0 == Some('S') && (!told || named(&state))) && Instant::now() < deadline {
            std::thread::yield_now();
            state = crate::diagnostics::copy_state(pid);
        }
        drop(copy);
        held.0.send(()).unwrap();
        holder.join().unwrap();
        let what = if told { "asleep on CALLERS" } else { "asleep (the system does not tell its call here)" };
        assert!(state.0 == Some('S') && (!told || named(&state)), "the copy was not {what} within 10 s: {state:?}");
        assert!(state.1.is_some(), "no processor time read: {state:?}");
        if !told {
            eprintln!("the call the copy waits in is not told here: its state alone was checked");
        }
    }
}
