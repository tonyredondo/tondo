//! The workers' queues: the shared one, each worker's next task and its own
//! tasks, which others take after a moment, and waking a worker for them, or
//! the one that waits for the network's events (docs/refactor.md, phase 2).

use super::*;

/// What a worker runs next: a task the task it runs made runnable, as Go's
/// `runnext`, so that two tasks that hand each other values run one after
/// the other on one thread, and when it was put there. On lines of its own,
/// which its worker writes all the time.
#[repr(align(128))]
pub(super) struct Next {
    pub(super) task: AtomicPtr<Task>,
    pub(super) since: AtomicU64,
    /// And the tasks the tasks it runs started, which idle workers take
    /// half of at a time.
    pub(super) tasks: Mutex<Local>,
    /// How many there are, which a worker that would take some reads
    /// without the lock.
    pub(super) count: AtomicUsize,
    /// Since when they wait: since the first was started, or since others
    /// last took some.
    pub(super) waiting: AtomicU64,
    /// The domain of cores its worker last looked for tasks in (`domains`).
    pub(super) domain: AtomicUsize,
    /// How many tasks its workers have started, which the monitor reads: a
    /// count that does not move while tasks wait is a worker held by one.
    /// A worker that takes the slot again after another retired moves it
    /// by one, so that the monitor and the checker, which judge the slot by
    /// how long the count stood, do not judge the new worker held by the
    /// time the last one stayed on its task.
    pub(super) turns: AtomicU64,
    /// Marked by the monitor, which started a worker beside this one: the
    /// worker lets one go when its task leaves it, or when it finds itself
    /// idle with the mark on (testing/models/tests/watcher.to).
    pub(super) held: AtomicBool,
    /// Its worker is one the monitor put beside a held one, which is given
    /// none beside it in turn (language 16.14), until the one it is beside
    /// leaves it alone (`unmark_left`).
    pub(super) beside: AtomicBool,
    /// A thread works on it now: a worker, or a thread of C that runs tasks
    /// while its call waits; not one that retired.
    pub(super) alive: AtomicBool,
    /// Its worker runs no task: it sleeps counted idle, waits for the
    /// network's events, or retired; or no worker took the slot yet. Set and
    /// cleared under the queue's lock where it does so, and read under it by
    /// the monitor, which marks a worker held only while this is false
    /// (testing/models/tests/retire.to). A thread that takes the slot clears
    /// it without the lock, after it moved `turns` and said whether it was
    /// put beside another: the monitor, which reads the count again under
    /// the lock, marks no worker that took the slot since it judged it, and
    /// judges no slot whose worker has not said yet that it was put beside
    /// one, which a slot never taken, shown when the count of slots moved,
    /// would otherwise seem to be.
    pub(super) free: AtomicBool,
    /// Its worker is back from a wait, or starts, and has not taken a task
    /// or gone to rest since: `NOT_LOOKING`, `LOOKING`, or `ADDED_LOOKING`
    /// for one the runtime added. Its own thread alone writes it, once each
    /// way for a wait and never for a task, and the scheduler does not read
    /// it: it tells the checker that a live thread looks, which `SEEKING`,
    /// a promise handed from thread to thread, may say with none behind it.
    pub(super) looks: std::sync::atomic::AtomicU8,
    /// Its worker's calls of C, which the monitor watches on their own.
    pub(super) in_c: AtomicPtr<InC>,
    /// Its worker's state for stopping the world, which says what task it
    /// runs while the world stands, as a dump's view of the scheduler shows.
    pub(super) runner: AtomicPtr<Runner>,
    /// Its worker retired, the last it wrote here: a worker that starts may
    /// take the slot (`take_slot`).
    pub(super) retired: AtomicBool,
}

/// What `Next::looks` holds.
pub(super) const NOT_LOOKING: u8 = 0;
pub(super) const LOOKING: u8 = 1;
pub(super) const ADDED_LOOKING: u8 = 2;

/// This worker looks for a task from now on, until it takes one or rests.
pub(super) fn begins_to_look() {
    if let Some(next) = own_next() {
        let looks = if worker(|w| w.added.get()) { ADDED_LOOKING } else { LOOKING };
        next.looks.store(looks, Ordering::Release);
    }
}

pub(super) struct Local(pub(super) VecDeque<*mut Task>);

unsafe impl Send for Local {}

impl Next {
    const fn new() -> Next {
        Next {
            task: AtomicPtr::new(std::ptr::null_mut()),
            since: AtomicU64::new(0),
            tasks: Mutex::new(Local(VecDeque::new())),
            count: AtomicUsize::new(0),
            waiting: AtomicU64::new(0),
            domain: AtomicUsize::new(0),
            turns: AtomicU64::new(0),
            held: AtomicBool::new(false),
            beside: AtomicBool::new(false),
            alive: AtomicBool::new(false),
            free: AtomicBool::new(true),
            looks: std::sync::atomic::AtomicU8::new(NOT_LOOKING),
            in_c: AtomicPtr::new(std::ptr::null_mut()),
            runner: AtomicPtr::new(std::ptr::null_mut()),
            retired: AtomicBool::new(false),
        }
    }

