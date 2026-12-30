//! `TONDO_CHECK_SCHEDULER=1` (toolchain 7.17): a thread that looks at the
//! scheduler every millisecond and holds what language 16.14 promises. It
//! counts in its own looks, so that a process the system stops breaks no
//! rule; a rule broken ends the program with `P0020` and its dump, as the
//! runtime's fault and not the program's. Off under the explorer, where one
//! task runs at a time and no worker is added, by design.

use super::*;
use std::collections::HashMap;

/// Looks what a worker at rest or the monitor is to put right may stay so
/// while nobody is called for it: a wake lost, or a look that did nothing,
/// but for a worker the system runs late between making a task ready and
/// waking for it. The monitor needs the watcher's two intervals, ten and a
/// hundred milliseconds, to put a worker beside a held one, and a look or
/// two to put one in the place of one in C.
const UNCALLED_LOOKS: u64 = 500;
/// Looks it may stay so while one is to come back and do it by itself
/// (`Look::coming`, `Look::monitor_coming`): the system may run that one
/// thread late for longer than `UNCALLED_LOOKS`, as on a core it shares with
/// others that compute. It has a limit all the same, as a wake that reached
/// nobody leaves its worker called for good.
const CALLED_LOOKS: u64 = 5000;
/// Looks without one of the monitor's from which one that is to look counts
/// as run late. It sleeps a millisecond between two of its own, and some
/// more where the system groups its timers or is loaded, and one that looks
/// at least this often has the time to act within `UNCALLED_LOOKS`.
const AWAY_LOOKS: u64 = 50;
/// Looks the workers may be past their bound, as one starts or retires.
const OVER_LOOKS: u64 = 2;
/// Where a ready task waits.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Place {
    /// Next to the worker of that slot, woken by the task it runs.
    Next(usize),
    /// In the queue of the tasks that worker's tasks started.
    Own(usize),
    /// In the queue every worker takes from.
    Shared,
}

/// A worker's slot, as one look saw it.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Slot {
    pub(super) alive: bool,
    /// The program ended and its thread left the loop, as the main thread
    /// does, which keeps the slot: it takes no task more.
    pub(super) left: bool,
    pub(super) turns: u64,
    pub(super) held: bool,
    pub(super) beside: bool,
    /// Its worker runs no task: it sleeps, waits for the network's events
    /// or retired, and is no worker a computation holds.
    pub(super) free: bool,
    pub(super) in_c: bool,
    /// Its worker rests in no wait and its thread runs no task: it ended one,
    /// looks for the next, or took it and has yet to wake another worker for
    /// those left. Read from what the thread says for a stop of the world
    /// (`Runner`), so that no path leaves it said.
    pub(super) between: bool,
    /// The calls of C its worker has made, which a call that goes on does
    /// not move.
    pub(super) c_calls: u64,
    /// Another worker stands in its place for the call it is in.
    pub(super) replaced: bool,
}

/// What one look saw.
#[derive(Default, Debug, Clone)]
pub(super) struct Look {
    /// The ready tasks, by identity, and where each waits.
    pub(super) ready: Vec<(usize, Place)>,
    /// The earliest timer, if it is due.
    pub(super) due: Option<Instant>,
    /// Whether the monitor waits until an end no later than that timer's, or was to:
    /// who sets a timer writes its end there and then tells the monitor
    /// (`timers::set_timer`), so a word of theirs that was lost shows as the monitor
    /// late, at `CALLED_LOOKS`.
    pub(super) kept: bool,
    /// The workers asleep a wake was sent to that are not back, and whether
    /// the one in the network's wait is another such (`called_in`).
    pub(super) called: usize,
    pub(super) poller_called: bool,
    /// Whether one of those is a worker the runtime added.
    pub(super) added_called: bool,
    /// The workers back from a wait, started, or at rest for a moment alone,
    /// after which they look by themselves, whose threads have taken no
    /// task since (`Next::looks`), and those whose thread is not at its slot
    /// yet; and whether one of the first is one the runtime added.
    pub(super) back: usize,
    pub(super) unstarted: usize,
    pub(super) added_back: bool,
    /// Workers asleep, and whether one was told to look or one looks.
    pub(super) idle: usize,
    pub(super) told: bool,
    /// A worker waits for the network's events, which only they or a wake
    /// through the poller end.
    pub(super) polling: bool,
    /// The monitor told that worker to look as a woken one does, and it has
    /// not looked yet (`POLLER_TOLD`): a tell not heard, where `polling`
    /// with no tell is a tell not made.
    pub(super) poller_told: bool,
    /// Workers started, retirements owed, and those that stand in for a
    /// worker in a call of C or one a tool holds.
    pub(super) workers: usize,
    pub(super) surplus: usize,
    /// Workers the runtime added, the ones that retire, asleep or in the
    /// network's wait.
    pub(super) resting_added: usize,
    /// What a wake for tasks goes by (`asleep_in`), read under the same
    /// lock, against the counts above: how many more workers the domains
    /// count asleep than `idle` does, or fewer, and how many more added
    /// ones they count asleep than are added at rest; both 0 when they
    /// agree.
    pub(super) asleep_astray: isize,
    pub(super) added_past_rest: usize,
    pub(super) standing_in: usize,
    /// Output waits, nobody delivers it, every worker rests and no call from
    /// a thread of C has something to do.
    pub(super) unseen: bool,
    /// The marks of slots whose worker runs a task, read under the queue's
    /// lock with the counts above: one for each held worker with another
    /// beside it. A worker lets its mark go before it sleeps, waits for the
    /// network's events or retires, and the monitor marks no such slot, so
    /// a mark on one is a retirement lost, not counted here.
    pub(super) marks: usize,
    pub(super) monitor_asleep: bool,
    /// Whether the end the monitor parked until passed (`monitor_until`).
    pub(super) monitor_past: bool,
    /// The monitor's count of its looks.
    pub(super) monitor_looks: u64,
    /// The system refuses it the thread of a worker more: it keeps its word once
    /// there is one (`foreign::Refusals`).
    pub(super) refused: bool,
    /// The domains marked as sought (`SEEKING`).
    pub(super) sought: Vec<usize>,
    pub(super) slots: Vec<Slot>,
}

impl Look {
    /// The workers the runtime added at rest, no more than sleep or wait
    /// for the network's events: one back from that wait still counts until
    /// it takes the lock again after waking what it found, a step after
    /// `polling` is cleared (`workers::poll`).
    fn added_at_rest(&self) -> usize {
        self.resting_added.min(self.idle + usize::from(self.polling))
    }

    /// Whether a worker is to look, one of those the runtime `added` or any:
    /// a wake was sent to it, or it is back, rests for a moment or starts and its
    /// thread has not taken a task. Not what says that one looks (`told`),
    /// which may be left set with nobody behind it.
    fn coming(&self, added: bool) -> bool {
        let called = match added {
            true => self.added_called || self.added_back,
            false => self.called > 0 || self.poller_called || self.poller_told || self.back > 0,
        };
        called || self.unstarted > 0
    }

    /// Whether the monitor is to look by itself: awake, as whoever calls it
    /// leaves it, or past the end it parked until.
    fn monitor_coming(&self) -> bool {
        !self.monitor_asleep || self.monitor_past
    }
}

/// Since which look the workers at rest, or the monitor, have left something
/// to be put right, and since which with none of them to come back. Every
/// rule that counts looks until one of them acts goes by it, so that one
/// called and late is taken for a wake lost by none of them.
#[derive(Clone, Copy)]
struct Left {
    since: u64,
    uncalled: Option<u64>,
}

/// Why something was left too long: nobody was called for it, or one was
/// and did not come back.
#[derive(Clone, Copy, PartialEq)]
enum Late {
    Uncalled,
    Called,
}

impl Late {
    fn limit(self) -> u64 {
        match self {
            Late::Uncalled => UNCALLED_LOOKS,
            Late::Called => CALLED_LOOKS,
        }
    }
}

impl Left {
    /// At the look `now`, after what the one before saw.
    fn at(before: Option<Left>, coming: bool, now: u64) -> Left {
        let before = before.unwrap_or(Left { since: now, uncalled: None });
        Left { uncalled: if coming { None } else { before.uncalled.or(Some(now)) }, ..before }
    }

    /// Whether it lasted past its limit, at the look `now`.
    fn late(self, now: u64) -> Option<Late> {
        let past = |since: Option<u64>, late: Late| since.is_some_and(|since| now - since + 1 >= late.limit());
        [(self.uncalled, Late::Uncalled), (Some(self.since), Late::Called)]
            .into_iter()
            .find_map(|(since, late)| past(since, late).then_some(late))
    }
}

/// What is said of something left to a monitor that is to look and does not.
const MONITOR_LATE: &str =
    "the monitor was to put right and was late: its thread did not run, or the wake did not reach it (16.14)";

/// What the looks before saw, by rule.
#[derive(Default)]
pub(super) struct Watch {
    pub(super) look: u64,
    /// Since which look each ready task has been ready, and where.
    ready: HashMap<usize, (u64, Place)>,
    /// The slots whose worker was between two tasks at the last look, and
    /// their counts of tasks then.
    between: HashMap<usize, u64>,
    /// Since which look the earliest timer, by when it falls, has been due.
    due: Option<(Instant, u64)>,
    /// Since which look a worker has slept or waited for the network.
    resting: Option<Left>,
    /// The monitor's count of its looks, and since which look it has not
    /// moved.
    still: Option<(u64, Left)>,
    /// Since which look each domain has been marked as sought while every
    /// worker slept.
    sought: HashMap<usize, Left>,
    /// Since which look each slot has run one task while others waited and
    /// none slept, with none beside it, and its count then.
    held: HashMap<usize, (u64, Left)>,
    /// Since which look the workers have been past their bound.
    over: Option<u64>,
    /// Since which look each slot has been in one call of C while others
    /// waited and none slept, with none in its place, and its calls and its
    /// count of tasks then: a worker that took the slot since moved the
    /// count, and its first call may count as many calls as the last one's.
    in_c: HashMap<usize, ((u64, u64), Left)>,
    /// Since which look the workers have been fewer than their number.
    under: Option<u64>,
    /// Since which look the workers have been more than their number, those
    /// that are more for a while aside.
    above: Option<u64>,
    /// Since which look a retirement has been owed while a worker the
    /// runtime added, or every worker, slept or waited for the network's
    /// events.
    owed: Option<Left>,
    /// Since which look output has waited while every worker rested.
    unseen: Option<Left>,
}

