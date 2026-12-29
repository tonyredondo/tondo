//! How the program ends: every task cancelled, with a time for their cleanups
//! when a panic ends it, and the status the program ends with (docs/refactor.md,
//! phase 2).

use super::*;

/// How long a program that ends waits for its cleanups, and for what is left
/// of them after a `within` of one.
pub(crate) const PANIC_GRACE: Duration = Duration::from_secs(5);

/// What the time that cleanups have is counted from (`graces`).
pub(super) static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// What the other tasks have at least from when a program that ends cancels
/// them, which may be late in its time, or past it: a cleanup reaches its
/// `within`, or does what is short.
pub(crate) const LEAST: Duration = Duration::from_secs(1);

/// How often the thread that ends the program looks.
const PACE: Duration = Duration::from_millis(10);

/// The exit status of a panic or a test's skip that ends the program, once it
/// cancels its tasks.
pub(super) static ENDING: AtomicUsize = AtomicUsize::new(usize::MAX);

/// When the program that ends cancelled its tasks, in nanoseconds after
/// `EPOCH`, or 0.
static CANCELLED_AT: AtomicU64 = AtomicU64::new(0);

/// How far the end is, which a task copies as it starts (`Task::late`): its
/// round, 0 until it begins, and `NO_TIME`.
///
/// The end goes by rounds (language 11.11). The first cancels the tasks there
/// were when it began and waits for them, and meanwhile whatever starts works
/// as any other: the cleanups there may need it. Each of the next does the same
/// with those that started in the one before. So a task needs no mark of who
/// started it, which a call from C has not, and a round ends, as its tasks are
/// counted before it cancels them.
static END: AtomicU8 = AtomicU8::new(0);
const ROUND: u8 = 7;
/// In this round a task that starts detached does not run: where each starts
/// the next there would always be one more.
const LAST: u8 = 3;
/// After it nothing runs that starts, for what is left: jobs of the last round
/// that had begun when they were detached, which start the next as well.
const NONE: u8 = LAST + 1;
/// A panic ends the program: the cleanups of its task run, and no round began.
const PANICS: u8 = 0x20;
/// The task does not run its body.
pub(super) const NEVER: u8 = 0x40;
/// A panic or a signal had cancelled the tasks there were: what this one's
/// cleanups enter gives the end no time.
pub(super) const NO_TIME: u8 = 0x80;

/// The main task ran its own cleanups, and waits for the other tasks to end.
pub(super) static WAITS_FOR_THE_REST: AtomicBool = AtomicBool::new(false);

/// Every task ran its cleanups. What is left is the end of any program, which
/// waits for whoever reads its output, and which nothing cuts.
static CLEANED: AtomicBool = AtomicBool::new(false);

/// When a program that ends may stop waiting for its cleanups: `PANIC_GRACE`
/// after `from`, `LEAST` after it cancelled its tasks, or what the `within`s
/// they entered give (`graces`).
pub(super) fn cleaned_by(from: Instant) -> Instant {
    let cancelled = match CANCELLED_AT.load(Ordering::SeqCst) {
        0 => from,
        at => *EPOCH + Duration::from_nanos(at) + LEAST,
    };
    (from + PANIC_GRACE).max(cancelled).max(graces::last())
}

/// `task` starts, and is among those alive from here on. Called with the lock
/// of its shard held: the end that cancels every task has all of them, so it
/// either finds this one or is read here.
#[inline]
pub(super) fn starts(task: &Task, detached: bool) {
    let end = END.load(Ordering::SeqCst);
    if end != 0 {
        starts_late(task, detached, end);
    }
}

#[cold]
#[inline(never)]
fn starts_late(task: &Task, detached: bool, end: u8) {
    let round = end & ROUND;
    // A call from C, which has no join, always runs, as C waits for it.
    let never = !task.join.is_null() && (round >= NONE || detached && round == LAST);
    task.late.store(end | if never { NEVER } else { 0 }, Ordering::SeqCst);
}

/// `task`, which started before, is detached now: in the last round it does not
/// run either, unless it had begun.
pub(super) fn detaches(task: &Task) {
    if leaves_out() {
        task.late.fetch_or(NEVER, Ordering::SeqCst);
    }
}

