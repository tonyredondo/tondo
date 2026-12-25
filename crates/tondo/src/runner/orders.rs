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
}

/// What a task did from when it ran until it gave way.
#[derive(Default)]
struct Step {
    task: u64,
    /// The choice that gave it its turn, if there was one.
    choice: Option<usize>,
    touched: Vec<u64>,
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
}

impl Did {
    pub(super) fn choices(&self) -> usize {
        self.choices.len()
    }
}

pub(super) fn read(written: &str) -> Did {
    let (mut choices, mut steps, mut cut) = (Vec::new(), Vec::<Step>::new(), false);
    let mut choice = None;
    for line in written.lines() {
        let mut words = line.split(' ');
        let word = words.next().unwrap_or_default();
        let mut number = || words.next().and_then(|text| text.parse::<u64>().ok());
        match word {
            "d" => {
                let (Some(made), Some(count)) = (number(), number()) else { continue };
                let tasks: Vec<u64> =
                    words.next().unwrap_or_default().split(',').filter_map(|task| task.parse().ok()).collect();
                choice = (!tasks.is_empty()).then_some(choices.len());
                choices.push(Choice { made: made as u32, count: count as u32, tasks });
            }
            "s" => {
                let Some(task) = number() else { continue };
                // Each of its steps sees whether it was cancelled.
                steps.push(Step { task, choice: choice.take(), touched: vec![task], ..Step::default() });
            }
            "t" => {
                if let (Some(object), Some(step)) = (number(), steps.last_mut()) {
                    step.touched.push(object);
                }
            }
            "h" => {
                if let (Some(object), Some(step)) = (number(), steps.last_mut()) {
                    step.after.push(object);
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
            "e" => cut = true,
            _ => {}
        }
    }
    Did { choices, steps, cut }
}

/// The order this run is one of: which step of which task came before which
/// in what they touched, and what the other choices took. Runs that agree on
/// that are the same order, whatever came first of what shares nothing.
pub(super) fn class(Did { choices, steps, .. }: &Did) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut count: HashMap<u64, u32> = HashMap::new();
    let mut last: HashMap<u64, (u64, u32)> = HashMap::new();
    let mut edges = Vec::new();
    let mut carried: HashMap<u64, Vec<u64>> = HashMap::new();
    for step in steps {
        let number = count.entry(step.task).or_default();
        *number += 1;
        let here = (step.task, *number);
        let waited = carried.remove(&step.task).unwrap_or_default();
        let touched: Vec<u64> = step.touched.iter().chain(&waited).copied().collect();
        for object in &touched {
            if let Some(&before) = last.get(object).filter(|before| before.0 != step.task) {
                edges.push((before, here));
            }
            last.insert(*object, here);
        }
        if step.waits {
            carried.insert(step.task, touched);
        }
    }
    edges.sort_unstable();
    edges.dedup();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    edges.hash(&mut hasher);
    count.iter().collect::<std::collections::BTreeMap<_, _>>().hash(&mut hasher);
    choices.iter().filter(|choice| choice.tasks.is_empty()).for_each(|choice| choice.made.hash(&mut hasher));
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
        if every || choice.tasks.is_empty() {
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
    let mut last: HashMap<u64, usize> = HashMap::new();
    let mut carried: HashMap<u64, (Vec<u64>, Vec<u64>)> = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        let mut clock = clocks.remove(&step.task).unwrap_or_default();
        clock.insert(step.task, index);
        let (waited, waited_after) = carried.remove(&step.task).unwrap_or_default();
        let touched: Vec<u64> = step.touched.iter().chain(&waited).copied().collect();
        let after: Vec<u64> = step.after.iter().chain(&waited_after).copied().collect();
        for at in after.iter().filter_map(|object| last.get(object)) {
            learn(&mut clock, &known[*at]);
        }
        let mut before: Vec<usize> = touched.iter().filter_map(|object| last.get(object).copied()).collect();
        before.retain(|&at| steps[at].task != step.task);
        before.sort_unstable();
        before.dedup();
        for &at in &before {
            let task = steps[at].task;
            if clock.get(&task).is_none_or(|&seen| seen < at) {
                // Turned around: what does not need the earlier step goes
                // first, up to this one.
                if let Some(choice) = steps[at].choice {
                    let after = |between: usize| known[between].get(&task).is_some_and(|&seen| seen >= at);
                    let tasks = (at + 1..index).filter(|&between| !after(between)).map(|between| steps[between].task);
                    find(choice, None, tasks.chain([step.task]).collect())?;
                }
            }
        }
        for &at in &before {
            learn(&mut clock, &known[at]);
        }
        for object in &touched {
            last.insert(*object, index);
        }
        for started in &step.started {
            clocks.insert(*started, clock.clone());
        }
        if step.waits {
            carried.insert(step.task, (touched, after));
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
