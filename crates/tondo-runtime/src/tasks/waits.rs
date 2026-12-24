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

/// The deadline of the task passed: it unwinds to its `within` at its next
/// check (11.17).
pub(super) fn expire(task: &mut Task) {
    if !task.expired {
        attend(true);
        task.expired = true;
    }
}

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

    /// The index of the operation that claimed the wait, or `NONE`.
    pub(super) fn index(&self) -> usize {
        match self.fired.load(Ordering::Acquire) {
            NONE => NONE,
            fired => fired >> 1,
        }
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

    fn parked(&self) -> usize {
        let task = unsafe { &mut *self.task };
        tools::note(|| "b\n".to_string());
        // The deadline of a `within` ends the wait when it passes, as a
        // cancellation would, and the task unwinds to it (11.17).
        let mut timed = false;
        if let Some(&Within { at, .. }) = task.withins.last() {
            let now = clock_now();
            match at.checked_duration_since(now).filter(|left| !left.is_zero()) {
                Some(left) => {
                    // Every wait is made in an `Arc` by `Wait::new`.
                    let wait = unsafe {
                        Arc::increment_strong_count(self as *const Wait);
                        Arc::from_raw(self as *const Wait)
                    };
                    timed = add_timer(left, wait, DEADLINE);
                }
                None => expire(task),
            }
        }
        lock_unseen(&task.waiting_lock);
        let stopped = halted(task);
        let fired = if stopped && self.claim_own(CANCELLED) {
            unlock(&task.waiting_lock);
            CANCELLED
        } else {
            task.waiting = self;
            unlock(&task.waiting_lock);
            // A panic that grace does not hold ends the wait as it would
            // outside (15.9). One delivered from now on claims the wait
            // (`alarm`); one delivered before, while there was no wait to
            // end, is seen here.
            let alarmed = task.grace.is_some() && crate::panics::alarmed_in_grace(task);
            let fired = if alarmed && self.claim_own(CANCELLED) { CANCELLED } else { self.block_fully() };
            lock_unseen(&task.waiting_lock);
            task.waiting = std::ptr::null();
            unlock(&task.waiting_lock);
            fired
        };
        let fired = if fired == DEADLINE {
            expire(task);
            CANCELLED
        } else {
            if timed {
                timers_ended(1);
            }
            fired
        };
        // In a `defer`, the code that waited unwinds to it; but under the
        // grace of a `within` the wait ended at its deadline, and the code
        // unwinds to that `within`, after which the `defer` goes on (11.15).
        // A panic that the grace does not hold ends a `defer` inside it.
        if fired == CANCELLED {
            cuts(task);
        }
        fired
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
        self.deliver_with(schedule_owing);
    }

    /// `deliver`, with `run` to make the task runnable and say what wake
    /// that owes.
    pub(super) fn deliver_with(self, run: impl FnOnce(*mut Task) -> Owed) {
        self.delivered_owing(run).pay();
    }

    /// `deliver` but the wake it owes, which `deliver_all` pays once every
    /// claim of a batch is delivered.
    fn delivered_owing(self, run: impl FnOnce(*mut Task) -> Owed) -> Owed {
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

/// A lock whose taking changes nothing another task could tell.
#[inline(always)]
pub(super) fn lock_unseen(flag: &AtomicBool) {
    while flag.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        // Waits reading, which leaves the line of memory to the holder that
        // writes it, rather than taking it from it at every try.
        while flag.load(Ordering::Relaxed) {
            std::hint::spin_loop();
        }
    }
}

pub(crate) fn unlock(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

/// `time.sleep(delay)` in nanoseconds; no wait when it is not positive.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sleep(nanos: i64) {
    if nanos <= 0 {
        return;
    }
    if cancelled() {
        // A sleep always waits: in a `defer` too, it ends at once.
        if let Some(task) = unsafe { current().as_mut() } {
            cuts(task);
        }
        crate::panics::start_noted();
        return;
    }
    let wait = Wait::new();
    let timed = add_timer(Duration::from_nanos(nanos as u64), wait.clone(), 0);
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
}