    /// Its worker retired: the last it writes here, after which a worker
    /// that starts may take the slot (`take_slot`).
    pub(super) fn give_up(&self) {
        self.in_c.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.retired.store(true, Ordering::Release);
    }

    /// As no worker has taken it yet, but for `turns`, which only moves, and
    /// what the tasks wait in, `tasks`, `count` and `task`, which every
    /// worker leaves empty.
    fn clear(&self) {
        self.held.store(false, Ordering::Relaxed);
        self.beside.store(false, Ordering::Relaxed);
        self.alive.store(false, Ordering::Relaxed);
        self.free.store(true, Ordering::Relaxed);
        self.looks.store(NOT_LOOKING, Ordering::Relaxed);
        self.in_c.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.runner.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.retired.store(false, Ordering::Relaxed);
    }

    pub(super) fn tasks(&self) -> MutexGuard<'_, Local> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Half of the tasks another worker started and has not run, the first to
/// run here and the rest to this worker's own, and whether more wait; or
/// whether some wait for less than they must, to look at again in a
/// moment. Tasks wait `NEXT_WAIT` before another worker of their domain
/// takes them, as a task next does: those that end sooner end on the worker
/// that started them, in the caches where they were made, and the others
/// are shared out as soon; and `CROSS_WAIT` before one of another domain
/// does, as crossing to it costs their caches. A worker past the slots,
/// with no queue of its own to keep the rest in, takes one alone: the one
/// that waits for the network's events, told to look for them
/// (`tell_poller`), may be such a worker.
pub(super) fn steal() -> Result<(*mut Task, bool), bool> {
    steal_from(nexts(), own_next())
}

/// As `steal`, from the queues of `slots`, for a worker whose own is `own`.
fn steal_from<'a>(slots: impl Iterator<Item = &'a Next>, own: Option<&'a Next>) -> Result<(*mut Task, bool), bool> {
    // The clock and the domain are read once a worker has tasks to take,
    // which is seldom when this one looks for them.
    let mut clock = None;
    let mut young = false;
    for other in slots.filter(|other| own.is_none_or(|own| !std::ptr::eq(*other, own))) {
        if other.count.load(Ordering::Relaxed) == 0 {
            continue;
        }
        let (now, here) = *clock.get_or_insert_with(|| {
            let here = super::domains::here();
            if let Some(own) = own {
                own.domain.store(here, Ordering::Relaxed);
            }
            (nanos(), here)
        });
        let since = other.waiting.load(Ordering::Relaxed);
        if now.saturating_sub(since) < wait_from(here, other) {
            young = true;
            continue;
        }
        let Ok(mut theirs) = other.tasks.try_lock() else { continue };
        let count = if own.is_some() { theirs.0.len().div_ceil(2) } else { theirs.0.len().min(1) };
        if count == 0 {
            continue;
        }
        let more = theirs.0.len() > 1;
        let mut taken: VecDeque<*mut Task> = theirs.0.drain(..count).collect();
        other.count.fetch_sub(count, Ordering::Relaxed);
        // The half it leaves stays with its worker a while more; one past
        // the slots takes one only as it has no queue for the rest, which
        // stay as takeable as they were, for the worker its `more` wakes.
        if own.is_some() {
            other.waiting.store(now, Ordering::Relaxed);
        }
        drop(theirs);
        let Some(first) = taken.pop_front() else { continue };
        if let Some(own) = own
            && !taken.is_empty()
        {
            // They waited already: another worker may take some at once.
            let mut mine = own.tasks();
            if mine.0.is_empty() {
                own.waiting.store(since, Ordering::Relaxed);
            }
            mine.0.extend(taken.iter().copied());
            // In one order with the look at who sleeps, for the wake that `more`
            // owes, as in `enqueue_owing`.
            own.count.fetch_add(taken.len(), Ordering::SeqCst);
        }
        return Ok((first, more));
    }
    Err(young)
}

/// Whether tasks wait in a worker's own queue.
pub(super) fn waiting_somewhere() -> bool {
    nexts().any(|next| next.count.load(Ordering::SeqCst) > 0)
}

/// The first of the tasks this worker's tasks started.
pub(super) fn own_started() -> Option<*mut Task> {
    let own = own_next()?;
    if own.count.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let task = own.tasks().0.pop_front()?;
    own.count.fetch_sub(1, Ordering::Relaxed);
    Some(task)
}

/// The tasks waiting in workers' own queues.
pub(super) fn waiting_local() -> Vec<*mut Task> {
    nexts().flat_map(|next| next.tasks().0.iter().copied().collect::<Vec<_>>()).collect()
}

