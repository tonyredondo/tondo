//! The debugger of a debug build (toolchain 7.6). The compiler puts a probe
//! where each line starts, with the addresses of the function's bindings
//! and a bit for each that holds a value; while no debugger is attached a
//! probe only reads a flag. A tool attaches through the diagnostics
//! socket: it sets breakpoints, steps, and reads the bindings and stack of
//! the task that stopped. When one task stops every task stops at its next
//! probe, and they all go on together.

use super::tasks::tools;
use super::{Str, str_bytes};
use expression::{Evaluator, Expr};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

mod bindings;
mod commands;
mod expression;
mod stopping;
pub(crate) use bindings::Showing;
use bindings::*;
pub(crate) use commands::*;
pub(crate) use stopping::*;

/// Shows a value: appends it, as the debugger writes it, to a builder.
type View = super::compiled::View;

/// The table the compiler writes (`codegen::debug_table`).
#[repr(C)]
pub struct Raw {
    text: *const Str,
    glues: *const View,
    count: u64,
}

struct Binding {
    name: String,
    ty: String,
    show: View,
    /// How `set` writes into it, among the table's layouts.
    layout: usize,
    /// For a type with a `debug.View`, how it shows as it is.
    raw: Option<View>,
}

/// How `set` writes into a value (`codegen::write_layout`).
enum Layout {
    /// A number, a `Bool`, a `Char` or a `String`, by its type's name.
    Scalar(String),
    /// A record's or a tuple's fields: each one's name, offset, whether a
    /// pointer to it is there, and its layout.
    Fields(Vec<(String, usize, bool, usize)>),
    /// A plain enum: the size of its tag, and its variants.
    Plain(usize, Vec<String>),
    /// An array: the size of its elements, and their layout.
    Array(usize, usize),
    /// A `std.sync` cell, shared by every task that has it.
    Shared,
    Other,
}

struct Function {
    name: String,
    /// Whether it takes a loan of its caller's, as a `mut` or `var`
    /// parameter or a closure's environment, which it can change.
    lends: bool,
    bindings: Vec<Binding>,
    /// Where the addresses of its bindings and which of them hold values
    /// are, from its frame pointer, when the compiler said.
    offsets: Option<(isize, isize)>,
    /// The number of the code it is in, the program's or a live build's
    /// patch's, and its own there, which a frame's return address finds
    /// (`trace::numbered_at`).
    code: Option<(usize, usize)>,
}

struct Site {
    file: String,
    line: u32,
    function: usize,
    /// Its line goes on here from the code before, which a stop at the line
    /// already stopped at.
    goes_on: bool,
    /// Whether a statement of a live build starts here: the code after the
    /// probe does what it answers, as to restart the frame.
    restarts: bool,
    /// What its frame may have given away there of what it was called with,
    /// in words, in a live build; or before it moved to this code, which a
    /// reload tells.
    gone: OnceLock<String>,
}

impl Site {
    /// Whether the site is in code the toolchain wrote, the standard
    /// library's or derived, as `<std>/json.to`.
    fn generated(&self) -> bool {
        self.file.starts_with('<')
    }
}

struct Table {
    functions: Vec<Function>,
    sites: Vec<Site>,
    layouts: Vec<Layout>,
    /// Whether each site has a breakpoint, which a probe reads first.
    marked: Vec<AtomicBool>,
    /// Where each function keeps the addresses of its bindings and the bits
    /// of those that hold a value, from its frame pointer, once one of its
    /// probes ran with a debugger attached: the frames of a stack show their
    /// bindings from them.
    offsets: Vec<(AtomicIsize, AtomicIsize)>,
    /// Where the functions and the sites of each code start: the program's, and
    /// those of the patches after it.
    codes: Vec<(usize, usize)>,
}

impl Table {
    /// The function whose code a return address is in: by its code, as the
    /// closures of a function share its name, and so do the versions of one
    /// that a live build's patches changed.
    fn function_at(&self, address: usize) -> Option<usize> {
        let code = crate::trace::numbered_at(address)?;
        self.functions.iter().position(|f| f.code == Some(code))
    }
}

/// An offset not known yet.
const UNKNOWN: isize = isize::MIN;
/// The site of a task that waits, switched out at no probe.
const WAITING: usize = usize::MAX - 1;

/// The program's table, to which a live build's patches add theirs. A
/// lock taken before `STATE`, and never held while a task waits.
static TABLE: OnceLock<RwLock<Table>> = OnceLock::new();

fn table() -> Option<std::sync::RwLockReadGuard<'static, Table>> {
    TABLE.get().map(|table| table.read().unwrap_or_else(|e| e.into_inner()))
}

/// `table` for a dump, unless its lock does not come `within` that time: a
/// thread that faulted may hold it itself, as one that adds a patch's.
fn table_within(within: std::time::Duration) -> Result<Option<std::sync::RwLockReadGuard<'static, Table>>, ()> {
    let Some(table) = TABLE.get() else { return Ok(None) };
    let (waiting, mut tries) = (crate::tasks::Waiting::Until(std::time::Instant::now() + within), 0);
    loop {
        match table.try_read() {
            Ok(table) => return Ok(Some(table)),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(Some(e.into_inner())),
            Err(std::sync::TryLockError::WouldBlock) => tries += 1,
        }
        if !waiting.again(tries) {
            return Err(());
        }
    }
}

/// The table of a debug build with no function, held as by a thread that adds
/// a patch's: for a test in a process of its own, as the table stays.
#[cfg(test)]
pub(crate) fn hold_table() -> impl Sized {
    let none = || Table {
        functions: Vec::new(),
        sites: Vec::new(),
        layouts: Vec::new(),
        marked: Vec::new(),
        offsets: Vec::new(),
        codes: vec![(0, 0)],
    };
    TABLE.get_or_init(|| RwLock::new(none())).write().unwrap_or_else(|e| e.into_inner())
}

/// Whether this is a build with probes, a debug build's, which stops and
/// logs at them rather than at latent sites.
pub(crate) fn probed() -> bool {
    TABLE.get().is_some()
}
/// What each line of a file left in its frame, while a tool looks: the
/// bindings as the next line of that frame found them.
struct LineValues {
    file: String,
    /// When the tool stops looking if it does not ask again: one that went
    /// away leaves the program as it was.
    until: std::time::Instant,
    lines: BTreeMap<u32, Vec<(String, String)>>,
    /// The line each frame was at, and when each line was shown last.
    at: BTreeMap<(u64, usize), u32>,
    shown: BTreeMap<u32, std::time::Instant>,
}

static LINE_VALUES: Mutex<Option<LineValues>> = Mutex::new(None);
static VALUES_ON: AtomicBool = AtomicBool::new(false);
/// A line in a loop shows at most this often.
const VALUES_EVERY: std::time::Duration = std::time::Duration::from_millis(100);
const VALUES_FOR: std::time::Duration = std::time::Duration::from_secs(5);

/// `values <file>`: starts or goes on looking at a file of a build with
/// probes, and says what its lines left so far.
pub(crate) fn line_values_asked(file: &str) -> String {
    if !has_probes() {
        return "{\"error\":\"the values of lines need a build with probes: run it with --live\"}".to_string();
    }
    let mut looking = LINE_VALUES.lock().unwrap_or_else(|e| e.into_inner());
    let until = std::time::Instant::now() + VALUES_FOR;
    let values = looking.get_or_insert_with(|| LineValues {
        file: file.to_string(),
        until,
        lines: BTreeMap::new(),
        at: BTreeMap::new(),
        shown: BTreeMap::new(),
    });
    if values.file != file {
        values.file = file.to_string();
        values.lines.clear();
        values.at.clear();
    }
    values.until = until;
    VALUES_ON.store(true, Ordering::Relaxed);
    let lines = values.lines.iter().map(|(line, bindings)| {
        let bindings =
            bindings.iter().map(|(name, value)| format!("{{\"name\":{},\"value\":{}}}", quoted(name), quoted(value)));
        format!("\"{line}\":[{}]", bindings.collect::<Vec<_>>().join(","))
    });
    let lines = lines.collect::<Vec<_>>().join(",");
    drop(looking);
    format!("{{\"values\":{{{lines}}},\"held\":{}}}", super::live::held_json())
}

