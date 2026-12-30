//! Calls of C: what a worker in C keeps for the monitor, which starts another
//! worker in the place of one that stays there, and a call of C back into
//! Tondo (docs/refactor.md, phase 2).

use super::*;

/// A worker's calls of C: how deeply it is inside them, and a count of
/// entries and exits that changes whenever a call starts or ends; and, for
/// stack traces, where the program made each call.
#[derive(Default)]
pub(super) struct InC {
    pub(super) depth: AtomicUsize,
    pub(super) calls: AtomicUsize,
    /// For each of the first calls deep, the outermost first, the frame of the
    /// code that called C, and where it called from.
    frames: [AtomicUsize; FIRST],
    returns: [AtomicUsize; FIRST],
    /// When each started, while a tool traces the program.
    started: [AtomicU64; FIRST],
    /// The same of those past them, in lists each twice as long as the one
    /// before, made as a thread first goes so deep and kept with it.
    more: [std::sync::OnceLock<Box<[Deep]>>; 20],
    /// Whether another worker took this one's place during the current call.
    pub(super) replaced: AtomicBool,
    /// Whether the thread is one of C's, not a worker, whose calls of C hold
    /// no worker: the monitor starts none in its place (`Task::native`).
    pub(super) native: AtomicBool,
}

/// A call past the first ones: the frame of the code that called C, where it
/// called from, and when it started.
type Deep = (AtomicUsize, AtomicUsize, AtomicU64);

/// How many calls deep are kept beside their count, where no list is needed.
const FIRST: usize = 8;

impl InC {
    /// Where the call `at` deep was made, the frame of the code that called C
    /// and where in it, and when it started: there once such a call was made. A
    /// signal's handler may ask it.
    fn made(&self, at: usize) -> Option<(usize, usize, u64)> {
        let (frame, from, started) = self.kept(at)?;
        let relaxed = Ordering::Relaxed;
        Some((frame.load(relaxed), from.load(relaxed), started.load(relaxed)))
    }

    /// What keeps the call `at` deep, unless it is past the first ones and no call
    /// went so deep yet.
    fn kept(&self, at: usize) -> Option<(&AtomicUsize, &AtomicUsize, &AtomicU64)> {
        if let Some(frame) = self.frames.get(at) {
            return Some((frame, &self.returns[at], &self.started[at]));
        }
        let (list, place) = InC::list(at)?;
        let (frame, from, started) = self.more.get(list)?.get()?.get(place)?;
        Some((frame, from, started))
    }

    /// Keeps `call` as the one `at` deep, where that has its room, and gives what was
    /// there: a signal may come as this thread writes it.
    fn replaces(&self, at: usize, call: Option<(usize, usize, u64)>) -> Option<(usize, usize, u64)> {
        let (before, (frame, from, started)) = (self.made(at)?, self.kept(at)?);
        let call = call?;
        frame.store(call.0, Ordering::Relaxed);
        from.store(call.1, Ordering::Relaxed);
        started.store(call.2, Ordering::Relaxed);
        Some(before)
    }

    /// Keeps where the call `at` deep is made, and when it started.
    #[inline(always)]
    fn begins(&self, at: usize, (frame, from): (usize, usize), started: impl Fn() -> u64) {
        if let (Some(kept), Some(returns)) = (self.frames.get(at), self.returns.get(at)) {
            kept.store(frame, Ordering::Relaxed);
            returns.store(from, Ordering::Relaxed);
            self.started[at].store(started(), Ordering::Relaxed);
        } else {
            self.keep_deep(at, (frame, from, started()));
        }
    }

    /// Keeps a call past the first ones, whose list is made if it is the first
    /// there. Apart from them, so that a call that is no deeper pays nothing.
    #[cold]
    #[inline(never)]
    fn keep_deep(&self, at: usize, (frame, from, started): (usize, usize, u64)) {
        let Some((kept, place, list)) = InC::list(at).and_then(|(list, at)| Some((self.more.get(list)?, at, list)))
        else {
            return;
        };
        let call = &kept.get_or_init(|| (0..FIRST << (list + 1)).map(|_| Default::default()).collect())[place];
        call.0.store(frame, Ordering::Relaxed);
        call.1.store(from, Ordering::Relaxed);
        call.2.store(started, Ordering::Relaxed);
    }

    /// When a call past the first ones started, or 0.
    #[cold]
    #[inline(never)]
    fn started_deep(&self, at: usize) -> u64 {
        self.made(at).map_or(0, |(_, _, started)| started)
    }

    /// The list of `more` that holds the call `at` deep, past the first ones,
    /// and its place there.
    fn list(at: usize) -> Option<(usize, usize)> {
        let past = at.checked_add(FIRST)?;
        let list = (past / FIRST).ilog2();
        Some((list as usize - 1, past - (FIRST << list)))
    }

    /// The calls in progress that the task whose stack has these bounds
    /// made, innermost first: the frame of the code that called C, which
    /// says whose the call is, so that no call pays to say it, and where in
    /// it it called.
    pub(super) fn calls_on(&self, bounds: (usize, usize)) -> impl Iterator<Item = (usize, usize)> + Clone {
        let calls = (0..self.depth.load(Ordering::SeqCst)).rev().filter_map(|at| self.made(at));
        calls.map(|(frame, from, _)| (frame, from)).filter(move |&(frame, _)| within(frame, bounds))
    }

    /// Whether it is inside more calls than a live build changes under: past
    /// eight a reload is refused (toolchain 7.10) and a panic is not held.
    pub(super) fn deeper(&self) -> bool {
        self.depth.load(Ordering::SeqCst) > FIRST
    }
}

/// Every thread that runs Tondo code, which the monitor watches in its calls of C.
pub(super) static CALLERS: Mutex<Vec<&'static InC>> = Mutex::new(Vec::new());
/// Those of threads that ended, for the next: a list of them taken before
/// may still read one.
static SPARE_CALLERS: Mutex<Vec<&'static InC>> = Mutex::new(Vec::new());
/// The calls of C made by threads that ended.
pub(super) static ENDED_C_CALLS: AtomicUsize = AtomicUsize::new(0);
pub(super) static MONITOR: ThreadSlot = ThreadSlot::new();
pub(super) static MONITOR_ASLEEP: AtomicBool = AtomicBool::new(false);
/// The monitor's looks, counted as it makes them: what the checker sees of
/// whether it looks (16.14), rather than what its flag says.
pub(super) static MONITOR_LOOKS: AtomicU64 = AtomicU64::new(0);
/// How often the monitor looks: a call still in C after one look and the
/// next is long, and blocks its worker.
pub(super) const MONITOR_PERIOD: Duration = Duration::from_millis(1);

/// Whether the program exports functions, which C calls by their symbols.
pub(crate) static EXPORTS: AtomicBool = AtomicBool::new(false);

/// Whether C may have a function of the program to call: one a call of C
/// gave it, or one it calls by its symbol.
pub(super) fn known_to_c() -> bool {
    EXPORTS.load(Ordering::Relaxed)
        || ENDED_C_CALLS.load(Ordering::SeqCst) > 0
        || CALLERS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|state| state.calls.load(Ordering::SeqCst) > 0)
}

/// This thread's calls of C, once it ran Tondo code.
pub(super) fn in_c_here() -> *const InC {
    worker(|w| w.in_c.get())
}

/// The same, made with its `Runner`, before it runs any: the handler of a signal that
/// calls the program may come at any moment of it, also as it allocates or holds a
/// lock (`called_from_outside`).
pub(super) fn in_c() -> &'static InC {
    let here = in_c_here();
    if !here.is_null() {
        return unsafe { &*here };
    }
    let spare = SPARE_CALLERS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let new: &'static InC = spare.unwrap_or_else(|| Box::leak(Box::default()));
    new.native.store(unsafe { current().as_ref() }.is_some_and(|task| task.native), Ordering::SeqCst);
    CALLERS.lock().unwrap_or_else(|e| e.into_inner()).push(new);
    worker(|w| w.in_c.set(new));
    kept().in_c.set(new);
    new
}

