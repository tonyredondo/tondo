//! What a worker does: looks for a task, runs it until it waits or ends,
//! sleeps when there is none, and says when no task can run again, a deadlock;
//! and the workers it starts, one per core (docs/refactor.md, phase 2).

use super::*;

/// What it means that no task can run: nothing yet, a deadlock (`P0013`),
/// or a wait that a thread of C may end by calling back.
pub(super) enum Stalled {
    No,
    Deadlock,
    MaybeC,
}

/// How often idle workers look again while only C could wake the program.
pub(super) const RECHECK: Duration = Duration::from_millis(100);

/// Every worker waits, for a task or inside a function C called, nobody
/// waits for a timer and no host work runs. That is a deadlock unless a
/// thread the runtime did not start exists, which C could use to call back.
pub(super) fn stalled(queue: &mut Queue) -> Stalled {
    stands(queue, 0, None)
}

/// Whether nothing can change what the other tasks do before `until`, asked
/// by a task that runs: each waits, for one that waits too or for a later
/// time, as sure as a deadlock is (`stalled`) with this task and its worker
/// left out. Work on the host may end at any time, so with any it is false.
pub(crate) fn stand_still(until: Instant) -> bool {
    matches!(stands(&mut queue(), 1, Some(until)), Stalled::Deadlock)
}

/// The workers at rest: asleep, in the network's wait, or waiting with
/// their task pinned to them. A task notified and about to wake on its
/// thread is running, and one pinned to the thread of C that called waits
/// on no worker, but in a library.
pub(super) fn at_rest(queue: &Queue) -> usize {
    let pinned = queue
        .pinned
        .iter()
        .filter(|pinned| pinned.works && unsafe { (*pinned.task).state.load(Ordering::Acquire) } == PINNED);
    queue.idle + usize::from(queue.polling) + pinned.count()
}

/// `stalled`, with `running` workers known to run and left out, and so the
/// timers of `until` or later, where it is given.
fn stands(queue: &mut Queue, running: usize, until: Option<Instant>) -> Stalled {
    if !queue.runnable.is_empty()
        || at_rest(queue) + running < queue.workers
        || super::timers::timer_awaited(queue, until)
        // A future of the host listed for a worker's turn, whose wake may
        // still wait for this lock: its turn may wake a task.
        || host_waits()
        // A library's tasks are its host's to wake, by a call from any of
        // its threads at any time: no deadlock is judged there.
        || crate::library()
    {
        return Stalled::No;
    }
    // Work on the host, which may be about to end, having made its task
    // runnable: the last to end looks again (`host_work_ended`).
    if HOST_WORK.load(Ordering::SeqCst) != 0 {
        HOST_WATCHED.store(true, Ordering::SeqCst);
        if HOST_WORK.load(Ordering::SeqCst) != 0 {
            return Stalled::No;
        }
    }
    if MAIN_DONE.load(Ordering::SeqCst)
        // A reload's barrier, which the tool that holds it lets go.
        || crate::live::barrier()
        // A signal the program waits for.
        || crate::signals::listening()
        // A change of the terminal's size.
        || crate::terminal::listening()
        // A program being ended: its tasks wait for the cancellation to
        // reach them, and that is no deadlock.
        || ENDING.load(Ordering::SeqCst) != usize::MAX
        || nexts().any(|next| !next.task.load(Ordering::Acquire).is_null() || !next.tasks().0.is_empty())
    {
        return Stalled::No;
    }
    // The threads are listed before the tasks pinned to those of C that
    // wait are read: a thread of C that notifies one of them and then ends
    // did so before it left the list, so a list without it finds the task
    // notified.
    let may_call = || {
        // A task notified on its thread of C goes on there, and that thread
        // is one that waits until it is back from its wait: then it is one
        // that may call back.
        may_call_back(thread_ids)
            || crate::http::drives()
            || queue.pinned.iter().any(|pinned| unsafe { (*pinned.task).state.load(Ordering::Acquire) } != PINNED)
    };
    // In a replay the threads of C get to their calls at other times than in the
    // run, so this may look where the run did not, as its other thread had yet
    // to go on: it does first, without this lock, which it takes too.
    if crate::replay::hands_over() {
        return Stalled::No;
    }
    // A recording keeps the answer of each look, not the system's count: a
    // thread of the runtime made and not begun yet is taken for one of C's,
    // and the run looks again, where its replay, whose threads are others
    // and begin at other times, called the deadlock at the first look.
    if crate::replay::kept(|| vec![u8::from(may_call())]) == [0] { Stalled::Deadlock } else { Stalled::MaybeC }
}

/// Runs tasks; on the main thread, until the main task finishes, wherever
/// it ran, and then returns its exit status.
pub(super) fn work(main: bool) -> i32 {
    work_until(main, None)
}

/// The main thread has nothing left to do: the program ended. Exploring
/// orders this thread is the only worker: after a panic it runs the other
/// tasks' cleanups itself, and the tasks left when the program ends where
/// leaks are checked, which other workers would have run by then.
pub(super) fn program_ended(queue: &Queue) -> bool {
    let done = MAIN_DONE.load(Ordering::SeqCst);
    let ending = ENDING.load(Ordering::SeqCst) != usize::MAX || (done && crate::config::config().check_leaks.is_some());
    done && !(exploring().is_some() && ending && (!queue.runnable.is_empty() || turn::is_owed(queue, true)))
}

/// `work`, or until `until` says.
pub(super) fn work_until(main: bool, until: Option<&dyn Fn() -> bool>) -> i32 {
    work_from(main, turn::asks(until, true).as_ref(), Started::Given, None)
}

/// `work` of a thread that has the turn while another task's thread waits, or
/// is in C, until it is told to end (`turn`).
pub(super) fn work_until_told() {
    work_from(false, turn::asks(None, false).as_ref(), Started::Given, None);
}

/// What a worker asks at each look, before it looks for a task.
pub(super) struct Until<'a> {
    /// It leaves its loop.
    pub(super) stop: Option<&'a dyn Fn() -> bool>,
    /// One thread at a time runs the program, and this one is the worker's own
    /// or works in its place.
    pub(super) turns: bool,
    pub(super) worker: bool,
}

impl Until<'_> {
    fn look(&self, queue: MutexGuard<'static, Queue>) -> turn::Look {
        match self.stop {
            Some(stop) if stop() => turn::Look::Leaves(queue),
            _ if self.turns => turn::look(queue, self.worker),
            _ => turn::Look::On(queue),
        }
    }

    /// Whether a look is due, as it sleeps.
    fn comes(&self, queue: &Queue) -> bool {
        self.stop.is_some_and(|stop| stop()) || self.turns && turn::is_owed(queue, self.worker)
    }
}

/// `work_until` no task is left. Under the queue's lock, where `until` is
/// asked, no shard of theirs is waited for: whoever cancels them all has the
/// shards and takes that lock. One that is busy is read again out of it.
pub(super) fn work_until_none() {
    while live_tasks() > 0 {
        work_until(false, Some(&|| none_or_busy(|_| true)));
    }
}

/// What a worker is: one of those given, the main thread's and any thread
/// that works until something, or one the runtime adds, in another's place
/// or beside a held one, which alone retires for a retirement owed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Started {
    Given,
    InPlace,
    Beside,
}