/// A rule broken: its headline, and the state under it.
#[derive(Debug, PartialEq)]
pub(super) struct Broken {
    pub(super) rule: &'static str,
    pub(super) headline: String,
}

/// Where a ready task waits, in the report's words.
fn shown(place: Place) -> String {
    match place {
        Place::Next(slot) => format!("beside worker {slot}, woken by the task it runs"),
        Place::Own(slot) => format!("in the queue of worker {slot}"),
        Place::Shared => "in the shared queue".to_string(),
    }
}

/// The eleven rules over one look more (16.14), with `given` workers.
pub(super) fn judge(watch: &mut Watch, look: &Look, given: usize, name: &dyn Fn(usize) -> String) -> Option<Broken> {
    watch.look += 1;
    let now = watch.look;
    // How long each ready task has been ready.
    let mut ready = HashMap::new();
    for &(task, place) in &look.ready {
        let since = watch.ready.get(&task).filter(|(_, was)| *was == place).map_or(now, |&(since, _)| since);
        ready.insert(task, (since, place));
    }
    watch.ready = ready;
    watch.due = match (look.due, watch.due) {
        (Some(at), Some((was, since))) if at == was => Some((at, since)),
        (Some(at), _) => Some((at, now)),
        (None, _) => None,
    };
    let looks = |since: u64| now - since + 1;
    // Of several since the same look, one that waits beside its worker last,
    // as it alone has the monitor to call for it with a worker asleep; and
    // always the same one.
    let oldest = watch
        .ready
        .iter()
        .min_by_key(|&(&task, &(since, place))| (since, matches!(place, Place::Next(_)), task))
        .map(|(&task, &(since, place))| (task, since, place));
    let beside = matches!(oldest, Some((_, _, Place::Next(_))));
    let still = watch.still.filter(|&(count, _)| count == look.monitor_looks).map(|(_, left)| left);
    let still = Left::at(still, look.monitor_coming(), now);
    watch.still = Some((look.monitor_looks, still));
    // The monitor is to look and has not for a while: what waits for it to
    // act waits for a thread run late.
    let away = look.monitor_coming() && looks(still.since) >= AWAY_LOOKS;
    // The worker in the network's wait rests as one asleep does: only a wake
    // through the poller ends that wait for a task. A task woken beside a
    // worker may have only the monitor to call one at rest for it; and with
    // none asleep, any that a worker's own tasks started, as only the monitor
    // then calls the one in the network's wait (`tell_poller`). And it alone
    // fires a timer that comes due with no worker at a turn.
    let resting = look.idle > 0 || look.polling;
    let monitors = beside || look.idle == 0 || watch.due.is_some();
    // A worker between two tasks at two looks, with none started from one to
    // the other, is run late, and the wakes it owes with it. At one look alone
    // it says nothing: a program of short tasks shows one now and then, and
    // the count of a wake lost would begin again each time.
    let between = |watch: &Watch, slot: usize, state: &Slot| {
        state.between && watch.between.get(&slot).is_some_and(|&turns| turns == state.turns)
    };
    let called = look.coming(false) || look.slots.iter().enumerate().any(|(slot, state)| between(watch, slot, state));
    watch.between = (look.slots.iter().enumerate())
        .filter(|(_, state)| state.between)
        .map(|(slot, state)| (slot, state.turns))
        .collect();
    let coming = called || away && monitors;
    watch.resting = resting.then(|| Left::at(watch.resting, coming, now));
    let all_asleep = look.workers > 0 && look.idle >= look.workers;
    watch.sought = look
        .sought
        .iter()
        .filter(|_| all_asleep)
        .map(|&domain| (domain, Left::at(watch.sought.get(&domain).copied(), look.coming(false), now)))
        .collect();
    let shown = shown;

    // A ready task, or a due timer, while a worker sleeps or waits for the
    // network's events: soon when nobody called one, and late when one was,
    // or one that may owe the call is between two tasks, whose thread the
    // system may have run late.
    let waiting = |most: u64| match (oldest, watch.due) {
        (Some((task, since, place)), _) if looks(since) >= most => {
            Some(format!("{} has been ready for {} looks {}", name(task), looks(since), shown(place)))
        }
        (_, Some((_, since))) if looks(since) >= most => {
            Some(format!("a timer has been due for {} looks", looks(since)))
        }
        _ => None,
    };
    if let Some(resting) = watch.resting
        && let Some(late) = resting.late(now)
        && let Some(waiting) = waiting(late.limit())
    {
        let (rule, why) = match late {
            Late::Uncalled => ("ready-while-idle", ": a wake the scheduler lost, not the program's (16.14)".into()),
            Late::Called if monitors && !called => ("late-while-idle", format!(", which {MONITOR_LATE}")),
            Late::Called => (
                "called-while-idle",
                ", though one was called, was back or between two tasks, or its time came: its thread did not run, or the wake did not reach it (16.14)"
                    .into(),
            ),
        };
        return Some(Broken {
            rule,
            headline: format!(
                "{waiting}, while a worker has {} for {} looks{why}",
                if look.idle > 0 { "slept" } else { "waited for the network's events" },
                looks(resting.since)
            ),
        });
    }

    // A worker held past the watcher's intervals, with none beside it.
    let waits = (!watch.ready.is_empty() || watch.due.is_some()) && !look.refused;
    // Those that stand in aside, as the watcher counts (`outside_c`).
    let room = look.workers.saturating_sub(look.standing_in) < 2 * given;
    // One more put beside than there are held ones and retirements owed is
    // beside none, as the watcher counts (`unmark_left`), and excuses nobody.
    // `beside` is read once the lock is let go, so one look may count wrong,
    // never as many in a row as the rule asks for.
    let count = |mark: fn(&Slot) -> bool| look.slots.iter().filter(|&state| mark(state)).count();
    let left = count(|state| state.beside) > count(|state| state.held) + look.surplus;
    for (slot, state) in look.slots.iter().enumerate() {
        let watched = state.alive
            && (!state.beside || left)
            && !state.held
            && !state.free
            && !state.in_c
            && waits
            && look.idle == 0
            && room;
        if !watched {
            watch.held.remove(&slot);
            continue;
        }
        let before = watch.held.get(&slot).filter(|(turns, _)| *turns == state.turns).map(|&(_, left)| left);
        let held = Left::at(before, away, now);
        watch.held.insert(slot, (state.turns, held));
        if let Some(late) = held.late(now) {
            let (rule, why) = match late {
                Late::Uncalled => ("held-without-beside", ": the watcher did not keep its word (16.14)".into()),
                Late::Called => ("late-without-beside", format!(", which {MONITOR_LATE}")),
            };
            return Some(Broken {
                rule,
                headline: format!(
                    "worker {slot} has run one task for {} looks while others wait and no worker sleeps, and has none beside it{why}",
                    looks(held.since)
                ),
            });
        }
    }

    // More workers than twice those given, the stand-ins aside.
    let counted = look.workers.saturating_sub(look.surplus + look.standing_in);
    watch.over = if counted > 2 * given { watch.over.or(Some(now)) } else { None };
    if watch.over.is_some_and(|since| looks(since) >= OVER_LOOKS) {
        return Some(Broken {
            rule: "workers-past-bound",
            headline: format!(
                "the program has {counted} workers, besides those standing in for a call of C or a task a tool holds, where twice its number is {}: past the bound of 16.14",
                2 * given
            ),
        });
    }

    // A worker held in one call of C, with none in its place.
    for (slot, state) in look.slots.iter().enumerate() {
        let watched = state.alive && state.in_c && !state.replaced && waits && look.idle == 0;
        let call = (state.c_calls, state.turns);
        if !watched {
            watch.in_c.remove(&slot);
            continue;
        }
        let before = watch.in_c.get(&slot).filter(|(seen, _)| *seen == call).map(|&(_, left)| left);
        let held = Left::at(before, away, now);
        watch.in_c.insert(slot, (call, held));
        if let Some(late) = held.late(now) {
            let (rule, why) = match late {
                Late::Uncalled => ("held-in-c", ": the monitor did not replace it (16.14)".into()),
                Late::Called => ("late-in-c", format!(", which {MONITOR_LATE}")),
            };
            return Some(Broken {
                rule,
                headline: format!(
                    "worker {slot} has been in one call of C for {} looks while others wait and no worker sleeps, and nothing stands in its place{why}",
                    looks(held.since)
                ),
            });
        }
    }

    // Fewer workers than their number: those owed retirement count as
    // retired already, as a worker counts as started from when it is.
    let remaining = look.workers.saturating_sub(look.surplus);
    watch.under = if remaining < given { watch.under.or(Some(now)) } else { None };
    if watch.under.is_some_and(|since| looks(since) >= OVER_LOOKS) {
        return Some(Broken {
            rule: "workers-below-number",
            headline: format!(
                "the program has {remaining} worker{} once those owed retirement retire, where it was given {given}: fewer than its number (16.14)",
                plural(remaining as u64)
            ),
        });
    }

    // More workers than their number for good: those owed retirement, those
    // that stand in for a call of C or a task a tool holds, and one for each
    // held worker with another beside it, aside. Each of those is added
    // under the queue's lock with what it is for, which becomes a retirement
    // owed under it as it goes, so the count is exact: a worker past it is
    // one whose retirement was lost, which no worker will pay.
    let kept = look.workers.saturating_sub(look.surplus + look.standing_in + look.marks);
    watch.above = if kept > given { watch.above.or(Some(now)) } else { None };
    if watch.above.is_some_and(|since| looks(since) >= OVER_LOOKS) {
        return Some(Broken {
            rule: "workers-above-number",
            headline: format!(
                "the program has {kept} workers once those owed retirement retire, besides those standing in for a call of C or a task a tool holds and those beside a held one, where it was given {given}: a retirement lost, which no worker will pay (16.14)"
            ),
        });
    }

    // The monitor not looking while a task woken beside a worker waits:
    // asleep, with nobody to call it, or to look and late.
    if let Some((task, since, place)) = oldest.filter(|_| beside)
        && let Some(late) = still.late(now)
        && looks(since) >= late.limit()
    {
        let (rule, why) = match late {
            Late::Uncalled => ("monitor-still", "nothing watches it (16.14)"),
            Late::Called => {
                ("late-monitor", "it was to look, and its thread did not run, or the wake did not reach it (16.14)")
            }
        };
        return Some(Broken {
            rule,
            headline: format!(
                "the monitor has not looked for {} looks while {} has been ready {} for {} looks: {why}",
                looks(still.since),
                name(task),
                shown(place),
                looks(since)
            ),
        });
    }

    // A domain marked as sought while every worker sleeps: no worker behind
    // the mark, and a task made ready from outside wakes nobody. Where a
    // worker is awake the first rule sees what is left of it. One called, or
    // whose end passed, may be the one behind it, late, as for a ready task.
    let sought = watch.sought.iter().filter_map(|(&domain, &left)| Some((domain, left, left.late(now)?)));
    if let Some((domain, left, late)) = sought.min_by_key(|&(domain, left, _)| (left.since, domain)) {
        let (rule, why) = match late {
            Late::Uncalled => ("sought-while-asleep", "no worker looks for its tasks"),
            Late::Called => (
                "called-while-sought",
                "one was called, or its time came: its thread did not run, or the wake did not reach it",
            ),
        };
        return Some(Broken {
            rule,
            headline: format!(
                "domain {domain} has been marked as sought for {} looks while every worker slept: {why}, and nothing wakes one for a task made ready from outside (16.14)",
                looks(left.since)
            ),
        });
    }

    // A retirement owed while a worker the runtime added, which may pay it,
    // sleeps or waits for the network's events, as nothing but a wake ends
    // that wait either: the place that made it owed woke none that may pay
    // it, which an added worker does at its next look. Every place that
    // makes one owed wakes the added workers asleep, which sleep apart, and
    // the one in the network's wait if it is one, under the same hold, so
    // in a run without fault this lasts only until the woken one takes the
    // lock. Or while every worker rests, which is implied while the count
    // of added workers is right, as one is alive for each retirement owed.
    // One of them called, or whose end passed, may be late, as for a ready
    // task above.
    let resting = look.idle + usize::from(look.polling);
    let unpaid = look.surplus > 0 && look.workers > 0 && (look.added_at_rest() > 0 || resting >= look.workers);
    watch.owed = unpaid.then(|| Left::at(watch.owed, look.coming(true), now));
    if let Some(owed) = watch.owed
        && let Some(late) = owed.late(now)
    {
        let (rule, why) = match late {
            Late::Uncalled => ("owed-while-asleep", "none was woken to pay it, and the worker stays (16.14)"),
            Late::Called => (
                "called-while-owed",
                "one was called to pay it, or its time came: its thread did not run, or the wake did not reach it (16.14)",
            ),
        };
        let who = match look.added_at_rest() {
            0 => "every worker".to_string(),
            1 => "a worker the runtime added, one of those that retire,".to_string(),
            added => format!("{added} workers the runtime added, of those that retire,"),
        };
        return Some(Broken {
            rule,
            headline: format!(
                "{} retirement{} owed for {} looks while {who} slept or waited for the network's events: {why}",
                look.surplus,
                if look.surplus == 1 { " has been" } else { "s have been" },
                looks(owed.since)
            ),
        });
    }

    // Output that nobody delivers while every worker rests: the last to stop
    // delivers it as it does, and what a call from a thread of C printed
    // since has the monitor wake one as that call ends.
    watch.unseen = look.unseen.then(|| Left::at(watch.unseen, look.coming(false) || away, now));
    if let Some(unseen) = watch.unseen
        && let Some(late) = unseen.late(now)
    {
        let (rule, why) = match late {
            Late::Uncalled => ("output-while-idle", "nobody was called to deliver it (16.14)"),
            Late::Called => (
                "called-while-output",
                "one was called, its time came or the monitor was to look: its thread did not run, or the wake did not reach it (16.14)",
            ),
        };
        return Some(Broken {
            rule,
            headline: format!(
                "what the program printed has waited for {} looks while every worker rested: {why}",
                looks(unseen.since)
            ),
        });
    }

    // The counts a wake for tasks goes by, which change with `idle` and
    // `resting_added` under the same hold of the lock: the workers asleep by
    // domain are all those asleep, and the added ones among them are no
    // more than the added at rest. A count astray sends a wake where none
    // sleeps, which waits for a worker's next look, and it stays astray.
    if look.asleep_astray != 0 || look.added_past_rest > 0 {
        return Some(Broken {
            rule: "counts-astray",
            headline: format!(
                "the queue counts {} worker{} asleep and {} by domain, and {} added one{} asleep past the {} added at rest: a wake for tasks goes by these counts, and one sent where none sleeps waits for a worker's next look (16.14)",
                look.idle,
                plural(look.idle as u64),
                look.idle as isize + look.asleep_astray,
                look.added_past_rest,
                plural(look.added_past_rest as u64),
                look.resting_added
            ),
        });
    }
    None
}