/// As a thread that ran Tondo code ends: its calls leave the list and its count,
/// and serve the next such thread.
pub(super) fn in_c_ended(kept: &Kept) {
    let Some(state) = (unsafe { kept.in_c.replace(std::ptr::null()).as_ref() }) else { return };
    CALLERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|&other| !std::ptr::eq(other, state));
    // `calls` counts entries and exits, all made.
    ENDED_C_CALLS.fetch_add(state.calls.swap(0, Ordering::SeqCst) / 2, Ordering::SeqCst);
    // C may end its thread inside a call of its own, whose stand-in stays for it.
    if state.depth.swap(0, Ordering::SeqCst) == 0 {
        out_of_c(state);
    }
    state.replaced.store(false, Ordering::SeqCst);
    SPARE_CALLERS.lock().unwrap_or_else(|e| e.into_inner()).push(state);
}

/// Compiled code calls this before a C function: while the call lasts the
/// worker runs nothing else, so the monitor may start another in its place.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_foreign_enter() {
    REACHED_OUTSIDE.store(true, Ordering::Relaxed);
    uses(OUTSIDE);
    let state = in_c();
    state.calls.fetch_add(1, Ordering::SeqCst);
    let depth = state.depth.load(Ordering::Relaxed);
    // The caller's frame lives while C runs; this function's own is gone once
    // it returns, and C may write over it.
    let fp = crate::trace::frame_pointer();
    let (caller, address) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
    state.begins(depth, (caller, address), || if recorder::on() { recorder::now() } else { 0 });
    state.depth.fetch_add(1, Ordering::SeqCst);
    // C follows no references of Tondo values. Only now, with the call
    // written: whoever stopped the world finds a task out of Tondo code
    // either in its call or switched out.
    leave_for_c();
    // Where one thread at a time runs the program, no other is started in its
    // place, unless a call of a thread of C waits for the turn.
    if exploring().is_some() {
        orders::c_goes_on();
        super::turn::goes_away();
        crate::replay::calls_c();
        return;
    }
    MONITOR.start_once(|| spawn_quiet(Some(64 * 1024), monitor));
    if MONITOR_ASLEEP.load(Ordering::SeqCst) && MONITOR_ASLEEP.swap(false, Ordering::SeqCst) {
        MONITOR.unpark();
    }
}

/// The calls of C in progress that the running task, whose stack has these
/// bounds, made, innermost first (`InC::calls_on`): it stays on its thread
/// meanwhile, which keeps them.
pub(crate) fn own_calls(bounds: (usize, usize)) -> impl Iterator<Item = (usize, usize)> + Clone {
    calls_of(in_c_here(), bounds)
}

/// The same of the thread whose calls of C are `in_c`.
pub(super) fn calls_of(in_c: *const InC, bounds: (usize, usize)) -> impl Iterator<Item = (usize, usize)> + Clone {
    unsafe { in_c.as_ref() }.into_iter().flat_map(move |state| state.calls_on(bounds))
}

/// Whether this thread is in a call of C, or in what one called back.
#[inline(always)]
pub(crate) fn under_c() -> bool {
    unsafe { in_c_here().as_ref() }.is_some_and(|state| state.depth.load(Ordering::Relaxed) > 0)
}

/// The frame of the code of the running task, whose stack has these bounds,
/// that made its innermost call of C in progress; 0 when it is past those a
/// live build holds a panic under (`InC::deeper`).
pub(crate) fn innermost_call(bounds: (usize, usize)) -> usize {
    match unsafe { in_c_here().as_ref() }.filter(|state| !state.deeper()) {
        Some(state) => state.calls_on(bounds).next().map_or(0, |(frame, _)| frame),
        None => 0,
    }
}

/// Where a fault inside C goes back to: the frame of the code that made the
/// running worker's innermost call of C, and the address it called from. None
/// while a function that C called back runs, or the runtime for it, also
/// where that waits: only a call of C, and the return to it from such a
/// function, leave Tondo code for C (`leave_for_c`).
pub(crate) fn c_frame() -> Option<(usize, usize)> {
    c_frame_of(worker(|w| w.runner.get()), in_c_here())
}

/// That of the thread of `runner`, with its calls of C.
pub(super) fn c_frame_of(runner: Option<&Runner>, in_c: *const InC) -> Option<(usize, usize)> {
    if runner?.running.load(Ordering::Relaxed) != Runner::IN_C {
        return None;
    }
    let state = unsafe { in_c.as_ref()? };
    let (frame, address, _) = state.made(state.depth.load(Ordering::Relaxed).checked_sub(1)?)?;
    (frame != 0).then_some((frame, address))
}

/// A call of C a trace shows: one of a millisecond or more, in nanoseconds.
pub(super) const LONG_CALL: u64 = 1_000_000;

/// After a C function returns: a worker that was replaced meanwhile makes
/// one worker retire.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_foreign_leave() {
    if super::turn::is_one_at_a_time() {
        crate::replay::waited();
        super::turn::comes_back();
        orders::c_is_back();
    }
    enter_tondo();
    let state = in_c();
    let depth = state.depth.load(Ordering::Relaxed).wrapping_sub(1);
    let started = match state.started.get(depth) {
        Some(started) => started.load(Ordering::Relaxed),
        None => state.started_deep(depth),
    };
    if started != 0 && recorder::on() {
        let took = recorder::now().saturating_sub(started);
        if took >= LONG_CALL
            && let Some((frame, from, _)) = state.made(depth)
        {
            let walk = crate::trace::own(frame, stack_bounds().unwrap_or((0, 0)));
            let at = recorder::frames(std::iter::once(from).chain(walk));
            let task = unsafe { current().as_ref().map_or(0, |task| task.id) };
            recorder::record(recorder::Event::Call { task, took, at });
        }
    }
    state.calls.fetch_add(1, Ordering::SeqCst);
    if state.depth.fetch_sub(1, Ordering::SeqCst) == 1 {
        out_of_c(state);
    }
}

/// Back from its outermost call, a worker another stood in for gives that
/// one back: its mark comes off and the surplus goes up in one step under
/// the queue's lock, where the monitor marks and the checker counts both
/// (`checker::looked`). A call nobody stood in for pays a load. A mark
/// this load misses is one the monitor takes back itself, as it looks
/// again, after marking, whether the call is still in C (`monitor`).
#[inline(always)]
fn out_of_c(state: &InC) {
    if state.replaced.load(Ordering::SeqCst) {
        super::stalls::here(super::stalls::Point::Leave);
        gives_back(state);
    }
}

/// The worker that stood in for one that is out of C goes, once, whoever says so.
fn gives_back(state: &InC) {
    let mut queue = queue();
    if state.replaced.swap(false, Ordering::SeqCst) {
        queue.surplus += 1;
        wake_for_retirement(&mut queue);
    }
}

/// The running task ends the program in a function that C called, and leaves
/// its worker for good: nothing goes back to C's frames, on a stack that no
/// longer runs. The worker, which runs the cleanups of the others, is inside
/// no call from here on.
pub(super) fn left_in_c() {
    let Some(state) = (unsafe { in_c_here().as_ref() }) else { return };
    let calls = state.depth.load(Ordering::Relaxed);
    if calls > 0 {
        state.calls.fetch_add(calls, Ordering::SeqCst);
        state.depth.store(0, Ordering::SeqCst);
        out_of_c(state);
    }
}

/// A task waits on its worker for long, held by a tool: another worker runs
/// the others, as for a long call of C, until `step_back`. One worker,
/// exploring orders, starts no other.
pub(crate) fn step_aside() {
    if exploring().is_none() {
        // One step under the queue's lock, as the checker counts both there.
        let mut queue = queue();
        ASIDE.fetch_add(1, Ordering::SeqCst);
        queue.workers += 1;
        drop(queue);
        start_worker(Started::InPlace, None);
    }
}

/// The tasks a tool holds on their worker, for each of which another
/// worker stands in (`step_aside`).
static ASIDE: AtomicUsize = AtomicUsize::new(0);

/// How many workers stand in for one in a call of C or one whose task a
/// tool holds: none of them counts against twice the workers (16.14). A
/// mark stays on from the monitor's mark to its call's return, both made
/// under the queue's lock, which the caller holds to count with the rest.
pub(super) fn standing_in() -> usize {
    let callers = CALLERS.lock().unwrap_or_else(|e| e.into_inner());
    let in_c = callers.iter().filter(|state| state.replaced.load(Ordering::SeqCst)).count();
    in_c + ASIDE.load(Ordering::SeqCst)
}