/// `work_until`, by a worker `started` as it says, that `seeks` the tasks
/// of a domain from its start.
fn work_from(main: bool, until: Option<&Until>, started: Started, seeks: Option<usize>) -> i32 {
    crate::trace::guard_thread(true, kept());
    worker(|w| w.added.set(started != Started::Given));
    if exploring().is_none()
        && own_next().is_none()
        && let Some(next) = take_slot(&NEXTS, &NEXT_COUNT, started == Started::Beside)
    {
        worker(|w| w.own_next.set(Some(next)));
    }
    // A thread works on its slot until it returns, which the checker reads.
    if let Some(next) = own_next() {
        // One that comes with tasks beside it runs them before it looks.
        if next.task.load(Ordering::Relaxed).is_null() && next.count.load(Ordering::Relaxed) == 0 {
            begins_to_look();
        }
        next.runner.store(running_here() as *const Runner as *mut Runner, Ordering::Release);
        next.in_c.store(in_c() as *const InC as *mut InC, Ordering::Release);
        next.alive.store(true, Ordering::Release);
    }
    let status = work_loop(main, until, seeks);
    if let Some(next) = own_next() {
        next.alive.store(false, Ordering::Release);
        next.runner.store(std::ptr::null_mut(), Ordering::Release);
        // A worker that retired gives its slot up, the last it writes there:
        // a worker that starts may take it from then on.
        if status.is_none() {
            worker(|w| w.own_next.set(None));
            next.give_up();
        }
    }
    status.unwrap_or(0)
}

