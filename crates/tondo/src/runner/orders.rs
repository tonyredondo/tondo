//! Which orders of a test differ from one that ran (testing 8.10): two steps
//! of different tasks can only change what comes of them if they touch the
//! same thing, so a run says what each step touched and only the orders that
//! turn such a pair around are worth running. This is the dynamic partial
//! order reduction of Flanagan and Godefroid.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::rc::Rc;

/// A choice of the run: what it took, among how many, and which tasks those
/// are, with no tasks for a choice of anything else.
struct Choice {
    made: u32,
    count: u32,
    tasks: Vec<u64>,
    /// Whether time passes, which its steps say too.
    clock: bool,
}

/// What a run names all that is outside the program by.
const OUTSIDE: u64 = 0;

/// What it names its clock by, which takes a step as time passes, as a task.
const CLOCK: u64 = 2;

/// What a step touches, by its number, and what it does to each.
type Things = Vec<(u64, How)>;

/// What a step does to what it touches.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Touches,
    /// Only reads it.
    Reads,
    /// Takes a lock, waiting while it is taken.
    Takes,
    /// Lets go of a lock.
    LetsGo,
}

/// What a task did from when it ran until it gave way.
#[derive(Default)]
struct Step {
    task: u64,
    /// The task went on by itself, below C, as soon as it was woken: no choice
    /// gave it its turn, nor can one.
    by_itself: bool,
    /// The choice that gave it its turn, if there was one, and the first since
    /// the step before, which may be of whether time passed.
    choice: Option<usize>,
    first: Option<usize>,
    touched: Things,
    /// What it only comes after, which is no race whenever it comes.
    after: Vec<u64>,
    started: Vec<u64>,
    /// It ended in a wait, and what it waits for it touches again.
    waits: bool,
}

/// What a run did, by the lines it wrote (`shared::Ordered::did`).
pub(super) struct Did {
    choices: Vec<Choice>,
    steps: Vec<Step>,
    /// It did more than its memory takes, and what is not in it.
    pub(super) cut: bool,
    /// Other tasks could come inside a step of it, as in a call that reaches
    /// outside the program.
    pub(super) joined: bool,
}

impl Did {
    pub(super) fn choices(&self) -> usize {
        self.choices.len()
    }
}

pub(super) fn read(written: &str) -> Did {
    let (mut choices, mut steps, mut cut, mut joined) = (Vec::new(), Vec::<Step>::new(), false, false);
    let (mut choice, mut first) = (None, None);
    for line in written.lines() {
        let mut words = line.split(' ');
        let word = words.next().unwrap_or_default();
        let mut number = || words.next().and_then(|text| text.parse::<u64>().ok());
        match word {
            "d" | "c" => {
                let (Some(made), Some(count)) = (number(), number()) else { continue };
                let tasks: Vec<u64> =
                    words.next().unwrap_or_default().split(',').filter_map(|task| task.parse().ok()).collect();
                choice = (!tasks.is_empty()).then_some(choices.len());
                if choice.is_some() || word == "c" {
                    first = first.or(Some(choices.len()));
                }
                choices.push(Choice { made: made as u32, count: count as u32, tasks, clock: word == "c" });
            }
            "s" => {
                let Some(task) = number() else { continue };
                steps.push(Step { task, choice: choice.take(), first: first.take(), ..Step::default() });
            }
            "g" => {
                let Some(task) = number() else { continue };
                steps.push(Step { task, by_itself: true, ..Step::default() });
            }
            "t" | "r" | "l" | "u" => {
                let how = match word {
                    "r" => How::Reads,
                    "l" => How::Takes,
                    "u" => How::LetsGo,
                    _ => How::Touches,
                };
                if let (Some(object), Some(step)) = (number(), steps.last_mut()) {
                    joined |= object == OUTSIDE;
                    step.touched.push((object, how));
                }
            }
            "h" => {
                if let (Some(object), Some(step)) = (number(), steps.last_mut()) {
                    step.after.push(object);
                }
            }
            // What cut the wait came before what would have ended it, which
            // then does not only come before it.
            "x" => {
                let task = steps.last().map(|step| step.task);
                if let Some(step) = steps.iter_mut().rev().find(|step| step.waits && Some(step.task) == task) {
                    let locks = step.touched.iter_mut().filter(|(_, how)| *how != How::Reads);
                    locks.for_each(|(_, how)| *how = How::Touches);
                    step.touched.extend(step.after.drain(..).map(|object| (object, How::Touches)));
                }
            }
            "n" => {
                if let (Some(task), Some(step)) = (number(), steps.last_mut()) {
                    step.started.push(task);
                }
            }
            "b" => {
                if let Some(step) = steps.last_mut() {
                    step.waits = true;
                }
            }
            "m" => joined = true,
            "e" => cut = true,
            _ => {}
        }
    }
    Did { choices, steps, cut, joined }
}