/// The workers that bound those put beside a held one (`puts_beside`): all but
/// the ones that stand in, as one that waits in C, or whose task a tool holds,
/// uses no core meanwhile. With them counted, a stand-in that a computation held
/// left a program of one worker with nobody for a timer that came due
/// (workers_awaited_in_c.to). Both counts are read under the queue's lock,
/// which the caller holds and each of them changes under. One that owes its
/// retirement counts until it retires: held by a computation, it is one more
/// that runs, and past twice the workers held so 16.14 promises no progress.
fn outside_c(queue: &Queue) -> usize {
    queue.workers - standing_in()
}

/// A worker put beside a held one is given none, for as long as there is one it
/// is beside. A stand-in that was held pays, as it looks, the retirement it owes
/// itself, and leaves the one put beside it in its place: that one's mark comes
/// off here, or it would stay alone with a computation (workers_left_in_place.to).
/// Each one marked `beside` has a held worker or a retirement owed, and one more
/// than those is beside none; which, does not matter, as each is as good to
/// stand in. The marks and what is owed change under the queue's lock, which the
/// caller holds. One that starts says that it is beside another once it has its
/// slot, without the lock: until then it counts for none, and a later look
/// finds it, where the one that left could not have told it.
fn unmark_left(queue: &Queue) {
    let marked = |mark: fn(&Next) -> &AtomicBool| nexts().filter(move |next| mark(next).load(Ordering::Relaxed));
    let put = marked(|next| &next.beside).count();
    if put > marked(|next| &next.held).count() + queue.surplus
        && let Some(left) = marked(|next| &next.beside).next()
    {
        left.beside.store(false, Ordering::Relaxed);
    }
}

/// The task goes on: one worker retires.
pub(crate) fn step_back() {
    if exploring().is_none() {
        let mut queue = queue();
        ASIDE.fetch_sub(1, Ordering::SeqCst);
        queue.surplus += 1;
        wake_for_retirement(&mut queue);
    }
}

/// How long a worker may stay on one task while tasks wait for one and none
/// is idle before the first task to ask gives its worker away (language
/// 11.15). By the clock, not by the monitor's looks, whose millisecond of
/// sleep lasts longer on some systems (macOS's coalesced timers).
const GIVE_WAY_AFTER: Duration = Duration::from_millis(10);
/// And before another worker starts beside it (language 16.14): a tenth of
/// a second, as a worker started and retired costs the processor some 100 µs
/// and buys a saturated machine nothing, so tasks that compute for less
/// never get one, while the task that waits is still served soon enough for
/// a person or a health check (docs/decisions.md).
const ADD_AFTER: Duration = Duration::from_millis(100);