/// A frame a panic holds, for what reads its bindings.
fn held_frames(table: &Table, task: u64, probe: super::tasks::Probe) -> Vec<Frame> {
    let super::tasks::Probe { frame, site, addresses, alive } = probe;
    if let Some((addressed, living)) = table.sites.get(site).and_then(|s| table.offsets.get(s.function))
        && addressed.load(Ordering::Relaxed) == UNKNOWN
    {
        addressed.store(addresses as isize - frame as isize, Ordering::Relaxed);
        living.store(alive as isize - frame as isize, Ordering::Relaxed);
    }
    frames(
        table,
        &Stop { task, site, frame, bounds: (0, 0), addresses, alive, pc: 0, within: false, why: String::new() },
    )
}

/// The bindings of a frame a panic holds, as JSON, each with its type.
pub(crate) fn frame_bindings(task: u64, probe: super::tasks::Probe) -> String {
    let Some(table) = table() else { return String::new() };
    let frames = held_frames(&table, task, probe);
    let bindings = visible(&table, &frames, 0).into_iter();
    let shown = bindings.map(|(binding, address, _)| {
        let value = clipped(&show(binding.show, address));
        format!("{{\"name\":{},\"type\":{},\"value\":{}}}", quoted(&binding.name), quoted(&binding.ty), quoted(&value))
    });
    shown.collect::<Vec<_>>().join(",")
}

/// Where the bindings named are in a frame a panic holds.
pub(crate) fn binding_addresses(task: u64, probe: super::tasks::Probe, names: &[&str]) -> Result<Vec<u64>, String> {
    let table = table().ok_or("the program has no probes")?;
    let frames = held_frames(&table, task, probe);
    let bound = visible(&table, &frames, 0);
    let find = |name: &&str| bound.iter().find(|(b, ..)| b.name == *name).map(|(_, address, _)| *address as u64);
    names.iter().map(|name| find(name).ok_or(format!("no binding `{name}` in that frame"))).collect()
}

/// At a probe, while a tool looks: what the line this frame was at left.
fn line_values(site: usize, frame: usize, addresses: usize, alive: usize) {
    if showing() {
        return;
    }
    let Some(table) = table() else { return };
    let Some(here) = table.sites.get(site) else { return };
    let task = super::tasks::current_id();
    let now = std::time::Instant::now();
    let due = {
        let mut looking = LINE_VALUES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(values) = looking.as_mut() else { return };
        if now > values.until {
            VALUES_ON.store(false, Ordering::Relaxed);
            *looking = None;
            return;
        }
        if here.file != values.file && !values.file.ends_with(&format!("/{}", here.file)) {
            return;
        }
        // A line says what the next found; until then, what it started with,
        // which is all the last line of a function ever has.
        let was = values.at.insert((task, frame), here.line);
        let line = was.or((!values.lines.contains_key(&here.line)).then_some(here.line));
        line.filter(|line| values.shown.get(line).is_none_or(|at| now.duration_since(*at) >= VALUES_EVERY))
    };
    let Some(line) = due else { return };
    if let Some((addressed, living)) = table.offsets.get(here.function)
        && addressed.load(Ordering::Relaxed) == UNKNOWN
    {
        addressed.store(addresses as isize - frame as isize, Ordering::Relaxed);
        living.store(alive as isize - frame as isize, Ordering::Relaxed);
    }
    let stop = Stop { task, site, frame, bounds: (0, 0), addresses, alive, pc: 0, within: false, why: String::new() };
    let frames = frames(&table, &stop);
    let bindings = visible(&table, &frames, 0).into_iter();
    let found = bindings.map(|(binding, address, _)| (binding.name.clone(), clipped(&show(binding.show, address))));
    let found: Vec<(String, String)> = found.collect();
    if let Some(values) = LINE_VALUES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        values.lines.insert(line, found);
        values.shown.insert(line, now);
    }
}

/// Whether a breakpoint of a request stops this task.
fn in_request(request: &Option<String>, task: u64) -> bool {
    request.as_ref().is_none_or(|text| super::tasks::request_of(task).is_some_and(|it| it.contains(text.as_str())))
}

/// The request a task works for, as a field of an answer.
fn request_field(task: u64) -> String {
    super::tasks::request_of(task).map_or(String::new(), |it| format!(",\"request\":{}", quoted(&it)))
}

/// Whether this build has probes, for a debugger to attach to.
pub(crate) fn has_probes() -> bool {
    TABLE.get().is_some()
}

/// A debugger is attached: probes look at what it asked for.
fn attached() -> bool {
    tools::listens(tools::DEBUGGER)
}

/// Every task stops at its next probe: one stopped, or the debugger asked.
static HOLD: AtomicBool = AtomicBool::new(false);

/// A task stopped, and the debugger has not let the program go on. Unlike
/// `HOLD`, not while it only asked: where every task waits, none stops.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Whether a debugger holds the program, stopped.
pub(crate) fn holding() -> bool {
    STOPPED.load(Ordering::Relaxed)
}

/// A frame watches an expression: every probe looks.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// Whether a frame watches an expression, as a cell's watch wants to know
/// which task last changed it.
pub(crate) fn watching() -> bool {
    WATCHING.load(Ordering::Relaxed)
}
/// Steps stop in the standard library's code: always (`steps all`), or
/// for a step that starts there.
static STEPS_ALL: AtomicBool = AtomicBool::new(false);
static STEPS_STD: AtomicBool = AtomicBool::new(false);
/// A line a task ran while the debugger recorded (`record`): where, its
/// stack, and the bindings its code could use as the line started.
struct Moment {
    task: u64,
    site: usize,
    stack: Vec<String>,
    bindings: Vec<Kept>,
    /// In a replay, the probes the program's thread passed before it.
    tick: u64,
}

/// How many lines the history keeps, or 0 while it does not record; and
/// those lines, oldest first.
static RECORDING: AtomicUsize = AtomicUsize::new(0);
static HISTORY: Mutex<std::collections::VecDeque<Moment>> = Mutex::new(std::collections::VecDeque::new());

/// A binding of a moment: its name, its type, and its value.
struct Kept {
    name: String,
    ty: String,
    value: Seen,
    /// The value is longer than what the history keeps of it: its text ends in `MORE`.
    cut: bool,
}

/// A value of a moment, to compare with that of another.
#[derive(Clone, PartialEq)]
struct Seen {
    text: String,
    /// The hash of the whole text, where `text` is the start of it.
    all: Option<u64>,
    /// What the program shows has the whole value (`shown::whole`): two that are the
    /// same are one value.
    whole: bool,
}

impl Kept {
    fn new(name: &str, ty: &str, mut text: String) -> Self {
        let whole = super::shown::whole(&text);
        let cut = text.len() > SHOWN;
        let all = cut.then(|| hash_of(&text));
        if cut {
            text.truncate(text.floor_char_boundary(SHOWN - MORE.len()));
            text.push_str(MORE);
        }
        Self { name: name.into(), ty: ty.into(), value: Seen { text, all, whole }, cut }
    }
}

impl Moment {
    fn binding(&self, name: &str) -> Option<&Kept> {
        self.bindings.iter().find(|kept| kept.name == name)
    }

    /// What `f` gives of the moment's bindings, whose texts it reads; or why that is
    /// not known, where it asked for one that is cut: its parts and its length are not
    /// those of the text.
    fn read<T>(&self, f: impl FnOnce(&mut Evaluator) -> T) -> Result<T, String> {
        let lacks = std::cell::Cell::new(None);
        let read = |name: &str| match self.binding(name) {
            Some(kept) if kept.cut => {
                lacks.set(Some(not_kept(name)));
                Err(not_kept(name))
            }
            Some(kept) => Ok(kept.value.text.clone()),
            None => Err(format!("no binding `{name}` held a value there")),
        };
        let given = f(&mut Evaluator::new(&read));
        lacks.take().map_or(Ok(given), Err)
    }