/// Whether a task that is detached now does not run: the last round began.
pub(super) fn leaves_out() -> bool {
    END.load(Ordering::SeqCst) & ROUND >= LAST
}

/// `main` returned, or its panic ends the program: the first round begins, if a
/// signal or another's panic did not begin it. Gives the round.
pub(super) fn begins() -> u8 {
    let first = |end| (end & ROUND == 0).then_some(end + 1);
    let _ = END.fetch_update(Ordering::SeqCst, Ordering::SeqCst, first);
    END.load(Ordering::SeqCst) & ROUND
}

/// Whether the end began: `main` returned, or a panic or a signal ends the program.
/// From here on C holds no task: neither a cancel of it nor a deadline waits until C
/// has returned (11.15), as nobody is left to use what it would give.
pub(super) fn begun() -> bool {
    END.load(Ordering::SeqCst) != 0
}

/// The end began: what C held until now ends or has its time. A task that starts to
/// wait after this sees that it did. Never inlined, for the test that leaves it apart by
/// its name (`shared_state` of the compiler's `thread_locals`).
#[cold]
#[inline(never)]
pub(super) fn frees_from_c(all: &All) {
    for task in all.in_start_order() {
        unsafe { free_from_c(task) };
    }
}

/// The round after `round`, whose tasks have ended.
pub(super) fn goes_on(round: u8) -> u8 {
    if round < NONE {
        END.fetch_add(1, Ordering::SeqCst);
    }
    NONE.min(round + 1)
}

/// Whether `round` cancels `task`: it started before it.
pub(super) fn cancels(round: u8, task: &Task) -> bool {
    round == NONE || task.late.load(Ordering::SeqCst) & ROUND < round
}

/// Whether the round there is now cancels `task`.
pub(super) fn owes(task: &Task) -> bool {
    cancels(END.load(Ordering::SeqCst) & ROUND, task)
}

/// Whether a panic or a signal ends the program, which has then so long: the
/// tasks of a round are cancelled at once, and not one after another.
pub(super) fn hurries() -> bool {
    END.load(Ordering::SeqCst) & NO_TIME != 0
}

/// The runtime of a library stops: begins the next round once the tasks of the
/// one before have ended. Asked again until no task is left.
pub(super) fn library_stops() {
    let all = tasks();
    let round = END.load(Ordering::SeqCst) & ROUND;
    let of = |task: *mut Task, round: u8| cancels(round, unsafe { &*task });
    if round == NONE || all.iter().any(|&task| of(task as *mut Task, round)) {
        return;
    }
    let round = goes_on(round);
    frees_from_c(&all);
    for task in all.in_start_order() {
        if of(task, round) {
            unsafe { cancel_always(task) };
        }
    }
}

/// Whether the tasks that the stop of a library's runtime waits for now have
/// ended, or may have (`none_or_busy`): then `library_stops` goes on.
pub(super) fn library_round_ended() -> bool {
    let round = END.load(Ordering::SeqCst) & ROUND;
    none_or_busy(|task| cancels(round, task))
}

/// The runtime of a library has stopped: the next call starts it again.
pub(super) fn library_stopped() {
    END.store(0, Ordering::SeqCst);
}

/// Waits at a `pace` until `by`, asked again each time, as a `within` may end
/// before its deadline, or until it is `done`. The time that no task could run
/// in counts in `held`, which the wait has besides (`stands_still`), and so does
/// that in which a test held one. Returns whether the wait ended by `done`.
fn wait_until(held: &mut Duration, pace: Duration, by: impl Fn() -> Instant, done: impl Fn() -> bool) -> bool {
    let mut now = Instant::now();
    while !done() {
        if now >= by() + *held {
            return false;
        }
        let looked = now;
        let none_held = super::stalls::none_held(|| std::thread::sleep(pace));
        now = Instant::now();
        *held += if none_held { stands_still(looked, now) } else { now - looked };
    }
    true
}

/// For how long the program stood still between `from` and `to`, which is now:
/// all of it if a debugger holds it. If the one thread of a recorded run writes
/// the recording, only up to `STUCK` in the whole end, as a disk may never
/// answer.
fn stands_still(from: Instant, to: Instant) -> Duration {
    static WRITTEN: Mutex<Written> = Mutex::new(Written { all: Duration::ZERO, until: None });
    if crate::debugger::holding() {
        return to - from;
    }
    if !crate::replay::writes() {
        return Duration::ZERO;
    }
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).counts(from, to)
}