/// Every worker's `Next`, which an idle worker takes a task from when the
/// worker that has it runs another for long: read without a lock, as every
/// idle worker reads them, and as a worker does before it waits for the
/// network. One after another: each made at the start of its thread's
/// first block put them all in one set of the caches, which a worker that
/// read more than eight missed every time. A worker past the last has none.
pub(super) static NEXTS: [Next; 1024] = [const { Next::new() }; 1024];
pub(super) static NEXT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The slot of a worker that starts, `beside` a held one or not, among
/// `slots` of which `taken` were taken since the runtime started, `NEXTS`
/// and `NEXT_COUNT` but in tests: one whose worker retired, so that a
/// program whose workers come and go, as those put in the place of calls of
/// C, never runs out of them; else the next never taken; none past the last.
pub(super) fn take_slot(slots: &'static [Next], taken: &AtomicUsize, beside: bool) -> Option<&'static Next> {
    let again = slots[..taken.load(Ordering::Acquire).min(slots.len())].iter().find(|next| {
        next.retired.load(Ordering::Relaxed)
            && next.retired.compare_exchange(true, false, Ordering::Acquire, Ordering::Relaxed).is_ok()
    });
    let next = match again {
        Some(next) => {
            // The worker that retired let its mark go and handed what waited
            // here to the queue, under the queue's lock, and let its calls
            // of C go.
            debug_assert!(!next.held.load(Ordering::Relaxed) && next.in_c.load(Ordering::Relaxed).is_null());
            debug_assert!(next.task.load(Ordering::Relaxed).is_null() && next.count.load(Ordering::Relaxed) == 0);
            next.turns.store(next.turns.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
            next
        }
        None => slots.get(taken.fetch_add(1, Ordering::AcqRel))?,
    };
    next.domain.store(super::domains::here(), Ordering::Relaxed);
    next.beside.store(beside, Ordering::Relaxed);
    next.free.store(false, Ordering::Release);
    Some(next)
}

/// Every slot of `slots` taken as new, and none taken, as the runtime starts
/// again (`unload`), its threads gone: a mark, a call of C or a retirement
/// left on one would be the next worker's, and two workers that start would
/// take one slot, one as never taken and one as retired.
pub(super) fn clear_slots(slots: &'static [Next], taken: &AtomicUsize) {
    slots[..taken.load(Ordering::SeqCst).min(slots.len())].iter().for_each(Next::clear);
    taken.store(0, Ordering::SeqCst);
}

/// This worker's next, read by tasks as they wake others: through
/// `worker`, or a task that resumes on another thread writes the next of
/// the worker it ran on before, which may sleep.
pub(super) fn own_next() -> Option<&'static Next> {
    worker(|w| w.own_next.get())
}

/// How long a task waits next to a worker that runs another before an idle
/// worker takes it, so that tasks that could run in parallel still do.
pub(super) const NEXT_WAIT: Duration = Duration::from_micros(20);
/// How long they wait before an idle worker of another domain of cores
/// takes them (`domains`).
pub(super) const CROSS_WAIT: Duration = Duration::from_micros(200);

/// How long the tasks of `other` wait before a worker in domain `here`
/// takes them.
fn wait_from(here: usize, other: &Next) -> u64 {
    match other.domain.load(Ordering::Relaxed) == here {
        true => NEXT_WAIT.as_nanos() as u64,
        false => CROSS_WAIT.as_nanos() as u64,
    }
}
/// When a worker was last woken for a task waiting next.
pub(super) static NEXT_WOKE: AtomicU64 = AtomicU64::new(0);
/// How many workers sleep, as the queue counts them, read without its lock.
pub(super) static IDLE: AtomicUsize = AtomicUsize::new(0);
/// A worker of the domain was woken for tasks, or looks for them since: no
/// other of the domain is woken until it finds one or sleeps again, and then
/// it wakes the next if more wait, as Go's scheduler wakes a thread only
/// when none looks for work. Workers that look at once would read what the
/// busy ones write all the time, and slow them. Set under the queue's lock.
pub(super) static SEEKING: [AtomicBool; super::domains::MOST] =
    [const { AtomicBool::new(false) }; super::domains::MOST];

/// Whether a worker looks for tasks in any domain.
pub(super) fn seeking_anywhere() -> bool {
    SEEKING[..super::domains::count()].iter().any(|seeking| seeking.load(Ordering::SeqCst))
}

/// The domain to wake a worker in for tasks made in `here`: `here`, when one
/// sleeps there and none of it looks; or, when none sleeps there, another
/// where one sleeps and none looks (the model of `testing/models/tests/
/// wake_domains.to`).
fn domain_to_wake(queue: &Queue, here: usize) -> Option<usize> {
    if queue.idle_in[here] > 0 {
        return (!SEEKING[here].load(Ordering::SeqCst)).then_some(here);
    }
    (0..super::domains::count()).find(|&domain| queue.idle_in[domain] > 0 && !SEEKING[domain].load(Ordering::SeqCst))
}

/// Wakes a worker that sleeps in `domain` to look for tasks there.
fn wake_in(mut queue: MutexGuard<'static, Queue>, domain: usize) {
    let woken = waking_in(&mut queue, domain);
    drop(queue);
    woken.wake();
}

/// `wake_in` under the queue's lock: the wake it then makes.
fn waking_in(queue: &mut Queue, domain: usize) -> Woken {
    queue.waking[domain] = true;
    SEEKING[domain].store(true, Ordering::SeqCst);
    Woken::Asleep(asleep_in(queue, domain))
}

/// A wake chosen under the queue's lock and made once it is let go.
pub(super) enum Woken {
    Nothing,
    Asleep(&'static Condvar),
    /// The worker that waits for the network's events.
    Polling,
    /// None asleep and every worker busy: the monitor watches.
    Busy,
}

impl Woken {
    pub(super) fn wake(self) {
        match self {
            Woken::Nothing => {}
            Woken::Asleep(asleep) => asleep.notify_one(),
            Woken::Polling => {
                if let Some(poller) = crate::poll::poller() {
                    poller.wake();
                }
            }
            Woken::Busy => watch_busy(),
        }
    }
}

/// A domain where a worker sleeps, `here` first.
fn domain_asleep(queue: &Queue, here: usize) -> Option<usize> {
    if queue.idle_in[here] > 0 {
        return Some(here);
    }
    (0..super::domains::count()).find(|&domain| queue.idle_in[domain] > 0)
}

/// Nanoseconds of the system's monotonic clock, read straight: through
/// `Instant` a stamp cost a check of its epoch and a subtraction of two
/// readings besides the reading.
pub(crate) fn nanos() -> u64 {
    super::cancel::monotonic(false)
}

pub(super) fn nexts() -> impl Iterator<Item = &'static Next> {
    NEXTS[..NEXT_COUNT.load(Ordering::Acquire).min(NEXTS.len())].iter()
}

/// The tasks waiting next to their workers.
pub(super) fn waiting_next() -> Vec<*mut Task> {
    nexts().map(|next| next.task.load(Ordering::Acquire)).filter(|task| !task.is_null()).collect()
}

/// A task another worker has had next for longer than `NEXT_WAIT`, taken
/// from it; and whether one waits there for less.
pub(super) fn take_next() -> (Option<*mut Task>, bool) {
    let mine = own_next().map(|next| next as *const Next);
    let mut clock = None;
    let mut young = false;
    for next in nexts().filter(|next| Some(*next as *const Next) != mine) {
        let task = next.task.load(Ordering::Acquire);
        if task.is_null() {
            continue;
        }
        let (now, here) = *clock.get_or_insert_with(|| (nanos(), super::domains::here()));
        if now.saturating_sub(next.since.load(Ordering::Relaxed)) < wait_from(here, next) {
            young = true;
        } else if next.task.compare_exchange(task, std::ptr::null_mut(), Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return (Some(task), young);
        }
    }
    (None, young)
}

/// Makes a notified task runnable: one that the running task notifies runs
/// next on its thread, and the one it replaces there, if any, goes to the
/// queue.
pub(super) fn schedule(task: *mut Task) {
    schedule_owing(task).pay();
}

/// `schedule` up to the wake it owes, which a delivery pays once it marked
/// the task's wait delivered (decision 392): the task is where a worker
/// takes it, and the wake touches neither it nor its wait.
pub(super) fn schedule_owing(task: *mut Task) -> Owed {
    if !current().is_null()
        && exploring().is_none()
        && let Some(next) = own_next()
    {
        let now = nanos();
        next.since.store(now, Ordering::Relaxed);
        let replaced = next.task.swap(task, Ordering::SeqCst);
        if !replaced.is_null() {
            return Owed::Next(Some(replaced));
        }
        // An idle worker takes it if this one runs on for long, as Go's
        // scheduler steals `runnext` from a processor busy for a while: one
        // woken now and then, not at every task two tasks hand each other.
        if now.saturating_sub(NEXT_WOKE.load(Ordering::Relaxed)) < 5 * NEXT_WAIT.as_nanos() as u64 {
            return Owed::Next(None);
        }
        NEXT_WOKE.store(now, Ordering::Relaxed);
        return Owed::NextIdle;
    }
    enqueue_owing(task)
}

/// Makes a task runnable: one a running task starts in its worker's own
/// queue, which idle workers take from; others in the queue every worker
/// takes from.
pub(super) fn enqueue(task: *mut Task) {
    enqueue_owing(task).pay();
}

/// `enqueue` up to the wake it owes, as `schedule_owing`.
fn enqueue_owing(task: *mut Task) -> Owed {
    if !current().is_null()
        && exploring().is_none()
        && let Some(own) = own_next()
    {
        let mut tasks = own.tasks();
        tasks.0.push_back(task);
        let first = tasks.0.len() == 1;
        #[cfg(test)]
        tests::pushed();
        // Counted under the lock it is pushed with: another worker takes half
        // of what is there and counts it off, and a task there not counted yet
        // would leave none counted, so that who looks next sleeps, while this
        // worker, whose queue was not empty, wakes nobody
        // (testing/models/tests/own_queue.to). And counted before the idle
        // workers are read: a worker that goes to sleep counts itself idle
        // before it reads these (`work`), so one of the two sees the other. The
        // first that waits wakes a worker, which takes some once they waited
        // for a while, and wakes the next if more wait; the next wait with it,
        // so that short tasks end where they started.
        own.count.fetch_add(1, Ordering::SeqCst);
        drop(tasks);
        if first {
            own.waiting.store(nanos(), Ordering::Relaxed);
            return Owed::Own;
        }
        return Owed::Nothing;
    }
    let mut queue = queue();
    queue.runnable.push_back(task);
    // Any worker that looks takes from the queue.
    if looks_next() || seeking_anywhere() {
        return Owed::Nothing;
    }
    // One worker woken at a time, not one for each task: the one woken
    // wakes the next if it finds more.
    Owed::Shared(waking_ready(&mut queue))
}

/// The wake for a task in the queue that every worker takes from.
pub(super) fn waking_ready(queue: &mut Queue) -> Woken {
    if seeking_anywhere() {
        return Woken::Nothing;
    }
    match domain_asleep(queue, super::domains::here()) {
        Some(domain) => waking_in(queue, domain),
        None => waking_one(queue),
    }
}

/// The wake that making a task runnable owes once the task is pushed.
pub(super) enum Owed {
    Nothing,
    /// Woken next to this worker: the monitor watches until it runs, and
    /// the task it replaced there, if any, goes to the queue.
    Next(Option<*mut Task>),
    /// Woken next, with an idle worker woken now and then to take it.
    NextIdle,
    /// The first in this worker's own queue.
    Own,
    /// In the queue every worker takes from: the wake chosen under its
    /// lock, so that the wakes of a batch take no lock that one holds.
    Shared(Woken),
    /// A task pinned to its thread, which waits there.
    Pinned,
}

impl Owed {
    pub(super) fn pay(self) {
        // A wake may take a lock, or let a recorded run's baton go, which a
        // thread waits for with no claim undelivered (decision 392).
        none_undelivered("a wake is paid");
        match self {
            Owed::Nothing => {}
            Owed::Next(replaced) => {
                // The monitor watches until it runs: its waker may compute
                // for long, and the wakes below are rationed.
                super::foreign::watch_next();
                if let Some(replaced) = replaced {
                    enqueue(replaced);
                }
            }
            Owed::NextIdle => {
                super::foreign::watch_next();
                wake_idle();
            }
            Owed::Own => tell_another(),
            Owed::Shared(woken) => woken.wake(),
            Owed::Pinned => {
                // Where one thread at a time runs the program, who has the
                // turn gives it at its look.
                if exploring().is_some() {
                    return super::turn::wakes_the_owner();
                }
                let _lock = PINNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                PINNED_WAKE.notify_all();
            }
        }
    }
}

/// Tasks wait that this worker leaves to another: one that sleeps is woken to
/// look. With none idle the monitor watches until one takes them, as for a task
/// woken next: this worker may compute for long, and the monitor may sleep,
/// having seen nothing waiting.
pub(super) fn tell_another() {
    match IDLE.load(Ordering::SeqCst) {
        0 => super::foreign::watch_busy(),
        _ => wake_idle(),
    }
}

/// Wakes a worker that sleeps to look for tasks, unless one looks already.
pub(super) fn wake_idle() {
    if IDLE.load(Ordering::SeqCst) == 0 {
        return;
    }
    let here = super::domains::here();
    if SEEKING[here].load(Ordering::SeqCst) {
        return;
    }
    let queue = queue();
    if let Some(domain) = domain_to_wake(&queue, here) {
        wake_in(queue, domain);
    }
}

/// Whether this worker looks at the queue next, once.
pub(super) fn looks_next() -> bool {
    worker(|w| w.looks_next.replace(false))
}

/// Whether a worker found nothing but work on the host keeping the program
/// from standing still, and sleeps on it.
pub(super) static HOST_WATCHED: AtomicBool = AtomicBool::new(false);

/// The end of work on the host, which counts down after the task it ran
/// for is runnable, so that no worker sees a moment with neither and reports
/// a deadlock: a worker that went to sleep meanwhile saw the work and
/// reported none, and nothing woke it when the program came to stand still.
/// When one sleeps on it, the last work to end has a worker look again: at
/// a deadlock, and when only a thread of C could still end the wait, which
/// the worker then looks at again and again (`Stalled::MaybeC`), as no one
/// else would.
pub(crate) fn host_work_ended() {
    if HOST_WORK.fetch_sub(1, Ordering::SeqCst) != 1
        || !HOST_WATCHED.load(Ordering::SeqCst)
        || !HOST_WATCHED.swap(false, Ordering::SeqCst)
    {
        return;
    }
    look_again(queue());
}

/// What kept the program from standing still ended: has a worker look for a
/// deadlock, if there may be one, as those asleep looked before.
pub(super) fn look_again(mut queue: MutexGuard<'static, Queue>) {
    if !matches!(super::work::stalled(&mut queue), super::work::Stalled::No) {
        wake_one(queue);
    }
}

/// A retirement became owed, under the queue's lock: the workers that may
/// pay it look, those the runtime added, every one asleep, as which of them
/// pays is not known, and the one in the network's wait if it is one. The
/// given ones sleep apart and are not woken, as they would only sleep
/// again. This wake neither takes nor sets `waking` and `SEEKING`, which
/// are the tasks'. A worker that cannot pay wakes nobody for it on its way
/// to sleep.
pub(super) fn wake_for_retirement(queue: &mut Queue) {
    for (domain, ready) in READY_ADDED.iter().enumerate().take(super::domains::count()) {
        let added = queue.added_in[domain];
        if added > 0 {
            queue.called_in[domain][1] = added;
            ready.notify_all();
        }
    }
    if queue.polling
        && queue.poller_added
        && let Some(poller) = crate::poll::poller()
    {
        queue.poller_called = true;
        poller.wake();
    }
}

/// Where a worker of `domain` sleeps, apart if the runtime `added` it.
pub(super) fn sleeps_on(domain: usize, added: bool) -> &'static Condvar {
    if added { &READY_ADDED[domain] } else { &READY[domain] }
}