/// The loop of `work_from`, until the program ends, with its status, `until`
/// says, with 0, or the worker retires, with none.
fn work_loop(main: bool, until: Option<&Until>, seeks: Option<usize>) -> Option<i32> {
    // Its slot, which stays its own while the thread works.
    let own = own_next();
    let added = worker(|w| w.added.get());
    // A worker just woken looks once more, a moment later, for a task
    // waiting next to a worker that runs another, before it sleeps again.
    // One that starts to take another's place was woken for that.
    let (mut woken, mut waited) = (seeks.is_some(), false);
    // The domain this worker looks for tasks for, as `SEEKING` says.
    let mut seeker: Option<usize> = seeks;
    loop {
        turn_host();
        // The task made runnable by the one that ran here, but now and then
        // the queue first, so that two tasks that wake each other do not
        // keep the others waiting.
        if let Some(next) = own_next() {
            let runs = worker(|w| w.next_turns.replace(w.next_turns.get().wrapping_add(1)));
            let task = next.task.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !task.is_null() {
                if !runs.is_multiple_of(61) {
                    run(task);
                    continue;
                }
                super::stalls::here(super::stalls::Point::Own);
                queue().runnable.push_back(task);
            }
            // Then the tasks its tasks started.
            if let Some(task) = own_started() {
                if !runs.is_multiple_of(61) {
                    run(task);
                    continue;
                }
                super::stalls::here(super::stalls::Point::Own);
                queue().runnable.push_back(task);
            }
        }
        let (task, more, back) = {
            let mut queue = queue();
            // `back`: its last wait since it took a task was a sleep, not the
            // network's.
            let (mut looked, mut stealing, mut back) = (false, false, false);
            loop {
                // Either leaves what waits to another (`leaves`): main, once
                // the program ended, while the ending waits for the other
                // tasks' cleanups, as much as a thread with an end.
                if main && program_ended(&queue) {
                    let turns = until.is_some_and(|until| until.turns);
                    if turns {
                        turn::leaves(&mut queue);
                    }
                    leaves(queue, seeker.take());
                    if turns {
                        turn::gone();
                    }
                    return Some(MAIN_STATUS.load(Ordering::SeqCst) as i32);
                }
                if let Some(until) = until {
                    queue = match until.look(queue) {
                        turn::Look::On(queue) => queue,
                        turn::Look::Again => {
                            queue = self::queue();
                            continue;
                        }
                        turn::Look::Leaves(queue) => {
                            leaves(queue, seeker.take());
                            return Some(0);
                        }
                    };
                }
                // Only a worker the runtime added retires, or every worker as
                // the runtime stops (`unload`).
                if !main && queue.surplus > 0 && (added || stopping()) {
                    if let Some(domain) = seeker {
                        SEEKING[domain].store(false, Ordering::SeqCst);
                    }
                    // A mark set after `run` last read it is let go first: the
                    // worker put beside it then retires in its place, or is
                    // left in it (`unmark_left`). The slot is free from here,
                    // never marked again.
                    if let Some(next) = own {
                        lets_one_go(next, &mut queue);
                        next.beside.store(false, Ordering::Relaxed);
                        next.free.store(true, Ordering::Relaxed);
                    }
                    queue.surplus -= 1;
                    queue.workers -= 1;
                    if let Some(next) = own_next() {
                        let task = next.task.swap(std::ptr::null_mut(), Ordering::AcqRel);
                        queue.runnable.extend(Some(task).filter(|task| !task.is_null()));
                        queue.runnable.extend(next.tasks().0.drain(..));
                        next.count.store(0, Ordering::Relaxed);
                    }
                    // What it leaves is another's, which may sleep trusting a
                    // worker that looks and leaves too (testing/models/Wake.tla);
                    // and without it the workers left may all wait, which one
                    // that looks sees is a deadlock, where the last to sleep
                    // counted this one as busy and slept for good. More owed
                    // wakes the workers that may pay it.
                    if queue.surplus > 0 {
                        wake_for_retirement(&mut queue);
                    }
                    wake_one(queue);
                    return None;
                }
                // The signals of a recorded run come at the worker's turns,
                // and it does the work that blocks its runtime meanwhile.
                if crate::replay::on() {
                    drop(queue);
                    let turn = crate::signals::next_turn();
                    loop {
                        crate::signals::come(turn);
                        crate::http::deferred();
                        super::stalls::here(super::stalls::Point::Turn);
                        queue = self::queue();
                        if !crate::signals::more_come(turn) {
                            break;
                        }
                        drop(queue);
                    }
                    // The program may have ended meanwhile, on a thread of
                    // C that ran its task, with nobody asleep to hear it.
                    if main && program_ended(&queue) {
                        continue;
                    }
                }
                match script() {
                    Some(_) => {
                        // Only the final timeout can add a choice to an order.
                        // A retry for an external lock waits until no task
                        // can run, even after the clock has had its turn.
                        patience::come(&mut queue, false);
                        time_passes(&mut queue);
                        if queue.runnable.is_empty() {
                            patience::come(&mut queue, true);
                        }
                    }
                    None => {
                        patience::come(&mut queue, true);
                        _ = fire_timers(&mut queue);
                    }
                }
                // What the look above gives may have come since: a timer woke
                // a task below C, or a thread came back from C at the turn of
                // a recorded run. No other wake says so, and a replay does not
                // sleep. A task in the queue runs first, and the next look
                // gives.
                if let Some(until) = until
                    && queue.runnable.is_empty()
                    && until.comes(&queue)
                {
                    continue;
                }
                // Now and then a worker with tasks to run looks at the
                // network first, so that what it woke does not wait behind
                // a queue that never empties.
                queue.picks = queue.picks.wrapping_add(1);
                if queue.picks.is_multiple_of(61)
                    && !queue.runnable.is_empty()
                    && let Some((poller, polled)) = claim(&mut queue, added)
                {
                    drop(queue);
                    super::stalls::here(super::stalls::Point::Pick);
                    // And a recorded run's worker at the runtime it drives.
                    if let Some(runtime) = crate::http::driven() {
                        crate::http::drive(runtime, false, None);
                    }
                    // Told to look, it does as it takes the queue's tasks.
                    queue = poll(poller, polled, Some(Instant::now())).0;
                    // The lock was let go: what the top reads, a retirement
                    // owed meanwhile among it, is read again under this hold.
                    // Not while exploring orders, recording or replaying, as
                    // no retirement is owed there, and the top would turn the
                    // clock and take the recorded signals twice in one pick:
                    // a choice more in a script, and a replay off its record.
                    if exploring().is_none() {
                        continue;
                    }
                }
                let next = match exploring() {
                    Some(seed) if !queue.runnable.is_empty() => {
                        let at = prioritized(seed, &mut queue);
                        queue.runnable.remove(at)
                    }
                    _ => queue.runnable.pop_front(),
                };
                if let Some(task) = next {
                    break (task, !queue.runnable.is_empty(), back);
                }
                // Tasks another worker started, looked for without the
                // queue's lock, which the workers that look would otherwise
                // take in turns; then the queue once more, which may have
                // changed meanwhile.
                if !looked {
                    looked = true;
                    drop(queue);
                    // Its own first: one of them went to the queue, for
                    // fairness, and another worker may have run it.
                    if let Some(task) = own_started() {
                        break (task, false, back);
                    }
                    match steal() {
                        Ok((task, more)) => break (task, more, back),
                        Err(young) => stealing = young,
                    }
                    queue = self::queue();
                    continue;
                }
                // Or one next to a worker that runs another for long, one
                // there for less looked at again in a moment. Only a worker
                // just woken looks at the others' next, which they write
                // all the time.
                let (taken, young) = if woken || waited { take_next() } else { (None, false) };
                if let Some(task) = taken {
                    break (task, false, back);
                }
                // The last worker to stop: with nothing to do, what the
                // program wrote goes out, as it may not write again. Under one
                // hold of the lock it reads so and is counted at rest, so
                // that one of two that stop at once finds the other.
                if at_rest(&queue) + 1 >= queue.workers && crate::stdout_waits() {
                    drop(queue);
                    crate::console::flush_stdout_idle();
                    queue = self::queue();
                    continue;
                }
                // What the host has ready to poll comes first.
                if host_waits() {
                    drop(queue);
                    turn_host();
                    queue = self::queue();
                    continue;
                }
                // With sockets to poll, an idle worker waits for their
                // events, unless another one does, and runs what they wake
                // on its own thread.
                // A worker the monitor started another beside, idle now, lets
                // one go: no task may come to it to do so. One that may pay it
                // does as it looks again; for one that may not, the workers
                // that may are woken now, where it became owed.
                if let Some(next) = own
                    && lets_one_go(next, &mut queue)
                {
                    if !added {
                        wake_for_retirement(&mut queue);
                    }
                    continue;
                }
                let polling = claim(&mut queue, added);
                if polling.is_none() {
                    queue.idle += 1;
                    IDLE.fetch_add(1, Ordering::SeqCst);
                }
                // Resting, asleep or in the network's wait, where a worker
                // the runtime added must be woken to pay a retirement owed.
                if added {
                    queue.resting_added += 1;
                }
                if let Some(next) = own {
                    next.free.store(true, Ordering::Relaxed);
                }
                // The domain of the core it runs on now, which the tasks it
                // starts or wakes next are of (`steal`).
                let here = super::domains::here();
                if let Some(own) = own_next() {
                    own.domain.store(here, Ordering::Relaxed);
                }
                // The monitor sleeps until the first timer, where there is one.
                // In a run given its choices one is left only while its clock is held,
                // and is of that clock, which is ahead.
                let ahead = Duration::from_nanos(ahead());
                let timer = exploring().and(queue.timers.peek()).and_then(|t| t.at.checked_sub(ahead));
                let mut next = timer.into_iter().chain(patience::first(&queue)).min();
                // A worker that looks for tasks looks again in a moment at
                // those that wait for less, and goes on looking.
                // One that looks keeps looking while tasks wait that are
                // not yet its to take, as those of another domain wait
                // longer for it than the moment it looks again in.
                waited = (young && (woken || seeker.is_some())) || (stealing && seeker.is_some());
                if !waited {
                    // Before it sleeps, one that looked for tasks stops, and
                    // then, counted idle, looks at the workers' queues once
                    // more: tasks started meanwhile, or too young to take,
                    // whose worker may not come back to them soon, as one
                    // that waits in a call of C. Unless another worker looks
                    // for them, this one does again in a moment.
                    if let Some(domain) = seeker.take() {
                        SEEKING[domain].store(false, Ordering::SeqCst);
                    }
                    if waiting_somewhere() && !SEEKING[here].swap(true, Ordering::SeqCst) {
                        (seeker, waited) = (Some(here), true);
                    }
                }
                // It sleeps in the domain it looks for tasks for, or in the
                // one of the core it runs on, where a task made there wakes it.
                let sleeps_in = seeker.unwrap_or(here);
                if polling.is_none() {
                    queue.idle_in[sleeps_in] += 1;
                    if added {
                        queue.added_in[sleeps_in] += 1;
                    }
                }
                if waited {
                    let soon = Instant::now() + NEXT_WAIT;
                    next = Some(next.map_or(soon, |at| at.min(soon)));
                }
                match stalled(&mut queue) {
                    Stalled::Deadlock => {
                        drop(queue);
                        deadlock();
                    }
                    // Look again later: the threads of C may end.
                    Stalled::MaybeC => next = Some(Instant::now() + RECHECK),
                    Stalled::No => {}
                }
                // For the checker, one that rests for a moment is to look by
                // itself, as one that is back.
                match (next, own) {
                    (Some(_), _) => begins_to_look(),
                    (None, Some(own)) => own.looks.store(NOT_LOOKING, Ordering::Relaxed),
                    (None, None) => {}
                }
                if let Some((poller, polled)) = polling {
                    drop(queue);
                    crate::replay::waits();
                    let (polled_queue, told) = match crate::http::driven() {
                        // A recorded run's worker waits in the runtime it
                        // drives, whose sources have the poller, unless the
                        // poller has events already, which the runtime
                        // would not hear of again.
                        Some(runtime) => {
                            if !poller.has_events() {
                                crate::http::drive(runtime, true, next);
                            }
                            poll(poller, polled, Some(Instant::now()))
                        }
                        None => poll(poller, polled, next),
                    };
                    queue = polled_queue;
                    if added {
                        queue.resting_added -= 1;
                    }
                    // Told to look, it looks as a woken worker does, at the
                    // tasks woken next to the others too.
                    woken = woken || told;
                    if crate::replay::on() {
                        drop(queue);
                        crate::replay::waited();
                        queue = self::queue();
                    }
                    if let Some(next) = own {
                        next.free.store(false, Ordering::Relaxed);
                    }
                    (looked, back) = (false, false);
                    continue;
                }
                let delay = next.map(|at| at.saturating_duration_since(Instant::now()));
                queue = if crate::replay::replaying() {
                    // A replay waits for nothing: what woke the recorded
                    // run comes next in its recording.
                    drop(queue);
                    crate::replay::waiting();
                    self::queue()
                } else {
                    crate::replay::waits();
                    // The wait's own reading of the clock is not the
                    // program's.
                    let outside = crate::replay::Outside::enter();
                    let ready = sleeps_on(sleeps_in, added);
                    let woken = match (delay, until) {
                        (Some(delay), _) => ready.wait_timeout(queue, delay).unwrap_or_else(|e| e.into_inner()).0,
                        (None, None) => ready.wait(queue).unwrap_or_else(|e| e.into_inner()),
                        // What it waits for may come without a wake, and
                        // looking again is no turn of the worker's, unless
                        // there is something to look at: a wake that came
                        // as the wait ended, before the lock was its again,
                        // reached nobody, and the time is the one way back
                        // for what it was sent for.
                        (None, Some(until)) => loop {
                            let (woken, waited) = ready.wait_timeout(queue, RECHECK).unwrap_or_else(|e| e.into_inner());
                            if !waited.timed_out() || until.comes(&woken) || worth_a_look(&woken, sleeps_in) {
                                break woken;
                            }
                            queue = woken;
                        },
                    };
                    drop(outside);
                    match crate::replay::on() {
                        true => {
                            drop(woken);
                            crate::replay::waited();
                            self::queue()
                        }
                        false => woken,
                    }
                };
                begins_to_look();
                queue.idle -= 1;
                queue.idle_in[sleeps_in] -= 1;
                let called = &mut queue.called_in[sleeps_in][usize::from(added)];
                *called = called.saturating_sub(1);
                IDLE.fetch_sub(1, Ordering::SeqCst);
                if added {
                    queue.added_in[sleeps_in] -= 1;
                    queue.resting_added -= 1;
                }
                if let Some(next) = own {
                    next.free.store(false, Ordering::Relaxed);
                }
                if queue.idle == 0 {
                    watch_busy();
                }
                // Woken for a task: the first to look after a wake looks for
                // what it was for, and one that waited a moment for a task
                // looks again as `waited` says. A wake that found nothing
                // must not make the next one count for nothing.
                woken = queue.waking[sleeps_in];
                if std::mem::take(&mut queue.waking[sleeps_in]) {
                    seeker = Some(sleeps_in);
                }
                (looked, back) = (false, true);
            }
        };
        if let Some(next) = own
            && next.looks.load(Ordering::Relaxed) != NOT_LOOKING
        {
            next.looks.store(NOT_LOOKING, Ordering::Relaxed);
        }
        // Found: the next worker looks, if more wait anywhere, the host's
        // futures too: the one it was woken for may have been one of them,
        // whose wake went where none waited (`asleep_in`). So may one that
        // came back from a sleep for another reason, as a retirement's wake
        // or its timer's end, while the counts still held it asleep, and
        // took a task, though it seeks none: it passes such a wake on, as a
        // thread that leaves does. The seeker reads the queue again; one
        // back for another reason counts it only as `more` does, which read
        // it when the task came from there, and not when it came from the
        // worker's own or another's.
        let mut more = more;
        if let Some(domain) = seeker.take() {
            SEEKING[domain].store(false, Ordering::SeqCst);
            more = more || waiting_somewhere() || !queue().runnable.is_empty() || host_waits();
        } else if back {
            more = more || waiting_somewhere() || host_waits();
        }
        #[cfg(test)]
        let more = more && super::checker::wakes_the_next();
        if more {
            tell_another();
        }
        (woken, waited) = (false, false);
        super::stalls::here(super::stalls::Point::Take);
        run(task);
    }
}