/// The steps that touched one thing, of which the next one may come after.
/// Letting go of a lock comes to the same before and after another task starts
/// to wait for it, or lets go of it too: only who tries it, and does not wait,
/// sees the difference. Nor do two that read it.
#[derive(Default)]
struct Touched {
    /// The last that did more than let go of it or read it, and the last that
    /// did not wait for it.
    last: Option<usize>,
    tried: Option<usize>,
    /// Those that let go of it or read it since `last`.
    freed: Vec<usize>,
}

impl Touched {
    /// The step `at` touches it: those it comes after, and how many of them,
    /// the first ones, it could have come before.
    fn by(&mut self, how: How, at: usize) -> (Vec<usize>, usize) {
        if how == How::LetsGo {
            self.freed.push(at);
            return (self.tried.into_iter().collect(), usize::MAX);
        }
        if how == How::Reads {
            self.freed.push(at);
            return (self.last.into_iter().collect(), usize::MAX);
        }
        let freed = std::mem::take(&mut self.freed);
        let races = if how == How::Takes { self.last.iter().count() } else { usize::MAX };
        if how == How::Touches {
            self.tried = Some(at);
        }
        (self.last.replace(at).into_iter().chain(freed).collect(), races)
    }
}

/// What a step that waited touches again as it goes on: a lock, to take it,
/// and not the clock, whose timer it set.
fn again(touched: Things) -> Things {
    let how = |how| if matches!(how, How::Touches | How::Reads) { how } else { How::Takes };
    touched.into_iter().filter(|&(object, _)| object != CLOCK).map(|(object, did)| (object, how(did))).collect()
}

/// The order this run is one of: which step of which task came before which
/// in what they touched, and what the other choices took. Runs that agree on
/// that are the same order, whatever came first of what shares nothing.
pub(super) fn class(Did { choices, steps, .. }: &Did) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut count: HashMap<u64, u32> = HashMap::new();
    let mut names: Vec<(u64, u32)> = Vec::new();
    let mut objects: HashMap<u64, Touched> = HashMap::new();
    let mut edges = Vec::new();
    let mut carried: HashMap<u64, Things> = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        let number = count.entry(step.task).or_default();
        *number += 1;
        let here = (step.task, *number);
        names.push(here);
        let waited = carried.remove(&step.task).unwrap_or_default();
        let touched: Things = step.touched.iter().copied().chain(waited).collect();
        for &(object, how) in &touched {
            let (before, _) = objects.entry(object).or_default().by(how, index);
            edges.extend(before.iter().map(|&at| (names[at], here)).filter(|(before, _)| before.0 != step.task));
        }
        if step.waits {
            carried.insert(step.task, again(touched));
        }
    }
    edges.sort_unstable();
    edges.dedup();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    edges.hash(&mut hasher);
    count.iter().collect::<std::collections::BTreeMap<_, _>>().hash(&mut hasher);
    let apart = choices.iter().filter(|choice| choice.tasks.is_empty() && !choice.clock);
    apart.for_each(|choice| choice.made.hash(&mut hasher));
    hasher.finish()
}

