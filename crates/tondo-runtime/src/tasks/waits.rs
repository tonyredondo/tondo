//! Waits: a task's wait for the first of one or more operations, which other
//! threads claim and notify it of, its deadline, and the short spin locks over
//! one object's state (docs/refactor.md, phase 2).

use super::*;

/// What `fired` holds while no operation claimed the wait, and what a
/// wait's index is then.
pub(super) const NONE: usize = usize::MAX;
/// The index a cancellation claims a wait with. The indices fit in `fired`
/// shifted by one bit, the delivery's.
pub(crate) const CANCELLED: usize = usize::MAX >> 2;
/// What a wait gives when its task's deadline passed (11.17).
pub(super) const DEADLINE: usize = CANCELLED - 1;
/// The bit of `fired` that says the claimer delivered the claim.
const DELIVERED: usize = 1;

/// A task's wait for the first of one or more operations. The objects it
/// waits on point to it until the task removes itself, and timers hold it,
/// since they outlive it.
///
/// The operation that claims it delivers the claim (`Claim::deliver`): it
/// notifies the task, then marks the wait delivered, and touches neither
/// after. The task goes on from a wait only once it is delivered, or once
/// it claimed the wait itself, so no notification of a wait comes after the
/// task left it, as one that came for an earlier wait would let it go on
/// before its claimer notified it, which could then touch a task that ended
/// (decision 392). What a claimer hands the task, as a channel's value, is
/// the task's once the wait is delivered.
///
/// What makes one wait serve a task's next: the task first leaves every
/// queue that points to the wait, with that queue's lock; whoever claims
/// it through such a pointer does so with the lock held, and reads the
/// task before notifying it. So when nothing but the task holds the wait,
/// as a timer or the waker of a future does until it is dropped, no one
/// can claim it any more, and it is the task's to wait with again, or,
/// once the task ends, another's on its thread.
pub(crate) struct Wait {
    pub(crate) task: *mut Task,
    /// `NONE`, or the index of the operation that claimed the wait shifted
    /// by one bit, with `DELIVERED` once delivered.
    fired: AtomicUsize,
}

// Other threads only claim the wait and deliver the claim.
unsafe impl Send for Wait {}
unsafe impl Sync for Wait {}

impl Wait {
    /// A wait for the running task: the one it waited with last, when
    /// nothing else holds it, or one a task that ended on this thread left,
    /// or a new one, which it keeps for its next (docs/speed.md, C).
    /// Outside a task, always a new one.
    pub(crate) fn new() -> Arc<Wait> {
        let task = current();
        let Some(running) = (unsafe { task.as_mut() }) else {
            return Arc::new(Wait { task, fired: AtomicUsize::new(NONE) });
        };
        if let Some(kept) = &running.kept_wait
            && Arc::strong_count(kept) == 1
        {
            // What dropped the other holder, a waker on another thread,
            // happens before the wait is used again, as `Arc::get_mut`
            // makes it below.
            std::sync::atomic::fence(Ordering::Acquire);
            kept.fired.store(NONE, Ordering::Relaxed);
            return kept.clone();
        }
        let spare = spare_waits();
        let mut wait = spare
            .pop()
            .or_else(|| SHARED_WAITS.try_lock().ok().and_then(|mut shared| shared.pop()))
            .unwrap_or_else(|| Arc::new(Wait { task, fired: AtomicUsize::new(NONE) }));
        match Arc::get_mut(&mut wait) {
            Some(only) => {
                only.task = task;
                *only.fired.get_mut() = NONE;
            }
            None => wait = Arc::new(Wait { task, fired: AtomicUsize::new(NONE) }),
        }
        running.kept_wait = Some(wait.clone());
        wait
    }

    /// What a task that ended leaves: the wait it kept, for the next task
    /// on this thread, when nothing else holds it.
    pub(super) fn left(task: &mut Task) {
        let Some(wait) = task.kept_wait.take() else { return };
        if Arc::strong_count(&wait) != 1 {
            return;
        }
        let spare = spare_waits();
        if spare.len() < SPARE_WAITS {
            spare.push(wait);
        } else if let Ok(mut shared) = SHARED_WAITS.try_lock()
            && shared.len() < SHARED_WAITS_KEPT
        {
            shared.push(wait);
        }
    }

