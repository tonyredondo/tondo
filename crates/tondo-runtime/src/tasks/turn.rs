//! Who runs the program where one thread at a time does: in the order of a
//! seed, a recording and its replay (`exploring`). A task that waits with
//! frames of C on its stack keeps its thread, so another works in its place,
//! and a thread of C may call the program at any time. The turn has one owner,
//! which alone runs tasks and looks for one, but for the first stretch of a
//! call of a thread of C, until it first waits
//! (testing/models/tests/turn.to). A plain run never comes here.

use super::work::Until;
use super::*;

/// The owner is away: in C, past the end of the program, or not there yet, as
/// in a library. Who counts itself in `WANTED` may then take the turn.
const AWAY: u64 = 1;

/// The owner's number, shifted by one, and `AWAY`. The owner changes it as it
/// likes while it is not away, and otherwise anybody with an exchange.
static TURN: AtomicU64 = AtomicU64::new(AWAY);

/// How many want the turn, of an owner that is away too: the calls of threads
/// of C that wait, the threads back from C that found it taken, and one that
/// ends the program or a library. Counted before `TURN` is read, as `AWAY` is
/// set before this is. With none, nothing runs while the program is in C, and
/// the order is the program's alone.
static WANTED: AtomicUsize = AtomicUsize::new(0);

/// Set where one thread at a time runs the program: what a call of C asks as
/// it returns, in every run.
static ONE: AtomicBool = AtomicBool::new(false);

/// The threads that worked for another's task end: the library stops.
static ENDS: AtomicBool = AtomicBool::new(false);

/// Those that wait for the turn, under the queue's lock, but for the tasks
/// that wait below C (`Queue::pinned`).
pub(super) struct Asks {
    /// The worker's own thread, in its loop.
    worker: Option<u64>,
    /// Those that worked in another's place, in their loops.
    spares: Vec<u64>,
    /// Back from C.
    back: VecDeque<u64>,
    /// The last look gave the turn to who was owed it: a task of the queue
    /// comes first at the next, or two tasks below C that wake each other
    /// would starve them.
    gave: bool,
}

impl Asks {
    pub(super) const fn new() -> Asks {
        Asks { worker: None, spares: Vec::new(), back: VecDeque::new(), gave: false }
    }
}