    /// What an expression gives as the moment starts, none where it has no value; or why
    /// that is not known. Of a binding alone it is what is kept.
    fn seen(&self, expr: &Expr) -> Result<Option<Seen>, String> {
        if let Expr::Name(name) = expr
            && let Some(kept) = self.binding(name)
        {
            return Ok(Some(kept.value.clone()));
        }
        let text = self.read(|e| e.evaluate(expr).ok().map(|e| e.text))?;
        Ok(text.map(|text| Seen { whole: super::shown::whole(&text), text, all: None }))
    }
}

/// Why nothing is said of a part of `name`, or of what is made from it.
fn not_kept(name: &str) -> String {
    format!(
        "the history keeps the start of a value as long as `{name}`, and this asks for more of it: a replay reads all of it, after `tondo run --record`"
    )
}

/// Keeps the line a task starts in the history: the program's own lines,
/// as steps go.
fn record(table: &Table, here: &Stop) {
    if table.sites.get(here.site).is_none_or(Site::generated) {
        return;
    }
    let frames = frames(table, here);
    let bindings = visible(table, &frames, 0)
        .into_iter()
        .map(|(b, address, _)| Kept::new(&b.name, &b.ty, show(b.show, address)))
        .collect();
    let stack = frames.iter().map(|f| f.place.clone()).collect();
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    while history.len() >= RECORDING.load(Ordering::Relaxed).max(1) {
        history.pop_front();
    }
    let tick = super::replay::ticks();
    history.push_back(Moment { task: here.task, site: here.site, stack, bindings, tick });
}

/// The line `goto` moves a stopped task's frame to as it goes on, where
/// its stack shows it until then.
static MOVED_TO: Mutex<Option<(u64, u32)>> = Mutex::new(None);

/// A place, `file:line in function`, at another line.
fn moved_place(place: &str, line: u32) -> String {
    match place.split_once(" in ").and_then(|(at, function)| Some((at.rsplit_once(':')?.0, function))) {
        Some((file, function)) => format!("{file}:{line} in {function}"),
        None => place.to_string(),
    }
}

/// A call the debugger asks a held task to make (`call`): the task, the
/// code, and the addresses of the bindings it reads; and what it gave.
static CALL: Mutex<Option<(u64, u64, Vec<u64>)>> = Mutex::new(None);
/// The task that makes such a call, whose probes let it run to its end.
static CALLING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CALLED: Mutex<Option<Result<String, String>>> = Mutex::new(None);
static CALLED_DONE: Condvar = Condvar::new();

/// `call <slot> <binding>...`: the stopped task calls the function a live
/// patch put in the slot, which `tondo` wrote for an expression, with the
/// addresses of those bindings of the frame looked at; gives what it
/// returned, or that it still runs after a while, as when it waits for
/// another task the stop holds.
fn called(table: &Table, rest: &str) -> Result<String, String> {
    let mut words = rest.split_whitespace();
    let slot: u64 = words.next().and_then(|w| w.parse().ok()).ok_or("call takes a slot and the bindings it reads")?;
    let code = super::live::patched_code(slot)?;
    let (frames, index) = selected(table)?;
    let bound = visible(table, &frames, index);
    let addresses = words
        .map(|name| bound.iter().find(|(b, ..)| b.name == name).map(|(_, a, _)| *a as u64).ok_or(missing(name, &bound)))
        .collect::<Result<Vec<u64>, String>>()?;
    let task = {
        let state = state();
        let stop = state.stopped.as_ref().ok_or("the program runs: `pause` stops it, or a breakpoint")?;
        state.selected.map_or(stop.task, |(task, _)| task)
    };
    *CALLED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let asking = state();
    *CALL.lock().unwrap_or_else(|e| e.into_inner()) = Some((task, code, addresses));
    drop(asking);
    RESUMED.notify_all();
    let called = CALLED.lock().unwrap_or_else(|e| e.into_inner());
    let (mut called, _) = CALLED_DONE
        .wait_timeout_while(called, std::time::Duration::from_secs(10), |c| c.is_none())
        .unwrap_or_else(|e| e.into_inner());
    match called.take() {
        Some(Ok(text)) => Ok(text),
        Some(Err(message)) => Err(message),
        None => Err("the call still runs after 10 seconds: it may wait for a task the stop holds".into()),
    }
}

/// The code that the debugger calls by its address and not by its slot: the
/// conditions of the breakpoints and a `call` not made yet.
pub(crate) fn codes() -> Vec<u64> {
    let mut codes: Vec<u64> =
        state().breakpoints.iter().flat_map(|b| b.compiled.iter().map(|&(code, ..)| code)).collect();
    codes.extend(CALL.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|&(_, code, _)| code));
    codes
}

/// An event the debugger hears once the answer to its command went.
static TELL_AFTER: Mutex<Option<String>> = Mutex::new(None);

/// `back [n | until <condition>]`, `forward [n | until <condition>]` and
/// `reverse`: the moment of the stopped task's history `locals`, `print`
/// and `stack` show: n lines before or after the one shown, the nearest
/// where the condition holds, or the last before it at a breakpoint;
/// forward past the last is the present again.
fn moved(table: &Table, word: &str, rest: &str) -> Result<String, String> {
    moved_because(table, word, rest, None)
}

/// `moved`, with what the stop says it is for.
fn moved_because(table: &Table, word: &str, rest: &str, because: Option<String>) -> Result<String, String> {
    let because = because.map_or(String::new(), |b| format!(",\"because\":{}", quoted(&b)));
    let until = match rest.strip_prefix("until ") {
        Some(condition) => Some(expression::parse(condition).map_err(|m| format!("the condition: {m}"))?),
        None => None,
    };
    let count = rest.parse().unwrap_or(1);
    let mut state = state();
    let stop = state.stopped.clone().ok_or("the program runs: `pause` stops it, or a breakpoint")?;
    let task = state.selected.map_or(stop.task, |(task, _)| task);
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mine: Vec<usize> = (0..history.len()).filter(|&i| history[i].task == task).collect();
    if mine.is_empty() {
        return Err("the history has no line of this task: `record` keeps them from now on".into());
    }
    // The last line recorded is where the task is now.
    let present = mine.len() - 1;
    let at = state.past.and_then(|past| mine.iter().position(|&i| i == past)).unwrap_or(present);
    // The nearest of some lines where the condition holds, as its bindings were:
    // it is not known past one that does not say.
    let nearest = |lines: &mut dyn Iterator<Item = usize>, condition: &Expr| {
        for index in lines {
            if history[mine[index]].read(|e| e.holds(condition))? {
                return Ok(Some(index));
            }
        }
        Ok::<_, String>(None)
    };
    let to = match (word, &until) {
        ("back", Some(condition)) => nearest(&mut (0..at).rev(), condition)?
            .ok_or(format!("no line before this one in task {task}'s history has `{}`", &rest[6..]))?,
        ("forward", Some(condition)) => nearest(&mut (at + 1..mine.len()), condition)?
            .ok_or(format!("no line after this one in task {task}'s history has `{}`", &rest[6..]))?,
        _ => match word {
            "back" => at.saturating_sub(count),
            "reverse" => {
                let marked =
                    |&&i: &&usize| table.marked.get(history[i].site).is_some_and(|m| m.load(Ordering::Relaxed));
                mine[..at].iter().rposition(|i| marked(&i)).unwrap_or(0)
            }
            _ => (at + count).min(present),
        },
    };
    if to == at {
        return Err(match word {
            "forward" => "this is the present: `continue` or a step goes on from here".into(),
            _ => format!(
                "no line of task {task}'s history comes before this one: `record` keeps them from when it starts"
            ),
        });
    }
    state.past = (to < present).then_some(mine[to]);
    state.selected = None;
    let moment = &history[mine[to]];
    let at = place_in(table, moment.site);
    let back = present - to;
    let tick = if super::replay::on() { format!(",\"tick\":{}", moment.tick) } else { String::new() };
    *TELL_AFTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
        "{{\"stopped\":{{\"why\":\"history\",\"task\":{task},\"at\":{},\"back\":{back}{tick}{because}}}}}",
        quoted(&at)
    ));
    Ok("{\"running\":true}".into())
}