/// Where to wake one worker asleep in `domain` for tasks, counted as called
/// until it is back (`called_in`): one the program
/// was given while the count says one sleeps there, else one the runtime
/// added. A count that holds one woken already, not yet back under the
/// lock, may send the wake where none waits while one sleeps in the other
/// place: the one woken stands for it, as it looks once back, passes the
/// wake on while anything waits as it leaves the loop instead (`leaves`),
/// or looks if anything waits when its RECHECK ended as the wake came
/// (`work_loop`, testing/models/tests/wake.to).
fn asleep_in(queue: &mut Queue, domain: usize) -> &'static Condvar {
    let (all, added) = (queue.idle_in[domain], queue.added_in[domain]);
    let wakes_added = all <= added;
    let called = &mut queue.called_in[domain][usize::from(wakes_added)];
    *called = (*called + 1).min(if wakes_added { added } else { all - added });
    sleeps_on(domain, wakes_added)
}

/// Wakes every worker asleep, wherever it sleeps. Those its callers wait
/// for are given ones, the main thread and threads of C in calls, and at a
/// stop (`unload`) every added worker was woken already for the retirement
/// it owed, as every task ended first: the added ones are woken all the
/// same, as a stop that waited on one would never end, for a wake that
/// costs only the added workers at rest. What they are woken to see was
/// written before `queue` was locked, or under it, so that none misses the
/// wake between its look and its wait.
pub(super) fn wake_every_sleeper(mut queue: MutexGuard<'static, Queue>) {
    for domain in 0..super::domains::count() {
        let added = queue.added_in[domain];
        queue.called_in[domain] = [queue.idle_in[domain] - added, added];
    }
    drop(queue);
    READY.iter().chain(&READY_ADDED).for_each(Condvar::notify_all);
}