/// The time that writing the recording took in the end of a run, and until when
/// it is counted: two may wait at once, for the end of a panic and for a signal
/// that came then, and each leaves out what the other did.
struct Written {
    all: Duration,
    until: Option<Instant>,
}

impl Written {
    /// How much of the time between `from` and `to` is left out.
    fn counts(&mut self, from: Instant, to: Instant) -> Duration {
        let since = self.until.map_or(from, |until| until.max(from));
        let new = to.saturating_duration_since(since);
        let fits = new.min(crate::replay::STUCK.saturating_sub(self.all));
        if !fits.is_zero() {
            self.all += fits;
            self.until = Some(since + fits);
        }
        to - from - (new - fits)
    }
}

/// After a panic, or a test's skip, ran its task's cleanups (11.11): cancels
/// every other task, which runs its own `defer`s at its next wait, but for
/// those whose panic ends it too, and finishes this one. The process then
/// ends with `status` once the main task has finished and the other tasks
/// with it, or at `cleaned_by`.
pub(crate) fn end_all(status: i32) -> ! {
    ends_now(status);
    end_others(status);
    let me = current();
    if me.is_null() {
        CLEANED.store(true, Ordering::SeqCst);
        leave(status, Leaves::Ended)
    }
    unsafe {
        leave_contexts(&mut *me);
        let join = (*me).join;
        if (*me).main {
            MAIN_STATUS.store(status as usize, Ordering::SeqCst);
            end_detached();
        } else if !(*me).foreign.is_null() {
            // The thread of C that waits for the callback goes on.
            (*(*me).foreign).end();
            // Its thread may be working for it, and sleep.
            wake_every_sleeper(queue());
        } else if !join.is_null() {
            // Its join completes without a result, so whoever waits for
            // it goes on and nothing releases what it never made.
            if !(*join).result.is_null() {
                std::ptr::write_bytes((*join).result, 0, (*join).size);
            }
            (*join).taken = true;
            (*join).empty = (*join).size > 0;
            give_places(&mut *me);
            if complete(join) {
                DETACHED.lock().unwrap_or_else(|e| e.into_inner()).ended(join);
                tondo_rt_join_release(join);
            }
        }
        graces::finish(&*me);
        (*me).finished = true;
        // A call on the stack of a thread of C has no worker to go back
        // to: its thread waits, as the program ends.
        if (*me).native {
            loop {
                std::thread::park();
            }
        }
        left_in_c();
        switch(&mut (*me).sp, *home());
    }
    runtime_fault("a finished task resumed")
}

/// The panic of the running task ends the program: nothing but a signal
/// cancels the task from here on. Said before the panic is reported, which
/// takes its time, as with a dump, and in which another's may end the program.
pub(crate) fn panics_for_good() {
    if let Some(task) = unsafe { current().as_ref() } {
        task.ends.store(true, Ordering::SeqCst);
    }
}

/// The panic of the running task is reported, and its cleanups, which come
/// next, have their time (`count_down`).
pub(crate) fn ends_in_panic() {
    panics_for_good();
    END.fetch_or(PANICS, Ordering::SeqCst);
    count_down(crate::PANIC_EXIT_CODE);
    frees_from_c(&tasks());
}

/// Whether a thread counts the time of the cleanups, which ends the program as it
/// runs out and says who was left (`watch`). In a replay none does.
static WATCHED: AtomicBool = AtomicBool::new(false);

/// The program ends, with `status`: its cleanups have their time from here,
/// the first call, and the process ends anyway at `cleaned_by`. A panic calls
/// it before the cleanups of its own task, which come before `end_all`: until
/// then no other task is cancelled, and one where every task waits is told.
/// Says whether the time runs: with no thread to be had, it does not.
fn count_down(status: i32) -> bool {
    // Read here, a call of the program's, and not first by the thread below,
    // which a replay does not have.
    std::sync::LazyLock::force(&EPOCH);
    if COUNTS_DOWN.swap(true, Ordering::SeqCst) {
        return true;
    }
    crate::live::ends();
    // The program ends after a while, unless it replays a recording, which
    // ends where the recording does.
    if crate::replay::replaying() {
        return true;
    }
    let _outside = crate::replay::Outside::enter();
    let own = unsafe { current().as_ref() }.map(graces::of);
    let from = Instant::now();
    WATCHED.store(true, Ordering::SeqCst);
    let started = try_spawn_thread(Some(64 * 1024), move || watch(status, own, from)).is_ok();
    if !started {
        WATCHED.store(false, Ordering::SeqCst);
    }
    COUNTS_DOWN.store(started, Ordering::SeqCst);
    started
}