/// `why <expression>`: the line of the stopped task's history that gave
/// the expression the value it has where the task is shown: the last line
/// before which it had another, or none. The history shows that line.
fn why(table: &Table, text: &str) -> Result<String, String> {
    let ((changed, now), at) = {
        let state = state();
        let (task, mine, at) = shown_lines(&state)?;
        let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let found = origin(table, &history, &mine, at, text).map_err(|e| e.replace("{task}", &task.to_string()))?;
        (found, at)
    };
    let count = (at - changed).to_string();
    let because = format!("`{text}` became {} on this line", clipped(&now));
    moved_because(table, "back", &count, Some(because))
}

/// The stopped task's lines in the history, and which of them the
/// debugger shows.
fn shown_lines(state: &State) -> Result<(u64, Vec<usize>, usize), String> {
    let stop = state.stopped.clone().ok_or("the program runs: `pause` stops it, or a breakpoint")?;
    let task = state.selected.map_or(stop.task, |(task, _)| task);
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mine: Vec<usize> = (0..history.len()).filter(|&i| history[i].task == task).collect();
    let present = mine.len().checked_sub(1).ok_or("the history has no line of this task: `record` keeps them")?;
    let at = state.past.and_then(|past| mine.iter().position(|&i| i == past)).unwrap_or(present);
    Ok((task, mine, at))
}

/// Why no line is said to have given `text` its value: another may have changed what
/// is not shown of it.
fn not_whole(text: &str) -> String {
    format!(
        "`{text}` goes on past what is shown of it (`{MORE}`), and what changed there is not known: ask for a part of it"
    )
}

/// Of the task's lines `mine`, the one before line `at` that gave the
/// expression the value it has as line `at` starts: the last that started
/// with another value. Gives that line and the value. A probe where a line
/// goes on, as after an entry of a map was added, is of the line it is in:
/// what the line did by then is the line's.
fn origin(
    table: &Table,
    history: &std::collections::VecDeque<Moment>,
    mine: &[usize],
    at: usize,
    text: &str,
) -> Result<(usize, String), String> {
    let expr = expression::parse(text).map_err(|m| format!("the expression: {m}"))?;
    // A line that does not say what it was counts as one with another value, at which
    // the look ends with why.
    let lacks = std::cell::Cell::new(None);
    let shown = |moment: &Moment| {
        moment.seen(&expr).unwrap_or_else(|why| {
            lacks.set(Some(why));
            None
        })
    };
    let now = history[mine[at]].seen(&expr)?.ok_or(format!("`{text}` has no value here"))?;
    if !now.whole {
        return Err(not_whole(text));
    }
    let goes_on = |moment: &Moment| table.sites.get(moment.site).is_some_and(|site| site.goes_on);
    let depth = history[mine[at]].stack.len();
    // A line that went on after a call changed what its own frame has
    // there, not what the call made and the next took.
    let resumed = |index: usize| {
        let moment = &history[mine[index]];
        index > 0
            && history[mine[index - 1]].stack.len() > moment.stack.len()
            && shown(moment).is_some_and(|then| then != now)
    };
    let mut found = None;
    let mut index = at;
    while index > 0 {
        index -= 1;
        let moment = &history[mine[index]];
        // The lines of a call the frame made: the call gave the value
        // unless the frame had it before the call.
        if moment.stack.len() > depth {
            let caller = mine[..index].iter().rposition(|&i| history[i].stack.len() <= depth);
            if let Some(caller) = caller.filter(|&caller| shown(&history[mine[caller]]).as_ref() == Some(&now)) {
                index = caller + 1;
                continue;
            }
            found = Some(index);
            break;
        }
        let changed = match goes_on(moment) {
            true => resumed(index),
            false => shown(moment).as_ref() != Some(&now),
        };
        if changed {
            found = Some(index);
            break;
        }
    }
    if let Some(why) = lacks.take() {
        return Err(why);
    }
    match found {
        Some(changed) => Ok((changed, now.text)),
        None => Err(format!(
            "`{text}` has been {} since the first line of task {{task}}'s history: `record` keeps more of it",
            clipped(&now.text)
        )),
    }
}

/// The most a `timeline` or a `ran` gives, the newest.
const LISTED: usize = 200;

/// `effects`: what each line of the call the debugger shows changed the
/// last time it ran, as the history has it: the bindings whose values the
/// call's next line started with were others, or new.
fn effects(table: &Table) -> Result<String, String> {
    let (_, mine, at) = shown_lines(&state())?;
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let now = &history[mine[at]];
    let depth = now.stack.len();
    // The call's lines, back to where it started: those of its callees have
    // its callers under them too.
    let within = |moment: &Moment| {
        moment.stack.len() >= depth && moment.stack[moment.stack.len() + 1 - depth..] == now.stack[1..]
    };
    let mut call: Vec<&Moment> = mine[..=at]
        .iter()
        .rev()
        .map(|&i| &history[i])
        .take_while(|moment| within(moment))
        .filter(|moment| moment.stack.len() == depth)
        .collect();
    call.reverse();
    let mut lines: Vec<(usize, String)> = Vec::new();
    for pair in call.windows(2) {
        let (before, after) = (pair[0], pair[1]);
        let changed: Vec<String> = after
            .bindings
            .iter()
            .filter(|kept| before.binding(&kept.name).is_none_or(|earlier| earlier.value != kept.value))
            .map(|kept| format!("{{\"name\":{},\"value\":{}}}", quoted(&kept.name), quoted(&kept.value.text)))
            .collect();
        lines.retain(|(site, _)| *site != before.site);
        lines.push((before.site, changed.join(",")));
    }
    let lines: Vec<String> = lines
        .iter()
        .filter_map(|(site, changed)| {
            let site = table.sites.get(*site)?;
            Some(format!("{{\"file\":{},\"line\":{},\"changed\":[{changed}]}}", quoted(&site.file), site.line))
        })
        .collect();
    Ok(format!("{{\"effects\":[{}]}}", lines.join(",")))
}

/// `timeline <expression>`: the lines of the stopped task's history, up
/// to the one shown, that gave the expression another value: the line
/// before the first that starts with it. Each with its place, how many
/// lines back, its probe in a replay, and the value.
fn timeline(table: &Table, text: &str) -> Result<String, String> {
    let expr = expression::parse(text).map_err(|m| format!("the expression: {m}"))?;
    let state = state();
    let (_, mine, at) = shown_lines(&state)?;
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mut changes = Vec::new();
    let mut last: Option<Seen> = None;
    for (index, &i) in mine[..=at].iter().enumerate() {
        let now = history[i].seen(&expr)?;
        if let Some(seen) = now.as_ref().filter(|_| now != last) {
            let gave = index.saturating_sub(1);
            let moment = &history[mine[gave]];
            changes.push(format!(
                "{{\"at\":{},\"back\":{},\"tick\":{},\"value\":{}}}",
                quoted(&place_in(table, moment.site)),
                at - gave,
                moment.tick,
                quoted(&clipped(&seen.text))
            ));
        }
        last = now;
    }
    if last.is_some_and(|last| !last.whole) {
        return Err(not_whole(text));
    }
    let from = changes.len().saturating_sub(LISTED);
    Ok(format!("{{\"timeline\":[{}],\"changes\":{}}}", changes[from..].join(","), changes.len()))
}

/// `ran <file>:<line> [<expression>]`: each line of the history, of any
/// task, that starts at that line, newest last: the task, its probe in a
/// replay, and the expression's value then.
fn ran(table: &Table, rest: &str) -> Result<String, String> {
    let (at, text) = rest.split_once(' ').map_or((rest, None), |(at, text)| (at, Some(text.trim())));
    let sites = line_sites(table, at)?;
    let expr = text.map(expression::parse).transpose().map_err(|m| format!("the expression: {m}"))?;
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let ran = history.iter().filter(|moment| sites.contains(&moment.site)).map(|moment| {
        let value = expr.as_ref().map(|expr| moment.seen(expr)).transpose()?.flatten();
        let value = value.map_or(String::new(), |v| format!(",\"value\":{}", quoted(&clipped(&v.text))));
        Ok(format!("{{\"task\":{},\"tick\":{}{value}}}", moment.task, moment.tick))
    });
    let runs = ran.collect::<Result<Vec<String>, String>>()?;
    let from = runs.len().saturating_sub(LISTED);
    let place = place_in(table, sites[0]);
    Ok(format!("{{\"ran\":[{}],\"times\":{},\"at\":{}}}", runs[from..].join(","), runs.len(), quoted(&place)))
}