/// Whether the checker runs: asked for, and not under the explorer, a
/// recording or its replay.
pub(super) fn asked() -> bool {
    crate::config::config().check_scheduler.as_deref().is_some_and(|value| value == "1")
        && exploring().is_none()
        && !crate::replay::on()
}

/// Set once the checker started, until a library's runtime ends.
static CHECKING: AtomicBool = AtomicBool::new(false);

/// The checker's looks since the process began (`scheduler.checks`).
static CHECKS: AtomicU64 = AtomicU64::new(0);

/// How many times the checker looked, in every life of the runtime.
pub(crate) fn checks() -> u64 {
    CHECKS.load(Ordering::Relaxed)
}

/// Starts the checker once, when the workers start.
pub(super) fn start() {
    if !asked() || CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    super::stalls::start();
    spawn_quiet(Some(256 * 1024), || {
        if let Some((broken, look)) = watched() {
            // The dump and the handlers of `exit` run the program's code.
            quiet_no_more();
            report(&broken, &look);
        }
    });
}

/// Looks at the scheduler every millisecond until a rule breaks, and gives
/// which with the look that broke it, or until the runtime stops. Never
/// inlined, so that the address of the keys of its hash maps, a
/// thread-local, stays here and out of the report, whose dump runs the
/// program's code (toolchain 7.19).
#[inline(never)]
fn watched() -> Option<(Broken, Look)> {
    let mut watch = Watch::default();
    let given = crate::config::workers();
    loop {
        std::thread::sleep(Duration::from_millis(1));
        if stopping() {
            return None;
        }
        // The program ends. No task goes on, or not before `exit` is late
        // (`leave`), and nothing of the scheduler is promised from here on.
        if over() {
            return None;
        }
        let look = looked();
        CHECKS.fetch_add(1, Ordering::Relaxed);
        if let Some(broken) = judge(&mut watch, &look, given, &named) {
            // What it counted of each ready task, which its dump shows.
            if matches!(broken.rule, "ready-while-idle" | "called-while-idle" | "late-while-idle") {
                let looks = |since: u64| watch.look - since + 1;
                super::views::judged(watch.ready.iter().map(|(&task, &(since, _))| (task, looks(since))).collect());
            }
            return Some((broken, look));
        }
    }
}

/// Once a library's runtime ended, whose checker's thread ended with it:
/// the workers' next start starts it again.
pub(super) fn restart() {
    CHECKING.store(false, Ordering::SeqCst);
}

/// A task as the report names it.
fn named(task: usize) -> String {
    let task = task as *mut Task;
    // Every task the scheduler holds is alive while the set is locked.
    let alive = tasks();
    if !alive.iter().any(|&t| t as *mut Task == task) {
        return "a task that has ended".into();
    }
    unsafe { if (*task).main { format!("task {} (main)", (*task).id) } else { format!("task {}", (*task).id) } }
}

impl Look {
    /// Whether no worker takes a task before one of those they run ends or
    /// waits: each runs one, and no other is put beside it (`foreign::
    /// puts_beside`), as one was or it is that one, or as they are `most`.
    pub(super) fn none_comes(&self, most: usize) -> bool {
        let full = self.workers.saturating_sub(self.standing_in) >= most;
        let done = |slot: &Slot| full || slot.held || slot.beside || slot.replaced;
        self.idle == 0
            && !self.polling
            && self.unstarted == 0
            && self.slots.iter().filter(|slot| slot.alive).all(|slot| !slot.free && !slot.between && done(slot))
    }
}