/// Whether the cleanups of a program that a panic or a signal ends have their
/// time (`count_down`).
static COUNTS_DOWN: AtomicBool = AtomicBool::new(false);

pub(crate) fn counts_down() -> bool {
    COUNTS_DOWN.load(Ordering::SeqCst)
}

/// Ends the program when its cleanups have had their time, counted `from`
/// then. That of the first task whose panic ends it comes first, with what
/// its `within`s say in `own`. Once it is over the others are cancelled, if
/// that task has not ended and done it: from there none of those goes on but
/// at its cleanups, whose `within`s give time. A task that a cleanup starts
/// later is not among them: it goes on, but its `within`s give none (`starts`).
/// Were the others cancelled sooner, a job that a cleanup of that task
/// started and waits for would be cut.
fn watch(status: i32, own: Option<&'static graces::Word>, from: Instant) {
    let mut held = Duration::ZERO;
    let its_own = || (from + PANIC_GRACE).max(own.map_or(from, graces::said));
    let ending = || ENDING.load(Ordering::SeqCst) != usize::MAX;
    wait_until(&mut held, PACE, its_own, ending);
    if !ending() {
        // With no task to cancel nobody has the second that these have, and
        // that a cleanup which waited for one of theirs has with them.
        if tasks().iter().any(|&task| unsafe { !(*(task as *mut Task)).ends.load(Ordering::SeqCst) }) {
            cancelled_now();
        }
        match crate::replay::on() {
            // As a signal does, which its replay has at the same turn.
            true => crate::signals::ask_for_the_end(),
            false => end_others(status),
        }
    }
    // What was left out until here is not of the others' second, which begins
    // now, but it is of a `within` that one of them was in.
    let (from, before) = (from + held, std::mem::take(&mut held));
    // With no task left the main thread ends the program, which waits for
    // whoever reads its output, and says so first. A look that finds none does not
    // say it: a thread of C may call the program next, and the main thread wait for
    // that task too, with nobody else to count.
    let cleaned = || CLEANED.load(Ordering::SeqCst);
    // Past the time a task that is there ends the program. With none the main thread
    // is about to say so, or delivers the output of one that ended before a signal: a
    // call of C that comes then has `LEAST` to be over, as one that comes and goes
    // holds nothing. A library has no such thread.
    let free = std::cell::Cell::new(from);
    let looks = || {
        if MAIN_DONE.load(Ordering::SeqCst) && live_tasks() == 0 {
            free.set(Instant::now());
        }
        cleaned()
    };
    wait_until(&mut held, PACE, || cleaned_by(from).max(graces::last() + before), looks);
    wait_until(&mut Duration::default(), PACE, || free.get() + LEAST, looks);
    if cleaned() {
        return;
    }
    let ending = ENDING.load(Ordering::SeqCst);
    cut_short(if ending == usize::MAX { status } else { ending as i32 })
}

/// Ends the program from a thread that is not its own, whose cleanups go on: a
/// recording says that it ended here.
fn cut_short(status: i32) -> ! {
    // Before the recording is written, which may take long.
    let left = who_is_left();
    while !crate::replay::cut(status, true) {
        // Another thread ends it.
        std::thread::park();
    }
    leaves(status, left)
}