/// `causes <expression>...`: where each got the value it has as the line
/// the debugger shows starts, without moving there: the line, how many
/// lines back, and its probe in a replay; or why that is not known, of a value that is
/// not shown whole.
fn causes(table: &Table, rest: &str) -> Result<String, String> {
    let state = state();
    let (_, mine, at) = shown_lines(&state)?;
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = Vec::new();
    for text in rest.split_whitespace() {
        let (changed, now) = match origin(table, &history, &mine, at, text) {
            Ok(found) => found,
            Err(why) if why == not_whole(text) => {
                found.push(format!("{{\"name\":{},\"unknown\":{}}}", quoted(text), quoted(&why)));
                continue;
            }
            Err(_) => continue,
        };
        let moment = &history[mine[changed]];
        found.push(format!(
            "{{\"name\":{},\"value\":{},\"at\":{},\"back\":{},\"tick\":{}}}",
            quoted(text),
            quoted(&clipped(&now)),
            quoted(&place_in(table, moment.site)),
            at - changed,
            moment.tick
        ));
    }
    Ok(format!("{{\"causes\":[{}]}}", found.join(",")))
}

/// The moment of the history the debugger shows, while it shows one.
fn past(state: &State) -> Option<(usize, std::sync::MutexGuard<'static, std::collections::VecDeque<Moment>>)> {
    state.past.map(|past| (past, HISTORY.lock().unwrap_or_else(|e| e.into_inner())))
}

/// `locals`, `print` and `children` in a moment of the history: the
/// bindings of its innermost frame, as they were.
fn in_past(moment: &Moment, word: &str, rest: &str, frame: usize) -> String {
    if frame != 0 {
        let message = "the history keeps the bindings of the innermost frame: `frame 0`";
        return format!("{{\"error\":{}}}", quoted(message));
    }
    match word {
        "locals" => {
            let items: Vec<String> = moment
                .bindings
                .iter()
                .map(|Kept { name, ty, value, .. }| {
                    format!("{{\"name\":{},\"type\":{},{}}}", quoted(name), quoted(ty), described(&value.text))
                })
                .collect();
            format!("{{\"locals\":[{}]}}", items.join(","))
        }
        "print" => {
            // One that is cut shows what is kept of it.
            if let Some(Kept { ty, value, .. }) = moment.binding(rest).filter(|kept| kept.cut) {
                let (name, ty) = (quoted(rest), quoted(ty));
                return format!("{{\"name\":{name},\"type\":{ty},{},\"path\":{name}}}", described(&value.text));
            }
            match expression::parse(rest).and_then(|expr| moment.read(|e| e.evaluate(&expr))?) {
                Ok(evaluated) => {
                    let ty = moment.binding(rest).map(|kept| kept.ty.as_str());
                    let ty = ty.or(evaluated.value.ty()).map_or("null".to_string(), quoted);
                    let path = evaluated.path.as_deref().map_or(String::new(), |p| format!(",\"path\":{}", quoted(p)));
                    format!("{{\"name\":{},\"type\":{ty},{}{path}}}", quoted(rest), described(&evaluated.text))
                }
                Err(message) => format!("{{\"error\":{}}}", quoted(&message)),
            }
        }
        _ => {
            let root = rest.find(['.', '[']).map_or(rest, |i| &rest[..i]);
            let found = match moment.binding(root) {
                Some(kept) if kept.cut => Err(not_kept(root)),
                Some(Kept { value, .. }) => super::shown::find(&value.text, &rest[root.len()..])
                    .ok_or_else(|| no_part(root, &rest[root.len()..], &value.text)),
                None => Err(format!("no binding `{root}` held a value there")),
            };
            match found {
                Ok(text) => children_of(rest, text, None),
                Err(message) => format!("{{\"error\":{}}}", quoted(&message)),
            }
        }
    }
}

/// The parts of a value's text, all or a page of them, each with its path.
fn children_of(path: &str, text: &str, page: Option<(usize, usize)>) -> String {
    let parts = match super::shown::parts(text) {
        Ok(parts) => parts,
        Err(message) => return format!("{{\"error\":{}}}", quoted(&format!("`{path}`: {message}"))),
    };
    let total = parts.len();
    let (start, count) = page.unwrap_or((0, total));
    let items: Vec<String> = parts
        .iter()
        .skip(start)
        .take(count)
        .map(|(name, part)| {
            format!(
                "{{\"name\":{},\"path\":{},{}}}",
                quoted(name),
                quoted(&format!("{path}{name}")),
                described(part.text)
            )
        })
        .collect();
    format!("{{\"children\":[{}],\"total\":{total}}}", items.join(","))
}

/// The task that steps, or 0; and the function that returned last in it,
/// with what it returned, which the step's stop shows.
static STEPPING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RETURNED: Mutex<Option<(u64, String, String)>> = Mutex::new(None);

/// The text of a value as the tools show it, being written. The code the compiler
/// makes for a type is given it as the builder it starts with, and hands it on to
/// that of each part.
#[repr(C)]
pub struct Viewed {
    builder: super::Builder,
    /// The cells and shared boxes shown so far, and of a cell being shown now, how many
    /// of its kind were with it; 0 of another, and of a box.
    shown: HashMap<usize, u32, std::hash::BuildHasherDefault<super::cycles::AddressHasher>>,
    /// How many are being shown now, of each kind.
    open: [u32; 2],
    /// Where the stack that shows it ends.
    floor: usize,
    /// Within how many cells shown before, one in another, is what is written now, up
    /// to `DEEP`; the text within any, and within that many; and how much of the text is
    /// counted.
    again: u8,
    repeated: usize,
    endless: usize,
    counted: usize,
    /// Within how many views of the program, one in another, is what is written now, and
    /// the text within `DEEP` of them or more; and whether the stack ended one, from
    /// when on it is the text within any.
    views: u32,
    viewed: usize,
    ended: bool,
}

/// What a value shows where it has more than is shown. A debugger that compares
/// two texts of it does not know whether that changed (`shown::whole`).
pub(crate) const MORE: &str = "<more>";

/// The stack a cell needs to be shown, with the code of a view: with less, what a
/// value has deeper is `MORE`.
const ROOM: usize = 32 * 1024;

/// Cells that refer to each other have ways through them without end, each of them
/// through cells shown before, one in another. Past that much text of so many or more,
/// all that were shown before are `MORE`. Fewer are records that share others, shown as
/// many times as they are there up to a length that no memory lacks: a few layers of
/// records, each with all of the next, have millions of ways.
const DEEP: u8 = 6;
const ENDLESS: usize = 1 << 20;
const REPEATED: usize = 64 << 20;

/// The stack that a view within others needs, as its code is the program's.
const VIEW_ROOM: usize = 256 * 1024;

impl Viewed {
    /// Counts the text written since the last time as what it is.
    fn count(&mut self) {
        let length = self.builder.len();
        let text = length - self.counted;
        self.repeated += if self.again > 0 { text } else { 0 };
        self.endless += if self.again == DEEP { text } else { 0 };
        let within = if self.ended { 1 } else { u32::from(DEEP) };
        self.viewed += if self.views >= within { text } else { 0 };
        self.counted = length;
    }
}

/// A value as the tools show it. One that runs the code of a `debug.View` passes
/// its probes under a `Showing`.
pub(crate) unsafe fn viewed(view: View, value: *const u8) -> String {
    let mut viewed = Viewed {
        builder: super::Builder::new(0),
        shown: Default::default(),
        open: [0; 2],
        floor: super::tasks::stack_floor(),
        again: 0,
        repeated: 0,
        endless: 0,
        counted: 0,
        views: 0,
        viewed: 0,
        ended: false,
    };
    unsafe { view.call(&mut viewed, value) };
    let text = viewed.builder.finish();
    let shown = String::from_utf8_lossy(unsafe { str_bytes(&text) }).into_owned();
    unsafe { super::tondo_rt_str_release(text) };
    shown
}