/// Wakes a worker to look at the queue, as for a signal that came.
pub(crate) fn wake_worker() {
    wake_one(queue());
}

/// Wakes a worker to look at the queue: one that sleeps, or the one that
/// waits for the network's events if none sleeps. Inlined, as each sleep makes
/// one: left to the compiler, a change far from it moved it out.
#[inline(always)]
pub(super) fn wake_one(mut queue: MutexGuard<'static, Queue>) {
    let woken = waking_one(&mut queue);
    drop(queue);
    woken.wake();
}

/// `wake_one` under the queue's lock: the wake it then makes.
fn waking_one(queue: &mut Queue) -> Woken {
    if let Some(domain) = domain_asleep(queue, super::domains::here()) {
        Woken::Asleep(asleep_in(queue, domain))
    } else if queue.polling {
        queue.poller_called = true;
        Woken::Polling
    } else if queue.idle == 0 {
        Woken::Busy
    } else {
        Woken::Nothing
    }
}

/// The wait for the network's events, unless no socket needs it or another
/// worker has it; `added` says whether the worker that claims it is one the
/// runtime added.
pub(super) fn claim(
    queue: &mut Queue,
    added: bool,
) -> Option<(&'static crate::poll::Poller, MutexGuard<'static, crate::poll::Polling>)> {
    let poller = crate::poll::poller().filter(|_| !queue.polling)?;
    let poll = poller.claim()?;
    queue.polling = true;
    queue.poller_added = added;
    queue.polls += 1;
    queue.unheard = false;
    watch_network();
    Some((poller, poll))
}