/// Whether a thread at rest in `domain` has something to look at, which a
/// wake may have been sent to it for: a wake for tasks there not taken yet,
/// or anything that waits.
fn worth_a_look(queue: &Queue, domain: usize) -> bool {
    queue.waking[domain] || anything_waits(queue)
}

/// Whether anything waits that a wake may have been sent for: a task in the
/// queue, in a worker's own or next to it, the host's futures, or a
/// recorded run's signals, which a worker takes at its turn.
fn anything_waits(queue: &Queue) -> bool {
    !queue.runnable.is_empty()
        || waiting_somewhere()
        || !waiting_next().is_empty()
        || host_waits()
        || crate::signals::pending()
}

/// A thread that leaves the loop: the main thread once the program ended, or
/// one whose `until` came. It wakes another while anything waits, as it may
/// be the one that was to look: for what it sought, as a `SEEKING` left set
/// wakes nobody again; back from a wait, for a wake that may have been for
/// another (`asleep_in`); and, back from none, for a task it put in the queue
/// itself with nobody told, as it looks there next: one turn in 61 its own,
/// one that yielded, or those a poll at a pick made ready. Main left that one
/// with every other worker asleep, and after a panic its cleanup never ran and
/// the end took the whole grace (crates/tondo/tests/scheduler.rs).
/// Threads with an `until` run beside one worker alone, where orders are
/// explored or a run is recorded or replayed (`exploring`): those that work
/// in its place, one at a time (`turn`); and, after a panic with one
/// worker, there or with `TONDO_WORKERS=1` or one core, the main thread,
/// that worker itself, which runs the other tasks' cleanups, and beside
/// which the monitor may add workers.
fn leaves(queue: MutexGuard<'static, Queue>, sought: Option<usize>) {
    if let Some(domain) = sought {
        SEEKING[domain].store(false, Ordering::SeqCst);
    }
    if anything_waits(&queue) {
        wake_one(queue);
    }
}

/// A worker the monitor put another beside, `next` its slot, owes one
/// retirement once its task leaves it, it idles, or it retires, whichever
/// comes first: the mark, taken under the queue's lock as the monitor sets
/// it, says it owes one still. The three ways go through here, so that the
/// cases that reach one hold what the others do (testing/models/tests/retire.to).
fn lets_one_go(next: &Next, queue: &mut Queue) -> bool {
    let owed = next.held.load(Ordering::Relaxed) && next.held.swap(false, Ordering::SeqCst);
    if owed {
        queue.surplus += 1;
    }
    owed
}