/// Writes with `view`, or `()` with none, what `at` holds: a `Ref` (`kind` 1), a
/// `std.sync` cell (0), or the box of a part of a recursive type (2). A cell in the
/// middle of being shown, which refers to itself, is `...`; or `...2` where another of
/// its kind is around it since, and so on: cells wired otherwise are another text. A box
/// is gone through and never `...`, as every way back to one is through a cell: whether
/// something else holds it too is no part of the value, nor of its text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_state(viewed: *mut Viewed, at: usize, kind: u8, view: Option<View>) {
    let Some(view) = view else { return unsafe { (*viewed).builder.extend(b"()") } };
    if !unsafe { has_room(viewed, ROOM) } {
        return;
    }
    let value = unsafe { &mut *viewed };
    // Only its one holder leads to it, so it comes again only within what does.
    if kind == 2 && unsafe { super::boxes::alone(at) } {
        return unsafe { view.call(viewed, at as *const u8) };
    }
    value.count();
    let (outer, level) = (value.again, value.open.get(kind as usize).map_or(0, |open| open + 1));
    let endless = value.endless > ENDLESS || value.repeated > REPEATED;
    match value.shown.entry(at) {
        Entry::Occupied(shown) if *shown.get() > 0 => {
            let out = level - *shown.get();
            value.builder.extend(b"...");
            if out > 1 {
                unsafe { super::tondo_rt_sb_u64(&mut value.builder, u64::from(out)) };
            }
            return;
        }
        Entry::Occupied(_) if endless => return value.builder.extend(MORE.as_bytes()),
        Entry::Occupied(mut shown) => {
            shown.insert(level);
            value.again = DEEP.min(outer + 1);
        }
        Entry::Vacant(shown) => _ = shown.insert(level),
    }
    if let Some(open) = value.open.get_mut(kind as usize) {
        *open = level;
    }
    let state: *const u8 = match kind {
        1 => super::ref_payload(at as *mut u8),
        2 => at as *const u8,
        _ => unsafe { super::sync::tondo_rt_sync_value(at) },
    };
    unsafe { view.call(viewed, state) };
    let value = unsafe { &mut *viewed };
    value.count();
    value.again = outer;
    if let Some(open) = value.open.get_mut(kind as usize) {
        *open = level - 1;
    }
    value.shown.insert(at, 0);
}

/// Asks to show a value as a `debug.View` gives it: 0 where `MORE` is written instead.
/// Views may give a value that has one again, each made by the one before, without end
/// and without an address that comes back. So the stack ends them, and then no other
/// within `DEEP` is shown, as there may be two in each, and none within another past
/// `ENDLESS` of text, as there may be many. Those that end, after more ways than can be
/// written, do so past `REPEATED` of text within `DEEP`. What the program holds, as a
/// tree of any size, is shown whole while the stack holds it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_view(viewed: *mut Viewed) -> u8 {
    let value = unsafe { &mut *viewed };
    value.count();
    let most = if value.ended { ENDLESS } else { REPEATED };
    if value.views > 0 && (value.viewed > most || value.ended && value.views >= u32::from(DEEP)) {
        value.builder.extend(MORE.as_bytes());
        return 0;
    }
    if value.views > 0 && !unsafe { has_room(viewed, VIEW_ROOM) } {
        if !value.ended {
            (value.ended, value.viewed) = (true, 0);
        }
        return 0;
    }
    value.views += 1;
    1
}

/// Ends what `tondo_rt_debug_view` let through, also where the view gave nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_viewed(viewed: *mut Viewed) {
    let value = unsafe { &mut *viewed };
    value.count();
    value.views -= 1;
}

/// Whether the stack has `needed` left for the parts of a value; where not, writes
/// `MORE`.
unsafe fn has_room(viewed: *mut Viewed, needed: usize) -> bool {
    let value = unsafe { &mut *viewed };
    let room = super::tasks::stack_left(value.floor) >= needed;
    if !room {
        value.builder.extend(MORE.as_bytes());
    }
    room
}

/// Writes an array or a deque with the `show` of its elements, which may hold others
/// as deep as the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_array(
    viewed: *mut Viewed,
    array: *mut super::ArrayHeader,
    size: usize,
    show: super::compiled::Show,
) {
    if unsafe { has_room(viewed, ROOM) } {
        unsafe { super::tondo_rt_sb_array(viewed.cast(), array, size, show) };
    }
}

/// The same for a map, or a set, which has no `value`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_map(
    viewed: *mut Viewed,
    map: *mut super::MapObject,
    key: super::compiled::Show,
    value: Option<super::compiled::Show>,
) {
    if unsafe { has_room(viewed, ROOM) } {
        unsafe { super::tondo_rt_sb_map(viewed.cast(), map, key, value) };
    }
}

/// In a debug build, a function returns a value: while its task steps,
/// the debugger keeps what it returned, from the program's own code or,
/// for steps that go there, the standard library's. One that a panic leaves
/// returns nothing, and one that a tool runs is no step of the program's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_returned(site: i64, glue: View, value: *const u8) {
    let stepping = STEPPING.load(Ordering::Relaxed);
    if stepping == 0 || stepping != super::tasks::current_id() {
        return;
    }
    if crate::panics::unwinds() || showing() {
        return;
    }
    let Some(table) = table() else { return };
    let Some(at) = table.sites.get(site as usize) else { return };
    if at.generated() && !STEPS_STD.load(Ordering::Relaxed) {
        return;
    }
    let function = table.functions[at.function].name.clone();
    let shown = clipped(&show(glue, value as usize));
    *RETURNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((stepping, function, shown));
}

/// Called by a debug build's process before anything else, or by a
/// library before its first call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_table(raw: *const Raw) {
    let (functions, sites, layouts) = unsafe { parse(raw, 0) };
    VIEWED.store(functions.iter().any(|f| f.bindings.iter().any(|b| b.raw.is_some())), Ordering::Relaxed);
    let marked = sites.iter().map(|_| AtomicBool::new(false)).collect();
    let offsets = functions
        .iter()
        .map(|f| {
            let (addresses, alive) = f.offsets.unwrap_or((UNKNOWN, UNKNOWN));
            (AtomicIsize::new(addresses), AtomicIsize::new(alive))
        })
        .collect();
    let _ = TABLE.set(RwLock::new(Table { functions, sites, layouts, marked, offsets, codes: vec![(0, 0)] }));
    super::heap::track_objects();
}

/// A patch's table, read and not yet added.
pub(crate) struct Added {
    functions: Vec<Function>,
    sites: Vec<Site>,
    layouts: Vec<Layout>,
}

/// A breakpoint's condition as a patch brings it: the bindings it was compiled
/// for, by their hash, and its code with those it reads; or no code, when it
/// does not compile for them. One with no hash is left for later.
pub(crate) struct Given {
    pub(crate) breakpoint: u32,
    pub(crate) bindings: Option<u64>,
    pub(crate) code: Option<(u64, Vec<String>)>,
}

/// Reads a patch's table, whose layouts are numbered after the program's.
pub(crate) fn read_table(raw: *const Raw) -> Option<Added> {
    let (functions, sites, layouts) = unsafe { parse(raw, table()?.layouts.len()) };
    Some(Added { functions, sites, layouts })
}

impl Added {
    /// The sites of a breakpoint's line in this code.
    fn sites_of(&self, table: &Table, breakpoint: &stopping::Breakpoint) -> Vec<usize> {
        let Some(at) = breakpoint.sites.first().map(|&known| &table.sites[known]) else { return Vec::new() };
        let same = |site: &Site| site.file == at.file && site.line == at.line && !site.goes_on;
        (0..self.sites.len()).filter(|&i| same(&self.sites[i])).collect()
    }