/// Waits for the network's events until `deadline` and makes runnable the
/// tasks they wake. With nothing else to run, this worker runs the first
/// one without waking another, as Go's scheduler does. It gives whether it
/// was told to look as a woken worker does (`POLLER_TOLD`).
pub(super) fn poll(
    poller: &'static crate::poll::Poller,
    poll: MutexGuard<'static, crate::poll::Polling>,
    deadline: Option<Instant>,
) -> (MutexGuard<'static, Queue>, bool) {
    let events = worker(|w| {
        if w.events.get().is_null() {
            w.events.set(Box::into_raw(Box::default()));
            kept().events.set(w.events.get());
        }
        w.events.get()
    });
    // Waking queues what waits, and polls nothing that could wait here again.
    let events = unsafe { &mut *events };
    poller.wait(poll, deadline, events);
    let mut queue = queue();
    // Before the queue says that it is back, which the checker reads under
    // the same lock.
    begins_to_look();
    (queue.polling, queue.poller_called) = (false, false);
    let told = POLLER_TOLD.swap(false, Ordering::SeqCst);
    let alone = queue.runnable.is_empty();
    drop(queue);
    if WATCHER_ASLEEP.load(Ordering::Relaxed) && WATCHER_ASLEEP.swap(false, Ordering::SeqCst) {
        WATCHER.unpark();
    }
    worker(|w| w.looks_next.set(alone));
    events.wake();
    turn_host();
    worker(|w| w.looks_next.set(false));
    (self::queue(), told)
}