    /// Claims the wait for operation `index`; none when another operation
    /// did first. The claim is delivered without waiting for anything in
    /// between, as a lock held to claim it, or another task.
    pub(crate) fn claim(&self, index: usize) -> Option<Claim> {
        debug_assert!(index <= CANCELLED);
        self.fired.compare_exchange(NONE, index << 1, Ordering::AcqRel, Ordering::Acquire).ok()?;
        #[cfg(any(debug_assertions, feature = "heap-checks"))]
        undelivered(1);
        Some(Claim(self))
    }

    /// Claims the wait for operation `index` from a holder that lets go of
    /// it before the task can go on: the task keeps it for its next wait
    /// only if nothing else holds it then. False when another operation
    /// claimed it first.
    pub(crate) fn fire(wait: Arc<Wait>, index: usize) -> bool {
        let Some(claim) = wait.claim(index) else { return false };
        // The task holds the wait until the claim is delivered.
        drop(wait);
        claim.deliver();
        true
    }

    /// The task's own claim of its wait, for operation `index`: delivered at
    /// once, as the task has no one to notify. False when another operation
    /// claimed it first.
    pub(crate) fn claim_own(&self, index: usize) -> bool {
        debug_assert!(index <= CANCELLED);
        self.fired.compare_exchange(NONE, index << 1 | DELIVERED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// The task leaves a wait it gave away and did not block on, as a
    /// future that was ready when polled: it claims the wait itself or, when
    /// an operation claimed it first, waits for that one's delivery, so that
    /// nothing notifies it of this wait afterwards.
    pub(crate) fn leave(&self) {
        if !self.claim_own(0) {
            self.delivered();
        }
    }

    /// Another reference to `wait`, which goes on: each is made in an `Arc` (`new`).
    pub(super) unsafe fn shared(wait: *const Wait) -> Arc<Wait> {
        unsafe {
            Arc::increment_strong_count(wait);
            Arc::from_raw(wait)
        }
    }

    /// The index of the operation that claimed the wait, or `NONE`.
    pub(super) fn index(&self) -> usize {
        match self.fired.load(Ordering::Acquire) {
            NONE => NONE,
            fired => fired >> 1,
        }
    }

    /// Whether an operation claimed the wait and delivered the claim, so that
    /// nothing notifies its task of it any more.
    pub(super) fn over(&self) -> bool {
        let fired = self.fired.load(Ordering::Acquire);
        fired != NONE && fired & DELIVERED != 0
    }

    /// `block`, for a wait on another task, as for a channel, a join or a
    /// lock, which `profile.startBlocking` samples.
    pub(crate) fn block_on_task(&self) -> usize {
        let since = tools::blocking();
        let fired = self.block();
        crate::profiling::blocked(since);
        fired
    }

    /// Parks until the operation that claimed the wait delivers it; returns
    /// its index, or `CANCELLED` if the task is cancelled first. A
    /// wait that counts goes on the timeline of the task's request.
    pub(crate) fn block(&self) -> usize {
        let task = unsafe { &*self.task };
        if task.flight == 0 {
            return self.parked();
        }
        let on = super::wakes::waiting_on(task.blocked_kind.load(Ordering::Acquire));
        let since = crate::replay::clock();
        let fired = self.parked();
        let took = crate::replay::clock().duration_since(since).as_millis();
        if took >= 1 {
            flight_step(|| crate::diagnostics::Did::Waited(on, took));
        }
        fired
    }

    /// Never inlined: by its name the compiler's tests find the functions whose
    /// wait a cancel ends.
    #[inline(never)]
    fn parked(&self) -> usize {
        let task = unsafe { &mut *self.task };
        tools::note(|| "b\n".to_string());
        if task.is_showing(ALONE) && self.claim_own(CANCELLED) {
            crate::panics::alone_cannot("waits");
            return CANCELLED;
        }
        // A cancel ends it.
        touch_task(task);
        // Whoever brings a reason from now on ends the wait, and the program's end
        // sets the timer that C held (`free_from_c`); what came before is seen here.
        // The panics are asked with no lock of the wait held: whoever gives one to a
        // `recover` takes that lock inside the `recover`'s.
        lock_unseen(&task.waiting_lock);
        task.waiting = self;
        unlock(&task.waiting_lock);
        // The deadline of a `within` ends the wait when it passes, as a
        // cancellation would, and the task unwinds to it (11.17).
        // One that passed already does too, unless whoever ends the wait came
        // first: what it handed over is the task's, as when the timer comes
        // second.
        let nearest = task.nearest_to_stop();
        #[cfg(test)]
        tests::looked_for_its_deadline(task);
        let (mut timed, mut late) = (false, None);
        if let Some(level) = nearest {
            takes_time();
            let now = deadline_now(task.clock);
            match task.withins[level].at.checked_duration_since(now).filter(|left| !left.is_zero()) {
                Some(left) => {
                    timed = add_timer(left, unsafe { Wait::shared(self) }, DEADLINE);
                }
                None => late = nearest,
            }
        }
        #[cfg(test)]
        if late.is_some() {
            tests::past_the_deadline(self);
        }
        let (told, place) = (task.is_told(), task.waits_at());
        let mut stop = if told { None } else { task.stops_at(place, late) };
        let stops = told || stop.is_some();
        let fired = if stops && self.claim_own(CANCELLED) { CANCELLED } else { self.block_fully() };
        lock_unseen(&task.waiting_lock);
        task.waiting = std::ptr::null();
        unlock(&task.waiting_lock);
        if timed && fired != DEADLINE {
            timers_ended(1);
        }
        if fired != CANCELLED && fired != DEADLINE {
            return fired;
        }
        tools::note(|| "x\n".to_string());
        // The code that waited has nothing to go on with: it unwinds to where the
        // reason comes from, or to the `defer` that runs inside of that. A reload
        // ends a wait with no reason, and the statement starts again.
        if !stops {
            // The program may have ended since: the nearest is that of now.
            stop = task.stops_at(place, if fired == DEADLINE { task.nearest_to_stop() } else { late });
        }
        if let Some(stop) = stop {
            task.is_told_to(stop);
        }
        CANCELLED
    }

    /// Parks until the operation that claimed the wait delivers it, even if
    /// the task is cancelled: how a release waits for a task.
    pub(crate) fn block_fully(&self) -> usize {
        loop {
            park();
            if self.fired.load(Ordering::Relaxed) != NONE {
                return self.delivered();
            }
        }
    }

    /// The index of the operation that claimed the wait, once it delivered
    /// it. A task notified meanwhile runs in the moment between the
    /// claimer's notifying it and its marking the wait delivered, where the
    /// claimer waits for nothing: the task spins, then gives its thread up
    /// for a claimer that the system stopped there.
    fn delivered(&self) -> usize {
        let fired = self.fired.load(Ordering::Acquire);
        if fired & DELIVERED != 0 {
            return fired >> 1;
        }
        self.until_delivered()
    }

    #[cold]
    #[inline(never)]
    fn until_delivered(&self) -> usize {
        none_undelivered("a task waits for a delivery");
        crate::shared::none_pinned("a task waits for a delivery");
        let (mut spins, mut paused) = (0, false);
        loop {
            let fired = self.fired.load(Ordering::Acquire);
            if fired & DELIVERED != 0 {
                if paused {
                    go_on_here();
                }
                return fired >> 1;
            }
            if spins < DELIVERY_SPINS {
                spins += 1;
                std::hint::spin_loop();
            } else {
                // Giving its thread up, the task is out of Tondo code, as one
                // that waits on its thread is: a stop of the world never
                // waits for it, which a claimer short of memory may wait for.
                // Its frames are kept for what looks at it meanwhile.
                if !paused {
                    paused = pause_here(crate::trace::frame_pointer());
                }
                std::thread::yield_now();
            }
        }
    }
}

/// How many times a task spins for the delivery of its wait before it
/// gives its thread up between looks.
const DELIVERY_SPINS: u32 = 100;

/// An operation's claim of a wait, which it delivers to the task.
#[must_use = "a task goes on from a claimed wait only once the claim is delivered"]
pub(crate) struct Claim(*const Wait);

impl Claim {
    /// The task whose wait this is.
    pub(crate) fn task(&self) -> *mut Task {
        unsafe { (*self.0).task }
    }

    /// Notifies the task, then marks the wait delivered, after which the
    /// task may go on and end: nothing of either is touched after. The wake
    /// of a worker, or of the thread a pinned task waits on, comes after the
    /// mark, as it touches only what every task shares: a worker that took
    /// the task before the mark would wait for it.
    pub(crate) fn deliver(self) {
        self.delivered_owing(schedule_owing).pay();
    }

    /// `deliver` but the wake it owes, which `deliver_all` pays once every
    /// claim of a batch is delivered, with `run` to make the task runnable and
    /// say what wake that owes.
    pub(super) fn delivered_owing(self, run: impl FnOnce(*mut Task) -> Owed) -> Owed {
        let wait = self.0;
        std::mem::forget(self);
        let owed = unsafe {
            let owed = notify_with((*wait).task, run);
            let fired = &(*wait).fired;
            fired.store(fired.load(Ordering::Relaxed) | DELIVERED, Ordering::Release);
            owed
        };
        #[cfg(any(debug_assertions, feature = "heap-checks"))]
        undelivered(-1);
        owed
    }
}

/// Delivers every claim of a batch, and only then pays the wakes they owe:
/// a wake may let a recorded run's baton go, or take a lock, and a thread
/// waits for neither with a claim it has not delivered (decision 392).
pub(crate) fn deliver_all(claims: impl IntoIterator<Item = Claim>) {
    let mut claims = claims.into_iter();
    let Some(first) = claims.next() else { return };
    let first = first.delivered_owing(schedule_owing);
    let rest: Vec<Owed> = claims.map(|claim| claim.delivered_owing(schedule_owing)).collect();
    first.pay();
    rest.into_iter().for_each(Owed::pay);
}

/// A claim dropped undelivered would hold its task in the wait for good.
#[cfg(any(debug_assertions, feature = "heap-checks"))]
impl Drop for Claim {
    fn drop(&mut self) {
        runtime_fault("a claim of a wait was dropped undelivered");
    }
}

#[cfg(any(debug_assertions, feature = "heap-checks"))]
thread_local! {
    /// The claims this thread made and has not delivered, which the
    /// runtime's checked builds hold to none where a thread could wait
    /// (decision 392).
    static UNDELIVERED: Cell<usize> = const { Cell::new(0) };
}

/// This thread's claims not delivered, once changed by `by`. Never inlined,
/// as `worker` is not: a function that parks in a loop, as `block_fully`,
/// would otherwise keep the thread-local's address from before a switch, and
/// read the count of the thread its task left.
#[cfg(any(debug_assertions, feature = "heap-checks"))]
#[inline(never)]
fn undelivered(by: isize) -> usize {
    UNDELIVERED.with(|count| {
        count.set(count.get().wrapping_add_signed(by));
        count.get()
    })
}

/// Where a thread could wait, for another task or the baton: a claim it
/// made and has not delivered would hold a task that may be the one to
/// run next, here or on the only worker (decision 392).
#[inline(always)]
pub(crate) fn none_undelivered(at: &str) {
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    if undelivered(0) != 0 {
        runtime_fault(&format!("{at} with a claim of a wait not delivered"));
    }
    let _ = at;
}

/// How many waits of tasks that ended a worker keeps.
const SPARE_WAITS: usize = 16;

/// The waits a worker with its own full left, for one with none: tasks
/// that start waiting on one worker and end on another would take theirs
/// from where they start and leave them where they end.
static SHARED_WAITS: std::sync::Mutex<Vec<Arc<Wait>>> = std::sync::Mutex::new(Vec::new());
const SHARED_WAITS_KEPT: usize = 256;

fn spare_waits() -> &'static mut Vec<Arc<Wait>> {
    let waits = worker(|w| {
        if w.waits.get().is_null() {
            w.waits.set(Box::into_raw(Box::default()));
            kept().waits.set(w.waits.get());
        }
        w.waits.get()
    });
    unsafe { &mut *waits }
}

/// The waker of a future the task waits on: its wake claims the wait as
/// operation 0.
impl std::task::Wake for Wait {
    fn wake(self: Arc<Self>) {
        Wait::fire(self, 0);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Some(claim) = self.claim(0) {
            claim.deliver();
        }
    }
}

/// A short spin lock over one object's state.
#[inline(always)]
pub(crate) fn lock(flag: &AtomicBool) {
    touch(flag as *const AtomicBool as usize);
    lock_unseen(flag);
}

/// `lock`, in a step of its own (`apart`): the first of what an operation of
/// the running task touches.
#[inline(always)]
pub(crate) fn lock_alone(flag: &AtomicBool) {
    uses(flag as *const AtomicBool as usize);
    lock_unseen(flag);
}

/// A lock whose taking changes nothing another task could tell.
#[inline(always)]
pub(crate) fn lock_unseen(flag: &AtomicBool) {
    while flag.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        // Waits reading, which leaves the line of memory to the holder that
        // writes it, rather than taking it from it at every try.
        while flag.load(Ordering::Relaxed) {
            std::hint::spin_loop();
        }
    }
}