/// What a task knows came before it: of each task, the last step.
type Clock = HashMap<u64, usize>;

fn learn(clock: &mut Clock, known: &Clock) {
    for (&task, &seen) in known {
        let mine = clock.entry(task).or_insert(seen);
        *mine = seen.max(*mine);
    }
}

/// An order to run: the first choices of a run, another in the place of the
/// next, and then the tasks to run. It holds that run's choices with the other
/// orders found in it, as a copy for each would take the square of its length.
pub(super) struct Order {
    run: Rc<[u32]>,
    at: usize,
    other: Option<u32>,
    next: Vec<u64>,
}

/// What an order is told from the others by, in place of its choices.
pub(super) type Key = u128;

/// The key of what has the key `before` and then `one`.
fn then(before: Key, one: u64) -> Key {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let half = |which: u8| {
        let mut hasher = DefaultHasher::new();
        (which, before, one).hash(&mut hasher);
        Key::from(hasher.finish())
    };
    half(0) << 64 | half(1)
}

impl Order {
    /// The order of `choices` alone.
    pub(super) fn of(choices: Vec<u32>) -> (Self, Key) {
        let key = choices.iter().fold(0, |key, &choice| then(key, choice.into()));
        (Self { at: choices.len(), run: choices.into(), other: None, next: Vec::new() }, key)
    }

    /// How many choices it gives.
    pub(super) fn given(&self) -> usize {
        self.at + usize::from(self.other.is_some())
    }

    /// As the runtime takes it.
    pub(super) fn text(&self) -> String {
        let choices: Vec<u32> = self.run[..self.at].iter().copied().chain(self.other).collect();
        let next: Vec<String> = self.next.iter().map(u64::to_string).collect();
        format!("{}/{}", dotted(&choices), next.join("."))
    }
}