    /// The breakpoints with a line in this code whose condition only compiled
    /// code reads, and which `given` does not bring for the bindings it has
    /// here, as `conditions` says them.
    pub(crate) fn asks(&self, given: &[Given]) -> Vec<String> {
        let Some(table) = table() else { return Vec::new() };
        let state = state();
        let asks = state.breakpoints.iter().filter_map(|breakpoint| {
            let sites = self.sites_of(&table, breakpoint);
            let functions = sites.iter().map(|&s| self.sites[s].function).collect();
            let wanted = Wanted::of(breakpoint, &self.functions, functions)?;
            let known = |g: &Given| g.breakpoint == breakpoint.id && g.bindings.is_none_or(|b| b == wanted.hash());
            (!given.iter().any(known)).then(|| wanted.json(&table))
        });
        asks.collect()
    }
}

/// A breakpoint's condition for `tondo` to compile, and the bindings it names
/// at the breakpoint's line with their types.
struct Wanted<'a> {
    breakpoint: &'a stopping::Breakpoint,
    condition: &'a str,
    bindings: Vec<(String, String)>,
}

impl<'a> Wanted<'a> {
    /// That of a breakpoint whose line is in the functions `at` of `all`;
    /// `None` when it is in none, or when the debugger reads its condition.
    fn of(breakpoint: &'a stopping::Breakpoint, all: &[Function], at: BTreeSet<usize>) -> Option<Wanted<'a>> {
        let condition = breakpoint.unparsed.as_deref().filter(|_| !at.is_empty())?;
        let words: Vec<&str> = condition.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
        let mut bindings = bindings_at(all, at);
        bindings.retain(|(name, _)| words.contains(&name.as_str()));
        Some(Wanted { breakpoint, condition, bindings })
    }

    fn hash(&self) -> u64 {
        hash_of(&self.bindings)
    }

    fn json(&self, table: &Table) -> String {
        let at = &table.sites[self.breakpoint.sites[0]];
        let bindings: Vec<String> = self
            .bindings
            .iter()
            .map(|(name, ty)| format!("{{\"name\":{},\"type\":{}}}", quoted(name), quoted(ty)))
            .collect();
        format!(
            "{{\"id\":{},\"condition\":{},\"file\":{},\"line\":{},\"hash\":{},\"bindings\":[{}]}}",
            self.breakpoint.id,
            quoted(self.condition),
            quoted(&at.file),
            at.line,
            self.hash(),
            bindings.join(",")
        )
    }
}

impl Table {
    /// The bindings a condition reads at some sites of one code.
    fn bindings(&self, sites: &[usize]) -> Vec<(String, String)> {
        let Some(&site) = sites.first() else { return Vec::new() };
        let &(functions, _) = self.codes.iter().rfind(|(_, first)| *first <= site).expect("the program's code");
        let at = sites.iter().map(|&site| self.sites[site].function - functions).collect();
        bindings_at(&self.functions[functions..], at)
    }

    /// Those of a breakpoint's line in the newest code that has it.
    fn newest_bindings(&self, breakpoint: &stopping::Breakpoint) -> Vec<(String, String)> {
        let last = breakpoint.sites.iter().max().copied().unwrap_or_default();
        let first = self.codes.iter().rfind(|(_, first)| *first <= last).map_or(0, |&(_, first)| first);
        let sites: Vec<usize> = breakpoint.sites.iter().copied().filter(|&site| site >= first).collect();
        self.bindings(&sites)
    }

    /// The sites of a breakpoint that have no compiled condition yet, and where
    /// the bindings `names` have the types that one was compiled for.
    fn unasked(&self, breakpoint: &stopping::Breakpoint, names: &[String], types: &[(String, String)]) -> Vec<usize> {
        let known = |site: usize| breakpoint.compiled.iter().any(|(.., sites)| sites.contains(&site));
        let as_there = |site: usize| {
            let there = self.bindings(&[site]);
            names.iter().all(|name| types.iter().find(|(n, _)| n == name).is_some_and(|b| there.contains(b)))
        };
        breakpoint.sites.iter().copied().filter(|&site| !known(site) && as_there(site)).collect()
    }
}

/// A hash, as of the bindings a condition was compiled for, which is the same in
/// every run of this `tondo`.
fn hash_of(what: &(impl std::hash::Hash + ?Sized)) -> u64 {
    use std::hash::BuildHasher;
    std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one(what)
}

/// The conditions that only compiled code reads, with the bindings they name in
/// the newest code: what a patch brings them for, unless its code has others.
fn conditions(table: &Table) -> Vec<String> {
    let &(functions, first) = table.codes.last().expect("the program's code");
    let state = state();
    let wanted = state.breakpoints.iter().filter_map(|breakpoint| {
        let newest = breakpoint.sites.iter().filter(|&&s| s >= first);
        let at = newest.map(|&s| table.sites[s].function - functions).collect();
        Wanted::of(breakpoint, &table.functions[functions..], at)
    });
    wanted.map(|wanted| wanted.json(table)).collect()
}

/// The bindings a condition reads in the functions `at` of `all`, with their
/// types: theirs, and those of the functions their closures are written in. A
/// name bound with two types, which compiled code could not tell apart, stays
/// out.
fn bindings_at(all: &[Function], at: BTreeSet<usize>) -> Vec<(String, String)> {
    let mut bindings: Vec<(&str, &str)> = Vec::new();
    for function in at {
        let mut name = all[function].name.as_str();
        let mut around = vec![function];
        while let Some((outer, false)) = written_in(name) {
            let Some(found) = all.iter().position(|f| f.name == outer) else { break };
            around.push(found);
            name = outer;
        }
        bindings.extend(around.iter().flat_map(|&f| &all[f].bindings).map(|b| (&*b.name, &*b.ty)));
    }
    let mut out = Vec::new();
    for (index, &(name, ty)) in bindings.iter().enumerate() {
        let earliest = bindings.iter().position(|(n, _)| *n == name) == Some(index);
        if earliest && bindings.iter().all(|(n, t)| *n != name || *t == ty) {
            out.push((name.to_string(), ty.to_string()));
        }
    }
    out
}

/// The conditions that a patch brings for the code that runs already: each
/// breakpoint, and what `Breakpoint::compiled` takes.
pub(crate) type Older = Vec<(u32, (u64, Vec<String>, Vec<usize>))>;

/// Adds a patch's table: its functions after the program's, its sites
/// after those it numbers from; the breakpoints of its lines mark it too,
/// with the conditions the patch brings for them. Those of the same lines in the
/// code that runs already are for `add_older`.
pub(crate) fn add_table(added: Added, given: Vec<Given>) -> Older {
    let mut older = Vec::new();
    let Some(lock) = TABLE.get() else { return older };
    let mut table = lock.write().unwrap_or_else(|e| e.into_inner());
    let mut state = state();
    let (offset, first) = (table.functions.len(), table.sites.len());
    for breakpoint in &mut state.breakpoints {
        let sites = added.sites_of(&table, breakpoint);
        let given = given.iter().find(|given| given.breakpoint == breakpoint.id && given.code.is_some());
        if let Some((code, names)) = given.and_then(|given| given.code.clone()).filter(|_| !sites.is_empty()) {
            let types = bindings_at(&added.functions, sites.iter().map(|&s| added.sites[s].function).collect());
            older.push((breakpoint.id, (code, names.clone(), table.unasked(breakpoint, &names, &types))));
            let sites = sites.iter().map(|&site| first + site).collect();
            breakpoint.compiled.push((code, names, sites));
            breakpoint.failed = false;
        }
        breakpoint.sites.extend(sites.iter().map(|&site| first + site));
    }
    let Added { mut functions, sites, layouts } = added;
    // Its code came just before its table.
    for function in &mut functions {
        function.code = function.code.map(|(_, code)| (crate::trace::patches(), code));
    }
    table.codes.push((offset, first));
    table.layouts.extend(layouts);
    let added = functions.iter().map(|f| {
        let (addresses, alive) = f.offsets.unwrap_or((UNKNOWN, UNKNOWN));
        (AtomicIsize::new(addresses), AtomicIsize::new(alive))
    });
    table.offsets.extend(added);
    table.functions.extend(functions);
    for mut site in sites {
        site.function += offset;
        table.sites.push(site);
        table.marked.push(AtomicBool::new(false));
    }
    remark(&table, &state);
    older
}

/// Gives the breakpoints the conditions that `add_table` left, once every function
/// that they may call is in: tasks pass their lines meanwhile.
pub(crate) fn add_older(older: Older) {
    let mut state = state();
    for (id, compiled) in older {
        if let Some(breakpoint) = state.breakpoints.iter_mut().find(|b| b.id == id) {
            breakpoint.compiled.push(compiled);
            breakpoint.failed = false;
        }
    }
}

/// The sites where a frame may be that gave a parameter away before it moved
/// there, and which.
pub(crate) fn gave(sites: &[(i64, String)]) {
    let Some(table) = table() else { return };
    for (site, gone) in sites {
        if let Some(site) = table.sites.get(*site as usize) {
            site.gone.get_or_init(|| gone.clone());
        }
    }
}

/// Whether the program is a debug build.
pub(crate) fn built() -> bool {
    TABLE.get().is_some()
}

/// The number of sites, which a patch's start from.
pub(crate) fn sites() -> usize {
    table().map_or(0, |table| table.sites.len())
}

/// A table's functions, sites and layouts, the layouts numbered from
/// `base`, after those of the tables before it.
unsafe fn parse(raw: *const Raw, base: usize) -> (Vec<Function>, Vec<Site>, Vec<Layout>) {
    let raw = unsafe { &*raw };
    let text = String::from_utf8_lossy(unsafe { str_bytes(&raw.text) }).into_owned();
    let glues = unsafe { std::slice::from_raw_parts(raw.glues, raw.count as usize) };
    let (mut functions, mut sites, mut layouts, mut next) = (Vec::new(), Vec::new(), Vec::new(), 0);
    let number = |text: &str| text.parse::<usize>().unwrap_or(0);
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        match parts.as_slice() {
            ["F", name, lends] => functions.push(Function {
                name: name.to_string(),
                lends: *lends == "1",
                bindings: Vec::new(),
                offsets: None,
                code: None,
            }),
            ["O", addresses, alive] => {
                if let (Some(function), Ok(addresses), Ok(alive)) =
                    (functions.last_mut(), addresses.parse(), alive.parse())
                {
                    function.offsets = Some((addresses, alive));
                }
            }
            ["C", code] => {
                if let (Some(function), Ok(code)) = (functions.last_mut(), code.parse()) {
                    function.code = Some((0, code));
                }
            }
            ["L", name, ty, layout, viewed] => {
                let show = glues[next];
                next += 1;
                // A view's binding has the glue that shows it as it is next.
                let raw = (*viewed == "1").then(|| {
                    next += 1;
                    glues[next - 1]
                });
                if let Some(function) = functions.last_mut() {
                    let (name, ty, layout) = (name.to_string(), ty.to_string(), base + number(layout));
                    function.bindings.push(Binding { name, ty, show, layout, raw });
                }
            }
            // The program has secrets, which any of its texts may hold.
            ["H"] => super::heap::hide_texts(),
            ["D", layout] => {
                let words: Vec<&str> = layout.split(' ').collect();
                layouts.push(match words.as_slice() {
                    ["s", ty] => Layout::Scalar(ty.to_string()),
                    ["r", fields @ ..] => Layout::Fields(
                        fields
                            .iter()
                            .filter_map(|field| {
                                let (name, at) = field.split_once('=')?;
                                let (offset, layout) = at.split_once(':')?;
                                let boxed = layout.starts_with('*');
                                let layout = base + number(layout.trim_start_matches('*'));
                                Some((name.to_string(), number(offset), boxed, layout))
                            })
                            .collect(),
                    ),
                    ["e", size, variants @ ..] => {
                        Layout::Plain(number(size), variants.iter().map(|v| v.to_string()).collect())
                    }
                    ["a", size, layout] => Layout::Array(number(size), base + number(layout)),
                    ["h"] => Layout::Shared,
                    _ => Layout::Other,
                });
            }
            ["S", file, line, function, goes_on, restarts, gone] => sites.push(Site {
                file: file.to_string(),
                line: line.parse().unwrap_or(0),
                function: function.parse().unwrap_or(0),
                goes_on: *goes_on == "1",
                restarts: *restarts == "1",
                gone: match *gone {
                    "" => OnceLock::new(),
                    gone => OnceLock::from(gone.to_string()),
                },
            }),
            _ => {}
        }
    }
    (functions, sites, layouts)
}