/// Watches the workers. One still in the same call of C after a period
/// blocks its tasks, so when tasks wait to run and no worker is idle,
/// another worker starts in its place (as Go's runtime does). One that stays
/// on the same task while tasks wait and none is idle has the first task to
/// ask give its worker away, and then another worker beside it
/// (testing/models/tests/watcher.to). Sleeps while no worker is in C and
/// none of that can happen.
pub(super) fn monitor() {
    let mut last: HashMap<usize, usize> = HashMap::new();
    let mut held: Vec<(u64, Instant)> = Vec::new();
    // Its room is kept: every worker is in the list, and a look allocates nothing.
    let mut callers: Vec<&'static InC> = Vec::new();
    let mut refusals = Refusals::default();
    loop {
        waits(Some(Instant::now() + MONITOR_PERIOD));
        if stopping() {
            return;
        }
        super::stalls::here(super::stalls::Point::Look);
        MONITOR_LOOKS.store(MONITOR_LOOKS.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        callers.clone_from(&CALLERS.lock().unwrap_or_else(|e| e.into_inner()));
        let mut busy = false;
        for &state in &callers {
            let key = state as *const InC as usize;
            let calls = state.calls.load(Ordering::SeqCst);
            if state.depth.load(Ordering::SeqCst) == 0 || state.native.load(Ordering::SeqCst) {
                last.remove(&key);
                // A call from outside takes no lock as it returns, and leaves this here.
                if state.replaced.load(Ordering::SeqCst) {
                    gives_back(state);
                }
                continue;
            }
            busy = true;
            if last.insert(key, calls) == Some(calls) {
                let queue = queue();
                if !tasks_wait(&queue) {
                    continue;
                }
                // What waits for this worker has another: one that sleeps,
                // told to look, as often as it takes, or a new one, once.
                if queue.idle > 0 {
                    drop(queue);
                    wake_idle();
                    continue;
                }
                if state.replaced.load(Ordering::SeqCst) {
                    continue;
                }
                drop(queue);
                let Some(spare) = refusals.spare() else { continue };
                // Again under the lock: a worker may have come to rest meanwhile.
                let queue = super::queue();
                if !tasks_wait(&queue) || queue.idle > 0 {
                    continue;
                }
                state.replaced.store(true, Ordering::SeqCst);
                // The call may have returned since it was looked at, and its
                // leave not seen the mark: then nobody stands in, and the mark
                // comes off. A leave that saw it waits for this lock and finds
                // it gone. Each side writes, then reads what the other writes.
                if state.depth.load(Ordering::SeqCst) == 0 || state.calls.load(Ordering::SeqCst) != calls {
                    state.replaced.store(false, Ordering::SeqCst);
                    continue;
                }
                crate::diagnostics::WORKERS_REPLACED.add(1);
                add_worker(queue, spare, false);
            }
        }
        let told = tell_of_output();
        let watched = watch_held(&mut held, &mut refusals);
        refusals.looked();
        if !busy && !told && watched != Watched::Looking {
            MONITOR_ASLEEP.store(true, Ordering::SeqCst);
            // Read again: a thread may have come to it since.
            callers.clone_from(&CALLERS.lock().unwrap_or_else(|e| e.into_inner()));
            let rests = |state: &InC| {
                !state.replaced.load(Ordering::SeqCst) && state.depth.load(Ordering::SeqCst) == 0
                    || state.native.load(Ordering::SeqCst)
            };
            let quiet = callers.iter().all(|state| rests(state));
            if quiet && !stopping() && !tell_of_output() && watch_held(&mut held, &mut refusals) != Watched::Looking {
                waits(None);
            }
            MONITOR_ASLEEP.store(false, Ordering::SeqCst);
        }
    }
}

/// The monitor's wait, until `end`, or with none until it is told to look
/// (`watch_busy`). It alone sleeps until the first timer: it fires those that
/// fall due and wakes a worker for the tasks they made ready. What it waits
/// until is written under the lock that a timer is set under: whoever sets one
/// before that tells it, which ends its next park if it comes before it
/// (testing/models/tests/timers.to). A timer that nobody waits for any more
/// wakes it, and no worker.
fn waits(end: Option<Instant>) {
    loop {
        let mut queue = queue();
        let woken = fire_timers(&mut queue).then(|| super::workers::waking_ready(&mut queue));
        let first = queue.timers.peek().map(|timer| timer.at);
        let until = first.into_iter().chain(end).min();
        queue.monitor_until = until;
        drop(queue);
        if let Some(woken) = woken {
            woken.wake();
        }
        if end.is_none() {
            super::stalls::here(super::stalls::Point::Parks);
        }
        if stopping()
            || end.is_some_and(|end| end <= Instant::now())
            || end.is_none() && !MONITOR_ASLEEP.load(Ordering::SeqCst)
        {
            return;
        }
        MONITOR.park_until(until);
    }
}

/// A timer was set before what the monitor waits until: it reads the first again.
pub(super) fn keep_first() {
    MONITOR.start_once(|| spawn_quiet(Some(64 * 1024), monitor));
    MONITOR.unpark();
}

/// Output waits that a thread of C printed in a call that ended, with every
/// worker at rest already: one is told to look, which finds itself the last
/// to stop and delivers it (`work_loop`). It gives whether it told one.
fn tell_of_output() -> bool {
    if !crate::console::STDOUT_WAITS.load(Ordering::SeqCst) {
        return false;
    }
    let queue = queue();
    let rest = at_rest(&queue) >= queue.workers;
    if rest {
        wake_one(queue);
    }
    rest
}

/// Whether tasks wait for a worker: in the queues, as events
/// of the network that nobody took (`watch`), or as the host's futures ready
/// (`poll_soon`), which a worker held or in C leaves waiting as much as a
/// task.
fn tasks_wait(queue: &Queue) -> bool {
    queue.unheard
        || !queue.runnable.is_empty()
        || !waiting_next().is_empty()
        || !waiting_local().is_empty()
        || host_waits()
}

/// Whether the system refuses the monitor a thread that tasks wait for, for the
/// scheduler's checker.
pub(super) static REFUSED: AtomicBool = AtomicBool::new(false);

/// The threads for workers more that the system refuses the monitor. The program
/// goes on without, as its tasks run once a worker is free, and the monitor asks again
/// at every look. It never waits for a collection, as the timers wait for it.
#[derive(Default)]
struct Refusals {
    /// Since when every look was refused one.
    since: Option<Instant>,
    /// This look was.
    now: bool,
}

const NO_THREADS: &str =
    "tondo runtime: the system gives no more threads, and tasks wait for one: they run once a worker is free\n";

/// The program was told of them, once in its life.
static TOLD: AtomicBool = AtomicBool::new(false);

impl Refusals {
    fn spare(&mut self) -> Option<super::work::Spare> {
        let spare = if self.now { None } else { super::work::Spare::start() };
        if spare.is_none() && !self.now {
            self.now = true;
            REFUSED.store(true, Ordering::SeqCst);
            // The garbage may hold the room of its stack.
            let since = *self.since.get_or_insert_with(|| {
                crate::cycles::collect_soon();
                clock_now()
            });
            // At a later look, where the error output would have it wait.
            if !TOLD.load(Ordering::Relaxed)
                && clock_now().saturating_duration_since(since) >= Duration::from_secs(1)
                && crate::console::tell_if_free(NO_THREADS.as_bytes())
            {
                TOLD.store(true, Ordering::Relaxed);
            }
        }
        spare
    }

    /// The look ends.
    fn looked(&mut self) {
        if !std::mem::take(&mut self.now) && self.since.take().is_some() {
            REFUSED.store(false, Ordering::SeqCst);
        }
    }
}

/// Makes a worker of `spare`, in the place of one in C or `beside` one a task holds.
fn add_worker(mut queue: MutexGuard<'static, Queue>, spare: super::work::Spare, beside: bool) {
    queue.workers += 1;
    // It looks for tasks for a domain where none looks, which it is given
    // as it starts: through a slot of the queue, two added in one look took
    // one domain, and the other's `SEEKING` stayed set with nobody seeking,
    // so that nothing woke a worker for a task made ready from outside.
    let domain = (0..super::domains::count()).find(|&domain| !SEEKING[domain].load(Ordering::SeqCst));
    if let Some(domain) = domain {
        SEEKING[domain].store(true, Ordering::SeqCst);
    }
    drop(queue);
    spare.works(if beside { Started::Beside } else { Started::InPlace }, domain);
}

/// What the watch of held workers found: workers to look at again in a
/// moment, or nothing that waits, or a worker idle, which need no watch.
#[derive(PartialEq)]
enum Watched {
    Looking,
    Idle,
}

/// One look at the workers that run Tondo code: while none is idle and tasks
/// wait, one whose count of started tasks has not moved for `GIVE_WAY_AFTER`
/// has the first task to ask give its worker away, and one still on it after
/// `ADD_AFTER` gets another worker beside it, once.
fn watch_held(held: &mut Vec<(u64, Instant)>, refusals: &mut Refusals) -> Watched {
    if exploring().is_some() {
        held.clear();
        return Watched::Idle;
    }
    let shared = queue();
    if watches_nexts(shared.idle) {
        held.clear();
        drop(shared);
        return watch_nexts();
    }
    if !tasks_wait(&shared) {
        held.clear();
        return Watched::Idle;
    }
    // Tasks wait and no worker is idle: the one that waits for the network's
    // events, which nothing else wakes for them, is told to look as a woken
    // one does, and may take a task woken next to a held worker, which no
    // worker put beside would take (workers_two_held.to).
    super::workers::tell_poller(shared.polling);
    unmark_left(&shared);
    let workers = outside_c(&shared);
    drop(shared);
    let given = crate::config::workers();
    let count = NEXT_COUNT.load(Ordering::Acquire).min(NEXTS.len());
    // The clock the runtime's timers keep.
    let now = clock_now();
    held.resize(count, (u64::MAX, now));
    for (next, (seen, since)) in NEXTS[..count].iter().zip(held.iter_mut()) {
        // A worker in a call of C is the watch above's.
        let in_c = next.in_c.load(Ordering::Acquire);
        if !in_c.is_null() && unsafe { (*in_c).depth.load(Ordering::SeqCst) } > 0 {
            (*seen, *since) = (u64::MAX, now);
            continue;
        }
        // A slot whose worker runs nothing, asleep, in the network's wait or
        // retired, stays on no task: nobody is asked to give way for it, and
        // it is passed over before the lock, as a hint the look under the
        // lock confirms, which would only refuse it and use up the passes
        // over which a seed draws the stops at `Point::Mark`. Read as the
        // look under the lock reads it: a worker that took the slot of one
        // that retired cleared `free` after it moved the count, and the count
        // read after is the one it moved, not the old worker's.
        let runs = !next.free.load(Ordering::Acquire);
        let mut look = (*seen, *since);
        let still = stayed(&mut look, next.turns.load(Ordering::Relaxed), runs, now);
        (*seen, *since) = look;
        if asks_to_give_way(still, CHECKPOINT_ASKS.load(Ordering::Relaxed)) {
            CHECKPOINT_ASKS.fetch_or(GIVE_WAY, Ordering::SeqCst);
        }
        let (marked, beside) = (next.held.load(Ordering::Relaxed), next.beside.load(Ordering::Relaxed));
        if puts_beside(still, marked, beside, workers, given)
            && let Some(spare) = refusals.spare()
        {
            super::stalls::here(super::stalls::Point::Mark);
            let queue = queue();
            // Again under the lock: another may have started meanwhile; and
            // this worker still runs a task, under the lock it counts itself
            // idle, waits for the network or retires under: one whose task
            // ended since the look above, and that sleeps, waits or retired
            // with no mark to see, would keep this one, and the worker put
            // beside it would never retire (testing/models/tests/retire.to).
            // And its count has not moved: a worker that took the slot since,
            // as one just put beside another or in a call's place, moved it
            // before it cleared `free`, and is not the one judged. Nor did a worker
            // come to rest while the thread started.
            if queue.idle == 0
                && tasks_wait(&queue)
                && !next.free.load(Ordering::Acquire)
                && next.turns.load(Ordering::Relaxed) == *seen
                && puts_beside(still, false, next.beside.load(Ordering::Relaxed), outside_c(&queue), given)
                && next.held.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok()
            {
                crate::diagnostics::WORKERS_ADDED.add(1);
                add_worker(queue, spare, true);
            } else {
                drop(queue);
                super::stalls::note("refused");
            }
        }
    }
    Watched::Looking
}

/// While a worker is idle, what waits for one that computes: the tasks woken
/// next to it, and the host's futures that its task made ready. A task there
/// for longer than NEXT_WAIT, or futures that no turn took since the last
/// look, have an idle worker told to look for them, as no other wake may come
/// while their waker computes (testing/models/tests/next.to). One that came
/// since is most often turned by its waker's worker a moment later: another
/// woken for it at once takes its work to another thread, which cost up to 2%
/// more instructions in a request of HTTP. The monitor watches while one waits
/// there.
fn watch_nexts() -> Watched {
    let now = nanos();
    let futures = super::work::host_waits_since();
    let mut waiting = futures != 0;
    let mut told = waiting && FUTURES_SEEN.load(Ordering::Relaxed) == futures;
    FUTURES_SEEN.store(futures, Ordering::Relaxed);
    if told {
        wake_idle();
    }
    for next in nexts() {
        if next.task.load(Ordering::SeqCst).is_null() {
            continue;
        }
        waiting = true;
        if !told && now.saturating_sub(next.since.load(Ordering::Relaxed)) >= NEXT_WAIT.as_nanos() as u64 {
            told = true;
            wake_idle();
        }
    }
    if waiting { Watched::Looking } else { Watched::Idle }
}

/// What `host_waits_since` gave at the monitor's last look, which alone reads
/// and writes it.
static FUTURES_SEEN: AtomicU64 = AtomicU64::new(0);

/// A task was woken next to a worker, or a future of the host made ready
/// there, whose task may compute for long: the monitor watches until it
/// runs, asleep as it may be with every worker busy and nothing waiting
/// before. With a worker idle it tells that one (`watch_nexts`); with none,
/// it watches the worker held (`watch_held`).
pub(super) fn watch_next() {
    watch_busy();
}

/// Whether the watch is of the tasks woken next to workers, not of held
/// workers: while a worker is idle, which takes what waits, so that none is
/// put beside a held one then (16.14).
fn watches_nexts(idle: usize) -> bool {
    idle > 0
}

/// Whether the watcher asks the first task to ask with `tasks.checkpoint()`
/// to give its worker away, a worker having stayed `still` on one task, by
/// the word `asks` checkpoints read (11.15): once past the first interval,
/// and not while it asks already.
fn asks_to_give_way(still: Duration, asks: u32) -> bool {
    still >= GIVE_WAY_AFTER && asks & GIVE_WAY == 0
}

/// Whether the watcher puts a worker beside one that has stayed `still` on
/// one task (16.14): only past the second interval, never beside one that
/// has one already (`marked`) or was itself put beside another (`beside`),
/// and never once `workers`, those that stand in aside (`outside_c`), are
/// twice the workers `given`. A promise about
/// one choice, held by this function's test, where the checker holds those
/// about what the scheduler does over time.
fn puts_beside(still: Duration, marked: bool, beside: bool, workers: usize, given: usize) -> bool {
    still >= ADD_AFTER && !marked && !beside && workers < 2 * given
}

/// How long a worker has stayed on one task, by a look at it: its count of
/// started tasks, `turns`, at `now`, against what the last look saw, `seen`,
/// which a count that moved starts again. One that `runs` no task, asleep,
/// in the network's wait or retired, has stayed on none, and is judged from
/// the first look that finds it running one again: its count stands still
/// while it rests, and a task would be asked to give way, or the worker get
/// one beside it, for the time it slept.
fn stayed(seen: &mut (u64, Instant), turns: u64, runs: bool, now: Instant) -> Duration {
    if !runs {
        *seen = (u64::MAX, now);
        return Duration::ZERO;
    }
    if seen.0 != turns {
        *seen = (turns, now);
        return Duration::ZERO;
    }
    now.saturating_duration_since(seen.1)
}

/// Every worker is busy, or a task was queued with none idle: the monitor
/// looks at what holds them, unless it does already.
pub(crate) fn watch_busy() {
    if exploring().is_some() {
        return;
    }
    MONITOR.start_once(|| spawn_quiet(Some(64 * 1024), monitor));
    if MONITOR_ASLEEP.load(Ordering::SeqCst) && MONITOR_ASLEEP.swap(false, Ordering::SeqCst) {
        MONITOR.unpark();
    }
}

/// Runs the body of a function C calls: on this worker when C called back
/// inside a task, or as a new task, which starts on the calling thread of
/// C and goes on on a worker if it waits, while that thread waits for it.
/// A library passes what starts it, for the first call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_callback(
    inner: crate::compiled::Run,
    frame: *mut u8,
    library: Option<crate::compiled::Start>,
) {
    let task = current();
    if !task.is_null() {
        let runner = running_here();
        if runner.running.load(Ordering::Relaxed) != Runner::IN_C {
            return unsafe { called_from_outside(runner, inner, frame) };
        }
        // A call back from C on a worker: Tondo code again until it returns.
        let turns = super::turn::is_one_at_a_time();
        let _held = turns.then(|| {
            let held = crate::replay::held();
            super::turn::comes_back();
            orders::c_is_back();
            held
        });
        super::stop::enters(runner);
        // The task stays on this thread, and returns here or never.
        unsafe {
            (*task).blocks.enter(Block::C);
            inner.call(frame);
            (*task).blocks.leave(Block::C);
        }
        runner.running.store(Runner::IN_C, Ordering::SeqCst);
        // C goes on, for as long as it likes.
        if turns {
            orders::c_goes_on();
            super::turn::goes_away();
        }
        return;
    }
    // A library's call is counted from before it reads whether the runtime
    // runs, which a stop ends once the calls counted return: counted after,
    // a call that found it running went on as the stop ended it.
    if let Some(start) = library {
        loop {
            FOREIGN_CALLS.fetch_add(1, Ordering::SeqCst);
            if crate::running() {
                break;
            }
            FOREIGN_CALLS.fetch_sub(1, Ordering::SeqCst);
            crate::start_library(start);
        }
    }
    let kept = kept();
    crate::trace::guard_thread(false, kept);
    // Where it is in the program, the same in another run.
    crate::replay::entered(inner.address().wrapping_sub(tondo_rt_callback as *const () as usize));
    // On this thread's own stack, as a task that stays here: no stack of its
    // own nor a switch to one, and if it waits, this thread waits for it. One
    // worker exploring orders runs every task, this one too; and a library's
    // tasks leave the threads of the program that loaded it, which keep
    // nothing of it, so that it unloads (`leave_host_thread`).
    if exploring().is_none() && !crate::library() {
        if crate::config::config().check_leaks.is_some() {
            super::threads::begins_unless_held(kept);
        }
        unsafe { run_here(inner, frame, kept) };
        crate::replay::left();
        if library.is_some() {
            crate::flush_stdout();
        }
        return;
    }
    let call = ForeignCall {
        inner,
        frame,
        state: AtomicU8::new(CALL_RUNS),
        lock: Mutex::new(()),
        finished: Condvar::new(),
        waits: exploring().is_some().then_some(kept),
    };
    let task = new_task(
        std::ptr::null_mut(),
        Some(task_stack()),
        std::ptr::null_mut(),
        std::ptr::null(),
        ResultKind::Nothing,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        None,
    );
    unsafe {
        (*task).main = false;
        (*task).foreign = &call;
        (*task).origin = Some(&crate::trace::FOREIGN);
    }
    if library.is_none() {
        FOREIGN_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    // On this thread until it ends or first waits.
    if call.waits.is_some() {
        super::turn::call_begins();
    }
    kept.calling.store(true, Ordering::Release);
    run(task);
    kept.calling.store(false, Ordering::Release);
    let wait = || {
        let locked = call.lock.lock().unwrap_or_else(|e| e.into_inner());
        let waits = call.state.compare_exchange(CALL_RUNS, CALL_WAITED, Ordering::AcqRel, Ordering::Acquire).is_ok();
        (locked, waits)
    };
    // Where one thread at a time runs the program, another works for what the
    // call waits for, and gets the turn if this one was given it. Nor can this
    // thread call back until the call ends, which says so and that it is done
    // under the lock: before the one that works looks for a deadlock.
    let wanted = call.waits.is_some_and(|kept| {
        let (locked, waits) = wait();
        if waits {
            kept.cannot_call();
        }
        drop(locked);
        super::turn::call_left(call.done())
    });
    // The workers start when a call first waits: one that returns at once
    // needs none.
    if !call.done() {
        start_workers();
        // No worker is told of what the call printed here before it waited,
        // and all may rest.
        drop(delivers(queue()));
        crate::replay::waits();
        // Waited for from now, unless it ended meanwhile; its end stores
        // that it is done under the lock, so this thread sees it there.
        let (mut locked, _) = wait();
        while !call.done() {
            locked = call.finished.wait(locked).unwrap_or_else(|e| e.into_inner());
        }
        drop(locked);
        crate::replay::waited();
    }
    super::turn::call_ended(wanted);
    crate::replay::left();
    FOREIGN_CALLS.fetch_sub(1, Ordering::SeqCst);
    // What a library wrote comes before what its caller writes next.
    if library.is_some() {
        crate::flush_stdout();
    }
}

/// C calls back into a task that is in no call of it that Tondo code made: in a
/// handler of `exit`, of a signal, or where the runtime called C, as a rule in a
/// pause. It is a call of C for as long as it lasts, made where the pause was: the
/// task stays on its thread, as C's frames are on its stack, and another worker
/// runs what it waits for.
///
/// A signal comes at any moment of its thread, which may be allocating, or hold any of
/// the runtime's locks. So this allocates nothing and takes no lock, but where one
/// thread at a time runs the program: what it needs was made with the thread, and it
/// tells the monitor only as it waits (`wait_pinned`). One inside of another may
/// allocate, as the first has the thread's `room`, and so may one inside of more blocks
/// than that takes.
#[cold]
#[inline(never)]
unsafe fn called_from_outside(runner: &'static Runner, inner: crate::compiled::Run, frame: *mut u8) {
    // Where one thread at a time runs the program, that thread kept the turn.
    let comes = super::turn::is_one_at_a_time() && !super::turn::is_mine();
    let _held = super::turn::is_one_at_a_time().then(crate::replay::held);
    if comes {
        super::turn::comes_back();
    }
    let before = super::stop::enters_from_outside(runner);
    let state = in_c();
    state.calls.fetch_add(1, Ordering::SeqCst);
    // The frame of the pause goes on, as whoever made it waits for C.
    let (caller, address) = match before.frame {
        0 => (0, 0),
        fp => unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) },
    };
    let depth = state.depth.load(Ordering::Relaxed);
    let written = state.replaces(depth, Some((caller, address, 0)));
    state.depth.fetch_add(1, Ordering::SeqCst);
    // The task's own blocks may be as one is put among them.
    let task = current();
    unsafe {
        let inside = (*task).blocks.with_c(kept().room.take());
        let around = std::mem::replace(&mut (*task).blocks, inside);
        inner.call(frame);
        kept().room.set(std::mem::replace(&mut (*task).blocks, around).into_room());
    }
    state.calls.fetch_add(1, Ordering::SeqCst);
    // One that stood in for it goes at the monitor's next look.
    state.depth.fetch_sub(1, Ordering::SeqCst);
    state.replaces(depth, written);
    super::stop::back_to(runner, before);
    if comes {
        super::turn::goes_away();
    }
}