/// One look at the scheduler, taking each lock on its own.
pub(super) fn looked() -> Look {
    let mut look = Look::default();
    // Sized before the lock, under which only a slot taken meanwhile would
    // make it grow.
    let mut pairs = Vec::with_capacity(nexts().count());
    {
        let queue = queue();
        look.ready.extend(queue.runnable.iter().map(|&task| (task as usize, Place::Shared)));
        let now = clock_now();
        look.monitor_past = queue.monitor_until.is_some_and(|until| until <= now);
        look.due = queue.timers.peek().map(|timer| timer.at).filter(|&at| at <= now);
        look.kept = look.due.is_some_and(|at| queue.monitor_until.is_some_and(|until| until <= at));
        look.called = queue.called_in.iter().flatten().sum();
        look.poller_called = queue.poller_called;
        look.added_called =
            queue.called_in.iter().any(|&[_, added]| added > 0) || queue.poller_called && queue.poller_added;
        look.idle = queue.idle;
        look.polling = queue.polling;
        look.poller_told = super::workers::POLLER_TOLD.load(Ordering::SeqCst);
        look.told = queue.waking.iter().any(|&waking| waking);
        look.workers = queue.workers;
        look.surplus = queue.surplus;
        look.resting_added = queue.resting_added;
        look.asleep_astray = queue.idle_in.iter().sum::<usize>() as isize - queue.idle as isize;
        look.added_past_rest = queue.added_in.iter().sum::<usize>().saturating_sub(queue.resting_added);
        // Under the same lock, as a stand-in's mark and the surplus that
        // gives it back change together under it (`foreign`), and so do a
        // held worker's mark, the surplus it becomes and whether its worker
        // runs a task (`lets_one_go`, `watch_held`): each slot's pair is
        // read here, and the report shows the pairs the rule counted.
        look.standing_in = super::foreign::standing_in();
        look.unseen =
            at_rest(&queue) >= queue.workers && crate::console::stdout_unseen() && !super::threads::a_call_works();
        pairs.extend(nexts().map(|next| (next.held.load(Ordering::SeqCst), next.free.load(Ordering::Relaxed))));
        look.marks = marks(&pairs);
        // Under it too, as a worker says that it is back before it stops
        // counting as called, and as one started counts from before its
        // thread is at its slot.
        let ended = MAIN_DONE.load(Ordering::SeqCst);
        let mut there = 0;
        for next in nexts() {
            let alive = next.alive.load(Ordering::Acquire);
            there += usize::from(alive || ended && !next.retired.load(Ordering::Acquire));
            let looks = if alive { next.looks.load(Ordering::Acquire) } else { NOT_LOOKING };
            look.back += usize::from(looks != NOT_LOOKING);
            look.added_back |= looks == ADDED_LOOKING;
        }
        look.unstarted = look.workers.saturating_sub(there);
    }
    look.told |= SEEKING.iter().any(|seeking| seeking.load(Ordering::SeqCst));
    // One that nobody started yet was not called either.
    look.monitor_asleep = !super::foreign::MONITOR.started() || MONITOR_ASLEEP.load(Ordering::SeqCst);
    look.monitor_looks = super::foreign::MONITOR_LOOKS.load(Ordering::Relaxed);
    look.refused = super::foreign::REFUSED.load(Ordering::SeqCst);
    look.sought = (0..super::domains::count()).filter(|&domain| SEEKING[domain].load(Ordering::SeqCst)).collect();
    let ended = MAIN_DONE.load(Ordering::SeqCst);
    for (slot, next) in nexts().enumerate() {
        let task = next.task.load(Ordering::SeqCst);
        if !task.is_null() {
            look.ready.push((task as usize, Place::Next(slot)));
        }
        look.ready.extend(next.tasks().0.iter().map(|&task| (task as usize, Place::Own(slot))));
        let in_c = next.in_c.load(Ordering::Acquire);
        let inside = unsafe { in_c.as_ref() }.filter(|state| state.depth.load(Ordering::SeqCst) > 0);
        // A thread of C's calls hold no worker (`native`).
        let calling = inside.filter(|state| !state.native.load(Ordering::SeqCst));
        // A slot taken since the lock was let go has no pair: it is read now.
        let (held, free) = pairs
            .get(slot)
            .copied()
            .unwrap_or_else(|| (next.held.load(Ordering::SeqCst), next.free.load(Ordering::Relaxed)));
        let alive = next.alive.load(Ordering::Acquire);
        // Out of Tondo code with no task that stands anywhere, which is said
        // before its thread leaves it (`Runner`); a task that waits on its
        // thread is under a call of C.
        let out = unsafe { next.runner.load(Ordering::Acquire).as_ref() }.is_some_and(|runner| {
            runner.running.load(Ordering::SeqCst) == Runner::OUT && runner.task.load(Ordering::SeqCst).is_null()
        });
        look.slots.push(Slot {
            alive,
            left: ended && !next.alive.load(Ordering::Acquire) && !next.retired.load(Ordering::Acquire),
            turns: next.turns.load(Ordering::Relaxed),
            held,
            beside: next.beside.load(Ordering::Relaxed),
            free,
            in_c: calling.is_some(),
            between: alive && !free && inside.is_none() && out,
            c_calls: calling.map_or(0, |state| state.calls.load(Ordering::SeqCst) as u64),
            replaced: calling.is_some_and(|state| state.replaced.load(Ordering::SeqCst)),
        });
    }
    look
}

/// The marks on workers that run a task, as `Look::marks` counts them,
/// from each slot's mark and whether its worker runs nothing: one on a
/// worker asleep, in the network's wait or retired is left out, as a
/// retirement lost that the eighth rule then names.
fn marks(pairs: &[(bool, bool)]) -> usize {
    pairs.iter().filter(|&&(held, free)| held && !free).count()
}

/// The process whose report began, which then ends it (`reported_first`): a
/// copy made meanwhile has no thread that writes one.
static REPORTS: AtomicU32 = AtomicU32::new(0);
/// Its thread, which does not wait for itself.
static REPORTER: AtomicUsize = AtomicUsize::new(0);

/// The program is about to end by itself, on a thread out of Tondo code: a
/// report under way ends it instead, with its own status, as one that ended
/// meanwhile with `main`'s hid a rule broken from whoever reads only that.
pub(crate) fn reported_first() {
    #[cfg(test)]
    tests::ENDS.store(true, Ordering::SeqCst);
    while REPORTS.load(Ordering::SeqCst) == std::process::id() && REPORTER.load(Ordering::SeqCst) != this_thread() {
        std::thread::park();
    }
}

/// Ends the program with `P0020`: the rule, the state under it, the dump.
fn report(broken: &Broken, look: &Look) -> ! {
    REPORTER.store(this_thread(), Ordering::SeqCst);
    REPORTS.store(std::process::id(), Ordering::SeqCst);
    #[cfg(test)]
    tests::until_the_program_ends();
    crate::console::flush_before_errors();
    crate::terminal::give_back();
    crate::console::tell(format!("{}\n", report_text(broken, look, &named)).as_bytes());
    crate::diagnostics::crash_dump("scheduler-rule", &broken.headline, Vec::new(), true);
    leave(crate::PANIC_EXIT_CODE, Leaves::Ended)
}

/// The report of a rule broken: its headline, then the state of the
/// scheduler at the look that broke it.
fn report_text(broken: &Broken, look: &Look, name: &dyn Fn(usize) -> String) -> String {
    let mut report = format!("panic[P0020]: scheduler-rule: {}", broken.headline);
    for (slot, state) in look.slots.iter().enumerate().filter(|(_, state)| state.alive || state.left) {
        let mut line = format!("\nworker {slot}: {} task{} started", state.turns, plural(state.turns));
        if state.left {
            report.push_str(&format!("{line}, left as the program ended"));
            continue;
        }
        line.push_str(match (state.held, state.free) {
            (true, false) => ", one beside it",
            (true, true) => ", marked held though it runs nothing",
            (false, true) => ", runs nothing",
            (false, false) => "",
        });
        if state.beside {
            line.push_str(", started beside a held one");
        }
        if state.in_c {
            line.push_str(if state.replaced { ", in a call of C, another in its place" } else { ", in a call of C" });
        }
        if state.between {
            line.push_str(", between two tasks, with a wake it may owe not made yet");
        }
        report.push_str(&line);
    }
    for &(task, place) in &look.ready {
        report.push_str(&format!("\nready: {} {}", name(task), shown(place)));
    }
    report.push_str(&format!(
        "\nworkers: {} started, {} asleep{}{}{}{}{}, {} added at rest, {} retirement{} owed, {} standing in, {} beside a held one",
        look.workers,
        look.idle,
        match (look.polling, look.poller_told) {
            (true, true) => ", one in the network's wait, told to look",
            (true, false) => ", one in the network's wait, not told to look",
            (false, _) => "",
        },
        if look.told { ", one told to look" } else { ", none told to look" },
        match look.called + usize::from(look.poller_called) {
            0 => ", none called and not back".to_string(),
            called => format!(", {called} called and not back"),
        },
        match look.back {
            0 => String::new(),
            back => format!(", {back} back, or about to be, that took no task yet"),
        },
        match look.unstarted {
            0 => String::new(),
            unstarted => format!(", {unstarted} whose thread has not started"),
        },
        look.added_at_rest(),
        look.surplus,
        plural(look.surplus as u64),
        look.standing_in,
        look.marks
    ));
    report.push_str(&format!("\nmonitor: {}", if look.monitor_asleep { "asleep" } else { "watching" }));
    if !look.sought.is_empty() {
        let domains: Vec<String> = look.sought.iter().map(usize::to_string).collect();
        report.push_str(&format!("\ndomains sought: {}", domains.join(", ")));
    }
    report.push_str(match (look.due, look.kept) {
        (Some(_), true) => "\ntimers: one due, which the monitor was to wake for",
        (Some(_), false) => "\ntimers: one due, which the monitor does not wake for",
        (None, _) => "\ntimers: none due",
    });
    report
}

/// Whether a worker that took a task goes on to wake the next, as it does but
/// in the test that holds one there, or has it lose that wake.
#[cfg(test)]
pub(super) fn wakes_the_next() -> bool {
    tests::wakes_the_next()
}