/// Touches nothing after its store: who takes the lock next may free what holds
/// it (`channels::last_of_discarding`).
pub(crate) fn unlock(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

/// `time.sleep(delay)` in nanoseconds; no wait when it is not positive.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sleep(nanos: i64) {
    if nanos <= 0 {
        return;
    }
    // A sleep always waits: in a `defer` too, it ends at once.
    if let Some(task) = unsafe { current().as_mut() } {
        let stop = task.stops_at(Place::Wait, None).filter(|_| !task.is_told());
        if let Some(stop) = stop {
            task.is_told_to(stop);
        }
        if task.is_told() || stop.is_some() {
            crate::panics::start_noted();
            return;
        }
    }
    let wait = Wait::new();
    let delay = Duration::from_nanos(nanos as u64);
    let timed = delay <= time_to_deadline() && add_timer(delay, wait.clone(), 0);
    if wait.block() == CANCELLED {
        if timed {
            timers_ended(1);
        }
        crate::panics::start_noted();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A task that waits for the delivery of its wait past its spin is out
    /// of Tondo code until the delivery comes: a stop of the world, which a
    /// claimer short of memory inside an allocation may wait for, goes on
    /// without it, where it would wait for it until its timeout.
    #[test]
    fn a_stop_of_the_world_goes_on_while_a_task_waits_for_a_delivery() {
        let _one = super::super::stop::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let wait = Arc::new(Wait { task: std::ptr::null_mut(), fired: AtomicUsize::new(NONE) });
        // The claim has no task to notify: the test marks the wait delivered
        // as its delivery would.
        std::mem::forget(wait.claim(3).expect("a wait no one claimed"));
        #[cfg(any(debug_assertions, feature = "heap-checks"))]
        undelivered(-1);
        let (waiting, (entered, runner)) = (wait.clone(), std::sync::mpsc::channel());
        let task = std::thread::spawn(move || {
            kept();
            enter_tondo();
            entered.send(running_here()).unwrap();
            let index = waiting.delivered();
            let inside = running_here().inside();
            leave_tondo();
            (index, inside)
        });
        let runner = runner.recv().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while runner.inside() {
            assert!(Instant::now() < deadline, "a task that waits for a delivery stays in Tondo code");
            std::thread::yield_now();
        }
        assert!(stop_world(Duration::from_secs(10)), "the stop of the world waited for the task");
        resume_world();
        wait.fired.store(3 << 1 | DELIVERED, Ordering::Release);
        assert_eq!(task.join().unwrap(), (3, true));
    }

    /// The look for a deadlock takes out no timer while a task waits for the
    /// last. Otherwise it takes those of waits that are over off the front, and
    /// counts each, and leaves every other: one that a task waits for, those
    /// behind it, and one that another thread claimed and is about to deliver,
    /// whose task is in no queue yet: without it a program about to go on would
    /// be told as a deadlock. It sets timers in the queue every test shares, so
    /// it runs alone in a process of its own.
    #[test]
    fn a_look_takes_the_old_timers_that_come_first() {
        if !crate::passes_alone("tasks::waits::tests::a_look_takes_the_old_timers_that_come_first", None) {
            return;
        }
        let waits: Vec<Arc<Wait>> = (0..5).map(|_| Wait::new()).collect();
        let first = Instant::now() + Duration::from_secs(3600);
        let mut queue = queue();
        for (wait, sequence) in waits.iter().zip(1..) {
            let at = first + Duration::from_secs(sequence);
            queue.timers.push(Timer { at, sequence, wait: wait.clone(), index: DEADLINE });
        }
        // The timers left, and how many are counted as old.
        let left = |queue: &Queue| {
            let mut left: Vec<u64> = queue.timers.iter().map(|timer| timer.sequence).collect();
            left.sort();
            (left, stale_timers())
        };
        let ends = |wait: &Wait| {
            assert!(wait.claim_own(0));
            timers_ended(1);
        };
        ends(&waits[0]);
        ends(&waits[1]);
        assert!(timer_awaited(&mut queue, None), "the last one goes on");
        assert_eq!(left(&queue), (vec![1, 2, 3, 4, 5], 2), "the last one answers, and none is taken out");
        assert!(!timer_awaited(&mut queue, Some(first)), "every one comes later than asked");
        assert_eq!(left(&queue), (vec![3, 4, 5], 0));
        // Old ones at both ends, and one that goes on between them.
        ends(&waits[4]);
        ends(&waits[2]);
        assert!(timer_awaited(&mut queue, None), "a wait that goes on between old ones");
        assert_eq!(left(&queue), (vec![4, 5], 1));
        std::mem::forget(waits[3].claim(0).expect("a wait no one claimed"));
        #[cfg(any(debug_assertions, feature = "heap-checks"))]
        undelivered(-1);
        assert!(timer_awaited(&mut queue, None), "a wait claimed and not delivered");
        assert_eq!(left(&queue), (vec![4, 5], 1));
        waits[3].fired.store(DELIVERED, Ordering::Release);
        timers_ended(1);
        assert!(!timer_awaited(&mut queue, None), "every wait is over");
        assert_eq!(left(&queue), (vec![], 0));
    }

    /// A batch's wakes are paid once every claim of it is delivered: two
    /// tasks pinned to their threads, whose wakes tell the condition they
    /// wait on, and under `--schedules` the network's wait, where a recorded
    /// run lets its baton go. A wake paid with a claim undelivered faults.
    #[test]
    fn a_batch_pays_its_wakes_once_every_claim_is_delivered() {
        use std::ptr::{null, null_mut};
        let tasks: Vec<*mut Task> = (0..2)
            .map(|_| {
                let task =
                    new_task(null_mut(), None, null_mut(), null(), ResultKind::Nothing, null_mut(), null_mut(), None);
                unsafe { (*task).state.store(PINNED, Ordering::SeqCst) };
                task
            })
            .collect();
        let waits: Vec<Arc<Wait>> =
            tasks.iter().map(|&task| Arc::new(Wait { task, fired: AtomicUsize::new(NONE) })).collect();
        let claims: Vec<Claim> = waits.iter().map(|wait| wait.claim(0).expect("a wait no one claimed")).collect();
        deliver_all(claims);
        for (wait, &task) in waits.iter().zip(&tasks) {
            assert_eq!(wait.fired.load(Ordering::Acquire), DELIVERED, "a claim of the batch not delivered");
            assert_eq!(unsafe { (*task).state.load(Ordering::SeqCst) }, RUNNING, "a pinned task not set running");
            unregister(task);
            drop(unsafe { Box::from_raw(task) });
        }
    }

    /// How many waits that began past their deadline have been held, where a
    /// test asks for it, until another ends them.
    static HELD: AtomicUsize = AtomicUsize::new(0);
    static HOLDS: AtomicBool = AtomicBool::new(false);

    /// Between a wait's seeing that its deadline passed and its ending itself.
    pub(super) fn past_the_deadline(wait: &Wait) {
        if HOLDS.load(Ordering::SeqCst) {
            HELD.fetch_add(1, Ordering::SeqCst);
            until("the wait to be ended by another", || wait.index() != NONE);
        }
    }

    /// Whether the program ends as the next wait has looked for its deadline.
    static ENDS: AtomicBool = AtomicBool::new(false);

    /// Between a wait's looking for the deadline that may end it and its timer.
    pub(super) fn looked_for_its_deadline(task: &mut Task) {
        // In waits_late the call has begun, but the wait has yet to ask
        // how much time is left. Let its deadline pass at just this point.
        if HOLDS.load(Ordering::SeqCst)
            && let Some(limit) = task.withins.last_mut()
        {
            limit.at = deadline_now(task.clock);
        }
        if ENDS.swap(false, Ordering::SeqCst) {
            ending::is_over(true);
            unsafe { free_from_c(task) };
        }
        if FIRES.load(Ordering::SeqCst) {
            let soon = clock_now() + Duration::from_secs(60);
            until("the timers set so far to be fired", || queue().timers.peek().is_none_or(|timer| timer.at > soon));
        }
    }

    /// Whether what a wait set before it looked for its deadline is fired there, as
    /// where the system holds its thread for longer.
    static FIRES: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn waits_past_its_deadline() -> i32 {
        const MILLISECOND: i64 = 1_000_000;
        // What waits for `delay` in a `within` of `limit`, and whether the limit cut it.
        let cut = |limit: i64, waits: &dyn Fn(i64), delay: i64| {
            crate::contexts::tondo_rt_within_enter(limit);
            waits(delay);
            let cut = crate::panics::unwinds();
            crate::contexts::tondo_rt_within_leave();
            cut
        };
        let selects = |nanos: i64| {
            use std::ptr::{null, null_mut};
            let mut cases = [Case { kind: SLEEP, found: 0, handle: null_mut(), value: null_mut(), nanos }];
            unsafe { tondo_rt_select(cases.as_mut_ptr(), 1, 1, null()) };
        };
        FIRES.store(true, Ordering::SeqCst);
        let waits: [&dyn Fn(i64); 2] = [&|nanos| tondo_rt_sleep(nanos), &selects];
        for waits in waits {
            assert!(cut(0, waits, MILLISECOND), "a wait past its deadline gave its time");
            assert!(cut(20 * MILLISECOND, waits, 30 * MILLISECOND), "one that ends after its deadline gave its time");
            assert!(!cut(3_600_000 * MILLISECOND, waits, MILLISECOND), "one that ends before its deadline was cut");
        }
        0
    }

    /// A wait with a time of its own, as a `sleep` or a `timeout:`, whose deadline comes
    /// first is cut by it, also where the thread is held between the two timers: the
    /// monitor fires what is due meanwhile.
    #[test]
    fn the_first_of_its_deadline_and_its_own_time_ends_a_wait() {
        let path = "tasks::waits::tests::the_first_of_its_deadline_and_its_own_time_ends_a_wait";
        if crate::passes_alone(path, None) {
            assert_eq!(run_main(waits_past_its_deadline), 0);
        }
    }

    unsafe extern "C" fn waits_as_the_program_ends() -> i32 {
        let task = unsafe { &mut *current() };
        // A cleanup gives itself a limit and calls C in it, which calls what waits.
        defer_starts();
        crate::contexts::tondo_rt_within_enter(20_000_000);
        task.blocks.enter(Block::C);
        ENDS.store(true, Ordering::SeqCst);
        let fired = Wait::new().block();
        let told = task.take_told();
        ending::is_over(false);
        task.blocks.leave(Block::C);
        crate::contexts::tondo_rt_within_leave();
        defer_ends();
        i32::from((fired, told) != (CANCELLED, Some(Reason::Deadline(1))))
    }

    /// The program ends just as a wait that C holds has found no deadline that may
    /// end it, and the end, which then lets the deadline through, finds the wait and
    /// sets the timer. Were the wait shown only after it looked, neither would.
    #[test]
    fn the_end_finds_a_wait_that_begins() {
        if !crate::passes_alone("tasks::waits::tests::the_end_finds_a_wait_that_begins", None) {
            return;
        }
        assert_eq!(run_main(waits_as_the_program_ends), 0, "the wait did not end by its limit");
    }

    fn until(what: &str, came: impl Fn() -> bool) {
        let since = Instant::now();
        while !came() {
            assert!(since.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::yield_now();
        }
    }

    /// What the tasks of the test share: the channel, its sender and the lock.
    static SHARED: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
    static LOCKED: AtomicBool = AtomicBool::new(false);
    /// Whether each wait gave what it was handed, and left its task to go on.
    static KEPT: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

    fn shared<T>(index: usize) -> *mut T {
        SHARED[index].load(Ordering::SeqCst) as *mut T
    }

    /// A task that gives each wait its due once it is held: a value to a
    /// `receive` and to a `select`, and a lock.
    unsafe extern "C" fn gives(_: *mut u8) {
        let held = |count| until("a wait held", || HELD.load(Ordering::SeqCst) == count);
        for mut value in 1..=2usize {
            held(value);
            unsafe { tondo_rt_channel_send(shared(1), (&raw mut value).cast(), std::ptr::null()) };
        }
        let guard = unsafe { crate::sync::tondo_rt_sync_lock(shared(2), 1, std::ptr::null()) };
        LOCKED.store(true, Ordering::SeqCst);
        held(3);
        unsafe { crate::sync::tondo_rt_sync_unlock(guard) };
    }

    /// A task that ends once the wait for it is held.
    unsafe extern "C" fn ends(_: *mut u8) {
        until("the wait for the task", || HELD.load(Ordering::SeqCst) == 4);
    }

    fn starts(body: unsafe extern "C" fn(*mut u8)) -> *mut JoinObject {
        let body = crate::tondo_rt_fn_new(body as *const u8, 0, None, None);
        unsafe { tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) }
    }

    unsafe extern "C" fn waits_late() -> i32 {
        use std::ptr::null;
        unsafe {
            let channel = tondo_rt_channel_new(0, 0, 8, 8, None, None, null(), 0);
            SHARED[0].store(channel as usize, Ordering::SeqCst);
            SHARED[1].store(tondo_rt_sender_new(channel) as usize, Ordering::SeqCst);
            SHARED[2].store(crate::sync::tondo_rt_sync_new(8, 8, None, None) as usize, Ordering::SeqCst);
            let mut value = 0usize;
            let out = (&raw mut value).cast::<u8>();
            // The call must be in time or it will never try to wait.
            let late = |index: usize, waits: &mut dyn FnMut() -> bool| {
                crate::contexts::tondo_rt_within_enter(3_600_000_000_000);
                let gave = waits();
                KEPT[index].store(gave && (*current()).told.is_none(), Ordering::SeqCst);
                crate::contexts::tondo_rt_within_leave();
            };
            HOLDS.store(true, Ordering::SeqCst);
            let giving = starts(gives);
            late(0, &mut || tondo_rt_channel_receive(channel, out) == 1 && out.cast::<usize>().read() == 1);
            late(1, &mut || {
                let mut cases = [Case { kind: RECEIVE, found: 0, handle: channel.cast(), value: out, nanos: 0 }];
                tondo_rt_select(cases.as_mut_ptr(), 1, 1, null()) == 0 && out.cast::<usize>().read() == 2
            });
            until("the lock taken by the other task", || LOCKED.load(Ordering::SeqCst));
            late(2, &mut || {
                let guard = crate::sync::tondo_rt_sync_lock(shared(2), 1, null());
                if guard != 0 {
                    crate::sync::tondo_rt_sync_unlock(guard);
                }
                guard != 0
            });
            let ending = starts(ends);
            late(3, &mut || {
                tondo_rt_join_wait(ending, out);
                (*ending).done
            });
            HOLDS.store(false, Ordering::SeqCst);
            tondo_rt_join_wait(giving, out);
            tondo_rt_join_release(giving);
            tondo_rt_join_release(ending);
            tondo_rt_channel_close(shared(1));
        }
        0
    }

    /// A wait that begins past its deadline and is ended by another before it
    /// ends itself keeps what it was handed, and its task goes on: a value of
    /// a channel, by `receive` and by `select`, a lock, and a task's end. The
    /// task was expired before it knew who ended the wait, and what it had
    /// been handed was lost as it unwound.
    #[test]
    fn what_a_late_wait_was_handed_is_kept() {
        let path = "tasks::waits::tests::what_a_late_wait_was_handed_is_kept";
        if !crate::passes_alone(path, Some("each was looked at")) {
            return;
        }
        // One is `main`'s, held in each wait. Read once, by the first that
        // asks for it, which is below. A thread more for the other task that
        // computes meanwhile.
        unsafe { std::env::set_var("TONDO_WORKERS", "3") };
        assert_eq!(run_main(waits_late), 0);
        let kept = KEPT.each_ref().map(|kept| kept.load(Ordering::SeqCst));
        eprintln!("each was looked at");
        assert_eq!(HELD.load(Ordering::SeqCst), 4, "each deadline passed as the wait began");
        assert_eq!(kept, [true; 4], "the value of a receive, that of a select, the lock, the end of a task");
    }
}