/// What the end says as the time of the cleanups runs out (11.11): how many
/// tasks have not ended, and where one is, by its frames: if it can, one that
/// waits for none of the others, and is in a cleanup. Nothing once they all
/// ended.
fn who_is_left() -> Option<String> {
    let left = |count: usize| {
        let tasks = if count == 1 { "task" } else { "tasks" };
        format!("tondo: the cleanups ran out of time with {count} {tasks} not ended")
    };
    let waits = usize::from(WAITS_FOR_THE_REST.load(Ordering::SeqCst));
    // A look that does not end leaves the number alone, and so does one with no
    // thread to be had.
    let number = Some(live_tasks().saturating_sub(waits)).filter(|&count| count > 0).map(left);
    let said = std::sync::Arc::new(Mutex::new(number));
    let says = said.clone();
    while_it_goes(
        || 0,
        move || {
            let shots = crate::cycles::without_collections(|| {
                let _still = hold_still(Duration::from_millis(100));
                let shots = snapshot(None, Others::Asked).into_iter();
                shots.filter(|shot| waits == 0 || !shot.main).collect::<Vec<_>>()
            });
            let held_up = |shot: &&Shot| (shot.wait.as_ref().is_some_and(|(_, on, ..)| !on.is_empty()), !shot.cleans);
            let found = shots.iter().min_by_key(held_up);
            let found = found.map(|shot| format!("{}: {}", left(shots.len()), stood(shot)));
            *says.lock().unwrap_or_else(|e| e.into_inner()) = found;
        },
    );
    said.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Where a task was as the time of the cleanups ran out, and what gives it
/// longer.
fn stood(shot: &Shot) -> String {
    let who = if shot.main { "the main task".to_string() } else { format!("task {}", shot.id) };
    let at = crate::trace::place_of(&shot.stack).map_or(String::new(), |place| format!(" at {place}"));
    match (shot.cleans, shot.state) {
        (true, _) => format!("{who} was in one{at}; a `within` around what needs longer gives it that time"),
        (false, "runs") => {
            format!("{who} had not come to its own, and ran{at}; `tasks.checkpoint()` stops a loop that does not wait")
        }
        (false, _) => format!("{who} had not come to its own, and was{at}"),
    }
}

/// The end of `cut_short`, whoever wrote the recording, or nobody, which says
/// what is `left`.
fn leaves(status: i32, left: Option<String>) -> ! {
    crate::replay::ends_with_its_status(status);
    // A task that goes on may hold what this needs.
    if crate::testing::ACTIVE.load(Ordering::Relaxed) {
        while_it_goes(|| 0, crate::testing::cleaned);
    }
    leave(status, Leaves::Cut(left))
}

/// In a recorded run, whose signals wait for a turn of its worker, one came
/// that cancels the program, with `status`: held in a call that takes time, or
/// in a task that computes, the worker may never come to its turn, and then the
/// program ends once its cleanups would have had their time, or that and the
/// `grace` of a server that drains at it, unless the signal is `taken` before.
pub(crate) fn ends_untaken(status: i32, grace: Duration, taken: impl Fn() -> bool + Send + 'static) {
    let from = Instant::now() + grace;
    // With no thread to be had, a second signal ends it.
    let _ = try_spawn_thread(Some(64 * 1024), move || watch_signal(status, from + PANIC_GRACE, taken));
}

/// Ends the program if the worker has not taken the signal by its deadline.
fn watch_signal(status: i32, by: Instant, taken: impl Fn() -> bool) {
    // Once taken, another look could find a later signal still waiting for its turn.
    if !wait_until(&mut Duration::default(), PACE, || by, taken) {
        cut_short(status);
    }
}

/// `ends_untaken`, for a signal whose own thread writes the end of the run and then
/// says where its tasks are, however long the program's last write takes: only if
/// that thread is held as it writes the recording.
pub(crate) fn ends_if_held(status: i32) {
    let _ = try_spawn_thread(Some(64 * 1024), move || {
        std::thread::sleep(PANIC_GRACE);
        if !crate::replay::cut_by_another() {
            leaves(status, None);
        }
    });
}

/// Says on stderr who was `left`, if somebody reads it, and leaves the dump that
/// says it too.
pub(super) fn tells(left: String) {
    // Its reader may leave while a write waits for it, and this end keeps its
    // status. For the whole process, as macOS sends the signal to it, whichever
    // thread writes.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    crate::console::tell_in_time(format!("{left}\n"));
    crate::diagnostics::dump_of_cleanups(left);
}

/// Delivers the output that is left, for as long as a reader takes it
/// (`while_it_goes`): a cleanup may hold it as it writes where nobody reads,
/// which a write here would wait for too.
pub(crate) fn flush_what_goes() {
    // What another thread writes is a step too, as this one waits for it.
    while_it_goes(crate::console::writes, crate::console::flush_by_parts);
}

/// Has a thread do `work`, whose `steps` are counted, and waits for it until it
/// is done or `LEAST` goes by without another step: it may wait for a reader
/// that never comes. Says whether there was a thread to be had.
pub(crate) fn while_it_goes(steps: impl Fn() -> usize, work: impl FnOnce() + Send + 'static) -> bool {
    let Some(done) = beside(work) else { return false };
    loop {
        let (seen, by) = (steps(), Instant::now() + LEAST);
        let goes = || done.load(Ordering::SeqCst) || steps() != seen;
        wait_until(&mut Duration::default(), Duration::from_millis(1), || by, goes);
        if done.load(Ordering::SeqCst) || steps() == seen {
            return true;
        }
    }
}

/// `while_it_goes` for work that tells no step: it has as long as cleanups do.
pub(crate) fn while_it_may(work: impl FnOnce() + Send + 'static) -> bool {
    let Some(done) = beside(work) else { return false };
    let by = Instant::now() + PANIC_GRACE;
    wait_until(&mut Duration::default(), Duration::from_millis(1), || by, || done.load(Ordering::SeqCst));
    true
}

/// Has a thread do `work`, and says when it is done; none with no thread to be
/// had.
fn beside(work: impl FnOnce() + Send + 'static) -> Option<std::sync::Arc<AtomicBool>> {
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let says = done.clone();
    let works = move || {
        work();
        says.store(true, Ordering::SeqCst);
    };
    try_spawn_thread(Some(64 * 1024), works).ok().map(|_| done)
}

/// The program cancels its tasks now, if it had not.
fn cancelled_now() {
    let _outside = crate::replay::Outside::enter();
    let now = EPOCH.elapsed().as_nanos().max(1) as u64;
    let _ = CANCELLED_AT.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst);
}

