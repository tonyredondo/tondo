//! What a dump shows of the scheduler (toolchain 7.15): where each ready
//! task waits, what each worker runs, and the monitor, from the look the
//! checker takes (`checker::looked`); and, for a dump on demand, the tasks
//! that stayed ready through its looks while a worker slept or waited for
//! the network's events.

use super::checker::{Look, Place, looked};
use super::*;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Looks a dump on demand takes, a millisecond apart, before it says that a
/// task ready while a worker sleeps or waits for the network's events is a
/// wake the scheduler lost: its own unit, as the checker's, and not another
/// thread's time.
pub(crate) const LOST_LOOKS: u64 = 100;

/// Where a ready task waits, as a dump says it.
pub(crate) struct Ready {
    pub(crate) place: &'static str,
    pub(crate) worker: Option<usize>,
    /// Since it was put beside its worker.
    pub(crate) waited_ms: Option<u64>,
    /// Since no other worker has taken from its worker's queue: since the
    /// queue filled from empty, or since another worker last took from it.
    pub(crate) untaken_ms: Option<u64>,
    /// Looks in a row it stayed ready where it was while a worker slept or
    /// waited for the network's events.
    pub(crate) unmoved_looks: Option<u64>,
}

impl Ready {
    /// As JSON, with the fields it has.
    pub(crate) fn json(&self) -> String {
        let field = |name: &str, value: Option<u64>| value.map_or(String::new(), |v| format!(",\"{name}\":{v}"));
        format!(
            "{{\"in\":\"{}\"{}{}{}{}}}",
            self.place,
            field("worker", self.worker.map(|w| w as u64)),
            field("waited_ms", self.waited_ms),
            field("untaken_ms", self.untaken_ms),
            field("unmoved_looks", self.unmoved_looks)
        )
    }
}

/// What the checker counted of the ready tasks when it broke its rule of a
/// task ready while a worker sleeps or waits for the network's events, for
/// the dump of its panic.
static JUDGED: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

pub(super) fn judged(looks: Vec<(usize, u64)>) {
    *JUDGED.lock().unwrap_or_else(|e| e.into_inner()) = looks;
}

/// The tasks a look finds ready while a worker sleeps or waits for the
/// network's events, as the checker's first rule counts them, and where.
fn idle_ready(look: &Look) -> Vec<(usize, Place)> {
    if look.idle == 0 && !look.polling { Vec::new() } else { look.ready.clone() }
}

/// The tasks ready while a worker sleeps or waits for the network's
/// events, and through how many looks in a row of `LOST_LOOKS`, a
/// millisecond apart, each stayed so where it was: for a dump on demand,
/// from a thread of its own, before the world stops.
pub(crate) fn unmoved_looks() -> Vec<(usize, u64)> {
    let mut counted: Vec<(usize, Place, u64)> =
        idle_ready(&looked()).into_iter().map(|(task, place)| (task, place, 1)).collect();
    for look in 1..LOST_LOOKS {
        if !counted.iter().any(|&(.., looks)| looks == look) {
            break;
        }
        // The pace of looking, not a wait for something to happen.
        std::thread::sleep(Duration::from_millis(1));
        let now = idle_ready(&looked());
        for (task, place, looks) in counted.iter_mut().filter(|(.., looks)| *looks == look) {
            if now.contains(&(*task, *place)) {
                *looks += 1;
            }
        }
    }
    counted.into_iter().map(|(task, _, looks)| (task, looks)).collect()
}

/// The tasks in a queue that never ran, by number, and whether no worker takes
/// one while a debugger holds those that run (`Look::none_comes`).
pub(crate) fn unbegun() -> (std::collections::BTreeSet<u64>, bool) {
    let look = looked();
    let ready: std::collections::BTreeSet<usize> = look.ready.iter().map(|&(task, _)| task).collect();
    // While the set is locked no task in it is freed.
    let alive = tasks();
    let queued = alive.iter().filter(|&task| ready.contains(task));
    // One that ran keeps the stack it began on.
    let never_ran = queued.map(|&task| unsafe { &*(task as *const Task) }).filter(|task| task.stack.is_none());
    // In an order of the tasks, the one held keeps the turn (`turn`).
    let none_comes = exploring().is_some() || look.none_comes(2 * crate::config::workers());
    (never_ran.map(|task| task.id).collect(), none_comes)
}