/// Runs a call of C's on the calling thread's stack as a task that stays
/// there (`Task::native`): it waits on this thread if it waits, and ends as
/// a task that switched back to its worker would.
unsafe fn run_here(inner: crate::compiled::Run, frame: *mut u8, kept: &Kept) {
    kept.find_stack();
    // In this thread's block, which the call before left: no allocation.
    let task = new_task(
        std::ptr::null_mut(),
        None,
        std::ptr::null_mut(),
        std::ptr::null(),
        ResultKind::Nothing,
        std::ptr::null_mut(),
        kept.call_block(),
        Some(kept.native()),
    );
    unsafe {
        (*task).main = false;
        (*task).origin = Some(&crate::trace::FOREIGN);
    }
    // Counted on this thread, as the others' calls are on theirs.
    kept.calling.store(true, Ordering::Release);
    if kept.runner.get().is_none() {
        running_here().native.store(true, Ordering::SeqCst);
        in_c().native.store(true, Ordering::SeqCst);
    }
    worker(|w| w.current.set(task));
    let traced = tools::running(task);
    enter_tondo();
    unsafe { inner.call(frame) };
    leave_contexts(unsafe { &mut *task });
    // Before it leaves Tondo code, as any task that ends: what the tools keep
    // of it goes, and a look at the tasks tells it apart.
    unsafe { (*task).finished = true };
    leave_tondo();
    worker(|w| w.current.set(std::ptr::null_mut()));
    tools::stopped(task, traced);
    unsafe {
        let clock = (*task).clock;
        for asked in [&(*task).cancelled, &(*task).again] {
            if asked.load(Ordering::SeqCst) {
                attend(false);
            }
        }
        Wait::left(&mut *task);
        left_held(&mut *task);
        unregister(task);
        (*task).mark = 0;
        std::ptr::drop_in_place(task);
        crate::clock::finished(clock);
    }
    kept.calling.store(false, Ordering::Release);
    // What it printed waits for the last worker to stop, and all may have:
    // the monitor looks, so that a thread that calls again and again prints
    // for many calls at once.
    if crate::console::STDOUT_WAITS.load(Ordering::Relaxed) {
        watch_busy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How a function that C calls finds its thread, as `Runner` says it: whether it is
    /// in Tondo code, whether it has a pause's place, and whether its task stays on it.
    unsafe extern "C" fn says_how_it_is(said: *mut u8) {
        let runner = running_here();
        let place = !runner.task.load(Ordering::SeqCst).is_null();
        unsafe { *said.cast() = (runner.inside(), place, stays(current())) };
    }

    unsafe extern "C" fn called_back_from_outside() -> i32 {
        let runner = running_here();
        let mut wrong = 0;
        for pauses in [true, false] {
            if pauses {
                pause_here(crate::trace::frame_pointer());
            }
            let now = || {
                let task = runner.task.load(Ordering::SeqCst);
                let frame = if task.is_null() { 0 } else { runner.frame.load(Ordering::SeqCst) };
                (runner.running.load(Ordering::SeqCst), task, frame, stays(current()))
            };
            let (before, mut said) = (now(), (false, false, false));
            let run = crate::compiled::Run::new(says_how_it_is);
            unsafe { tondo_rt_callback(run, (&raw mut said).cast(), None) };
            if (said, now()) != ((true, false, true), before) {
                eprintln!("in a pause, {pauses}: {said:?}, {before:?} and then {:?}", now());
                wrong += 1;
            }
            if pauses {
                go_on_here();
            }
        }
        wrong
    }

    /// C may call the program where Tondo code made no call of it: in a handler of `exit`
    /// or of a signal, with its thread in a pause of the runtime's or in no pause. What
    /// runs is in Tondo code and stays on its thread, and then all is as it was. The
    /// thread stayed out, or was left out of the code that it went back to.
    #[test]
    fn a_function_that_c_calls_from_outside_is_in_tondo_code_until_it_returns() {
        let path = "tasks::foreign::tests::a_function_that_c_calls_from_outside_is_in_tondo_code_until_it_returns";
        if crate::passes_alone(path, None) {
            assert_eq!(run_main(called_back_from_outside), 0);
        }
    }

    unsafe extern "C" fn does_nothing(_: *mut u8) {}

    extern "C" fn calls_the_program(_: libc::c_int) {
        unsafe { tondo_rt_callback(crate::compiled::Run::new(does_nothing), std::ptr::null_mut(), None) };
    }

    /// The tasks that run at once, each on a worker of its own, and those of them that
    /// had their signals: one after another.
    static HERE_NOW: AtomicUsize = AtomicUsize::new(0);
    static SIGNALLED: AtomicUsize = AtomicUsize::new(0);
    /// What each thread asked of the allocator in its first signal and in the next.
    static ASKED: [[AtomicUsize; 2]; 3] = [const { [const { AtomicUsize::new(0) }; 2] }; 3];

    fn awaits(what: &str, comes: impl Fn() -> bool) {
        let since = Instant::now();
        while !comes() {
            assert!(since.elapsed() < Duration::from_secs(60), "{what} never came");
            std::thread::yield_now();
        }
    }

    fn spawns(body: unsafe extern "C" fn(*mut u8)) -> *mut u8 {
        let body = crate::tondo_rt_fn_new(body as *const u8, 0, None, None);
        unsafe { tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) }.cast()
    }

    fn joins(join: *mut u8) {
        unsafe {
            tondo_rt_join_wait(join.cast(), std::ptr::null_mut());
            tondo_rt_join_release(join.cast());
        }
    }

    unsafe extern "C" fn has_its_signals(_: *mut u8) {
        let turn = HERE_NOW.fetch_add(1, Ordering::SeqCst);
        awaits("a task on each worker", || HERE_NOW.load(Ordering::SeqCst) == ASKED.len());
        awaits("its turn", || SIGNALLED.load(Ordering::SeqCst) == turn);
        // To this thread, which has it before the call returns.
        let signal = || assert_eq!(unsafe { libc::raise(libc::SIGUSR1) }, 0);
        for asked in &ASKED[turn] {
            asked.store(crate::meta::asked::by(signal), Ordering::SeqCst);
        }
        if ASKED[turn].iter().all(|asked| asked.load(Ordering::SeqCst) == 0) {
            // As it stops whoever holds each of these, for which it would wait.
            MONITOR.while_held(|| {
                let _queue = queue();
                let _callers = CALLERS.lock().unwrap_or_else(|e| e.into_inner());
                let _spare = SPARE_CALLERS.lock().unwrap_or_else(|e| e.into_inner());
                signal();
            });
        }
        SIGNALLED.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn signals_every_worker() -> i32 {
        start_workers();
        let others = [(); 2].map(|()| spawns(has_its_signals));
        unsafe { has_its_signals(std::ptr::null_mut()) };
        others.into_iter().for_each(joins);
        let asked = ASKED.each_ref().map(|asked| asked.each_ref().map(|asked| asked.load(Ordering::SeqCst)));
        eprintln!("asked of the allocator by each thread, in its first signal and the next: {asked:?}");
        i32::from(asked != [[0; 2]; 3])
    }

    /// The handler of a signal may call the program wherever its thread is, as where that
    /// allocates or holds a lock of the runtime's. On a thread that never called C the
    /// first such call made what the runtime keeps of a thread's calls of C, and freed
    /// memory was given twice.
    #[test]
    fn a_signal_on_a_thread_that_never_called_c_allocates_nothing_and_takes_no_lock() {
        let path =
            "tasks::foreign::tests::a_signal_on_a_thread_that_never_called_c_allocates_nothing_and_takes_no_lock";
        if !crate::passes_alone(path, None) {
            return;
        }
        // Read once, by the first that asks for it, which is below.
        unsafe { std::env::set_var("TONDO_WORKERS", "3") };
        let mut handler: libc::sigaction = unsafe { std::mem::zeroed() };
        handler.sa_sigaction = calls_the_program as extern "C" fn(libc::c_int) as usize;
        assert_eq!(unsafe { libc::sigaction(libc::SIGUSR1, &handler, std::ptr::null_mut()) }, 0);
        assert_eq!(run_main(signals_every_worker), 0);
    }

    static RAN: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn runs(_: *mut u8) {
        RAN.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn computes_until_it_ran(_: *mut u8) {
        awaits("another worker for the task that waits", || RAN.load(Ordering::SeqCst));
    }

    unsafe extern "C" fn computes_in_a_call_from_outside() -> i32 {
        let other = spawns(runs);
        unsafe {
            tondo_rt_callback(crate::compiled::Run::new(computes_until_it_ran), std::ptr::null_mut(), None);
        }
        assert!(in_c().replaced.load(Ordering::SeqCst) || queue().surplus > 0 || queue().workers == 1);
        awaits("the end of the worker that stood in", || {
            let queue = queue();
            queue.workers == 1 && queue.surplus == 0 && standing_in() == 0
        });
        joins(other);
        0
    }

    /// A function called from outside that keeps its worker has another in its place, as
    /// a call of C has. It returns with no lock taken, and the monitor has that one go.
    #[test]
    fn who_stands_in_for_a_call_from_outside_goes_once_it_returns() {
        let path = "tasks::foreign::tests::who_stands_in_for_a_call_from_outside_goes_once_it_returns";
        if !crate::passes_alone(path, None) {
            return;
        }
        unsafe { std::env::set_var("TONDO_WORKERS", "1") };
        assert_eq!(run_main(computes_in_a_call_from_outside), 0);
    }

    /// Starts a task that only another worker runs, as the one there is stays in
    /// `waits`, which is given once the system refuses that worker's thread.
    fn another_runs(refuses: impl FnOnce(), waits: impl FnOnce()) -> i32 {
        start_workers();
        // Its own thread is not one of those refused.
        keep_first();
        refuses();
        let other = spawns(runs);
        waits();
        joins(other);
        0
    }

    fn ran() {
        awaits("the worker", || RAN.load(Ordering::SeqCst));
        assert!(THREADS_REFUSALS.load(Ordering::SeqCst) >= 3, "no thread was refused");
    }

    fn one_comes_later(test: &str, main: unsafe extern "C" fn() -> i32) {
        if crate::passes_alone(&format!("tasks::foreign::tests::{test}"), None) {
            unsafe { std::env::set_var("TONDO_WORKERS", "1") };
            assert_eq!(run_main(main), 0);
        }
    }

    /// The monitor puts a worker beside a held one at a later look where the system
    /// refuses its thread at the first. The program ended with "cannot start a
    /// thread", though it could go on.
    #[test]
    fn a_worker_refused_beside_a_held_one_comes_later() {
        unsafe extern "C" fn main() -> i32 {
            another_runs(|| THREADS_REFUSE_NEXT.store(3, Ordering::SeqCst), ran)
        }
        one_comes_later("a_worker_refused_beside_a_held_one_comes_later", main);
    }

    /// And so does the one in the place of a worker in C.
    #[test]
    fn a_worker_refused_in_the_place_of_one_in_c_comes_later() {
        unsafe extern "C" fn main() -> i32 {
            let refuses = || THREADS_REFUSE_NEXT.store(3, Ordering::SeqCst);
            another_runs(refuses, || {
                // As `tondo_rt_foreign_enter`, whose caller has a frame, as Rust's
                // code here has none.
                let state = in_c();
                state.calls.fetch_add(1, Ordering::SeqCst);
                state.depth.store(1, Ordering::SeqCst);
                leave_for_c();
                ran();
                assert!(state.replaced.load(Ordering::SeqCst), "the worker that came is beside it");
                tondo_rt_foreign_leave();
            })
        }
        one_comes_later("a_worker_refused_in_the_place_of_one_in_c_comes_later", main);
    }

    /// Where the system gives none for a second, the program is told so once and goes
    /// on, and the worker comes as soon as there is a thread for it.
    #[test]
    fn a_program_refused_its_workers_is_told_once_and_goes_on() {
        unsafe extern "C" fn told() -> i32 {
            another_runs(
                || THREADS_REFUSED.store(true, Ordering::SeqCst),
                || {
                    awaits("the word of it", || TOLD.load(Ordering::SeqCst));
                    // Asked for at later looks, which say nothing.
                    let refused = THREADS_REFUSALS.load(Ordering::SeqCst);
                    awaits("a later look", || THREADS_REFUSALS.load(Ordering::SeqCst) > refused + 3);
                    assert!(!RAN.load(Ordering::SeqCst), "a worker came that the system refused");
                    THREADS_REFUSED.store(false, Ordering::SeqCst);
                    ran();
                },
            )
        }
        let path = "tasks::foreign::tests::a_program_refused_its_workers_is_told_once_and_goes_on";
        let alone = crate::alone_in_process(path, |status, out, err| {
            assert!(status.success(), "{out}\n{err}");
            assert_eq!(err.matches(NO_THREADS).count(), 1, "{err}");
        });
        if alone {
            unsafe { std::env::set_var("TONDO_WORKERS", "1") };
            assert_eq!(run_main(told), 0);
        }
    }

    /// A library that ends while the system refuses its monitor a thread leaves nothing
    /// of it to the next that starts, whose checker would go on excusing the monitor.
    #[test]
    fn a_librarys_end_forgets_what_the_system_refused() {
        if !crate::passes_alone("tasks::foreign::tests::a_librarys_end_forgets_what_the_system_refused", None) {
            return;
        }
        crate::LIBRARY.store(true, Ordering::Relaxed);
        REFUSED.store(true, Ordering::SeqCst);
        stop_runtime();
        assert!(!REFUSED.load(Ordering::SeqCst));
    }

    /// Which signals this thread blocks, of those that the test asks about: two that the
    /// program blocks, the second one that a quiet thread leaves as it finds it, one that
    /// ends a program, a fault's and the profiler's.
    fn blocks_here() -> [bool; 5] {
        unsafe {
            let mut blocked: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut blocked);
            ASKED_ABOUT.map(|signal| libc::sigismember(&blocked, signal) == 1)
        }
    }

    const ASKED_ABOUT: [libc::c_int; 5] = [libc::SIGUSR2, libc::SIGSYS, libc::SIGTERM, libc::SIGSEGV, libc::SIGPROF];
    const PROGRAMS: [bool; 5] = [true, true, false, false, false];
    #[cfg(target_os = "linux")]
    const QUIETS: [bool; 5] = [true, true, true, false, false];
    static STANDS_IN: Mutex<Option<[bool; 5]>> = Mutex::new(None);

    /// How many threads of the process block `these`, as the system says.
    #[cfg(target_os = "linux")]
    fn threads_that_block(these: [bool; 5]) -> usize {
        let blocks = |thread: std::io::Result<std::fs::DirEntry>| {
            // One that ends meanwhile has no such file.
            let status = std::fs::read_to_string(thread.ok()?.path().join("status")).ok()?;
            let blocked = status.lines().find_map(|line| line.strip_prefix("SigBlk:"))?;
            let blocked = u64::from_str_radix(blocked.trim(), 16).unwrap();
            Some(ASKED_ABOUT.map(|signal| blocked >> (signal - 1) & 1 == 1))
        };
        std::fs::read_dir("/proc/self/task").unwrap().filter_map(blocks).filter(|blocked| *blocked == these).count()
    }

    unsafe extern "C" fn says_what_it_blocks(_: *mut u8) {
        *STANDS_IN.lock().unwrap() = Some(blocks_here());
        RAN.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn has_every_quiet_thread() -> i32 {
        super::super::workers::watch_network();
        assert!(crate::cycles::try_start_collector());
        let other = spawns(says_what_it_blocks);
        // Computes, so that the monitor adds the worker that runs the other task.
        unsafe {
            tondo_rt_callback(crate::compiled::Run::new(computes_until_it_ran), std::ptr::null_mut(), None);
        }
        joins(other);
        assert_eq!(*STANDS_IN.lock().unwrap(), Some(PROGRAMS), "the worker that the monitor added");
        assert_eq!(blocks_here(), PROGRAMS, "the thread that started them");
        // The monitor, the network's watcher, the checker and the collector.
        #[cfg(target_os = "linux")]
        awaits("the four quiet threads", || threads_that_block(QUIETS) == 4);
        0
    }

    /// A handler of the program's may call it, on whichever thread has the signal. On the
    /// monitor's it waited for the list of the threads in calls of C, which the monitor
    /// may hold, and the program hung. A thread that runs none of the program's code
    /// blocks all but its own faults, and one that it starts for the program does not.
    #[test]
    fn a_signal_to_the_process_goes_to_a_thread_of_the_program() {
        let path = "tasks::foreign::tests::a_signal_to_the_process_goes_to_a_thread_of_the_program";
        if !crate::passes_alone(path, None) {
            return;
        }
        for (name, value) in [("TONDO_WORKERS", "1"), ("TONDO_CHECK_SCHEDULER", "1")] {
            unsafe { std::env::set_var(name, value) };
        }
        unsafe {
            let mut blocked: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut blocked);
            libc::sigaddset(&mut blocked, libc::SIGUSR2);
            libc::sigaddset(&mut blocked, libc::SIGSYS);
            libc::pthread_sigmask(libc::SIG_SETMASK, &blocked, std::ptr::null_mut());
        }
        assert_eq!(run_main(has_every_quiet_thread), 0);
    }

    /// Each call deep keeps its own place, past the first ones too, and one
    /// that returned gives it to the next.
    #[test]
    fn every_call_deep_has_its_place() {
        let state = InC::default();
        let enter = |at: usize, frame: usize| {
            match state.frames.get(at) {
                Some(kept) => kept.store(frame, Ordering::Relaxed),
                None => state.keep_deep(at, (frame, 0, 0)),
            }
            state.depth.store(at + 1, Ordering::SeqCst);
        };
        let calls = || state.calls_on((0, usize::MAX)).map(|(frame, _)| frame).collect::<Vec<_>>();
        (0..300).for_each(|at| enter(at, 8 * (1000 - at)));
        assert_eq!(calls(), (0..300).rev().map(|at| 8 * (1000 - at)).collect::<Vec<_>>());
        // Back to five deep, whose places those past them did not take.
        state.depth.store(5, Ordering::SeqCst);
        enter(5, 8);
        assert_eq!(calls(), [8, 8 * 996, 8 * 997, 8 * 998, 8 * 999, 8 * 1000]);
        assert!(state.made(usize::MAX).is_none());
    }

    /// A worker whose tasks change, as tasks of 2 ms each change it, never
    /// stays on one long enough to give way or to get a worker beside it,
    /// however long it is watched; one whose count stops moving stays from
    /// the look that last saw it move, a late look counting the time it
    /// missed. What the watch decides is a matter of counts and of the clock
    /// it is given, not of how the threads were run.
    #[test]
    fn a_worker_stays_only_while_its_count_does_not_move() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut seen = (u64::MAX, start);
        for millis in 0..1000 {
            let still = stayed(&mut seen, millis / 2, true, at(millis));
            assert!(still < GIVE_WAY_AFTER, "at {millis} ms it stayed {still:?}");
        }
        let mut seen = (u64::MAX, start);
        assert_eq!(stayed(&mut seen, 7, true, at(0)), Duration::ZERO);
        assert_eq!(stayed(&mut seen, 7, true, at(10)), GIVE_WAY_AFTER);
        assert_eq!(stayed(&mut seen, 7, true, at(100)), ADD_AFTER);
        assert_eq!(stayed(&mut seen, 8, true, at(150)), Duration::ZERO);
        assert_eq!(stayed(&mut seen, 8, true, at(400)), Duration::from_millis(250));
    }

    /// A worker that runs nothing, asleep, in the network's wait or retired,
    /// stays on no task however long its count stands, and one that wakes
    /// is judged from the first look that finds it running: neither the
    /// time it rested nor the time before counts, though its count is the
    /// one seen before it rested.
    #[test]
    fn a_worker_that_runs_nothing_stays_on_no_task() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut seen = (u64::MAX, start);
        assert_eq!(stayed(&mut seen, 3, true, at(0)), Duration::ZERO);
        assert_eq!(stayed(&mut seen, 3, true, at(5)), Duration::from_millis(5));
        for millis in [6, 50, 500] {
            assert_eq!(stayed(&mut seen, 3, false, at(millis)), Duration::ZERO);
        }
        assert_eq!(stayed(&mut seen, 3, true, at(600)), Duration::ZERO);
        assert_eq!(stayed(&mut seen, 3, true, at(610)), GIVE_WAY_AFTER);
    }

    /// A worker is put beside one only once that one has stayed on its task
    /// past the second interval, never beside one that has one already or
    /// was itself put beside another, and never at twice the workers given.
    #[test]
    fn a_worker_is_put_beside_only_one_held_past_the_intervals() {
        let long = ADD_AFTER;
        assert!(puts_beside(long, false, false, 1, 1));
        assert!(!puts_beside(ADD_AFTER - Duration::from_nanos(1), false, false, 1, 1));
        assert!(!puts_beside(GIVE_WAY_AFTER, false, false, 1, 1));
        assert!(!puts_beside(long, true, false, 1, 1));
        assert!(!puts_beside(long, false, true, 1, 1));
        assert!(!puts_beside(long, false, false, 2, 1));
        assert!(puts_beside(long, false, false, 7, 4));
        assert!(!puts_beside(long, false, false, 8, 4));
    }

    /// The watcher asks a task to give its worker away once that worker has
    /// stayed on one task past the first interval, and not while it asks
    /// already; another bit of the word, as that of deadlines, changes
    /// nothing of it.
    #[test]
    fn a_worker_idle_turns_the_watch_to_the_nexts() {
        assert!(!watches_nexts(0));
        assert!(watches_nexts(1));
        assert!(watches_nexts(7));
    }

    #[test]
    fn a_task_is_asked_to_give_way_only_past_the_first_interval() {
        let deadlines = 1;
        assert!(asks_to_give_way(GIVE_WAY_AFTER, 0));
        assert!(asks_to_give_way(ADD_AFTER, deadlines));
        assert!(!asks_to_give_way(GIVE_WAY_AFTER - Duration::from_nanos(1), 0));
        assert!(!asks_to_give_way(ADD_AFTER, GIVE_WAY));
        assert!(!asks_to_give_way(ADD_AFTER, GIVE_WAY | deadlines));
    }
}