/// Cancels every task but those whose own panic ends the program, with
/// `status`: their cleanups still run (`cancel_task`).
pub(crate) fn end_others(status: i32) {
    end_with(status, cancel_task);
}

/// The program ends with `status`: `cancels` every task but the running one,
/// and those that started since another panic or signal ended it, as two may:
/// a cleanup that runs may need them, and they work as any other.
fn end_with(status: i32, cancels: unsafe fn(*mut Task)) {
    let _ = ENDING.compare_exchange(usize::MAX, status as usize, Ordering::SeqCst, Ordering::SeqCst);
    let me = current();
    let all = tasks();
    // With the lock of every shard held (`starts`).
    begins();
    END.fetch_or(NO_TIME, Ordering::SeqCst);
    frees_from_c(&all);
    for task in all.in_start_order() {
        if task != me && unsafe { (*task).late.load(Ordering::SeqCst) } & NO_TIME == 0 {
            unsafe { cancels(task) };
        }
    }
}

/// The time of the cleanups runs, if it did not yet, and the program cancels
/// its tasks now.
fn ends_now(status: i32) {
    let _ = ENDING.compare_exchange(usize::MAX, status as usize, Ordering::SeqCst, Ordering::SeqCst);
    if !count_down(status) {
        runtime_fault("cannot start a thread");
    }
    cancelled_now();
}

/// Ends the program with `status`, as a signal does, once its tasks have run
/// their cleanups: cancels every task but the running one, those that a panic
/// of theirs ends too.
pub(crate) fn abandon(status: i32) {
    ends_now(status);
    end_with(status, cancel_always);
}

/// Ends the program as a signal nothing listens for does, from a task or
/// from none: cancels every task, this one too, which unwinds at its next
/// wait.
pub(crate) fn abandon_all(status: i32) {
    abandon(status);
    let me = current();
    if !me.is_null() {
        unsafe { cancel_always(me) };
    }
}

/// Ends the program with `status` for a panic that is of no task: as one of a
/// task's own does (`end_others`), and the task that runs here, if one does, is
/// cancelled by the same rule as every other.
pub(crate) fn abandon_from_any(status: i32) {
    ends_now(status);
    end_others(status);
    let since = |task: &Task| task.late.load(Ordering::SeqCst) & NO_TIME != 0;
    let me = current();
    if unsafe { me.as_ref() }.is_some_and(|task| !since(task)) {
        unsafe { cancel_task(me) };
    }
}