/// The worker that waits for the network's events was told to look as a
/// woken one does, and may take a task woken next to a held worker, which
/// nothing else wakes it for: set by the monitor (`watch_held`) under the
/// queue's lock while it waits there, taken by it back from the wait under
/// the same lock (`poll`), so that it is never left set with none waiting.
pub(super) static POLLER_TOLD: AtomicBool = AtomicBool::new(false);

/// Tells the worker that waits for the network's events, if one does, to
/// look as a woken one does: once until it has.
pub(super) fn tell_poller(polling: bool) {
    if polling
        && !POLLER_TOLD.swap(true, Ordering::SeqCst)
        && let Some(poller) = crate::poll::poller()
    {
        poller.wake();
    }
}

pub(super) static WATCHER: ThreadSlot = ThreadSlot::new();
pub(super) static WATCHER_ASLEEP: AtomicBool = AtomicBool::new(false);
/// How long the network may go without a worker waiting for its events.
pub(super) const WATCH_PERIOD: Duration = Duration::from_millis(10);

/// The program has a socket, or a worker waits for the network's events: the
/// watcher looks after them. One worker, exploring orders, waits for them
/// itself: nothing else wakes it.
pub(crate) fn watch_network() {
    if exploring().is_none() {
        WATCHER.start_once(|| spawn_thread(Some(64 * 1024), watch));
    }
}