/// What a look for a task does first.
pub(super) enum Look {
    /// It looks for one.
    On(MutexGuard<'static, Queue>),
    /// The turn went and came back: it begins again.
    Again,
    /// The thread leaves its loop.
    Leaves(MutexGuard<'static, Queue>),
}

pub(super) fn one_at_a_time() {
    ONE.store(true, Ordering::Relaxed);
}

#[inline(always)]
pub(super) fn is_one_at_a_time() -> bool {
    ONE.load(Ordering::Relaxed)
}

/// This thread's number here, given as it first asks, or by who starts it.
fn me() -> u64 {
    let kept = kept();
    if kept.turn.get() == 0 {
        kept.turn.set(another());
    }
    kept.turn.get()
}

fn another() -> u64 {
    static NUMBERS: AtomicU64 = AtomicU64::new(1);
    NUMBERS.fetch_add(1, Ordering::Relaxed)
}

/// A copy of the process that shows the values of a dump has one thread, which
/// is no owner and has nobody to ask for the turn: it runs what it shows, as a
/// `debug.View` that calls C, without one. Only a store, as the thread copied
/// may hold any lock.
pub(crate) fn copied() {
    ONE.store(false, Ordering::Relaxed);
}

pub(super) fn is_mine() -> bool {
    is_one_at_a_time() && TURN.load(Ordering::SeqCst) == me() << 1
}

/// The main thread takes the turn as the program begins.
pub(super) fn begins() {
    TURN.store(me() << 1, Ordering::SeqCst);
}

/// Changes the owner, from `from`, and wakes it. The store is made with the
/// lock it sleeps with, so that it misses none.
fn gives(from: u64, to: u64) -> bool {
    let lock = PINNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let given = TURN.compare_exchange(from, to << 1, Ordering::SeqCst, Ordering::SeqCst).is_ok();
    drop(lock);
    if given {
        PINNED_WAKE.notify_all();
    }
    given
}

/// The turn goes, from `from`, to a thread in its loop: the worker's, a spare
/// or one started. Under one hold of the queue's lock, as a thread chosen
/// before it may have been given the turn since. False when somebody changed
/// the owner first.
fn to_a_loop(from: u64) -> bool {
    let mut queue = queue();
    let asks = &queue.asks;
    let waiting = asks.worker.or(asks.spares.last().copied());
    let to = waiting.unwrap_or_else(another);
    if !gives(from, to) {
        return false;
    }
    if queue.asks.worker == Some(to) {
        queue.asks.worker = None;
    } else {
        queue.asks.spares.retain(|&spare| spare != to);
    }
    // It works again, or begins to, before it can look.
    queue.workers += 1;
    drop(queue);
    if waiting.is_none() {
        starts(to);
    }
    true
}

/// Starts a thread that has the turn already, as `number`.
fn starts(number: u64) {
    let outside = crate::replay::Outside::enter();
    // It may end the program (`ending::main_ended`).
    super::threads::spawn_with(Some(super::ending::END_STACK), Some(256 * 1024), move || {
        kept().turn.set(number);
        crate::replay::entered(0);
        super::work::work_until_told();
        crate::replay::left();
    });
    drop(outside);
}

/// Waits until this thread has the turn. False when it ends instead, as a
/// spare does at a library's stop.
fn waits() -> bool {
    none_undelivered("a thread waits for its turn");
    crate::shared::none_pinned("a thread waits for its turn");
    crate::replay::waits_for_the_turn();
    // The wait's own reading of the clock is not the program's.
    let outside = crate::replay::Outside::enter();
    let mine = me() << 1;
    let mut lock = PINNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let given = loop {
        if TURN.load(Ordering::SeqCst) == mine {
            break true;
        }
        if ENDS.load(Ordering::SeqCst) {
            break false;
        }
        lock = PINNED_WAKE.wait(lock).unwrap_or_else(|e| e.into_inner());
    };
    drop(lock);
    drop(outside);
    crate::replay::waited();
    given
}

/// Has an owner that sleeps look again.
pub(super) fn wakes_the_owner() {
    wake_worker();
    // It may wait in the runtime a recorded run drives, which nothing else
    // tells.
    if let Some(poller) = crate::poll::poller() {
        poller.wake();
    }
}

/// This thread, or its call, wants the turn, until `wanted_no_more`: it takes
/// that of an owner that is away, for a thread in its loop.
fn wants() {
    WANTED.fetch_add(1, Ordering::SeqCst);
    let owner = TURN.load(Ordering::SeqCst);
    if owner & AWAY == 0 || !to_a_loop(owner) {
        wakes_the_owner();
    }
}

fn wanted_no_more() {
    WANTED.fetch_sub(1, Ordering::SeqCst);
}

/// The owner goes into C, or back to it from what C called.
pub(crate) fn goes_away() {
    if is_mine() {
        let away = me() << 1 | AWAY;
        TURN.store(away, Ordering::SeqCst);
        if WANTED.load(Ordering::SeqCst) > 0 {
            // Unless who wants it took it first.
            to_a_loop(away);
        }
    }
}

/// Back from C, or called by it: the thread has the turn if nobody took it,
/// and otherwise waits for it. One of C's, in its call's first stretch, runs
/// beside the owner and needs none. Its task is in no code of the program
/// meanwhile, for who stops the world.
pub(crate) fn comes_back() {
    if kept().beside.get() {
        return;
    }
    let mine = me() << 1;
    if TURN.compare_exchange(mine | AWAY, mine, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
        return;
    }
    queue().asks.back.push_back(me());
    wants();
    waits();
    wanted_no_more();
    orders::goes_on();
}

/// Runs `work` of the host's that may take long, as opening a pipe waits for
/// its other side, on this thread, which is away meanwhile. It is out of Tondo
/// code too: who works in its place may stop the world, as a collection does,
/// before it does what this waits for.
pub(crate) fn beside_the_turn<R>(work: impl FnOnce() -> R) -> R {
    let _held = holds_clock(|| true);
    if !is_mine() {
        return out_of_tondo(work);
    }
    goes_away();
    out_of_tondo(|| {
        let done = work();
        // Its task has its place while the thread waits for the turn: whoever
        // ends the program meanwhile sees it in the middle of one.
        comes_back();
        done
    })
}

/// The task waits below C, on this thread, until it is notified and has the
/// turn.
pub(super) fn waits_below(task: *mut Task, frame: usize) {
    let kept = kept();
    // In a library, which judges no deadlock, the call stands for the worker
    // that is counted and may not be there yet: what it printed is delivered.
    let works = !kept.calling.load(Ordering::Relaxed) || crate::library();
    let mut queue = queue();
    queue.pinned.push(Pinned { task, frame, works, thread: me() });
    drop(super::park::delivers(queue));
    kept.cannot_call();
    // Waiting, the thread runs no Tondo code that a collection could meet.
    leave_tondo();
    rests();
    waits();
    orders::goes_on();
    kept.may_call();
    enter_tondo();
    super::queue().pinned.retain(|pinned| pinned.task != task);
}

/// This thread runs no task for now, and is in no loop: the turn, if it has
/// it, goes to one that is. A thread of C whose call waits for the first time
/// wants it from here on (`call_ended`).
fn rests() {
    if kept().beside.replace(false) {
        wants();
    } else if is_mine() {
        to_a_loop(me() << 1);
    }
}

/// Whether this thread is one of C's in its call's first stretch, which runs
/// beside the one that has the turn.
pub(crate) fn is_beside() -> bool {
    kept().beside.get()
}

/// A thread of C calls the program, whose task runs here until it first waits.
pub(super) fn call_begins() {
    me();
    kept().beside.set(true);
}

/// The call's task left the thread: it is `done`, or waits, and what it waits
/// for is another thread's to run. `ended` lets go of what this counted.
pub(super) fn call_left(done: bool) -> bool {
    let first = kept().beside.get();
    if first && done {
        kept().beside.set(false);
        return false;
    }
    rests();
    true
}

pub(super) fn call_ended(waited: bool) {
    if waited {
        wanted_no_more();
    }
}

/// What the owner does first at a look, under the queue's lock: it gives the
/// turn to who is owed it, or, where it worked in another's place, to the
/// worker's loop, and waits for it in its own. `worker` says whose loop this
/// is.
pub(super) fn look(mut queue: MutexGuard<'static, Queue>, worker: bool) -> Look {
    let ready = !queue.runnable.is_empty();
    let owed = match queue.asks.gave && ready {
        true => None,
        false => owed(&mut queue),
    };
    queue.asks.gave = owed.is_some();
    let next = owed.or_else(|| if worker { None } else { queue.asks.worker.take().inspect(|_| queue.workers += 1) });
    let Some(next) = next else {
        return match !worker && ENDS.load(Ordering::SeqCst) {
            true => Look::Leaves(queue),
            false => Look::On(queue),
        };
    };
    match worker {
        true => queue.asks.worker = Some(me()),
        false => queue.asks.spares.push(me()),
    }
    queue.workers -= 1;
    gives(me() << 1, next);
    drop(queue);
    match waits() {
        true => Look::Again,
        false => Look::Leaves(super::queue()),
    }
}

/// Who goes on now: a task woken below C, by its thread, or a thread back
/// from C.
fn owed(queue: &mut Queue) -> Option<u64> {
    owed_below(queue).or_else(|| queue.asks.back.pop_front())
}

fn owed_below(queue: &Queue) -> Option<u64> {
    let woken = |pinned: &&Pinned| unsafe { (*pinned.task).state.load(Ordering::Acquire) } == RUNNING;
    queue.pinned.iter().find(woken).map(|pinned| pinned.thread)
}

/// Whether a look has something to give, for an owner that sleeps in one.
pub(super) fn is_owed(queue: &Queue, worker: bool) -> bool {
    owed_below(queue).is_some() || !queue.asks.back.is_empty() || (!worker && queue.asks.worker.is_some())
}

/// The program ended, and the worker leaves its loop: under the queue's lock
/// in which it read so. `gone` follows, without it.
pub(super) fn leaves(queue: &mut Queue) {
    queue.workers -= 1;
    TURN.store(me() << 1 | AWAY, Ordering::SeqCst);
}

/// A call of a thread of C that still waits is worked for by another.
pub(super) fn gone() {
    if WANTED.load(Ordering::SeqCst) > 0 {
        to_a_loop(me() << 1 | AWAY);
    }
}

/// Runs `work`, whose loops are the worker's, with the turn: as the program or
/// a library ends, on a thread that may have left its loop.
pub(super) fn works_again(work: impl FnOnce()) {
    if exploring().is_none() {
        return work();
    }
    queue().asks.worker = Some(me());
    wants();
    waits();
    wanted_no_more();
    work();
    leaves(&mut self::queue());
    gone();
}

/// The spares end, for a library's last thread to join them. No task is left
/// and no call, so nobody wants the turn.
pub(super) fn spares_end() {
    let lock = PINNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ENDS.store(true, Ordering::SeqCst);
    drop(lock);
    PINNED_WAKE.notify_all();
}

/// As before a library's first call, once its threads ended.
pub(super) fn starts_again() {
    ENDS.store(false, Ordering::SeqCst);
    TURN.store(AWAY, Ordering::SeqCst);
    queue().asks = Asks::new();
}

/// What the loop of a worker asks at each look (`work_until`): where one thread
/// at a time runs the program, the turn first.
pub(super) fn asks(stop: Option<&dyn Fn() -> bool>, worker: bool) -> Option<Until<'_>> {
    let turns = exploring().is_some();
    (turns || stop.is_some()).then_some(Until { stop, turns, worker })
}