/// Under `tondo debug`, a debug build waits a while for the debugger, then
/// stands still before `main` until it says go on, so that it can set its
/// breakpoints first.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn start_stopped() {
    if TABLE.get().is_none() || !WAIT.load(Ordering::Relaxed) {
        return;
    }
    commands::wait_before_main(std::time::Duration::from_secs(5));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shows with `view` a cell that is not there but by its number, as `at` gives it.
    fn cell(viewed: *mut Viewed, number: usize, view: unsafe extern "C" fn(*mut Viewed, *const u8)) {
        let view = unsafe { std::mem::transmute::<unsafe extern "C" fn(*mut Viewed, *const u8), View>(view) };
        unsafe { tondo_rt_debug_state(viewed, (number + 1) << 8, 1, Some(view)) };
    }

    fn number(payload: *const u8) -> usize {
        (payload as usize >> 8) - 1
    }

    /// One of 200 cells that all refer to all of them.
    unsafe extern "C" fn hub(viewed: *mut Viewed, _: *const u8) {
        for other in 0..200 {
            unsafe { (*viewed).builder.extend(b",") };
            cell(viewed, other, hub);
        }
    }

    /// A cell that refers twice to that of the level below.
    unsafe extern "C" fn branches(viewed: *mut Viewed, payload: *const u8) {
        let level = number(payload);
        unsafe { (*viewed).builder.extend(b"node") };
        for _ in 0..if level == 0 { 0 } else { 2 } {
            cell(viewed, level - 1, branches);
        }
    }

    /// The same record of a thousand letters, held by 5,000 others that share one.
    unsafe extern "C" fn shares(viewed: *mut Viewed, payload: *const u8) {
        match number(payload) {
            0 => unsafe { (*viewed).builder.extend(&[b'x'; 1000]) },
            _ => cell(viewed, 0, shares),
        }
    }

    /// A cell that refers to 200 others, each to the same 200 of the level below.
    unsafe extern "C" fn layers(viewed: *mut Viewed, payload: *const u8) {
        let level = number(payload) / 200;
        unsafe { (*viewed).builder.extend(b"node") };
        for below in 0..if level == 0 { 0 } else { 200 } {
            cell(viewed, (level - 1) * 200 + below, layers);
        }
    }

    unsafe extern "C" fn hubs(viewed: *mut Viewed, _: *const u8) {
        cell(viewed, 0, hub);
    }

    unsafe extern "C" fn tree(viewed: *mut Viewed, _: *const u8) {
        cell(viewed, 40, branches);
    }

    unsafe extern "C" fn layered(viewed: *mut Viewed, _: *const u8) {
        cell(viewed, 4 * 200, layers);
    }

    unsafe extern "C" fn records(viewed: *mut Viewed, _: *const u8) {
        for _ in 0..5000 {
            cell(viewed, 1, shares);
        }
    }

    /// Ways without end through cells that others share have one, soon past the limit;
    /// and records that share others are shown each time.
    #[test]
    fn shows_shared_cells_up_to_a_length() {
        let text = |view: unsafe extern "C" fn(*mut Viewed, *const u8)| {
            let view = unsafe { std::mem::transmute::<unsafe extern "C" fn(*mut Viewed, *const u8), View>(view) };
            unsafe { viewed(view, std::ptr::null()) }
        };
        for (name, text, most) in
            [("hubs", text(hubs), ENDLESS), ("tree", text(tree), ENDLESS), ("layers", text(layered), REPEATED)]
        {
            assert!(text.contains(MORE) && text.len() < 4 * most, "{name}: {}", text.len());
        }
        assert_eq!(text(records).len(), 5000 * 1000);
    }
}