/// Runs a task on this thread until it waits, yields or ends; a task that
/// ends is freed.
pub(super) fn run(task: *mut Task) {
    worker(|w| {
        w.current.set(task);
        if let Some(next) = w.own_next.get() {
            next.turns.store(next.turns.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        }
    });
    let traced = tools::running(task);
    // Before the task gets its stack, which whoever stopped the world reads.
    enter_tondo();
    unsafe {
        if (*task).stack.is_none() {
            let stack = task_stack();
            (*task).sp = initial_stack(stack.top());
            (*task).stack = Some(stack);
        }
    }
    unsafe { switch(home(), (*task).sp) };
    none_undelivered("a task switches out");
    crate::shared::none_pinned("a task switches out");
    none_paused();
    leave_tondo();
    // A worker the monitor started another beside lets one go as its task
    // leaves it.
    let (yielded, held) = worker(|w| {
        w.current.set(std::ptr::null_mut());
        let held = w.own_next.get().is_some_and(|next| next.held.load(Ordering::Relaxed));
        (w.yielded.replace(false), held)
    });
    tools::stopped(task, traced);
    if held && let Some(next) = own_next() {
        // This worker runs on, another task or a call of C, and may not look
        // soon, one the runtime added as well: the workers that may pay
        // what it lets go are woken now.
        let mut queue = queue();
        if lets_one_go(next, &mut queue) {
            wake_for_retirement(&mut queue);
        }
    }
    // Given away at a checkpoint: behind the tasks that wait for a worker.
    if yielded {
        unsafe { (*task).state.swap(RUNNING, Ordering::AcqRel) };
        // This worker takes first what waits beside it, which may compute for
        // long: another is told then, and none when it takes from the queue
        // next (testing/models/tests/next.to).
        let beside = own_next()
            .is_some_and(|next| !next.task.load(Ordering::Relaxed).is_null() || next.count.load(Ordering::Relaxed) > 0);
        match beside {
            true => enqueue(task),
            false => queue().runnable.push_back(task),
        }
        return;
    }
    unsafe {
        let clock = (*task).clock;
        if (*task).finished {
            let (was_main, join) = ((*task).main, (*task).join);
            for asked in [&(*task).cancelled, &(*task).again] {
                if asked.load(Ordering::SeqCst) {
                    attend(false);
                }
            }
            Wait::left(&mut *task);
            left_held(&mut *task);
            unregister(task);
            // Only now: who reads the tasks with their set locked may walk it.
            if let Some(stack) = (*task).stack.take() {
                recycle(stack);
            }
            (*task).mark = 0;
            // A spawned task lives in its join's block.
            if join.is_null() {
                drop(Box::from_raw(task));
            } else {
                std::ptr::drop_in_place(task);
                let_go(join);
            }
            crate::clock::finished(clock);
            if was_main {
                MAIN_DONE.store(true, Ordering::SeqCst);
                wake_every_sleeper(queue());
                if let Some(poller) = crate::poll::poller() {
                    poller.wake();
                }
                super::ending::main_ended();
            }
        } else if (*task).state.compare_exchange(PARKING, PARKED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            crate::clock::stopped(clock);
        } else {
            // Notified while switching out, taken with a write as `park`
            // takes it.
            (*task).state.swap(RUNNING, Ordering::AcqRel);
            schedule(task);
        }
    }
}

/// A future of the host that the workers poll at their turns, where the
/// code that woke it holds none of its locks (docs/speed.md, H2): a
/// connection of the HTTP server.
pub(crate) trait Turned: Send + Sync {
    fn turn(self: Arc<Self>);
}

/// The host's futures ready for a worker's turn.
#[repr(align(128))]
struct HostReady {
    list: Mutex<Vec<Arc<dyn Turned>>>,
    /// The length of `list`, for a look without its lock: written under the
    /// lock with each change of the list, so that a turn that takes one a
    /// wake listed never counts it out before the wake counted it in. A
    /// look that reads it late takes the lock for nothing once, and then
    /// reads what it is; before it sleeps, a worker reads it holding the
    /// queue's lock, which a wake on another thread than a worker's takes
    /// after it counts (`poll_soon`).
    count: AtomicUsize,
    /// How many times a turn took the list, written under the lock: a look of
    /// the monitor that reads the same as the last found what it found then.
    taken: AtomicU64,
}

/// On a line of its own, the count beside its lock: on another, which every
/// worker that looks reads, whoever writes it waits for that line with the
/// lock held, and those that want the lock sleep.
static HOST_READY: HostReady =
    HostReady { list: Mutex::new(Vec::new()), count: AtomicUsize::new(0), taken: AtomicU64::new(1) };

/// The turns of the host's futures in a library, whose end closes it first:
/// a turn let in polls in the runtime of HTTP and gives the pool what it
/// let go of, which the end then waits for, and one after the runtime ended
/// would build another, whose threads no one ends and which keep the
/// library loaded. A program never ends its runtime, and counts no turn.
pub(super) static HOST_TURNS: Gate = Gate::new();

/// What lets users in, and lets a closer wait out those inside, as the
/// turns of the host's futures and the users of the runtime of HTTP at a
/// library's end: a count of those inside and the mark that it closed,
/// each read after the other is written, sequentially consistent, so that
/// of a user that counts itself as it closes and the closer, one sees the
/// other. On a line of its own, as its users write it beside nothing else.
#[repr(align(128))]
pub(crate) struct Gate {
    inside: AtomicUsize,
    closed: AtomicBool,
}

/// One let in, until it drops.
pub(crate) struct Inside<'a>(&'a Gate);

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.0.inside.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    pub(crate) const fn new() -> Gate {
        Gate { inside: AtomicUsize::new(0), closed: AtomicBool::new(false) }
    }

    /// In, unless it closed.
    pub(crate) fn enter(&self) -> Option<Inside<'_>> {
        self.inside.fetch_add(1, Ordering::SeqCst);
        let inside = Inside(self);
        (!self.closed.load(Ordering::SeqCst)).then_some(inside)
    }

    /// Lets no other in, and waits for those inside to leave.
    pub(super) fn close(&self) {
        self.shut();
        self.wait_out();
    }

    /// Lets no other in: those inside may be told to leave, after it.
    pub(crate) fn shut(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// Waits for those inside to leave.
    pub(crate) fn wait_out(&self) {
        while self.inside.load(Ordering::SeqCst) > 0 {
            #[cfg(test)]
            WAITED_OUT.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lets them in again, as before the first call of a library.
    pub(crate) fn open(&self) {
        self.closed.store(false, Ordering::SeqCst);
    }

    /// Whether it closed, as a look that may be late: only `enter` decides.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

/// Set as a gate's close waits for one inside, for a test.
#[cfg(test)]
static WAITED_OUT: AtomicBool = AtomicBool::new(false);

/// Lets go of the futures of the host still listed for the workers' turns,
/// at a library's end, once its threads have ended: each ended, and kept
/// there, it would hold the count up into the next life, where a worker
/// would be woken or added for nothing, and outlive the library's unload.
/// Dropped once the lock is let go, as a drop may wake.
pub(super) fn drop_host_ready() {
    let mut list = HOST_READY.list.lock().unwrap_or_else(|e| e.into_inner());
    let ready = std::mem::take(&mut *list);
    HOST_READY.count.store(0, Ordering::SeqCst);
    drop(list);
    drop(ready);
}

/// Polls `future` at a worker's turn: on a worker, its next, once the task
/// it runs waits or ends, or after the events of the network it woke for,
/// with no other worker woken; elsewhere, one woken for it. A task may
/// compute for long before it waits, as one that sent a message and works on
/// the next: the monitor is told, as for a task woken next (`watch_next`),
/// and has another worker turn it, one that sleeps or waits for the
/// network's events within two looks (testing/models/tests/next.to), and
/// with every worker busy one put beside after `ADD_AFTER`, while there are
/// fewer than twice as many as were given (language 16.14). What wakes it in
/// no task is turned as soon as that ends: the events of the network
/// (`poll`) and another turn (`turn_host`).
pub(crate) fn poll_soon(future: Arc<dyn Turned>) {
    let mut list = HOST_READY.list.lock().unwrap_or_else(|e| e.into_inner());
    list.push(future);
    HOST_READY.count.store(list.len(), Ordering::SeqCst);
    drop(list);
    if own_next().is_none() {
        wake_one(queue());
    } else if !current().is_null() {
        super::foreign::watch_next();
    }
}

/// Whether the host has futures ready that no worker turned yet, and a
/// turn would take them: while a library's end keeps the turns out, a
/// worker goes on to the network's poll, which what the end waits for
/// needs, rather than back to a turn it may not take.
pub(super) fn host_waits() -> bool {
    HOST_READY.count.load(Ordering::SeqCst) > 0 && !HOST_TURNS.is_closed()
}

/// While something waits for a turn, how many turns took what was there
/// before it, from 1; or 0.
pub(super) fn host_waits_since() -> u64 {
    if host_waits() { HOST_READY.taken.load(Ordering::Relaxed) } else { 0 }
}

/// Polls what the host has ready. A turn may queue another future, as
/// HTTP/2's streams after their connection or a future that wakes itself,
/// whose wake, on a worker, went to nobody (`poll_soon`); this worker may
/// take a task before its next turn, which may compute: one that sleeps is
/// woken for it when the counts say one does (testing/models/tests/wake.to).
/// They are read without the lock, so a worker about to sleep may pass the
/// wake by, and with none idle it wakes nobody, not even the worker in the
/// network's wait: the monitor is told besides, as by `poll_soon`.
pub(crate) fn turn_host() {
    if !host_waits() {
        return;
    }
    // In a library, a turn let in before its end closed `HOST_TURNS` polls
    // all it took, and the end waits for it before it ends the host's
    // futures; none is let in after.
    let _inside = match crate::library() {
        true => match HOST_TURNS.enter() {
            Some(inside) => Some(inside),
            None => return,
        },
        false => None,
    };
    // What they allocate is sampled with this thread's stack, which a
    // worker started before the sampling began looks up now.
    super::find_thread_stack();
    // Swapped with the worker's own list, which keeps its room for the next
    // wake: taken whole, the list left the next wake to allocate another.
    let turns = worker(|w| {
        if w.turns.get().is_null() {
            w.turns.set(Box::into_raw(Box::default()));
            kept().turns.set(w.turns.get());
        }
        w.turns.get()
    });
    let mut ready = std::mem::take(unsafe { &mut *turns });
    let mut list = HOST_READY.list.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::swap(&mut ready, &mut *list);
    HOST_READY.count.store(list.len(), Ordering::SeqCst);
    HOST_READY.taken.store(HOST_READY.taken.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    drop(list);
    let turned = !ready.is_empty();
    for future in ready.drain(..) {
        crate::indirect::turn(future);
    }
    unsafe { *turns = ready };
    if turned && host_waits() {
        super::foreign::watch_next();
        wake_idle();
    }
}

pub(super) fn deadlock() -> ! {
    // Several idle workers may see it at once; one reports it.
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if REPORTED.swap(true, Ordering::SeqCst) {
        // In a recorded run the one that reports it may let the baton go
        // meanwhile, and take it again after.
        crate::replay::waits();
        loop {
            std::thread::park();
        }
    }
    crate::console::flush_before_errors();
    crate::terminal::give_back();
    let headline = "panic[P0013]: deadlock: every task waits and none of them can wake the others";
    // A debugger shows where every task waits first.
    crate::debugger::deadlocked(headline);
    let mut report = String::from(headline);
    // The tasks that wait for each other, when locks or joins tie them.
    let all: Vec<u64> = tasks().iter().map(|&t| unsafe { (*(t as *mut Task)).id }).collect();
    if let Some(cycle) = crate::debugger::cycle(&all) {
        report.push_str(&format!("\n{cycle}"));
    }
    // Where each task waits, the same place once, with the main task first.
    let mut waits: Vec<(String, usize)> = Vec::new();
    let mut all = tasks().in_start_order();
    all.sort_by_key(|&t| unsafe { !(*t).main });
    for task in all {
        let text = unsafe { waiting_at(task) };
        match waits.iter_mut().find(|(t, _)| *t == text) {
            Some((_, count)) => *count += 1,
            None => waits.push((text, unsafe { !(*task).main } as usize)),
        }
    }
    for (text, count) in waits {
        let title = match count {
            0 => "the main task waits at".to_string(),
            1 => "a task waits at".to_string(),
            _ => format!("{count} tasks wait at"),
        };
        report.push_str(&text.replacen("TITLE", &title, 1));
    }
    // What the others wait for may be what one of these would have given.
    for (task, spawned, result) in unread_failures() {
        report.push_str(&format!("\ntask {task} ended with an error nobody read: {result}"));
        crate::trace::write_stack(&mut report, "it was spawned at", || spawned.iter().copied(), None);
    }
    for panic in tasks().iter().flat_map(|&t| crate::panics::untaken(unsafe { &*(t as *const Task) })) {
        report.push_str(&format!("\na panic waits for its recover: {panic}"));
    }
    crate::console::tell(format!("{report}\n").as_bytes());
    crate::diagnostics::crash_dump(
        "deadlock",
        "every task waits and none of them can wake the others",
        Vec::new(),
        true,
    );
    // A handler of `exit` is one of those that wait, and no other `exit` would go on:
    // what the runtime has for that end runs here.
    if exits_already() {
        flush_stdout();
        crate::run_at_exit();
        crate::replay::finishes(std::ptr::null_mut());
        unsafe { libc::_exit(crate::PANIC_EXIT_CODE) }
    }
    // Told already, the program waits for whoever reads its output.
    leave(crate::PANIC_EXIT_CODE, Leaves::AsTheyAre)
}

/// The trace of a task that waits, under a `TITLE` to fill in: from the
/// frame pointer it saved when it switched out, from where it waits inside
/// a function C called, or from here for the running one.
pub(super) unsafe fn waiting_at(task: *mut Task) -> String {
    unsafe {
        let walk: Vec<usize> = if task == current() {
            let Some(stack) = (*task).stack.as_ref() else { return String::new() };
            let bounds = (stack.base as usize + GUARD, stack.top() as usize);
            crate::trace::own(crate::trace::frame_pointer(), bounds).collect()
        } else if (*task).state.load(Ordering::Acquire) == PARKED {
            parked_walk(task).collect()
        } else {
            let pinned = queue().pinned.iter().find(|pinned| pinned.task == task).copied();
            let (Some(Pinned { frame, .. }), Some(stack)) = (pinned, (*task).stack.as_ref()) else {
                return "\nTITLE: a call to C".into();
            };
            let bounds = (stack.base as usize + GUARD, stack.top() as usize);
            callers(frame, bounds).into_iter().map(|caller| caller.address).collect()
        };
        crate::trace::stack(walk.into_iter(), (*task).origin, "TITLE")
    }
}

/// Starts the other workers, one per core, the first time a task spawns or
/// a call from C waits; every spawn and wait asks, and after the first
/// asking is a load.
#[inline]
pub(super) fn start_workers() {
    if !STARTED.load(Ordering::Acquire) {
        start_workers_now();
    }
}

#[cold]
fn start_workers_now() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if exploring().is_some() {
        return;
    }
    let count = crate::config::workers();
    // Added to those counted already: the one that runs, and any put in the
    // place of a task a tool held before the first start (`step_aside`),
    // which retires when the tool lets it go. Counting only those given
    // would leave the count short of the workers there are once it retired,
    // and the program would see a deadlock with every worker counted idle.
    queue().workers += count - 1;
    // A library has none that runs: the thread of its host that calls it
    // runs the call only until it waits (`tondo_rt_callback`), so every
    // worker starts here, the first in the place counted for the one.
    let running = usize::from(!crate::library());
    for _ in running..count {
        start_worker(Started::Given, None);
    }
    super::checker::start();
}

/// Another worker, `started` as it says, and one that `seeks` a domain's
/// tasks from its start, whose `SEEKING` its starter set.
pub(super) fn start_worker(started: Started, seeks: Option<usize>) {
    spawn_thread(Some(256 * 1024), move || {
        work_from(false, None, started, seeks);
    });
}

/// A thread for a worker more, which waits to be told what it is and ends if it
/// never is. The monitor has it before it marks or counts a worker for it, as
/// the system may refuse it, and a mark taken back could have been read already.
///
/// It waits with nothing that registers a destructor for its thread, as a channel of
/// std does: glibc takes the loader's lock for that, and a task inside a `dlclose` may
/// hold it as it waits for what only this worker will run.
pub(super) struct Spare(Arc<(Mutex<Tells>, Condvar)>);

/// What a `Spare` tells its thread: nothing yet, then what `start_worker` takes, or
/// that it never will.
type Tells = Option<Option<(Started, Option<usize>)>>;

impl Spare {
    pub(super) fn start() -> Option<Spare> {
        let told = Arc::new((Mutex::new(None), Condvar::new()));
        let tells = told.clone();
        let waits = move || {
            let (says, said) = &*told;
            let says = says.lock().unwrap_or_else(|e| e.into_inner());
            let mut says = said.wait_while(says, |says| says.is_none()).unwrap_or_else(|e| e.into_inner());
            let what = says.take().flatten();
            drop(says);
            drop(told);
            if let Some((started, seeks)) = what {
                work_from(false, None, started, seeks);
            }
        };
        try_spawn_thread(Some(256 * 1024), waits).ok().map(|_| Spare(tells))
    }

    /// Makes a worker of it, as `start_worker` starts one.
    pub(super) fn works(self, started: Started, seeks: Option<usize>) {
        super::stalls::here(super::stalls::Point::Spare);
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some((started, seeks)));
    }
}

impl Drop for Spare {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(None);
        self.0.1.notify_one();
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// In a library, a turn of the host's futures let in before its end
    /// closed the turns polls what it took, and the close waits for it;
    /// none is let in after, nor does a worker look for the futures listed
    /// meanwhile, until the turns open again, as at the library's next
    /// start. The turn inside is held until the close waits. It ends the
    /// turns of the whole runtime, so it runs alone in a process of its own.
    #[test]
    fn a_librarys_end_waits_for_the_turn_inside_and_lets_none_after() {
        if !crate::passes_alone(
            "tasks::work::tests::a_librarys_end_waits_for_the_turn_inside_and_lets_none_after",
            None,
        ) {
            return;
        }
        use std::sync::mpsc::{Receiver, Sender, channel};
        /// A future whose turn says it began, then waits until told to end.
        struct Held {
            turns: AtomicUsize,
            began: Mutex<Sender<()>>,
            end: Mutex<Receiver<()>>,
        }
        impl Turned for Held {
            fn turn(self: Arc<Self>) {
                self.turns.fetch_add(1, Ordering::SeqCst);
                let _ = self.began.lock().unwrap().send(());
                let _ = self.end.lock().unwrap().recv();
            }
        }
        let held = || {
            let ((began, beginning), (ending, end)) = (channel(), channel());
            let future = Arc::new(Held { turns: AtomicUsize::new(0), began: Mutex::new(began), end: Mutex::new(end) });
            (future, beginning, ending)
        };
        crate::LIBRARY.store(true, Ordering::Relaxed);
        let bound = Duration::from_secs(10);
        let (first, began, end) = held();
        poll_soon(first.clone());
        let turn = std::thread::spawn(turn_host);
        began.recv_timeout(bound).expect("the turn did not begin within 10 s");
        let (closed, close) = channel();
        let closer = std::thread::spawn(move || {
            HOST_TURNS.close();
            closed.send(()).unwrap();
        });
        let deadline = Instant::now() + bound;
        while !WAITED_OUT.load(Ordering::SeqCst) {
            assert!(close.try_recv().is_err(), "the close returned with a turn inside");
            assert!(Instant::now() < deadline, "the close did not wait for the turn inside within 10 s");
            std::thread::yield_now();
        }
        assert!(HOST_TURNS.enter().is_none(), "the closed turns let one in");
        let (second, _, second_end) = held();
        drop(second_end);
        poll_soon(second.clone());
        assert!(!host_waits(), "the workers look for the host's futures while the turns are closed");
        turn_host();
        assert_eq!(second.turns.load(Ordering::SeqCst), 0, "a turn polled a future while the turns are closed");
        end.send(()).unwrap();
        turn.join().unwrap();
        close.recv_timeout(bound).expect("the close did not return within 10 s of the turn's end");
        closer.join().unwrap();
        HOST_TURNS.open();
        assert!(host_waits(), "the workers do not look for the host's futures once the turns open again");
        turn_host();
        assert_eq!(
            second.turns.load(Ordering::SeqCst),
            1,
            "the turns open again did not poll the future listed meanwhile"
        );
        assert_eq!(first.turns.load(Ordering::SeqCst), 1, "the turn inside polled its future again");
    }

    /// The count of the host's ready futures is the length of their list,
    /// whatever wakes list and turns take at once: one taken as soon as it
    /// was listed was counted out before it was counted in, and the count,
    /// gone below nothing, said the host had futures ready that no turn
    /// would find. Whoever takes the lock finds it exact, so that a worker
    /// that looked for nothing does so once. It wakes the monitor, so it runs
    /// alone in a process of its own.
    #[test]
    fn the_count_of_the_hosts_ready_futures_never_goes_below_nothing() {
        if !crate::passes_alone(
            "tasks::work::tests::the_count_of_the_hosts_ready_futures_never_goes_below_nothing",
            None,
        ) {
            return;
        }
        struct Ready;
        impl Turned for Ready {
            fn turn(self: Arc<Self>) {}
        }
        let listing = AtomicBool::new(true);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..200_000 {
                    poll_soon(Arc::new(Ready));
                }
                listing.store(false, Ordering::SeqCst);
            });
            while listing.load(Ordering::SeqCst) {
                drop_host_ready();
                let count = HOST_READY.count.load(Ordering::SeqCst);
                assert!(count <= 200_000, "the count of the host's ready futures went below nothing: {count}");
                let list = HOST_READY.list.lock().unwrap();
                let count = HOST_READY.count.load(Ordering::SeqCst);
                assert_eq!(count, list.len(), "the count is not the list's length with its lock free");
            }
        });
        drop_host_ready();
        assert_eq!(HOST_READY.count.load(Ordering::SeqCst), 0, "the count stayed after the list emptied");
    }

    /// A future of the host is listed and counted before its wake takes the
    /// queue's lock, which a worker holds from its last look at the count
    /// until it sleeps: so either the look finds the future or the wake
    /// finds the worker asleep. It holds the queue's lock, so it runs alone
    /// in a process of its own.
    #[test]
    fn a_future_of_the_host_is_counted_before_its_wake_takes_the_queue() {
        if !crate::passes_alone(
            "tasks::work::tests::a_future_of_the_host_is_counted_before_its_wake_takes_the_queue",
            None,
        ) {
            return;
        }
        struct Ready;
        impl Turned for Ready {
            fn turn(self: Arc<Self>) {}
        }
        let held = queue();
        let wake = std::thread::spawn(|| poll_soon(Arc::new(Ready)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !host_waits() {
            assert!(Instant::now() < deadline, "the wake waited 10 s for the queue before it counted its future");
            std::thread::yield_now();
        }
        assert_eq!(HOST_READY.list.lock().unwrap().len(), 1, "the wake counted a future it did not list");
        drop(held);
        wake.join().unwrap();
        drop_host_ready();
    }

    /// A future of the host listed for a worker's turn may wake a task, so
    /// a look for a deadlock that comes before its wake has the queue finds
    /// none. It lists one with no worker to turn it, so it runs alone in a
    /// process of its own.
    #[test]
    fn a_future_of_the_host_listed_is_no_deadlock() {
        if !crate::passes_alone("tasks::work::tests::a_future_of_the_host_listed_is_no_deadlock", None) {
            return;
        }
        struct Ready;
        impl Turned for Ready {
            fn turn(self: Arc<Self>) {}
        }
        poll_soon(Arc::new(Ready));
        // The one worker the queue counts sleeps.
        queue().idle = 1;
        assert!(matches!(stalled(&mut queue()), Stalled::No), "a look took a future listed for nothing to wait for");
        drop_host_ready();
        assert!(!matches!(stalled(&mut queue()), Stalled::No), "with none listed the look found something to wait for");
    }

    /// The tasks that a test left stand still though a timer comes soon, when
    /// the wait that set it is over, and not while a task waits for it. It sets
    /// timers in the queue every test shares, so it runs alone in a process of
    /// its own.
    #[test]
    fn tasks_with_only_old_timers_stand_still() {
        if !crate::passes_alone("tasks::work::tests::tasks_with_only_old_timers_stand_still", None) {
            return;
        }
        let soon = Instant::now() + Duration::from_millis(50);
        let until = soon + Duration::from_millis(50);
        // The one worker the queue counts runs the task that asks.
        let still = || !matches!(stands(&mut queue(), 1, Some(until)), Stalled::No);
        let waits = [Wait::new(), Wait::new(), Wait::new()];
        for (wait, sequence) in waits.iter().zip(1..) {
            let at = soon + Duration::from_millis(sequence);
            queue().timers.push(Timer { at, sequence, wait: wait.clone(), index: DEADLINE });
        }
        // The first and the last are over, and one between them goes on.
        assert!(waits[0].claim_own(0) && waits[2].claim_own(0));
        assert!(!still(), "a task waits for a timer that comes soon");
        assert!(waits[1].claim_own(0));
        assert!(still(), "nobody waits for a timer that comes soon");
        queue().timers.clear();
    }

    /// A library's end lets go of the host's futures still listed for the
    /// workers' turns (`drop_host_ready`): each, ended, would be held into
    /// the library's next life, and the count with them. It wakes the
    /// monitor, so it runs alone in a process of its own.
    #[test]
    fn a_librarys_end_lets_go_of_the_hosts_ready_futures() {
        if !crate::passes_alone("tasks::work::tests::a_librarys_end_lets_go_of_the_hosts_ready_futures", None) {
            return;
        }
        struct Ready;
        impl Turned for Ready {
            fn turn(self: Arc<Self>) {}
        }
        let ready: Vec<Arc<Ready>> = (0..3).map(|_| Arc::new(Ready)).collect();
        for future in &ready {
            poll_soon(future.clone());
        }
        assert_eq!(HOST_READY.count.load(Ordering::SeqCst), 3, "the futures were not listed for a turn");
        drop_host_ready();
        assert_eq!(HOST_READY.count.load(Ordering::SeqCst), 0, "the count stayed after the end");
        assert!(HOST_READY.list.lock().unwrap().is_empty(), "the list kept futures after the end");
        for future in &ready {
            assert_eq!(Arc::strong_count(future), 1, "a ready future was held after the end");
        }
    }

    /// A library's end lets go of the futures of the host listed for a turn
    /// once its threads ended (`stop_runtime`, `drop_host_ready`). It ends
    /// the whole runtime, so it runs alone in a process of its own.
    #[test]
    fn a_librarys_stop_lets_go_of_the_hosts_ready_futures() {
        if !crate::passes_alone("tasks::work::tests::a_librarys_stop_lets_go_of_the_hosts_ready_futures", None) {
            return;
        }
        struct Ready;
        impl Turned for Ready {
            fn turn(self: Arc<Self>) {}
        }
        let ready: Vec<Arc<Ready>> = (0..3).map(|_| Arc::new(Ready)).collect();
        for future in &ready {
            poll_soon(future.clone());
        }
        assert_eq!(HOST_READY.count.load(Ordering::SeqCst), 3, "the futures were not listed for a turn");
        super::super::stop_runtime();
        assert_eq!(HOST_READY.count.load(Ordering::SeqCst), 0, "the count stayed after the stop");
        assert!(HOST_READY.list.lock().unwrap().is_empty(), "the list kept futures after the stop");
        for future in &ready {
            assert_eq!(Arc::strong_count(future), 1, "a ready future was held after the stop");
        }
    }

    /// A worker says that it looks for a task from its start, and again from
    /// each wait it comes back from, and not while it waits: what the checker
    /// reads of one that is back and that the system runs late. It works with
    /// no task of its own, in a process of its own, as the tasks and the
    /// counts are the whole runtime's.
    #[test]
    fn a_worker_says_that_it_looks_from_its_start_and_after_each_wait() {
        if !crate::passes_alone(
            "tasks::work::tests::a_worker_says_that_it_looks_from_its_start_and_after_each_wait",
            None,
        ) {
            return;
        }
        use super::super::workers::{ADDED_LOOKING, LOOKING, NOT_LOOKING};
        // More than there are, so that none sees a deadlock.
        queue().workers = 4;
        for (started, looking) in [(Started::Given, LOOKING), (Started::Beside, ADDED_LOOKING)] {
            let worker = std::thread::spawn(move || {
                let said = std::cell::RefCell::new(Vec::new());
                // Asked before each look for a task, and in a wait, which a
                // yes there ends.
                let until = || {
                    let looks = own_next().expect("a slot").looks.load(Ordering::Relaxed);
                    let mut said = said.borrow_mut();
                    if said.last() != Some(&looks) {
                        said.push(looks);
                    }
                    looks == NOT_LOOKING || said.len() == 3
                };
                let until = Until { stop: Some(&until), turns: false, worker: false };
                work_from(false, Some(&until), started, None);
                said.into_inner()
            });
            assert_eq!(worker.join().unwrap(), [looking, NOT_LOOKING, looking]);
        }
    }

    /// A recorded run's signals wait for a worker's turn, and their wake
    /// went to a worker as any other: a thread back from a RECHECK looks,
    /// and one that leaves passes the wake on, while they wait, and not
    /// once the turn took them. No other test keeps signals.
    #[test]
    fn a_recorded_runs_signals_are_worth_a_look() {
        let queue = Queue::new();
        crate::signals::keep(libc::SIGUSR1, 1);
        let (pending, worth) = (crate::signals::pending(), worth_a_look(&queue, 0));
        let taken = crate::signals::first_kept();
        crate::signals::taken();
        let (still, worth_after) = (crate::signals::pending(), worth_a_look(&queue, 0));
        assert!(pending && worth, "signals that wait for a worker's turn are not worth a look");
        assert_eq!(taken, Some((libc::SIGUSR1, 1)), "the turn took other signals than those kept");
        assert!(!still && !worth_after, "signals the turn took still count as waiting");
    }
}