/// When the main task has finished after a panic: waits for the other
/// tasks to run their cleanups, and gives the panic's exit status.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn ending() -> Option<i32> {
    let status = ENDING.load(Ordering::SeqCst);
    if status == usize::MAX {
        return None;
    }
    // How long this takes is no part of a recording.
    let _outside = crate::replay::Outside::enter();
    let (from, cleaned) = (Instant::now(), || live_tasks() == 0);
    // `watch` counts from a little sooner and looks for who is left before it ends
    // the program: this thread would end it meanwhile, in silence.
    let by = || match WATCHED.load(Ordering::SeqCst) {
        true => Instant::now() + PACE,
        false => cleaned_by(from),
    };
    wait_until(&mut Duration::default(), Duration::from_millis(1), by, cleaned);
    if cleaned() {
        super::stalls::here(super::stalls::Point::Cleaned);
        CLEANED.store(true, Ordering::SeqCst);
    }
    crate::testing::cleaned();
    Some(status as i32)
}

/// What another thread sees of the process's first one, which works from its
/// start: whether it runs Tondo code, and its calls of C.
static FIRST: std::sync::OnceLock<(&'static Runner, &'static foreign::InC)> = std::sync::OnceLock::new();

/// Whether a thread ends the program, whose `main` ended.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// The stack of a thread that may end the program: the handlers that C runs in
/// `exit` have there what the process's first thread mostly gives them.
pub(super) const END_STACK: usize = 8 * 1024 * 1024;

/// The process's first thread is about to work.
pub(super) fn first_works() {
    let _ = FIRST.set((running_here(), foreign::in_c()));
}

/// The first thread found the program ended, and ends it, or stands for good if
/// another does.
pub(super) fn first_ends() {
    if TAKEN.swap(true, Ordering::SeqCst) {
        crate::diagnostics::none_comes();
        loop {
            unsafe { libc::pause() };
        }
    }
}

/// Whether the first thread is in the middle of a task: it runs it, or stands or
/// waits in it, in C or below it.
fn first_is_in_a_task() -> bool {
    FIRST.get().is_some_and(|(runner, in_c)| {
        runner.running.load(Ordering::SeqCst) != Runner::OUT
            || !runner.task.load(Ordering::SeqCst).is_null()
            || in_c.depth.load(Ordering::SeqCst) > 0
    })
}