/// Watches the network when no worker waited for its events in a period, as
/// when the one that did runs a long task since: one that sleeps wakes to
/// wait for them (as Go's `sysmon` polls). With every worker held, computing
/// or in C, events that came wait for one as a task does (`tasks_wait`): the
/// monitor finds it one, which takes them. Here nothing takes them, as what
/// they run is a worker's. Sleeps while a worker waits for them.
pub(super) fn watch() {
    let mut seen = 0;
    loop {
        std::thread::sleep(WATCH_PERIOD);
        if stopping() {
            return;
        }
        let mut queue = queue();
        let unattended = !queue.polling && queue.polls == seen;
        seen = queue.polls;
        if queue.polling {
            WATCHER_ASLEEP.store(true, Ordering::SeqCst);
            drop(queue);
            if !stopping() {
                WATCHER.park();
            }
            continue;
        }
        if unattended && queue.idle == 0 && crate::poll::poller().is_some_and(|poller| poller.has_events()) {
            queue.unheard = true;
            // A worker that picks a task looks at the network at its next.
            queue.picks = u32::MAX;
            drop(queue);
            watch_busy();
            continue;
        }
        let asleep = domain_asleep(&queue, 0).filter(|_| unattended).map(|domain| asleep_in(&mut queue, domain));
        drop(queue);
        if let Some(asleep) = asleep {
            asleep.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Next, Task, clear_slots, steal_from, take_slot};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// How many tasks were pushed in a worker's own queue since the test below
    /// began, and how many of them ran.
    static PUSHED: AtomicUsize = AtomicUsize::new(usize::MAX);
    static BEGAN: AtomicUsize = AtomicUsize::new(0);

    /// Whether `done` came to be so in `most`.
    fn comes(most: Duration, done: impl Fn() -> bool) -> bool {
        let since = Instant::now();
        while !done() {
            if since.elapsed() > most {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    /// A worker pushed a task in its own queue. In the test below the one that
    /// pushes the second stops here until another worker took the first and
    /// the third sleeps again, or for a moment where none can take it.
    pub(super) fn pushed() {
        if PUSHED.load(Ordering::SeqCst) == usize::MAX || PUSHED.fetch_add(1, Ordering::SeqCst) != 1 {
            return;
        }
        let taken = comes(Duration::from_millis(200), || BEGAN.load(Ordering::SeqCst) == 1);
        // Time is what is under test: long for a look, so that whoever was
        // woken for the second looked.
        std::thread::sleep(Duration::from_millis(50));
        eprintln!("held at the second, the first {}", if taken { "taken" } else { "not taken" });
    }

    unsafe extern "C" fn meets(_: *mut u8) {
        BEGAN.fetch_add(1, Ordering::SeqCst);
        assert!(comes(Duration::from_secs(20), || BEGAN.load(Ordering::SeqCst) == 2), "the second never began");
    }

    /// Two tasks started in a row by a task that then computes: each begins on
    /// another worker, also where the system stops the thread that starts them
    /// as it pushed the second and a worker takes the first meanwhile.
    unsafe extern "C" fn starts_two() -> i32 {
        super::super::start_workers();
        assert!(comes(Duration::from_secs(20), || super::IDLE.load(Ordering::SeqCst) == 2), "the others never slept");
        PUSHED.store(0, Ordering::SeqCst);
        let joins = [(); 2].map(|()| {
            let body = crate::tondo_rt_fn_new(meets as *const u8, 0, None, None);
            unsafe { super::super::tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) }
        });
        let began = comes(Duration::from_secs(10), || BEGAN.load(Ordering::SeqCst) == 2);
        assert!(began, "a task pushed waits with a worker asleep, and nobody was woken for it");
        for join in joins {
            unsafe {
                super::super::tondo_rt_join_wait(join, std::ptr::null_mut());
                super::super::tondo_rt_join_release(join);
            }
        }
        eprintln!("both began");
        0
    }

    #[test]
    fn a_worker_stopped_as_it_pushed_a_task_leaves_it_to_another() {
        let path = "tasks::workers::tests::a_worker_stopped_as_it_pushed_a_task_leaves_it_to_another";
        if !crate::passes_alone(path, Some("both began")) {
            return;
        }
        // Read once, by the first that asks for it, which is below.
        unsafe { std::env::set_var("TONDO_WORKERS", "3") };
        assert_eq!(super::super::run_main(starts_two), 0);
    }

    /// A worker past the slots, with no queue of its own, takes the tasks
    /// that another worker started and has not run one at a time, where
    /// before it took none: the one that waits for the network's events,
    /// told at every look of the monitor to take them, may be one. Those it
    /// leaves waited as long as the one it took, and are taken as soon.
    #[test]
    fn a_worker_with_no_slot_takes_another_s_tasks_one_at_a_time() {
        static SLOTS: [Next; 1] = [const { Next::new() }; 1];
        let started = &SLOTS[0];
        let (first, second) =
            (std::ptr::without_provenance_mut::<Task>(8), std::ptr::without_provenance_mut::<Task>(16));
        started.tasks().0.extend([first, second]);
        started.count.store(2, Ordering::Relaxed);
        // Waiting since the clock's start: past the wait of any domain.
        started.waiting.store(0, Ordering::Relaxed);
        assert_eq!(steal_from(SLOTS.iter(), None), Ok((first, true)));
        assert_eq!(started.count.load(Ordering::Relaxed), 1);
        assert_eq!(steal_from(SLOTS.iter(), None), Ok((second, false)));
        assert_eq!(started.count.load(Ordering::Relaxed), 0);
        assert_eq!(steal_from(SLOTS.iter(), None), Err(false));
    }

    /// A worker that starts takes the slot of one that retired before one
    /// never taken, its count moved so that the monitor does not judge it by
    /// the task the last one stayed on; and once the runtime clears its
    /// slots as it starts again, every worker having retired as it stopped,
    /// two workers that start take two, with nothing of the last ones. A
    /// slot no worker took, or cleared, runs nothing, which the monitor
    /// does not judge.
    #[test]
    fn a_retired_workers_slot_is_taken_again_and_cleared_with_the_runtime() {
        static SLOTS: [Next; 3] = [const { Next::new() }; 3];
        static TAKEN: AtomicUsize = AtomicUsize::new(0);
        let take = |beside| take_slot(&SLOTS, &TAKEN, beside).map(|next| next as *const Next);
        let free = |next: &Next| next.free.load(Ordering::Relaxed);
        assert!(SLOTS.iter().all(free), "a slot no worker took runs a task");
        let (first, second) = (take(false), take(false));
        assert!(first.is_some() && second.is_some() && first != second);
        assert!(!free(&SLOTS[0]) && !free(&SLOTS[1]) && free(&SLOTS[2]));
        let again = &SLOTS[1];
        again.turns.store(7, Ordering::Relaxed);
        again.give_up();
        assert_eq!(take(true), second, "a slot never taken was taken before the retired one");
        assert_eq!(TAKEN.load(Ordering::SeqCst), 2);
        assert!(again.beside.load(Ordering::Relaxed) && !again.free.load(Ordering::Relaxed));
        assert_eq!(again.turns.load(Ordering::Relaxed), 8);
        SLOTS[0].held.store(true, Ordering::Relaxed);
        SLOTS.iter().take(2).for_each(Next::give_up);
        clear_slots(&SLOTS, &TAKEN);
        assert!(SLOTS.iter().all(free), "a slot cleared runs a task");
        let (first, second) = (take(false), take(false));
        assert!(first != second, "two workers took one slot");
        assert!(SLOTS.iter().all(|next| !next.held.load(Ordering::Relaxed) && !next.retired.load(Ordering::Relaxed)));
        assert!(take(false).is_some() && take(false).is_none());
    }

    /// A worker counted idle may wake before `wake_idle` takes the queue's
    /// lock: then none is woken and none is marked as looking for tasks, for
    /// a mark that no worker clears keeps every later task from waking one.
    #[test]
    fn a_worker_is_marked_looking_only_when_one_sleeps() {
        super::IDLE.store(1, Ordering::SeqCst);
        super::wake_idle();
        super::IDLE.store(0, Ordering::SeqCst);
        let waking = std::mem::take(&mut super::queue().waking).iter().any(|&waking| waking);
        let seeking = super::SEEKING.iter().any(|seeking| seeking.swap(false, Ordering::SeqCst));
        assert!(!waking && !seeking, "marked as looking with no worker asleep");
    }
}