/// Gives `found` the orders worth running after a run that did `did` and was
/// given its first `given` choices, until it wants no more; with `every`, each
/// order there is past those.
pub(super) fn others(
    did: &Did,
    every: bool,
    given: usize,
    mut found: impl FnMut(Order, Key) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Did { choices, steps, .. } = did;
    let run: Rc<[u32]> = choices.iter().map(|choice| choice.made).collect();
    // The key of the choices before each, and how many are left of them
    // without the zeros at their end, which a run makes by itself.
    let (mut keys, mut ends) = (vec![0], vec![0]);
    for (at, &made) in run.iter().enumerate() {
        keys.push(then(keys[at], made.into()));
        ends.push(if made == 0 { ends[at] } else { at + 1 });
    }
    let mut find = |at: usize, other: Option<u32>, next: Vec<u64>| {
        let (at, other) = match other {
            Some(0) | None if next.is_empty() => (ends[at], None),
            other => (at, other),
        };
        let mut key = other.map_or(keys[at], |other| then(keys[at], other.into()));
        if !next.is_empty() {
            key = next.iter().fold(then(key, u64::MAX), |key, &task| then(key, task));
        }
        found(Order { run: run.clone(), at, other, next }, key)
    };
    // A choice of what no step says anything about has no way to be reduced.
    for (at, choice) in choices.iter().enumerate().skip(if every { given } else { 0 }) {
        if every || (choice.tasks.is_empty() && !choice.clock) {
            for made in (0..choice.count).filter(|&made| made != choice.made) {
                find(at, Some(made), Vec::new())?;
            }
        }
    }
    if every {
        return ControlFlow::Continue(());
    }
    let mut clocks: HashMap<u64, Clock> = HashMap::new();
    let mut known: Vec<Clock> = Vec::new();
    let mut objects: HashMap<u64, Touched> = HashMap::new();
    let mut carried: HashMap<u64, (Things, Vec<u64>)> = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        let mut clock = clocks.remove(&step.task).unwrap_or_default();
        clock.insert(step.task, index);
        let (waited, waited_after) = carried.remove(&step.task).unwrap_or_default();
        let touched: Things = step.touched.iter().copied().chain(waited).collect();
        let after: Vec<u64> = step.after.iter().chain(&waited_after).copied().collect();
        for at in after.iter().filter_map(|object| objects.get(object)?.last) {
            learn(&mut clock, &known[at]);
        }
        let (mut before, mut behind): (Vec<usize>, Vec<usize>) = Default::default();
        for &(object, how) in &touched {
            let (mut comes, races) = objects.entry(object).or_default().by(how, index);
            comes.retain(|&at| at != index);
            before.extend(comes.iter().take(races));
            behind.extend(comes);
        }
        before.retain(|&at| steps[at].task != step.task);
        before.sort_unstable();
        before.dedup();
        for &at in &before {
            // One that went on by itself does so wherever the one before it
            // comes, so that one is turned around in its place.
            let from = (0..=at).rev().find(|&at| !steps[at].by_itself).unwrap_or(at);
            let needs = |clock: &Clock, at: usize| clock.get(&steps[at].task).is_some_and(|&seen| seen >= at);
            if !needs(&clock, at) && !needs(&clock, from) {
                // Turned around: what does not need the earlier step goes
                // first, up to this one.
                if let Some(choice) = steps[from].first {
                    let first = |&between: &usize| {
                        !steps[between].by_itself
                            && (between == index || !needs(&known[between], at) && !needs(&known[between], from))
                    };
                    let tasks: Vec<u64> = (from + 1..=index).filter(first).map(|between| steps[between].task).collect();
                    if !tasks.is_empty() {
                        find(choice, None, tasks)?;
                    }
                }
            }
        }
        for at in behind {
            learn(&mut clock, &known[at]);
        }
        for started in &step.started {
            learn(clocks.entry(*started).or_default(), &clock);
        }
        if step.waits {
            carried.insert(step.task, (again(touched), after));
        }
        known.push(clock.clone());
        clocks.insert(step.task, clock);
    }
    // A task that could run and never did: nothing says what it would touch.
    let mut ran = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        ran.insert(step.task, index);
    }
    for (index, step) in steps.iter().enumerate() {
        let Some(at) = step.choice else { continue };
        for (position, task) in choices[at].tasks.iter().enumerate() {
            if ran.get(task).is_none_or(|&last| last < index) {
                find(at, Some(position as u32), Vec::new())?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// The choices a run made, to give it again.
pub(super) fn path(did: &Did) -> Vec<u32> {
    did.choices.iter().map(|choice| choice.made).collect()
}

/// Choices as `--schedules at:` and the runtime take them: dotted, and a
/// choice made many times in a row as `0*1000`, since a long run makes
/// millions.
pub(super) fn dotted(choices: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut at = 0;
    while at < choices.len() {
        let same = choices[at..].iter().take_while(|&&choice| choice == choices[at]).count();
        parts.push(if same > 2 { format!("{}*{same}", choices[at]) } else { choices[at].to_string() });
        if same <= 2 {
            parts.extend(std::iter::repeat_n(choices[at].to_string(), same - 1));
        }
        at += same;
    }
    parts.join(".")
}

/// The choices `dotted` writes.
pub(super) fn undotted(text: &str) -> Vec<u32> {
    let each = text.split('.').filter_map(|part| {
        let (choice, times) = part.split_once('*').unwrap_or((part, "1"));
        Some(std::iter::repeat_n(choice.parse().ok()?, times.parse().ok()?))
    });
    each.flatten().collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn choices_made_many_times_in_a_row_are_written_once() {
        let choices = [0, 0, 0, 0, 1, 2, 2, 0];
        assert_eq!(super::dotted(&choices), "0*4.1.2.2.0");
        assert_eq!(super::undotted("0*4.1.2.2.0"), choices);
        assert_eq!(super::undotted(&super::dotted(&[3; 2_000_000])).len(), 2_000_000);
    }
}