/// The ending of a count's noun: none for one.
fn plural(count: u64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::{Broken, Look, Place, Slot, Watch, judge, marks, report, report_text};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn name(task: usize) -> String {
        format!("task {task}")
    }

    /// Runs `looks` looks of the same state; the first rule broken.
    /// The same look over and over, with a monitor that looks, as in a
    /// program whose monitor works.
    fn run(look: &Look, looks: u64, given: usize) -> Option<Broken> {
        let mut watch = Watch::default();
        (0..looks).find_map(|at| {
            let looking = Look { monitor_looks: look.monitor_looks + at, ..look.clone() };
            judge(&mut watch, &looking, given, &name)
        })
    }

    /// The same look with a monitor whose count does not move.
    fn run_still(look: &Look, looks: u64, given: usize) -> Option<Broken> {
        let mut watch = Watch::default();
        (0..looks).find_map(|_| judge(&mut watch, look, given, &name))
    }

    fn busy(turns: u64) -> Slot {
        Slot { alive: true, turns, ..Slot::default() }
    }

    /// A debugger stops waiting for a task in a queue only when no worker comes
    /// for it, as when they are all that there may be.
    #[test]
    fn no_worker_comes_once_each_runs_a_task_and_has_one_beside_it() {
        let slots = |more: &[Slot]| Look { slots: more.to_vec(), workers: more.len(), ..Look::default() };
        let (held, beside) = (Slot { held: true, ..busy(1) }, Slot { beside: true, ..busy(2) });
        assert!(slots(&[held, beside]).none_comes(4));
        // The monitor has yet to put one beside it.
        assert!(!slots(&[busy(1)]).none_comes(2));
        assert!(slots(&[busy(1), busy(1)]).none_comes(2));
        // One in the place of another is not one of those.
        assert!(!Look { standing_in: 1, ..slots(&[busy(1), busy(1)]) }.none_comes(2));
        // It is on its way, or one rests, or looks for its next task.
        assert!(!Look { unstarted: 1, ..slots(&[held]) }.none_comes(2));
        assert!(!Look { idle: 1, ..slots(&[held, beside]) }.none_comes(2));
        assert!(!Look { polling: true, ..slots(&[held, beside]) }.none_comes(2));
        assert!(!slots(&[held, Slot { between: true, ..beside }]).none_comes(2));
        assert!(!slots(&[held, Slot { free: true, ..beside }]).none_comes(2));
    }

    /// Today's first path: a task woken beside a worker that computes, a
    /// worker asleep: a wake lost (testing/models/tests/next.to's
    /// counterexample). Told to look or not: one told would have looked, and
    /// a flag that says one looks, left set with nobody behind it, once hid
    /// such a wake.
    #[test]
    fn a_task_ready_beside_a_busy_worker_with_one_asleep_breaks_the_first_rule() {
        let look = Look {
            ready: vec![(7, Place::Next(0))],
            idle: 1,
            workers: 2,
            slots: vec![busy(3), Slot { alive: true, ..Slot::default() }],
            ..Look::default()
        };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "ready-while-idle");
        assert!(broken.headline.starts_with("task 7 has been ready for 500 looks beside worker 0"), "{broken:?}");
        let told = Look { told: true, ..look.clone() };
        assert_eq!(run(&told, 600, 2).map(|b| b.rule), Some("ready-while-idle"));
        // Within the bound, as a worker run late, no rule breaks.
        assert_eq!(run(&look, 400, 2), None);
    }

    /// R1 of the review of the retirement: worker 0 held and marked, the one
    /// put beside it computing, worker 1 in the network's wait and a task
    /// woken beside worker 0. No worker is idle, and the waiting one is
    /// free, so only the first rule names the wake lost, counting the wait
    /// for the network's events as a sleep.
    #[test]
    fn a_task_ready_while_the_only_free_worker_waits_for_the_network_breaks_the_first_rule() {
        let look = Look {
            ready: vec![(7, Place::Next(0))],
            polling: true,
            workers: 3,
            slots: vec![
                Slot { held: true, ..busy(3) },
                Slot { free: true, ..busy(1) },
                Slot { beside: true, ..busy(2) },
            ],
            marks: 1,
            ..Look::default()
        };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "ready-while-idle");
        assert!(
            broken.headline.contains("while a worker has waited for the network's events for 500 looks"),
            "{broken:?}"
        );
        // The report says whether the monitor told it to look: a tell not
        // made, or one not heard.
        let report = report_text(&broken, &look, &name);
        assert!(report.contains(", one in the network's wait, not told to look,"), "{report}");
        let told = Look { poller_told: true, ..look.clone() };
        let report = report_text(&broken, &told, &name);
        assert!(report.contains(", one in the network's wait, told to look,"), "{report}");
        // With nobody in the network's wait, every worker runs: no rule.
        assert_eq!(run(&Look { polling: false, ..look }, 600, 2), None);
    }

    /// A mark counts on a worker that runs a task, and not on one that runs
    /// nothing, whose mark no task's exit will let go: what lets the eighth
    /// rule see a mark left on a worker gone free.
    #[test]
    fn a_mark_counts_only_on_a_worker_that_runs_a_task() {
        // Each slot's mark, and whether its worker runs nothing.
        assert_eq!(marks(&[(true, false), (true, true)]), 1);
        assert_eq!(marks(&[(true, false), (true, false)]), 2);
        assert_eq!(marks(&[(false, false), (true, false), (false, true)]), 1);
    }

    /// A due timer with a worker asleep breaks it too.
    #[test]
    fn a_due_timer_with_a_worker_asleep_breaks_the_first_rule() {
        let look = Look { due: Some(Instant::now()), idle: 1, workers: 2, ..Look::default() };
        assert_eq!(run(&look, 600, 2).map(|b| b.rule), Some("ready-while-idle"));
    }

    /// A worker called may be late, as the system runs its thread late: 900
    /// looks break nothing, asleep or in the network's wait, and it may be
    /// called at any of them. One called for
    /// ever is told, in words of its own, as a wake that reached nobody.
    #[test]
    fn a_worker_called_has_a_limit_of_its_own() {
        let ready = Look { ready: vec![(7, Place::Shared)], idle: 1, workers: 2, ..Look::default() };
        let due = Look { due: Some(Instant::now()), ready: Vec::new(), ..ready.clone() };
        for look in [
            Look { called: 1, ..ready.clone() },
            Look { back: 1, ..ready.clone() },
            Look { back: 1, kept: true, ..due.clone() },
            Look { idle: 0, polling: true, poller_called: true, ..due.clone() },
            Look { idle: 0, polling: true, poller_told: true, ..ready.clone() },
        ] {
            assert_eq!(run(&look, 900, 2), None, "{look:?}");
            assert_eq!(run(&look, 4999, 2), None, "{look:?}");
            let broken = run(&look, 5000, 2).expect("no rule broke");
            assert_eq!(broken.rule, "called-while-idle", "{look:?}");
            assert!(broken.headline.contains(" for 5000 looks"), "{broken:?}");
            assert!(
                broken.headline.contains(", though one was called, was back or between two tasks, or its time came: "),
                "{broken:?}"
            );
        }
        // Called at the 400th look, and back at the 900th to take nothing: a
        // wake lost from there on.
        let mut watch = Watch::default();
        let at = (1..=2000u64).find(|&at| {
            let called = usize::from((400..900).contains(&at));
            judge(&mut watch, &Look { called, monitor_looks: at, ..ready.clone() }, 2, &name).is_some()
        });
        assert_eq!(at, Some(1399));
    }

    /// A worker that is back, or whose thread has not started, was not run
    /// yet: the task it is to take has the limit of one called. So has a
    /// retirement, for a worker the runtime added alone.
    #[test]
    fn a_worker_back_or_not_started_has_the_limit_of_one_called() {
        let ready = Look { ready: vec![(7, Place::Shared)], idle: 1, workers: 3, ..Look::default() };
        assert_eq!(run(&ready, 600, 3).map(|b| b.rule), Some("ready-while-idle"));
        for look in [Look { back: 1, ..ready.clone() }, Look { unstarted: 1, ..ready.clone() }] {
            assert_eq!(run(&look, 4999, 3), None, "{look:?}");
            let broken = run(&look, 5000, 3).expect("no rule broke");
            assert_eq!(broken.rule, "called-while-idle");
            let report = report_text(&broken, &look, &name);
            let said = [", 1 back, or about to be, that took no task yet, ", ", 1 whose thread has not started, "];
            assert!(report.contains(said[look.unstarted]), "{report}");
        }
        let owed = Look { surplus: 1, workers: 3, idle: 1, resting_added: 1, ..Look::default() };
        assert_eq!(
            run(&owed, 4999, 2).map(|b| b.rule),
            run(&Look { back: 1, ..owed.clone() }, 4999, 2).map(|b| b.rule)
        );
        assert!(run(&owed, 4999, 2).is_some());
        assert_eq!(run(&Look { back: 1, added_back: true, ..owed }, 4999, 2), None);
    }

    /// A worker between two tasks may owe the wake that a ready task waits
    /// for: late there, the task has the limit of one called, and the report
    /// names it. Seen there between other tasks, as in a program of short
    /// ones, it says nothing of a wake lost.
    #[test]
    fn a_worker_late_between_two_tasks_has_the_limit_of_one_called() {
        let between = |turns| Look {
            ready: vec![(7, Place::Own(0))],
            idle: 1,
            workers: 3,
            slots: vec![busy(3), Slot { between: true, ..busy(turns) }, Slot { free: true, ..busy(2) }],
            ..Look::default()
        };
        let late = between(5);
        assert_eq!(run(&late, 4999, 3), None);
        let broken = run(&late, 5000, 3).expect("no rule broke");
        assert_eq!(broken.rule, "called-while-idle");
        let report = report_text(&broken, &late, &name);
        let said = "\nworker 1: 5 tasks started, between two tasks, with a wake it may owe not made yet\nworker 2:";
        assert!(report.contains(said), "{report}");
        // The first look that breaks a rule, `look` at each.
        let first = |look: &dyn Fn(u64) -> Look| {
            let mut watch = Watch::default();
            (1..=6000).find_map(|at| {
                let look = Look { monitor_looks: at, ..look(at) };
                judge(&mut watch, &look, 3, &name).map(|broken| (at, broken.rule))
            })
        };
        // Late for 900 looks, and then on its way with nobody woken; and there
        // at every look, one more task started each time.
        let went = |at| if at <= 900 { between(5) } else { Look { slots: vec![busy(3), busy(6)], ..between(5) } };
        assert_eq!(first(&went), Some((1400, "ready-while-idle")));
        assert_eq!(first(&between), Some((500, "ready-while-idle")));
    }

    /// What a worker that took a task does of the wake for the next: makes it,
    /// is held before it, or loses it (`wakes_the_next`).
    static NEXT: AtomicUsize = AtomicUsize::new(MADE);
    const MADE: usize = 0;
    const STAYS: usize = 1;
    const LOST: usize = 2;
    /// Whether one is held there; how many tasks computed, and whether they end.
    static HOLDS: AtomicBool = AtomicBool::new(false);
    static BEGAN: AtomicUsize = AtomicUsize::new(0);
    static DONE: AtomicBool = AtomicBool::new(false);

    fn awaits(what: &str, done: impl Fn() -> bool) {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(60), "{what} did not come");
            std::thread::yield_now();
        }
    }

    pub(super) fn wakes_the_next() -> bool {
        if NEXT.load(Ordering::SeqCst) == STAYS {
            HOLDS.store(true, Ordering::SeqCst);
            awaits("the end of the hold", || NEXT.load(Ordering::SeqCst) != STAYS);
        }
        NEXT.load(Ordering::SeqCst) != LOST
    }

    unsafe extern "C" fn computes(_: *mut u8) {
        BEGAN.fetch_add(1, Ordering::SeqCst);
        awaits("the end of the computations", || DONE.load(Ordering::SeqCst));
    }

    /// The first rule broken in `looks` looks at the runtime as it is.
    fn looks_at(looks: u64) -> Option<(u64, Broken, Look)> {
        let mut watch = Watch::default();
        (1..=looks).find_map(|at| {
            let look = super::looked();
            judge(&mut watch, &look, 3, &name).map(|broken| (at, broken, look))
        })
    }

    /// Two tasks: the worker that takes one is held before it wakes another for
    /// the second, and then loses that wake. Whether the second was left alone
    /// all along: the worker may take the first before the second is there,
    /// whose own wake brings the third worker then, or that one may come back
    /// from its sleep with nobody's wake, as the system allows.
    fn holds_a_taker() -> bool {
        BEGAN.store(0, Ordering::SeqCst);
        DONE.store(false, Ordering::SeqCst);
        HOLDS.store(false, Ordering::SeqCst);
        super::super::start_workers();
        awaits("the sleep of the other workers", || super::looked().idle == 2);
        NEXT.store(STAYS, Ordering::SeqCst);
        let joins = [(); 2].map(|()| {
            let body = crate::tondo_rt_fn_new(computes as *const u8, 0, None, None);
            unsafe { super::super::tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None) }
        });
        awaits("a worker that took a task", || HOLDS.load(Ordering::SeqCst) || BEGAN.load(Ordering::SeqCst) == 2);
        let alone = |began: usize| {
            let look = super::looked();
            BEGAN.load(Ordering::SeqCst) == began && look.ready.len() == 1 && look.idle == 1 && look.called == 0
        };
        // What the looks said counts only if the shape was there after them.
        let mut said = Vec::new();
        let left = HOLDS.load(Ordering::SeqCst)
            && alone(0)
            && {
                said.extend([looks_at(4900), looks_at(5100)]);
                alone(0)
            }
            && {
                NEXT.store(LOST, Ordering::SeqCst);
                awaits("the task it took", || BEGAN.load(Ordering::SeqCst) > 0);
                said.push(looks_at(600));
                alone(1)
            };
        NEXT.store(MADE, Ordering::SeqCst);
        DONE.store(true, Ordering::SeqCst);
        for join in joins {
            unsafe {
                super::super::tondo_rt_join_wait(join, std::ptr::null_mut());
                super::super::tondo_rt_join_release(join);
            }
        }
        if !left {
            return false;
        }
        let [soon, late, lost]: [_; 3] = said.try_into().unwrap();
        assert!(soon.is_none(), "a worker late before a wake it owes was taken for a wake lost: {soon:?}");
        let (at, broken, look) = late.expect("a worker held for good before the wake broke no rule");
        assert_eq!((at, broken.rule), (5000, "called-while-idle"));
        let report = report_text(&broken, &look, &name);
        assert!(report.contains(", between two tasks, with a wake it may owe not made yet"), "{report}");
        // Gone on with no wake, it runs its task, and nobody is to come.
        let (at, broken, look) = lost.expect("a wake lost after a task was taken broke no rule");
        assert_eq!((at, broken.rule), (500, "ready-while-idle"), "{look:?}");
        assert!(!report_text(&broken, &look, &name).contains("between two tasks"), "{look:?}");
        true
    }

    unsafe extern "C" fn rounds() -> i32 {
        let round = (1..=100).find(|_| holds_a_taker()).expect("no round of 100 left the second task alone");
        // A join completes before the worker unregisters the task. While
        // the first thread still runs one, main_ended can end the process
        // on another thread before the test harness reports success.
        awaits("both tasks to leave the registry", || super::super::live_tasks() == 1);
        eprintln!("looked at in round {round}");
        0
    }

    /// A worker that took a task, held before it wakes another for the one
    /// left, in the runtime itself: no wake lost, as it is to come. One that
    /// goes on without that wake is one, at the limit of nobody called.
    #[test]
    fn a_worker_held_before_the_wake_it_owes_is_late_and_loses_none() {
        let path = "tasks::checker::tests::a_worker_held_before_the_wake_it_owes_is_late_and_loses_none";
        if !crate::passes_alone(path, Some("looked at in round")) {
            return;
        }
        // Read once, by the first that asks for it, which is below.
        unsafe { std::env::set_var("TONDO_WORKERS", "3") };
        assert_eq!(super::super::run_main(rounds), 0);
    }

    /// The second path: one worker, held by a computation while a task waits,
    /// and none put beside it.
    #[test]
    fn a_held_worker_with_none_beside_breaks_the_second_rule() {
        let look = Look { ready: vec![(7, Place::Next(0))], workers: 1, slots: vec![busy(3)], ..Look::default() };
        let broken = run(&look, 600, 1).expect("no rule broke");
        assert_eq!(broken.rule, "held-without-beside");
        // With one beside it, or at the bound, or itself beside, it holds.
        let beside = Look { slots: vec![Slot { held: true, ..busy(3) }], ..look.clone() };
        assert_eq!(run(&beside, 600, 1), None);
        // Nor does a worker that runs nothing, as one in the network's wait.
        let free = Look { slots: vec![Slot { free: true, ..busy(3) }], ..look };
        assert_eq!(run(&free, 600, 1), None);
        // At the bound, two workers of a program of one, the first with another
        // put beside it.
        let bound = Look {
            ready: vec![(7, Place::Shared)],
            workers: 2,
            marks: 1,
            slots: vec![Slot { held: true, ..busy(3) }, busy(5)],
            ..Look::default()
        };
        assert_eq!(run(&bound, 600, 1), None);
        // One that stands in for a call of C is not of the bound: it gets one
        // beside it too.
        let called = Slot { in_c: true, replaced: true, ..busy(3) };
        let stands = Look { standing_in: 1, marks: 0, slots: vec![called, busy(5)], ..bound };
        assert_eq!(run(&stands, 600, 1).map(|b| b.rule), Some("held-without-beside"));
        // One put beside another holds while that one is there, or its
        // retirement owed; left alone in the place of the one in C, it does not.
        let put = |held, surplus| Look {
            surplus,
            workers: 2 + usize::from(held),
            marks: usize::from(held),
            slots: vec![called, Slot { beside: true, ..busy(5) }, Slot { held, alive: held, ..busy(7) }],
            ..stands.clone()
        };
        assert_eq!(run(&put(true, 0), 600, 1), None);
        assert_eq!(run(&put(false, 0), 600, 1).map(|b| b.rule), Some("held-without-beside"));
    }

    /// The chain: workers put beside ones put beside, past twice the number.
    #[test]
    fn workers_past_twice_their_number_break_the_third_rule() {
        let look = Look { workers: 3, slots: vec![busy(1), busy(1), busy(1)], ..Look::default() };
        assert_eq!(run(&look, 5, 1).map(|b| b.rule), Some("workers-past-bound"));
        // Those standing in for C or a tool, and those owed retirement, aside:
        // one stands in, and one is beside a held one.
        let standing = Look { standing_in: 1, marks: 1, ..look };
        assert_eq!(run(&standing, 5, 1), None);
    }

    /// The third path: the monitor not looking while a task woken beside
    /// the one worker waits (workers_woken_asleep.to), by its own count of
    /// looks: asleep, with nobody to call it, or to look and late.
    #[test]
    fn the_monitor_still_beside_a_woken_task_breaks_the_fourth_rule() {
        let look = Look {
            ready: vec![(7, Place::Next(0))],
            workers: 1,
            monitor_looks: 9,
            slots: vec![Slot { held: true, ..busy(3) }],
            monitor_asleep: true,
            ..Look::default()
        };
        assert_eq!(run_still(&look, 600, 1).map(|b| b.rule), Some("monitor-still"));
        assert_eq!(run_still(&look, 400, 1), None);
        for look in [Look { monitor_asleep: false, ..look.clone() }, Look { monitor_past: true, ..look.clone() }] {
            assert_eq!(run_still(&look, 4999, 1), None, "{look:?}");
            assert_eq!(run_still(&look, 5000, 1).map(|b| b.rule), Some("late-monitor"), "{look:?}");
        }
        // A monitor that looks breaks nothing.
        assert_eq!(run(&look, 2000, 1), None);
    }

    /// What waits for the monitor to act waits for longer while the system
    /// runs its thread late, and no longer when it looks and does nothing,
    /// or sleeps and nobody called it.
    #[test]
    fn a_monitor_run_late_has_a_limit_of_its_own() {
        // The first look that breaks a rule, the monitor having looked
        // `looked(at)` times by the look `at`.
        let first = |look: &Look, looked: &dyn Fn(u64) -> u64| {
            let mut watch = Watch::default();
            (1..=6000).find_map(|at| {
                judge(&mut watch, &Look { monitor_looks: looked(at), ..look.clone() }, 2, &name)
                    .map(|broken| (at, broken.rule))
            })
        };
        let held = Look {
            ready: vec![(7, Place::Shared)],
            workers: 2,
            slots: vec![busy(3), Slot { held: true, ..busy(5) }],
            ..Look::default()
        };
        let in_c = Look { slots: vec![Slot { in_c: true, c_calls: 4, ..busy(3) }], ..held.clone() };
        // Only the monitor calls the worker asleep for a task woken beside
        // one that computes, as those wakes are rationed (`schedule_owing`).
        let near = Look { ready: vec![(7, Place::Next(0))], idle: 1, slots: vec![busy(3)], ..held.clone() };
        for (look, lost, late) in [
            (held, "held-without-beside", "late-without-beside"),
            (in_c, "held-in-c", "late-in-c"),
            (near, "ready-while-idle", "late-while-idle"),
        ] {
            // Awake and doing nothing, whether it looks at each look of the
            // checker's or now and then.
            assert_eq!(first(&look, &|at| at), Some((500, lost)));
            assert_eq!(first(&look, &|at| at / 40), Some((500, lost)));
            // Asleep, with nobody to call it.
            assert_eq!(first(&Look { monitor_asleep: true, ..look.clone() }, &|_| 0), Some((500, lost)));
            // Late for ever, and late for 900 looks, from which it has the
            // time to act that it had.
            assert_eq!(first(&look, &|_| 0), Some((5000, late)));
            assert_eq!(first(&look, &|at| at.saturating_sub(900)), Some((1400, lost)));
            // Late now and then, the 500 begin again each time, and the 5,000
            // are of all the time it lasts: late for 60 looks of every 400.
            let at_times = |at: u64| at / 400 * 340 + (at % 400).min(340);
            assert_eq!(first(&look, &at_times), Some((5000, late)));
            // It has its thread from the system: with none it breaks no word.
            // It needs none to call the one asleep.
            let refused = first(&Look { refused: true, ..look.clone() }, &|at| at);
            assert_eq!(refused, (look.idle > 0).then_some((500, lost)));
            let past = Look { monitor_asleep: true, monitor_past: true, ..look };
            assert_eq!(first(&past, &|_| 0), Some((5000, late)));
        }
        // A timer waits for the monitor though a worker sleeps, as nobody else
        // sleeps until it: late if that was to wake for it, and lost if not.
        let timer = Look { due: Some(Instant::now()), idle: 1, workers: 2, monitor_asleep: true, ..Look::default() };
        assert_eq!(first(&timer, &|_| 0), Some((500, "ready-while-idle")));
        let kept = Look { kept: true, monitor_past: true, ..timer };
        assert_eq!(first(&kept, &|_| 0), Some((5000, "late-while-idle")));
        // A task in the queue every worker takes from, or started by a
        // worker's own, waits for no monitor while a worker sleeps: whoever
        // put it there calls that one.
        for place in [Place::Shared, Place::Own(0)] {
            let look = Look { ready: vec![(7, place)], idle: 1, workers: 2, ..Look::default() };
            assert_eq!(first(&look, &|_| 0), Some((500, "ready-while-idle")));
            // With none asleep and one in the network's wait, only the
            // monitor calls that one.
            let look = Look { idle: 0, polling: true, ..look };
            assert_eq!(first(&look, &|at| at), Some((500, "ready-while-idle")));
            assert_eq!(first(&look, &|_| 0), Some((5000, "late-while-idle")));
        }
        // With another ready since the same look beside its worker, the one
        // that waits for no monitor keeps its limit, whatever their order.
        for (near, far) in [(7, 9), (9, 7)] {
            let ready = vec![(near, Place::Next(0)), (far, Place::Shared)];
            let look = Look { ready, idle: 1, workers: 2, ..Look::default() };
            assert_eq!(first(&look, &|_| 0), Some((500, "ready-while-idle")));
        }
    }

    /// The fourth path: a domain marked as sought with every worker asleep,
    /// left so by two workers added in one look (workers_seeking.to).
    #[test]
    fn a_domain_sought_while_every_worker_sleeps_breaks_the_seventh_rule() {
        let look = Look { idle: 2, workers: 2, sought: vec![1], monitor_looks: 3, ..Look::default() };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "sought-while-asleep");
        assert!(broken.headline.starts_with("domain 1 has been marked as sought for 500 looks"), "{broken:?}");
        // A worker awake, or within the bound, as a seeker run late: nothing.
        assert_eq!(run(&Look { idle: 1, ..look.clone() }, 600, 2), None);
        assert_eq!(run(&look, 400, 2), None);
        // One called, or whose time came, may be the one that seeks, late.
        for look in [Look { called: 1, ..look.clone() }, Look { back: 1, ..look.clone() }] {
            assert_eq!(run(&look, 4999, 2), None, "{look:?}");
            let broken = run(&look, 5000, 2).expect("no rule broke");
            assert_eq!(broken.rule, "called-while-sought", "{look:?}");
            assert!(broken.headline.starts_with("domain 1 has been marked as sought for 5000 looks"), "{broken:?}");
        }
    }

    /// A retirement owed while every worker sleeps, or one waits for the
    /// network's events and the others sleep: nobody was woken to pay it.
    #[test]
    fn a_retirement_owed_while_every_worker_sleeps_breaks_the_ninth_rule() {
        let look = Look { idle: 3, workers: 3, surplus: 1, monitor_looks: 3, ..Look::default() };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "owed-while-asleep");
        assert!(broken.headline.starts_with("1 retirement has been owed for 500 looks"), "{broken:?}");
        let polling = Look { idle: 2, polling: true, ..look.clone() };
        assert_eq!(run(&polling, 600, 2).map(|b| b.rule), Some("owed-while-asleep"));
        // A worker awake, nothing owed, or within the bound: nothing.
        assert_eq!(run(&Look { idle: 2, ..look.clone() }, 600, 2), None);
        assert_eq!(run(&Look { surplus: 0, workers: 2, idle: 2, ..look.clone() }, 600, 2), None);
        assert_eq!(run(&look, 400, 2), None);
    }

    /// The counts a wake for tasks goes by agree with the workers asleep, at
    /// once and at every look: one left counting an added worker asleep
    /// after it woke, or a worker asleep by domain that is not, breaks the
    /// tenth rule at the first look that reads it.
    #[test]
    fn counts_astray_from_the_workers_asleep_break_the_tenth_rule() {
        let look = Look { idle: 2, workers: 2, resting_added: 1, monitor_looks: 3, ..Look::default() };
        assert_eq!(run(&look, 600, 2), None);
        let leaked = Look { added_past_rest: 1, ..look.clone() };
        let broken = run(&leaked, 1, 2).expect("no rule broke");
        assert_eq!(broken.rule, "counts-astray");
        assert!(
            broken
                .headline
                .starts_with("the queue counts 2 workers asleep and 2 by domain, and 1 added one asleep past the 1"),
            "{broken:?}"
        );
        assert_eq!(run(&Look { asleep_astray: -1, ..look.clone() }, 1, 2).map(|b| b.rule), Some("counts-astray"));
        assert_eq!(run(&Look { asleep_astray: 1, ..look.clone() }, 1, 2).map(|b| b.rule), Some("counts-astray"));
    }

    /// A retirement owed while a worker the runtime added sleeps, though
    /// the others work: the one that may pay it was not woken.
    #[test]
    fn a_retirement_owed_while_an_added_worker_rests_breaks_the_ninth_rule() {
        let look = Look { idle: 1, workers: 3, surplus: 1, resting_added: 1, monitor_looks: 3, ..Look::default() };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "owed-while-asleep");
        assert!(
            broken.headline.contains("while a worker the runtime added, one of those that retire, slept"),
            "{broken:?}"
        );
        let report = report_text(&broken, &look, &name);
        assert!(report.contains(", 1 added at rest, 1 retirement owed,"), "{report}");
        // The added ones awake, nothing owed, or within the bound: nothing.
        assert_eq!(run(&Look { resting_added: 0, ..look.clone() }, 600, 2), None);
        // Nor one back from the network's wait that has not taken the lock
        // again, which the count holds as at rest a step longer.
        assert_eq!(run(&Look { idle: 0, ..look.clone() }, 600, 2), None);
        assert_eq!(run(&Look { surplus: 0, workers: 2, ..look.clone() }, 600, 2), None);
        assert_eq!(run(&look, 400, 2), None);
    }

    /// An added worker called to pay it, or whose end passed, may be late: it
    /// has the limit of a called worker, and words of its own. A given one
    /// called pays nothing, and leaves the limit as it is.
    #[test]
    fn an_added_worker_called_to_retire_has_a_limit_of_its_own() {
        let look = Look { idle: 2, workers: 3, surplus: 1, resting_added: 1, monitor_looks: 3, ..Look::default() };
        for look in
            [Look { called: 1, added_called: true, ..look.clone() }, Look { back: 1, added_back: true, ..look.clone() }]
        {
            assert_eq!(run(&look, 900, 2), None, "{look:?}");
            assert_eq!(run(&look, 4999, 2), None, "{look:?}");
            let broken = run(&look, 5000, 2).expect("no rule broke");
            assert_eq!(broken.rule, "called-while-owed", "{look:?}");
            assert!(broken.headline.starts_with("1 retirement has been owed for 5000 looks"), "{broken:?}");
            assert!(broken.headline.contains(": one was called to pay it, or its time came: "), "{broken:?}");
        }
        assert_eq!(run(&Look { called: 1, ..look }, 600, 2).map(|b| b.rule), Some("owed-while-asleep"));
    }

    /// A task that moves, as two tasks that hand work to each other, never
    /// stays ready long enough, however long it is watched.
    #[test]
    fn tasks_that_come_and_go_break_nothing() {
        let mut watch = Watch::default();
        for at in 0..2000 {
            let look = Look {
                ready: vec![(at % 2, Place::Next(0))],
                idle: 1,
                workers: 2,
                monitor_asleep: true,
                slots: vec![busy(at as u64), Slot { alive: true, ..Slot::default() }],
                ..Look::default()
            };
            assert_eq!(judge(&mut watch, &look, 2, &name), None, "at look {at}");
        }
    }

    /// The report of P0020 says the rule's headline and, under it, each
    /// worker, each ready task where it waits, the workers' counts, the
    /// monitor and the timers, in the words `why` will use.
    #[test]
    fn the_report_of_p0020_says_whose_fault_and_the_state_under_it() {
        let look = Look {
            ready: vec![(7, Place::Next(0))],
            idle: 1,
            workers: 2,
            slots: vec![busy(3), Slot { alive: true, ..Slot::default() }],
            ..Look::default()
        };
        let broken = run(&look, 600, 2).expect("no rule broke");
        let report = report_text(&broken, &look, &name);
        let expected = [
            "panic[P0020]: scheduler-rule: task 7 has been ready for 500 looks beside worker 0, woken by the task it runs, while a worker has slept for 500 looks: a wake the scheduler lost, not the program's (16.14)",
            "worker 0: 3 tasks started",
            "worker 1: 0 tasks started",
            "ready: task 7 beside worker 0, woken by the task it runs",
            "workers: 2 started, 1 asleep, none told to look, none called and not back, 0 added at rest, 0 retirements owed, 0 standing in, 0 beside a held one",
            "monitor: watching",
            "timers: none due",
        ];
        assert_eq!(report.lines().collect::<Vec<_>>(), expected);
    }

    /// Each worker's line says whether it runs a task, whether it is marked
    /// held, and whether the monitor started it beside a held one.
    #[test]
    fn the_report_of_p0020_says_what_each_worker_runs_and_is_marked() {
        let look = Look {
            ready: vec![(7, Place::Next(0))],
            idle: 1,
            workers: 4,
            slots: vec![
                Slot { held: true, ..busy(3) },
                Slot { held: true, free: true, ..busy(2) },
                Slot { free: true, beside: true, ..busy(1) },
                busy(4),
            ],
            ..Look::default()
        };
        let broken = run(&look, 600, 2).expect("no rule broke");
        let report = report_text(&broken, &look, &name);
        assert!(report.contains("\nworker 0: 3 tasks started, one beside it\n"), "{report}");
        assert!(report.contains("\nworker 1: 2 tasks started, marked held though it runs nothing\n"), "{report}");
        assert!(report.contains("\nworker 2: 1 task started, runs nothing, started beside a held one\n"), "{report}");
        assert!(report.contains("\nworker 3: 4 tasks started\n"), "{report}");
    }

    /// The report says who keeps a due timer, how many workers a wake was
    /// sent to that are not back, and which thread left the workers.
    #[test]
    fn the_report_of_p0020_says_who_was_called_who_keeps_the_timer_and_who_left() {
        let look = Look {
            due: Some(Instant::now()),
            idle: 1,
            workers: 2,
            slots: vec![Slot { left: true, ..Slot::default() }, busy(3), Slot::default()],
            ..Look::default()
        };
        let broken = run(&look, 600, 2).expect("no rule broke");
        let report = report_text(&broken, &look, &name);
        let expected = [
            "worker 0: 0 tasks started, left as the program ended",
            "worker 1: 3 tasks started",
            "workers: 2 started, 1 asleep, none told to look, none called and not back, 0 added at rest, 0 retirements owed, 0 standing in, 0 beside a held one",
            "monitor: watching",
            "timers: one due, which the monitor does not wake for",
        ];
        assert_eq!(report.lines().skip(1).collect::<Vec<_>>(), expected);
        let called = Look { kept: true, called: 1, polling: true, poller_called: true, ..look };
        let report = report_text(&broken, &called, &name);
        assert!(report.contains(", 2 called and not back,"), "{report}");
        assert!(report.ends_with("\ntimers: one due, which the monitor was to wake for"), "{report}");
    }

    /// Output that waits while every worker rests has a limit, longer once
    /// one was called to look or while the monitor, which calls one for what
    /// a thread of C printed, is late.
    #[test]
    fn output_left_while_every_worker_rests_breaks_the_eleventh_rule() {
        let look = Look { unseen: true, idle: 2, workers: 2, ..Look::default() };
        let broken = run(&look, 600, 2).expect("no rule broke");
        assert_eq!(broken.rule, "output-while-idle");
        assert!(broken.headline.starts_with("what the program printed has waited for 500 looks"), "{broken:?}");
        assert_eq!(run(&look, 499, 2), None);
        assert_eq!(run(&Look { unseen: false, ..look.clone() }, 6000, 2), None);
        let called = Look { called: 1, ..look.clone() };
        assert_eq!(run(&called, 4999, 2), None);
        assert_eq!(run(&called, 5000, 2).map(|b| b.rule), Some("called-while-output"));
        // The monitor's first looks without one of its own are its nap.
        assert_eq!(run_still(&look, 549, 2).map(|b| b.rule), None);
        assert_eq!(run_still(&look, 5000, 2).map(|b| b.rule), Some("called-while-output"));
        // One asleep, with nobody to call it, is not late.
        let asleep = Look { monitor_asleep: true, ..look };
        assert_eq!(run_still(&asleep, 600, 2).map(|b| b.rule), Some("output-while-idle"));
    }

    /// One worker left, one task started and one retirement owed are said
    /// in the singular.
    #[test]
    fn the_report_of_p0020_says_one_in_the_singular() {
        let look = Look { idle: 2, workers: 2, surplus: 1, slots: vec![busy(1)], monitor_looks: 3, ..Look::default() };
        let broken = run(&look, 600, 2).expect("no rule broke");
        let report = report_text(&broken, &look, &name);
        assert!(report.contains(": the program has 1 worker once"), "{report}");
        assert!(report.contains("\nworker 0: 1 task started\n"), "{report}");
        assert!(report.contains(", 1 retirement owed,"), "{report}");
    }

    /// A worker held in one call of C while others wait and none sleeps,
    /// and nothing put in its place: the monitor's oldest remedy undone.
    #[test]
    fn a_worker_held_in_c_with_none_in_its_place_breaks_the_fifth_rule() {
        let calling = Slot { in_c: true, c_calls: 4, ..busy(3) };
        let look = Look { ready: vec![(7, Place::Shared)], workers: 1, slots: vec![calling], ..Look::default() };
        let broken = run(&look, 600, 1).expect("no rule broke");
        assert_eq!(broken.rule, "held-in-c");
        assert!(broken.headline.starts_with("worker 0 has been in one call of C for 500 looks"), "{broken:?}");
        // With another in its place, or a worker asleep, it holds.
        let replaced = Look { slots: vec![Slot { replaced: true, ..calling }], ..look.clone() };
        assert_eq!(run(&replaced, 600, 1), None);
        // A worker that took the slot since, its first call counting as many
        // calls as the last one's, is watched from that call.
        let mut watch = Watch::default();
        let (last, taken) = (Slot { c_calls: 1, ..calling }, Slot { c_calls: 1, turns: 4, ..calling });
        let broken = (0..800).find_map(|at| {
            let slots = vec![if at < 400 { last } else { taken }];
            judge(&mut watch, &Look { monitor_looks: at, slots, ..look.clone() }, 1, &name)
        });
        assert_eq!(broken, None);
        let asleep = Look {
            idle: 1,
            told: true,
            workers: 2,
            slots: vec![calling, Slot { alive: true, ..Slot::default() }],
            ..look
        };
        assert_ne!(run(&asleep, 600, 1).map(|b| b.rule), Some("held-in-c"));
    }

    /// The workers fewer than their number, those owed retirement counted
    /// as gone; one being started counts already.
    #[test]
    fn workers_fewer_than_their_number_break_the_sixth_rule() {
        let look = Look { workers: 4, surplus: 2, slots: vec![busy(1), busy(1), busy(1), busy(1)], ..Look::default() };
        let broken = run(&look, 5, 3).expect("no rule broke");
        assert_eq!(broken.rule, "workers-below-number");
        assert!(
            broken
                .headline
                .starts_with("the program has 2 workers once those owed retirement retire, where it was given 3")
        );
        let owed = Look { surplus: 1, ..look };
        assert_eq!(run(&owed, 5, 3), None);
    }

    /// More workers than their number for good, those owed retirement, those
    /// standing in and those beside a held one aside: a retirement lost, as
    /// a mark let go with nothing owed, or one left on a worker that runs
    /// nothing, which is not counted.
    #[test]
    fn workers_past_their_number_for_good_break_the_eighth_rule() {
        let look = Look { workers: 3, slots: vec![busy(1), busy(1), busy(1)], ..Look::default() };
        let broken = run(&look, 5, 2).expect("no rule broke");
        assert_eq!(broken.rule, "workers-above-number");
        assert!(broken.headline.starts_with("the program has 3 workers once those owed retirement retire, besides"));
        // One owed retirement, standing in or beside a held one: none past.
        for (surplus, standing_in, marks) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            let counted = Look { surplus, standing_in, marks, ..look.clone() };
            assert_eq!(run(&counted, 5, 2), None);
        }
        // One look past, as a worker starts or retires, is no rule broken.
        assert_eq!(run(&look, 1, 2), None);
    }

    /// Set as the program is about to end, whether a test has its report wait for
    /// that, and whether one does.
    pub(super) static ENDS: AtomicBool = AtomicBool::new(false);
    static WAITS_FOR_END: AtomicBool = AtomicBool::new(false);
    static HELD: AtomicBool = AtomicBool::new(false);

    /// A report that began, held until the program is about to end in the test that
    /// asks for it. In any other it ends a program that would not end.
    pub(super) fn until_the_program_ends() {
        if WAITS_FOR_END.load(Ordering::SeqCst) {
            HELD.store(true, Ordering::SeqCst);
            until("the program to end", &ENDS);
        }
    }

    fn until(what: &str, flag: &AtomicBool) {
        let since = Instant::now();
        while !flag.load(Ordering::SeqCst) {
            assert!(since.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::yield_now();
        }
    }

    /// A program that ends by itself with 0 while the report of a broken rule
    /// is being written ends with the report's status, once it is written: it
    /// ended with its own, and a case that reads only that was green.
    #[test]
    fn a_program_that_ends_during_a_report_ends_with_it() {
        let path = "tasks::checker::tests::a_program_that_ends_during_a_report_ends_with_it";
        let read = |status: std::process::ExitStatus, _: &str, err: &str| {
            assert_eq!(status.code(), Some(crate::PANIC_EXIT_CODE), "{err}");
            assert!(err.contains("panic[P0020]: scheduler-rule: a rule broken by the test"), "{err}");
        };
        if !crate::alone_in_process(path, read) {
            return;
        }
        WAITS_FOR_END.store(true, Ordering::SeqCst);
        std::thread::spawn(|| {
            let headline = "a rule broken by the test".to_string();
            report(&Broken { rule: "ready-while-idle", headline }, &Look::default())
        });
        until("the report to begin", &HELD);
        super::super::leave(0, super::super::Leaves::Ended)
    }
}