/// The scheduler as a dump shows it, while the world stands: each ready
/// task's place by its number, with the times its slot keeps when `timed`
/// and the looks of `unmoved`, or of the checker at its panic; and the
/// `scheduler` object, of the workers, each with the task of `shots` found
/// running on it, the slots marked, a retired worker's among them, and the
/// monitor. A worker that has taken a task and not run it yet, as one that
/// waits for the end of a stop, names none and is not `free`: the task's
/// shot says `ready`.
pub(crate) fn viewed(
    shots: &[Shot],
    timed: bool,
    unmoved: &[(usize, u64)],
    panicked: bool,
) -> (BTreeMap<u64, Ready>, String) {
    let look = looked();
    let judged = if panicked { JUDGED.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { Vec::new() };
    let now = workers::nanos();
    let ms = |since: u64| now.saturating_sub(since) / 1_000_000;
    let slots: Vec<&Next> = nexts().collect();
    // A task is read while the set holds it: one a dump that could not stop
    // the world sees may end meanwhile.
    let alive = tasks();
    let id = |task: *mut Task| alive.iter().any(|&t| t as *mut Task == task).then(|| unsafe { (*task).id });
    let mut ready = BTreeMap::new();
    for &(task, place) in &look.ready {
        let (name, worker) = match place {
            Place::Next(slot) => ("next", Some(slot)),
            Place::Own(slot) => ("own", Some(slot)),
            Place::Shared => ("shared", None),
        };
        let stamp = |pick: fn(&Next) -> u64| worker.and_then(|slot| slots.get(slot)).map(|next| ms(pick(next)));
        let waited_ms = matches!(place, Place::Next(_)).then(|| stamp(|n| n.since.load(Ordering::Relaxed))).flatten();
        let untaken_ms = matches!(place, Place::Own(_)).then(|| stamp(|n| n.waiting.load(Ordering::Relaxed))).flatten();
        let looks = unmoved.iter().chain(&judged).find(|(t, _)| *t == task).map(|&(_, looks)| looks);
        let Some(id) = id(task as *mut Task) else { continue };
        let (waited_ms, untaken_ms) = if timed { (waited_ms, untaken_ms) } else { (None, None) };
        ready.insert(id, Ready { place: name, worker, waited_ms, untaken_ms, unmoved_looks: looks });
    }
    let mut workers = Vec::new();
    for (slot, state) in look.slots.iter().enumerate().filter(|(_, state)| state.alive) {
        let runner = slots.get(slot).map_or(std::ptr::null_mut(), |next| next.runner.load(Ordering::Acquire));
        let on = |shot: &&Shot| shot.runner != 0 && shot.runner == runner as usize && shot.state != "ready";
        let task = shots.iter().find(on).map_or(String::new(), |shot| format!("\"task\":{},", shot.id));
        workers.push(format!(
            "{{\"worker\":{slot},{task}\"turns\":{},\"held\":{},\"beside\":{},\"free\":{},\"in_c\":{},\"replaced\":{}}}",
            state.turns, state.held, state.beside, state.free, state.in_c, state.replaced
        ));
    }
    // Every slot marked, of a worker alive or not: a mark on one that
    // retired is a retirement no worker will pay.
    let marked: Vec<String> =
        look.slots.iter().enumerate().filter(|(_, state)| state.held).map(|(slot, _)| slot.to_string()).collect();
    let sought: Vec<String> = look.sought.iter().map(usize::to_string).collect();
    let mut out = String::new();
    let _ = write!(
        out,
        "{{\"workers\":[{}],\"asleep\":{},\"polling\":{},\"told\":{},\"retiring\":{},\"marked\":[{}],\"standing_in\":{},\"monitor\":\"{}\",\"sought\":[{}],\"timer_due\":{}}}",
        workers.join(","),
        look.idle,
        look.polling,
        look.told,
        look.surplus,
        marked.join(","),
        look.standing_in,
        if look.monitor_asleep { "asleep" } else { "watching" },
        sought.join(","),
        look.due.is_some()
    );
    drop(alive);
    (ready, out)
}

#[cfg(test)]
mod tests {
    use super::Ready;

    fn keys(ready: &Ready) -> Vec<String> {
        let json = ready.json();
        json.trim_matches(|c| c == '{' || c == '}')
            .split(',')
            .map(|field| field.split(':').next().unwrap().trim_matches('"').to_string())
            .collect()
    }

    /// A ready task's place, by what a dump writes of each: `worker` but
    /// for the shared queue, the time of its place where it has one and
    /// the dump keeps times, and the looks where a dump on demand or the
    /// checker counted them. The tools read these names.
    #[test]
    fn a_ready_tasks_place_has_the_fields_of_its_place() {
        let place = |place, worker, waited_ms, untaken_ms, unmoved_looks| Ready {
            place,
            worker,
            waited_ms,
            untaken_ms,
            unmoved_looks,
        };
        assert_eq!(keys(&place("next", Some(2), Some(5), None, None)), ["in", "worker", "waited_ms"]);
        assert_eq!(keys(&place("own", Some(0), None, Some(7), None)), ["in", "worker", "untaken_ms"]);
        assert_eq!(keys(&place("shared", None, None, None, None)), ["in"]);
        // Under a debugger, without times; on demand, with its looks.
        assert_eq!(keys(&place("next", Some(1), None, None, None)), ["in", "worker"]);
        assert_eq!(keys(&place("shared", None, None, None, Some(100))), ["in", "unmoved_looks"]);
        assert_eq!(
            place("own", Some(3), None, Some(12), Some(4)).json(),
            r#"{"in":"own","worker":3,"untaken_ms":12,"unmoved_looks":4}"#
        );
    }
}