/// `main`'s task ended on this thread. The first thread ends the program, as it
/// sees that between two tasks; but a task that has its own `Join`, which the
/// program does not wait for (language 11.11), may never leave it. Where it is in
/// the middle of one, another ends the program. With no task left it is in none,
/// and after a panic or a signal the end has its time (`count_down`).
pub(super) fn main_ended() {
    let first = FIRST.get().is_none_or(|(runner, _)| std::ptr::eq(*runner, running_here()));
    if first || live_tasks() == 0 || ENDING.load(Ordering::SeqCst) != usize::MAX {
        return;
    }
    if exploring().is_some() {
        // This thread has the turn, and does what the first does as it leaves.
        if first_is_in_a_task() && !TAKEN.swap(true, Ordering::SeqCst) {
            turn::leaves(&mut queue());
            turn::gone();
            ends_the_program();
        }
        return;
    }
    // Its own thread, for the handlers of `exit`, and as this one may be the only
    // worker that such a handler has.
    let ends = || {
        // The first was told, and comes unless it is in a task: nothing else says
        // which.
        while !first_is_in_a_task() {
            if TAKEN.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if !TAKEN.swap(true, Ordering::SeqCst) {
            ends_the_program();
        }
    };
    if super::threads::try_spawn_with(END_STACK, 256 * 1024, ends).is_err() {
        ends();
    }
}

/// Ends the program as its first thread does once `main` returned.
fn ends_the_program() -> ! {
    after_main();
    let status = MAIN_STATUS.load(Ordering::SeqCst) as i32;
    #[cfg(tondo_staticlib)]
    let status = crate::end_main(status);
    super::checker::reported_first();
    exits_alone();
    // C's, which `main`'s return calls too: Rust's aborts where a handler calls
    // `process.exit`.
    unsafe { libc::exit(status) }
}

/// The program ends, or no more, for a test that goes on.
#[cfg(test)]
pub(super) fn is_over(over: bool) {
    END.store(if over { PANICS } else { 0 }, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worker takes the first signal. Another is pending by the next look.
    /// Only the second watch may end the program, with its own status.
    #[test]
    fn a_taken_signal_leaves_the_next_to_its_own_watch() {
        let path = "tasks::ending::tests::a_taken_signal_leaves_the_next_to_its_own_watch";
        if !crate::alone_in_process(path, |status, out, err| {
            assert_eq!(status.code(), Some(130), "{out}{err}");
        }) {
            return;
        }
        let first = std::cell::Cell::new(true);
        watch_signal(143, Instant::now() + PANIC_GRACE, || first.replace(false));
        assert!(!first.get());
        watch_signal(130, Instant::now(), || false);
    }

    /// With no thread to be had at the panic its cleanups run with no time,
    /// and the end asks again. The end of the process is what is asked for,
    /// so it runs alone in one.
    #[test]
    fn a_panic_with_no_thread_to_be_had_goes_on() {
        if !crate::passes_alone("tasks::ending::tests::a_panic_with_no_thread_to_be_had_goes_on", None) {
            return;
        }
        THREADS_REFUSE_NEXT.store(1, Ordering::SeqCst);
        assert!(!count_down(crate::PANIC_EXIT_CODE), "a refused thread was started");
        assert!(count_down(crate::PANIC_EXIT_CODE), "the end did not ask again");
    }

    /// With no thread to be had for the look, the end says how many are left.
    #[test]
    fn who_is_left_is_counted_with_no_thread_to_be_had() {
        if !crate::passes_alone("tasks::ending::tests::who_is_left_is_counted_with_no_thread_to_be_had", None) {
            return;
        }
        start_apart(Box::new(|| {}));
        THREADS_REFUSED.store(true, Ordering::SeqCst);
        assert_eq!(who_is_left().as_deref(), Some("tondo: the cleanups ran out of time with 1 task not ended"));
    }

    /// Tasks cancelled when the time is over, or nearly, have `LEAST`.
    #[test]
    fn cancelled_tasks_have_the_least() {
        if !crate::passes_alone("tasks::ending::tests::cancelled_tasks_have_the_least", None) {
            return;
        }
        std::sync::LazyLock::force(&EPOCH);
        let Some(long_ago) = Instant::now().checked_sub(PANIC_GRACE * 2) else { return };
        assert!(cleaned_by(long_ago) < Instant::now());
        let before = Instant::now();
        cancelled_now();
        assert!(cleaned_by(long_ago) >= before + LEAST);
        assert_eq!(cleaned_by(before), before + PANIC_GRACE);
    }

    /// Two waits at once, each at its own pace, leave out the same time once: both
    /// have all of it up to `STUCK`, and neither has more.
    #[test]
    fn two_waits_leave_out_the_same_time_once() {
        let mut written = Written { all: Duration::ZERO, until: None };
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let (mut panics, mut signals) = (Duration::ZERO, Duration::ZERO);
        for ms in (0..40_000).step_by(10) {
            panics += written.counts(at(ms), at(ms + 10));
            // The second comes at 2 s, and looks 5 ms after the first.
            if ms >= 2000 {
                signals += written.counts(at(ms - 5), at(ms + 5));
            }
        }
        assert_eq!(written.all, crate::replay::STUCK);
        assert_eq!(panics, crate::replay::STUCK);
        let whole = crate::replay::STUCK - Duration::from_secs(2);
        assert!(signals >= whole && signals <= whole + Duration::from_millis(20), "{signals:?}");
    }

    /// Past the last round no task starts, but for those of the runtime's own
    /// that close what a collection let go of.
    #[test]
    fn what_a_collection_left_is_done_in_any_round() {
        if !crate::passes_alone("tasks::ending::tests::what_a_collection_left_is_done_in_any_round", None) {
            return;
        }
        static CLOSED: AtomicBool = AtomicBool::new(false);
        END.store(NONE, Ordering::SeqCst);
        start_apart(Box::new(|| CLOSED.store(true, Ordering::SeqCst)));
        queue().workers += 1;
        work_until(false, Some(&|| none_or_busy(|_| true)));
        assert!(CLOSED.load(Ordering::SeqCst), "the work did not run");
    }
}
