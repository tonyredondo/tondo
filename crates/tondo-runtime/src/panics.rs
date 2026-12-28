//! Panics: how one is raised, its name and exit status, the cleanups that
//! run as it unwinds and the end of a program nothing recovers; what it
//! carries beyond its message (language 15.7), the program's own code and
//! data, which `panic(message, code:, data:)` stages here just before it
//! panics; and the forms its report takes, the text of 15.7 and the JSON of
//! `TONDO_PANIC_FORMAT=json` (toolchain 7.5).

use super::*;
use crate::tasks::{Block, Place, Reason, Task};
use std::cell::RefCell;
use std::fmt::Write;
use std::io::Write as _;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// A value of a panic's data: `Int | Float | Bool | String`.
#[derive(Clone)]
pub(crate) enum Datum {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
}

impl Datum {
    /// As `Display` shows the member it holds.
    fn text(&self) -> String {
        match self {
            Datum::Int(n) => n.to_string(),
            Datum::Float(x) => format!("{x:?}"),
            Datum::Bool(b) => b.to_string(),
            Datum::Text(text) => text.clone(),
        }
    }

    /// As JSON: a number, a boolean or a string, and a float that is not
    /// finite as its text.
    fn json(&self) -> String {
        match self {
            Datum::Int(n) => n.to_string(),
            Datum::Float(x) if x.is_finite() => format!("{x:?}"),
            Datum::Float(x) => crate::diagnostics::quoted(&format!("{x:?}")),
            Datum::Bool(b) => b.to_string(),
            Datum::Text(text) => crate::diagnostics::quoted(text),
        }
    }
}

/// What the program gave the panic it is about to raise.
#[derive(Default)]
struct Staged {
    code: Option<String>,
    data: Vec<(String, Datum)>,
    /// Whether the language gave the data, from the values its message
    /// already shows, rather than the program.
    language: bool,
    /// For `panic.resume()`: the code, location and stack of the panic it
    /// raises again.
    resumed: Option<(String, String, String)>,
}

/// The data of a panic of the language, which its message already shows
/// (22.2 of the language).
pub(crate) fn language_data(data: Vec<(&str, Datum)>) {
    with_staged(|staged| {
        let mut staged = staged.borrow_mut();
        staged.data = data.into_iter().map(|(key, value)| (key.to_string(), value)).collect();
        staged.language = true;
    });
}

/// What this thread staged for the panic it raises. Never inlined: making
/// a panic shows the task's contexts and may stop it for the debugger, both
/// of which run the program's code, which may wait and go on on another
/// thread, where an address taken before is the old thread's.
#[inline(never)]
fn with_staged<R>(f: impl FnOnce(&RefCell<Staged>) -> R) -> R {
    thread_local! {
        /// Not dropped as the thread ends, which in a library would keep it
        /// loaded while the thread of its host lives: it is empty but
        /// between a panic's staging and its raising.
        static STAGED: std::mem::ManuallyDrop<RefCell<Staged>> = std::mem::ManuallyDrop::new(RefCell::new(Staged::default()));
    }
    STAGED.with(|staged| f(staged))
}

fn text(s: *const Str) -> String {
    unsafe { crate::str_text(&s) }.to_owned()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_code(code: *const Str) {
    let code = text(code);
    with_staged(|staged| staged.borrow_mut().code = Some(code));
}

fn stage(key: *const Str, datum: Datum) {
    let key = text(key);
    with_staged(|staged| {
        let data = &mut staged.borrow_mut().data;
        data.retain(|(k, _)| *k != key);
        data.push((key, datum));
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_int(key: *const Str, value: i64) {
    stage(key, Datum::Int(value));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_float(key: *const Str, value: f64) {
    stage(key, Datum::Float(value));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_bool(key: *const Str, value: u8) {
    stage(key, Datum::Bool(value != 0));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_text(key: *const Str, value: *const Str) {
    stage(key, Datum::Text(text(value)));
}

/// Whether a code is the program's own: segments of a lowercase letter
/// followed by letters and digits, separated by dots (15.7).
pub(crate) fn own_code(code: &str) -> bool {
    !code.is_empty()
        && code.split('.').all(|segment| {
            let mut chars = segment.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_alphanumeric())
        })
}

/// A panic as its report shows it.
#[derive(Clone)]
pub(crate) struct Panic {
    /// `P0001`, or the program's own code.
    pub code: String,
    /// The stable name of a code of the language, as `bounds`.
    pub name: Option<&'static str>,
    pub message: String,
    pub data: Vec<(String, Datum)>,
    /// Whether the program gave the data, which the text then shows.
    pub given: bool,
    pub location: String,
    /// The fields of the task's contexts marked `@log` (11.16).
    pub context: Vec<(String, String)>,
}

/// The `@log` fields for the report of a panic of the running task. That panic
/// is the task's: one of a field's `Display` meanwhile is told as suppressed,
/// and the report has no fields.
fn logged() -> Vec<(String, String)> {
    // Where nothing stops a panic, the one of the `Display` ends the program.
    if !recoverable(8) {
        return crate::contexts::shown(false);
    }
    let shown = evaluated(|| {
        let fields = crate::contexts::shown(false);
        match task().and_then(|task| task.unwinding.as_ref()) {
            Some(record) if !record.takes() => record.first.as_ref().unwrap_or(record).print(false, true),
            _ => {}
        }
        Ok(fields)
    });
    shown.unwrap_or_default()
}

impl Panic {
    /// The panic that `code` of the language raises with `message`, and
    /// what the program staged for it: its own code and its data. A code
    /// that is not one is `P0017`, with what it was as `code`.
    pub(crate) fn new(code: u32, name: &'static str, message: String, location: String) -> Panic {
        let staged = with_staged(|staged| std::mem::take(&mut *staged.borrow_mut()));
        // Raised again by `panic.resume()`: as it was.
        if let Some((code, location, _)) = staged.resumed {
            let number = code.strip_prefix('P').and_then(|c| c.parse::<u32>().ok());
            let given = number.is_none_or(|n| n == 8 || n == 17);
            let (name, data, context) = (number.map(crate::panic_name), staged.data, logged());
            return Panic { code, name, message, data, given, location, context };
        }
        let mut given = !staged.data.is_empty() && !staged.language;
        let mut data = staged.data;
        let (code, name) = match staged.code {
            Some(own) if own_code(&own) => (own, None),
            Some(other) => {
                data.retain(|(key, _)| key != "code");
                data.push(("code".into(), Datum::Text(other)));
                given = true;
                ("P0017".into(), Some("invalid-panic-code"))
            }
            None => (format!("P{code:04}"), Some(name)),
        };
        Panic { code, name, message, data, given, location, context: logged() }
    }

    /// The report's lines after the first: the location, and the fields of
    /// the contexts marked `@log`.
    pub(crate) fn place(&self) -> String {
        let mut text = format!("\n --> {}", self.location);
        if !self.context.is_empty() {
            let fields: Vec<String> = self.context.iter().map(|(name, value)| format!("{name}={value}")).collect();
            let _ = write!(text, "\ncontext: {}", fields.join(" "));
        }
        text
    }

    /// The report's first lines: `panic[code]: name: message`, and the
    /// data the program gave, a line each.
    pub(crate) fn headline(&self) -> String {
        let mut text = format!("panic[{}]: ", self.code);
        if let Some(name) = self.name {
            text.push_str(name);
            if !self.message.is_empty() {
                text.push_str(": ");
            }
        }
        text.push_str(&self.message);
        if self.given {
            for (key, value) in &self.data {
                let _ = write!(text, "\n  {key}: {}", value.text());
            }
        }
        text
    }

    /// The data as a JSON object, its keys in order, or `null`.
    pub(crate) fn data_json(&self) -> String {
        let mut data: Vec<&(String, Datum)> = self.data.iter().collect();
        data.sort_by(|a, b| a.0.cmp(&b.0));
        match data.is_empty() {
            true => "null".to_string(),
            false => {
                let members: Vec<String> = data
                    .iter()
                    .map(|(key, value)| format!("{}:{}", crate::diagnostics::quoted(key), value.json()))
                    .collect();
                format!("{{{}}}", members.join(","))
            }
        }
    }

    /// The report as one line of `tondo-panic-0.1/1`, with the frames of
    /// `stack`, a JSON array.
    pub(crate) fn json(&self, stack: &str, recovered: bool, suppressed: bool) -> String {
        let data = self.data_json();
        let name = self.name.map_or("null".to_string(), crate::diagnostics::quoted);
        let context = match self.context.is_empty() {
            true => "null".to_string(),
            false => {
                let mut fields: Vec<&(String, String)> = self.context.iter().collect();
                fields.sort();
                let members: Vec<String> = fields
                    .iter()
                    .map(|(name, value)| {
                        format!("{}:{}", crate::diagnostics::quoted(name), crate::diagnostics::quoted(value))
                    })
                    .collect();
                format!("{{{}}}", members.join(","))
            }
        };
        let mut out = format!(
            "{{\"code\":{},\"context\":{context},\"data\":{data},\"error_type\":null,\"format\":\"tondo-panic-0.1/1\",\"kind\":\"panic\",\"message\":{},\"name\":{name},\"recovered\":{recovered},\"source\":{},\"stack\":{stack}",
            crate::diagnostics::quoted(&self.code),
            crate::diagnostics::quoted(&self.message),
            source(&self.location),
        );
        if suppressed {
            out.push_str(",\"suppressed\":true");
        }
        out.push('}');
        out
    }
}

/// A `file:line:column` location as JSON, or `null`.
pub(crate) fn source(location: &str) -> String {
    let mut parts = location.rsplitn(3, ':');
    let (column, line, file) = (parts.next(), parts.next(), parts.next());
    match (file, line.and_then(|l| l.parse::<u32>().ok()), column.and_then(|c| c.parse::<u32>().ok())) {
        (Some(file), Some(line), Some(column)) => {
            format!("{{\"column\":{column},\"file\":{},\"line\":{line}}}", crate::diagnostics::quoted(file))
        }
        _ => "null".into(),
    }
}

/// Whether the program reports its failures as JSON, for tools.
pub(crate) fn json_reports() -> bool {
    super::config::config().panic_format.as_ref().is_some_and(|v| v == "json")
}

// ---------------------------------------------------------------------------
// `recover` (language 15.9)
// ---------------------------------------------------------------------------

/// `testing.failNow`, which ends a test as a failed assertion and which no
/// `recover` stops.
pub const FAIL_NOW: u32 = 2012;

/// A panic on its way to a `recover`: what it says, and its stack as the
/// report writes it and as JSON.
#[derive(Clone)]
pub(crate) struct Record {
    pub(crate) panic: Panic,
    /// The lines after the location: `stack:` and the frames.
    pub(crate) stack: String,
    pub(crate) frames: String,
    /// Not a panic: the deadline of the task's `within` of this index
    /// passed, and the task unwinds to it (11.17).
    pub(crate) deadline: Option<usize>,
    /// Of a deadline, the first panic of the `defer`s that ran as the task
    /// unwound to its `within`, from where it goes on in its place (13.7).
    first: Option<Box<Record>>,
    /// The `recover` whose task ended with it, which alone stops it: those
    /// inside that block unwind (language 15.9). `None` for one of the code
    /// that runs, which the innermost stops.
    owner: Option<Arc<Owner>>,
    /// What a wait for that task gives once its `recover` has the panic:
    /// the same one, told there, and not again as another.
    copy: bool,
    /// Of a `defer` that a cancellation ran, kept while the function's others
    /// run: how deep in cleanups that function is.
    kept: Option<usize>,
    /// Of one that a task of a test ended with, whether anybody heard of it.
    unheard: Option<Arc<crate::testing::Unheard>>,
}

impl Record {
    /// Whether it is `owner`'s.
    fn is_of(&self, owner: &Arc<Owner>) -> bool {
        self.owner.as_ref().is_some_and(|of| Arc::ptr_eq(of, owner))
    }

    /// Whether it is of a `recover` around the tasks of `owner`: theirs, or
    /// one that theirs is inside of.
    fn is_around(&self, owner: &Arc<Owner>) -> bool {
        std::iter::successors(Some(owner.clone()), |owner| owner.around()).any(|owner| self.is_of(&owner))
    }

    /// One of the code that runs.
    fn new(panic: Panic, frames: String, stack: String) -> Record {
        Record {
            panic,
            stack,
            frames,
            deadline: None,
            first: None,
            owner: None,
            copy: false,
            kept: None,
            unheard: None,
        }
    }

    /// Whether it is a deadline behind which nothing panicked yet.
    fn takes(&self) -> bool {
        self.deadline.is_some() && self.first.is_none()
    }

    /// The panic that goes on where this ends: of a deadline, the first of the
    /// `defer`s it ran, if one panicked.
    fn goes_on(mut self: Box<Self>) -> Box<Self> {
        self.first.take().unwrap_or(self)
    }

    fn report(&self) -> String {
        format!("{}{}{}", self.panic.headline(), self.panic.place(), self.stack)
    }

    /// The report, as `suppressed` says it.
    fn text(&self, suppressed: bool) -> String {
        match suppressed {
            true => format!("suppressed while unwinding: {}", self.report()),
            false => self.report(),
        }
    }

    /// Tells a panic that nothing takes any more as the program ends: a test
    /// build tells `tondo test`, where it prevails over a skip.
    fn tell(&self, suppressed: bool) {
        if !crate::testing::terminal(&self.text(suppressed), Some(&self.panic), self.unheard.as_deref()) {
            self.print(false, suppressed);
        }
    }

    /// It stops where nobody reads it, as in a cancelled task (15.9).
    fn stops_unread(&self) {
        self.suppressed(false);
    }

    /// Written as suppressed, and dropped: who has the one it came after, which `read`
    /// says of, has heard of it too. Where nobody has, and a skip ended the test, the
    /// test fails with it, and it is not written here as well (testing 7.4).
    fn suppressed(&self, read: bool) {
        if !goes_with(self, read) {
            self.print(false, true);
        }
    }

    /// Written as suppressed as it comes, before the cleanup that it ends says whether
    /// somebody has it (`settles`): the process may end first.
    fn comes_suppressed(&self) {
        crate::console::flush_before_errors();
        let line = self.line(false, true);
        if !self.unheard.as_ref().is_some_and(|unheard| unheard.suppressed(&line)) {
            crate::console::tell(line.as_bytes());
        }
    }

    /// Writes the report to standard error, as text or as JSON. The program may go
    /// on, as after one suppressed.
    fn print(&self, recovered: bool, suppressed: bool) {
        crate::console::flush_before_errors();
        crate::console::tell(self.line(recovered, suppressed).as_bytes());
    }

    fn line(&self, recovered: bool, suppressed: bool) -> String {
        match json_reports() {
            true => format!("{}\n", self.panic.json(&self.frames, recovered, suppressed)),
            false => format!("{}\n", self.text(suppressed)),
        }
    }
}

/// Whether a panic of the running task's cleanups comes behind another, which
/// suppresses it. A deadline is no panic: behind one, the first is told where it
/// stops.
fn behind(task: &Task) -> bool {
    task.paused.iter().any(|held| held.as_ref().is_none_or(|held| !held.takes()))
}

pub(crate) fn task<'a>() -> Option<&'a mut Task> {
    unsafe { crate::tasks::current().as_mut() }
}

/// Whether a panic with `code` stops at a `recover` of the running task:
/// one of the language's, but a deadlock and those of the test runner, in
/// a task running a `recover` or belonging to one, with no call of C between.
fn recoverable(code: u32) -> bool {
    let holds = crate::live::holds_panics();
    let stops = |task: &Task| match below_c(task) {
        // Held for a fix, it goes up no further than C (`tondo_rt_panic_held`).
        true => holds && task.paused.is_empty(),
        false => holds || !task.recovers.is_empty() || belongs(task),
    };
    code != 13 && code < 2000 && task().is_some_and(|task| stops(task))
}

/// Whether the running task is in a function that C called since it entered
/// its innermost `recover`, or since it started if it runs none. No panic
/// unwinds from there: C's frames are in the way, and C would go on with what
/// nobody gave it (language 15.9).
fn below_c(task: &Task) -> bool {
    task.blocks.below_c()
}

/// Whether a panic that another task ended with ends the program here: there is
/// no way on for it but through C (`below_c`). Never in the tests of the runtime,
/// which read where it goes.
fn ends_below_c(task: &Task) -> bool {
    below_c(task) && !cfg!(test)
}

fn belongs(task: &Task) -> bool {
    task.owner.is_some() && !task.free.load(Ordering::Acquire)
}

/// A `recover` that tasks started in its block belong to (language 15.9):
/// the first panic one of them ends with stops the task that runs it.
pub(crate) struct Owner(Mutex<Stop>);

struct Stop {
    /// The task that runs the `recover`, `None` once it ended.
    task: Option<usize>,
    panic: Option<Box<Record>>,
    /// The checks that left that panic for a later one (`Task::hears_late`).
    put_off: u8,
    /// How many `recover`s of that task are around this one.
    level: usize,
    /// The `recover` around it, when that one has tasks, until this one ends:
    /// of the task that runs it, or the one that task belongs to.
    outer: Option<Arc<Owner>>,
    /// The program ended in the task that runs it before it took that panic,
    /// which nobody was told of: it is left to whoever waits for its task.
    left: bool,
}

impl Stop {
    /// What it has for `task`, which runs its `recover`, with `level` others around.
    fn reason(&self, task: &Task, level: usize) -> Option<Reason> {
        let at = task.blocks.place(Block::Recover, level);
        self.panic.as_ref().map(|panic| if panic.deadline.is_some() { Reason::Ended(at) } else { Reason::Panic(at) })
    }
}

impl Owner {
    fn state(&self) -> std::sync::MutexGuard<'_, Stop> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The `recover` it is inside of: the one its task belonged to is no
    /// longer, once that task is detached.
    fn around(&self) -> Option<Arc<Owner>> {
        let state = self.state();
        let outer = state.outer.clone()?;
        // Under the lock: the task cannot leave the `recover` meanwhile.
        let left = state.task.is_some_and(|at| {
            let task = unsafe { &*(at as *const Task) };
            !belongs(task) && task.owner.as_ref().is_some_and(|of| Arc::ptr_eq(of, &outer))
        });
        (!left).then_some(outer)
    }

    /// The `recover` ends: what a task of it delivered and the running
    /// task has not taken.
    fn close(&self) -> Option<Box<Record>> {
        let mut state = self.state();
        state.task = None;
        state.outer = None;
        state.panic.take()
    }

    /// The program ends in the task that runs the `recover`, which takes no
    /// panic any more.
    fn leave(&self) {
        let mut state = self.state();
        state.task = None;
        state.outer = None;
        state.left = state.panic.take().is_some();
    }
}

/// The `recover` a task started now belongs to: the innermost one the
/// running task runs, or the one that task belongs to.
pub(crate) fn owner_of_new() -> Option<Arc<Owner>> {
    let task = task()?;
    let at = task as *mut Task as usize;
    let belongs = belongs(task);
    let own = || task.owner.clone().filter(|_| belongs);
    let Some((innermost, around)) = task.recovers.split_last_mut() else { return own() };
    let level = around.len();
    let make = || {
        let outer = around.iter().rev().find_map(Option::clone).or_else(own);
        Arc::new(Owner(Mutex::new(Stop { task: Some(at), panic: None, put_off: 0, level, outer, left: false })))
    };
    Some(innermost.get_or_insert_with(make).clone())
}

/// A task ended with `panic`: its `recover` takes it, while it runs, and
/// stops. What the task's `Join` holds of it, and whether the `recover` has
/// it: then only a wait finds it there, as it has no value to give.
pub(crate) fn deliver(task: &Task, mut panic: Box<Record>) -> (Box<Record>, bool) {
    if panic.unheard.is_none() && panic.deadline.is_none() {
        panic.unheard = crate::testing::ended_in(&panic.panic, || panic.report());
    }
    let Some(owner) = task.owner.as_ref().filter(|_| belongs(task)) else { return (panic, false) };
    // It waited for another task of the same `recover`, or of one around it,
    // which has the panic.
    if panic.copy && panic.is_around(owner) {
        return (panic, true);
    }
    let mut state = owner.state();
    let Some(at) = state.task else { return (panic, false) };
    panic.owner = Some(owner.clone());
    if state.panic.is_some() {
        return (panic, false);
    }
    panic.copy = false;
    let copy = Box::new(Record { copy: true, ..(*panic).clone() });
    (state.panic, state.put_off) = (Some(panic), 0);
    // Under the lock: the task cannot leave the `recover` meanwhile.
    unsafe { crate::tasks::alarm(at as *mut Task, state.level, Reason::Panic) };
    (copy, true)
}

/// Ends what a tool has a task run in the `recover` of `owner` (`evaluated`), from
/// another thread, as soon as it can: its wait ends, and it unwinds past what it is
/// inside of, its cleanups run, but not through C, which it leaves first. Nothing
/// comes of it if that is over.
pub(crate) fn ends_evaluated(owner: &Arc<Owner>, why: &str) {
    let mut state = owner.state();
    let Some(at) = state.task.filter(|_| state.panic.is_none()) else { return };
    (state.panic, state.put_off) = (Some(untold(Some(PAST_ALL), why.into())), 0);
    // Under the lock: the task cannot leave the `recover` meanwhile.
    unsafe { crate::tasks::alarm(at as *mut Task, state.level, Reason::Ended) };
}

/// The `recover`s of `task` that have the panic of a task of theirs, which has not
/// gone on in it yet, the innermost first.
pub(crate) fn panics(task: &Task) -> impl Iterator<Item = Reason> {
    let alarmed = task.alarm.load(Ordering::Acquire);
    let recovers = task.recovers.iter().enumerate().rev().filter(move |_| alarmed);
    recovers.filter_map(|(level, owner)| owner.as_ref()?.state().reason(task, level))
}

/// Counts a check that leaves for a later one each panic of `panics` that `stops` the
/// task there, and gives the most that one of them was left. One that waits for a
/// cleanup to end counts none.
pub(crate) fn put_off(task: &Task, stops: impl Fn(Reason) -> bool) -> u8 {
    let mut most = 0;
    for (level, owner) in task.recovers.iter().enumerate() {
        let Some(owner) = owner else { continue };
        let mut state = owner.state();
        if state.reason(task, level).is_some_and(&stops) {
            state.put_off = state.put_off.saturating_add(1);
            most = most.max(state.put_off);
        }
    }
    most
}

/// The running task unwinds from here, for `reason`: to its `recover` or its
/// `within`. A cancel, which compiled code asks for, unwinds with nothing to say.
fn unwinds_for(task: &mut Task, reason: Reason) {
    match reason {
        Reason::Cancel => {}
        Reason::Panic(at) | Reason::Ended(at) => {
            let level = task.blocks.level(Block::Recover, at);
            let owner = level.and_then(|level| task.recovers.get(level)?.as_ref());
            let panic = owner.and_then(|owner| owner.state().panic.take());
            calm(task);
            if let Some(panic) = panic {
                unwind_from(task, panic);
            }
        }
        Reason::Deadline(at) => {
            if let Some(level) = task.blocks.level(Block::Within, at) {
                unwinds_untold(task, Some(level), String::new());
            }
        }
    }
}

/// A turn of a loop that waits for what another task changes, which changed
/// nothing: the panic of a task of a `recover` goes on here, as at
/// `tasks.checkpoint()`.
pub(crate) fn turns(task: &mut Task) {
    if let Some(reason) = task.panic_stops_at(Place::Checkpoint).filter(|_| task.unwinding.is_none()) {
        unwinds_for(task, reason);
    }
}

/// The running task unwinds from a panic of a task of one of its
/// `recover`s, which that one stops, in the cleanups of another too, where
/// it is reported as every panic is (15.7). In a function that C called it ends
/// the program.
fn unwind_from(task: &mut Task, panic: Box<Record>) {
    // What a tool ends is no panic, which nobody is told.
    if panic.deadline.is_none() {
        if ends_below_c(task) {
            end_with(panic)
        }
        if behind(task) {
            panic.comes_suppressed();
        }
    }
    task.unwinding = Some(panic);
    crate::tasks::attend(true);
}

/// The reports of the panics that tasks of the `recover`s of `task` ended with,
/// and that it has not taken: as while C runs what it called, or in a cleanup.
pub(crate) fn untaken(task: &Task) -> Vec<String> {
    let owners = task.recovers.iter().flatten();
    owners.filter_map(|owner| Some(owner.state().panic.as_ref()?.report())).collect()
}

/// After a wait for a task whose panic went to its `recover`: the wait has
/// nothing to give, so the panic goes on here, as a wait's (`rethrow`).
/// Where the running task runs that `recover`, which has not taken it, it
/// is the one the `recover` holds; otherwise the wait's own `copy`, as in
/// another task, or in a cleanup of the unwinding of that same panic.
pub(crate) fn delivered(copy: Box<Record>) {
    let Some(task) = task() else { return };
    let held =
        task.recovers.iter().flatten().find(|owner| copy.is_of(owner)).and_then(|owner| owner.state().panic.take());
    calm(task);
    rethrow(held.unwrap_or(copy), true);
}

/// Ends the alarm when no `recover` of the task holds a panic any more.
#[inline]
fn calm(task: &mut Task) {
    if task.alarm.load(Ordering::Acquire) {
        calm_down(task);
    }
}

#[cold]
#[inline(never)]
fn calm_down(task: &mut Task) {
    let states: Vec<_> = task.recovers.iter().flatten().map(|owner| owner.state()).collect();
    if states.iter().all(|state| state.panic.is_none()) && task.alarm.swap(false, Ordering::AcqRel) {
        drop(states);
        crate::tasks::attend(false);
        if matches!(task.told, Some(Reason::Panic(_) | Reason::Ended(_))) {
            task.take_told();
        }
    }
}

/// Records a panic that a `recover` stops, which compiled code unwinds
/// from when the call returns; false for one that ends the program. A
/// panic while another unwinds is the first's: one in a cleanup is
/// reported as suppressed, and its own cleanup unwinds it.
pub(crate) unsafe fn record(code: u32, message: *const Str, location: *const Str) -> bool {
    if !recoverable(code) {
        return false;
    }
    let Some(task) = task() else { return false };
    if task.unwinding.is_some() {
        return true;
    }
    let message = match message.is_null() {
        true => String::new(),
        false => text(message),
    };
    let mut location = text(location);
    if location.starts_with("<std>/") {
        location = crate::trace::caller().unwrap_or(location);
    }
    let resumed = resumed_stack();
    let panic = Panic::new(code, crate::panic_name(code), message, location);
    let text = panic.headline();
    if crate::events::on() {
        crate::events::add(crate::events::What::Panicked(format!("{text} at {}", panic.location)));
    }
    crate::tasks::flight_step(|| crate::diagnostics::Did::Panicked(text.clone()));
    crate::debugger::recovering(&text);
    let record = match resumed {
        Some(stack) => Record::new(panic, frames_of(&stack), stack),
        None => {
            let stack = crate::trace::report();
            Record::new(panic, crate::trace::report_json(), stack)
        }
    };
    if behind(task) {
        record.print(false, true);
    }
    task.unwinding = Some(Box::new(record));
    crate::tasks::attend(true);
    true
}

/// Asked where a statement of a live build unwinds from a panic that no
/// `recover` stops, under `tondo run --watch`: the task waits at the program's
/// innermost frame, the program going on, until the code changes. Then that
/// function starts again: the statement of its caller that called it, with all
/// the caller has, on the new code; or, without a caller, its own statement,
/// also where the caller is C, whose frames nothing unwinds.
/// A panic of the standard library waits at the program's call.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_panic_held() -> u8 {
    let Some(task) = task() else { return 0 };
    let below = below_c(task);
    let stops = !task.paused.is_empty() || (!below && (!task.recovers.is_empty() || belongs(task)));
    // A deadline that passed is no panic to fix: its `within` stops it (11.17).
    let panicked = task.unwinding.as_ref().is_some_and(|record| record.deadline.is_none());
    if !crate::live::holds_panics() || stops || !panicked {
        return 0;
    }
    let fp = crate::trace::frame_pointer();
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    // The frames up to the call of C that called this back, if one did.
    let c = if below { crate::tasks::innermost_call(bounds) } else { usize::MAX };
    let callers = crate::trace::own_callers(fp, bounds).take_while(|caller| caller.fp < c);
    let mut places = callers.filter_map(|caller| Some(crate::trace::scopes_at(caller.address).first()?.1.clone()));
    let own = |place: &String| !place.starts_with("<std>/");
    let Some(place) = places.next().filter(own) else {
        // C called the standard library, where nothing starts again.
        if below && !places.any(|place| own(&place)) {
            let panic = task.unwinding.take().expect("a panic that unwinds");
            crate::tasks::attend(false);
            end_with(panic)
        }
        return 0;
    };
    if !std::mem::take(&mut task.retrying) {
        let text = task.unwinding.as_ref().map_or(String::new(), |record| {
            record.print(false, false);
            record.panic.headline()
        });
        // One write, so that a reader of the stream, as `run_output`, never
        // finds half of it: `eprintln!` writes each piece of its format.
        let said = format!("tondo: task {} waits here: save a fix, and this function starts again\n", task.id);
        crate::console::tell(said.as_bytes());
        // A debugger stops here first, and a fix may come while it does.
        let patches = crate::live::patches();
        crate::debugger::panicked(&text, Some(patches));
        let frame = crate::tasks::probe_of(unsafe { *(fp as *const usize) });
        if patches == crate::live::patches() && !crate::live::wait_for_patch(task.id, place, text, frame) {
            // Cancelled: the panic, already told, does not go through C.
            if below {
                task.unwinding = None;
                crate::tasks::attend(false);
                end_told()
            }
            return 0;
        }
        // Its caller's statement calls it again.
        if places.any(|place| own(&place)) {
            task.retrying = true;
            return 0;
        }
    } else {
        crate::debugger::called_again();
    }
    task.unwinding = None;
    crate::tasks::attend(false);
    1
}

/// A task that ends in a panic a held statement did not keep: the program
/// ends, as it would have where the panic was.
pub(crate) fn unheld(task: &mut crate::tasks::Task) {
    if crate::live::holds_panics()
        && task.recovers.is_empty()
        && !belongs(task)
        && let Some(record) = task.unwinding.take()
    {
        record.print(false, false);
        crate::tasks::end_all(crate::PANIC_EXIT_CODE)
    }
}

/// The text of an expression that a tool compiled, or why there is none.
pub(crate) fn expression(code: u64, addresses: &[u64]) -> Result<String, String> {
    evaluated(|| {
        let made = unsafe { crate::compiled::evaluate(code, addresses.as_ptr() as u64) };
        let said = match made.is_null() {
            true => Err("the expression gave nothing".to_string()),
            false => Ok(String::from_utf8_lossy(unsafe { crate::str_bytes(&made) }).into_owned()),
        };
        unsafe { crate::tondo_rt_str_release(made) };
        said
    })
}

/// What `evaluate` gives, code of a tool that the running task runs, or what it
/// panicked with, which stops here, as at a `recover` of its own: the task goes
/// on as it was, also from a panic it was stopped in or whose cleanups it runs,
/// which suppress none of the expression's. A cancel of the task, or a deadline
/// or a panic of a block around, ends the expression's waits, as those of a
/// `defer`, and no more here: the task is at a line that waits for nothing, and
/// stops where it would have without a tool.
pub(crate) fn evaluated<T>(evaluate: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let Some(task) = task() else { return evaluate() };
    let before = evaluates(task);
    let said = evaluate();
    match evaluated_failed(task, before) {
        Some(why) => Err(why),
        None => said,
    }
}

/// What `show` gives, which runs a `debug.View` of the program for the debugger.
/// A view that panics ends the program (14.42 of the library), also where the
/// task runs a `recover`, which is not around the view. A cancel of the task ends
/// the view's waits alone, as those of a `defer`.
pub(crate) fn viewed(show: impl FnOnce() -> String) -> String {
    let Some(task) = task() else { return show() };
    let around = recoverable(8).then(|| evaluates(task));
    crate::tasks::defer_starts();
    let shown = show();
    let cut = crate::tasks::tools_code_ends(task);
    let panicked = task.unwinding.take_if(|record| around.is_some() && !record.takes()).map(Record::goes_on);
    if panicked.is_some() {
        crate::tasks::attend(false);
    }
    if let Some(before) = around {
        evaluated_failed(task, before);
    }
    match panicked {
        Some(record) => end_with(record),
        None if cut => "(its view waits, and its task is cancelled)".into(),
        None => shown,
    }
}

/// Whether the `debug.View` that ran left with nothing to show: it panicked, or
/// a cancel of its task ended its wait.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_view_left() -> u8 {
    task().is_some_and(|task| task.unwinding.is_some() || task.is_cut()).into()
}

/// What the running task was at before a tool's code ran on it: what it unwinds
/// from, the cleanups it is in, and whether it ran such code already.
type Before = (Option<Box<Record>>, Vec<Option<Box<Record>>>, bool);

fn evaluates(task: &mut Task) -> Before {
    let ran = task.shows(crate::tasks::EVALUATES, true);
    let before = (task.unwinding.take(), std::mem::take(&mut task.paused), ran);
    crate::tasks::defer_starts();
    tondo_rt_recover_enter();
    before
}

/// The tool's code ended, and the task is as it was: why it gave nothing, when
/// something ended it.
fn evaluated_failed(task: &mut Task, (unwinding, cleans, ran): Before) -> Option<String> {
    task.shows(crate::tasks::EVALUATES, ran);
    let of_a_task = recover_over(task).and_then(|owner| owner.close());
    let cancelled = crate::tasks::tools_code_ends(task);
    calm(task);
    // Those of the expression are over. Not `=`, which releases a `Vec`: only the
    // end of a task does, and so has it in place.
    debug_assert!(task.paused.is_empty());
    task.paused.extend(cleans);
    let ended = task.unwinding.take();
    task.unwinding = unwinding;
    if let Some(record) = ended {
        crate::tasks::attend(false);
        let record = record.goes_on();
        let why = match record.deadline {
            Some(PAST_ALL) => record.panic.message.clone(),
            Some(_) => "the deadline of a `within` around it passed while it waited".into(),
            None => record.panic.headline(),
        };
        waits_again(task, record);
        return Some(why);
    }
    match of_a_task {
        Some(record) if record.takes() => Some(record.panic.message.clone()),
        Some(record) => Some(record.panic.headline()),
        None => cancelled.then(|| "its task was cancelled, which ends its waits".into()),
    }
}

/// A panic that a task of a `recover` around delivered, and that what a tool ran
/// here took, is again where the running task finds it by itself. No other one is
/// of the program.
fn waits_again(task: &mut Task, record: Box<Record>) {
    let mut around = task.recovers.iter().flatten().cloned();
    let Some(owner) = around.find(|owner| !record.copy && record.is_of(owner)) else { return };
    let mut state = owner.state();
    if let Some(other) = state.panic.replace(record) {
        other.print(false, true);
    }
    unsafe { crate::tasks::alarm(task, state.level, Reason::Panic) };
}

/// A panic that a task ended with goes on in the task that waits for it:
/// recorded when a `recover` there stops it, or the end of the program.
/// One while another unwinds, or in a cleanup, is reported as suppressed;
/// one a wait gives in a cleanup ends that cleanup too, as a panic of its
/// own would, as the code after the wait would read zeros for a value. A
/// copy was told where its panic went, and is not reported as another.
pub(crate) fn rethrow(record: Box<Record>, waited: bool) {
    let code = record.panic.code.strip_prefix('P').and_then(|c| c.parse().ok()).unwrap_or(8);
    let Some(task) = task() else { return };
    // The cleanup it would end may have called the C that called this.
    if waited && task.unwinding.is_none() && !task.paused.is_empty() && ends_below_c(task) {
        end_with(record)
    }
    let suppressed = behind(task) || task.unwinding.as_ref().is_some_and(|held| !held.takes());
    if suppressed {
        if task.unwinding.is_some() || !waited {
            if !record.copy {
                record.suppressed(reads(task));
            }
            return;
        }
        if !record.copy {
            record.comes_suppressed();
        }
    } else if !recoverable(code) {
        // Behind a deadline too: past its `within` nothing would stop it.
        end_with(record)
    }
    match &mut task.unwinding {
        Some(deadline) => deadline.first = Some(record),
        None => {
            task.unwinding = Some(record);
            crate::tasks::attend(true);
        }
    }
}

/// Whether somebody has the panic that the task unwinds from, or whose cleanups
/// it runs. A `recover` has it for its code, which nobody reads where the task
/// is cancelled, but in a `defer` (15.9). With none around it the task ends
/// with it, and it is told unless whoever waits has it.
fn reads(task: &Task) -> bool {
    if !crate::tasks::cancelled_itself() {
        return true;
    }
    let held = task.paused.last().and_then(|held| held.as_ref());
    if task.unwinding.as_ref().or(held).is_some_and(|panic| panic.deadline.is_some()) {
        return task.blocks.runs_defer();
    }
    // One that a cleanup entered is not around what it cleans up after.
    let around = task.blocks.unwindings().saturating_sub(usize::from(task.unwinding.is_none()));
    task.blocks.recover_in(around).is_none_or(|outside| outside.iter().any(|block| matches!(block, Block::Defer(_))))
}

/// A suppressed panic is dropped: who has the one it came after, which `read` says
/// of, has heard of it too. A copy says nothing of its panic, which went elsewhere.
/// Whether the test fails with it, as nobody has and a skip ended it.
fn goes_with(panic: &Record, read: bool) -> bool {
    let Some(unheard) = panic.unheard.as_ref().filter(|_| !panic.copy) else { return false };
    if read {
        unheard.heard();
    }
    unheard.dropped()
}

/// The program ends in the running task with a panic that another ended with.
fn end_with(record: Box<Record>) -> ! {
    crate::tasks::panics_for_good();
    tell_the_end(record);
    end_told()
}

/// The program ends in the running task with a panic that was reported.
fn end_told() -> ! {
    crate::tasks::ends_in_panic();
    run_cleanups();
    crate::tasks::end_all(crate::PANIC_EXIT_CODE)
}

/// Reports a panic that a task ended with and that ends the program. As
/// `end_in_panic` does: one after another that does, as in a cleanup that
/// one runs, is reported as suppressed.
fn tell_the_end(record: Box<Record>) {
    crate::tasks::stop_point();
    let suppressed = PANICKING.fetch_add(1, Ordering::SeqCst) > 0;
    let left = record.owner.as_ref().is_some_and(|owner| owner.state().left);
    if !(suppressed && record.copy) || left {
        record.tell(suppressed);
    }
}

/// A panic that a task ended with, whose `Join` nobody can wait for any
/// more, as one that a dead cycle held (16.7): it ends the program, as it
/// would where the `Join` was let go of, but in no task: the task that runs
/// here, if one does, has nothing to do with it, and is cancelled as every
/// other is, or goes on where they do. Once the program's time is over, whoever collects
/// goes on only to let go of its lock (`tasks::enter_tondo`): it tells of nothing.
pub(crate) fn nobodys(record: Box<Record>) {
    if crate::tasks::over() && crate::cycles::collects_here() {
        return;
    }
    tell_the_end(record);
    crate::tasks::abandon_from_any(crate::PANIC_EXIT_CODE);
}

/// The `within` at `level` ended: the task no longer unwinds to it, nor
/// will once the `defer`s that a cancellation runs have.
pub(crate) fn deadline_gone(task: &mut Task, level: usize) {
    let kept = |record: &Record| record.deadline == Some(level) && record.kept == Some(task.blocks.defers());
    if matches!(task.paused.last(), Some(Some(record)) if kept(record)) {
        kept_gone(task);
    }
    if task.unwinding.as_ref().is_some_and(|record| record.deadline == Some(level)) {
        task.unwinding = task.unwinding.take().and_then(|held| held.first);
        if task.unwinding.is_none() {
            crate::tasks::attend(false);
        }
    }
}

/// `deadline_gone` of one kept until the `defer`s have run: the first panic
/// behind it, if there is one, is kept in its place.
#[cold]
#[inline(never)]
fn kept_gone(task: &mut Task) {
    settle(task);
    if let Some(mut panic) = goes_again(task).flatten().and_then(|held| held.first) {
        panic.kept = Some(task.blocks.defers());
        pauses(task, Some(panic));
    }
}

/// Whether the running task unwinds from a panic: compiled code asks after
/// a call that may panic.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unwinding() -> u8 {
    let Some(task) = task() else { return 0 };
    if !task.recovers.is_empty() {
        crate::tasks::asks();
    }
    starts(task, Place::Other);
    u8::from(task.unwinding.is_some())
}

/// The running task starts to unwind for what it was told, or for a panic that
/// stops it where `place` asks. One that unwinds goes on alone: it may stop before
/// the `recover` of another.
fn starts(task: &mut Task, place: Place) {
    let told = task.take_told();
    if task.unwinding.is_none()
        && let Some(reason) = told.or_else(|| task.panic_stops_at(place))
    {
        unwinds_for(task, reason);
    }
}

/// The level of no `within`: what unwinds to it passes every `recover` and every
/// `within`, up to `evaluated`.
const PAST_ALL: usize = usize::MAX;

/// The running task unwinds from here with no panic: from a `deadline`, or as
/// what a tool has it run cannot go on, `message` says why.
fn unwinds_untold(task: &mut Task, deadline: Option<usize>, message: String) {
    task.unwinding = Some(untold(deadline, message));
    crate::tasks::attend(true);
}

fn untold(deadline: Option<usize>, message: String) -> Box<Record> {
    let (code, location, data, context) = (String::new(), String::new(), Vec::new(), Vec::new());
    let panic = Panic { code, name: None, message, data, given: false, location, context };
    Box::new(Record { deadline, ..Record::new(panic, String::from("[]"), String::new()) })
}

/// What a tool has the running task run ends here, for `why`, and the task goes
/// on as it was.
#[cold]
pub(crate) fn evaluated_fails(task: &mut Task, why: String) {
    if task.unwinding.is_none() {
        unwinds_untold(task, Some(PAST_ALL), why);
    }
}

/// Whether the running task runs a breakpoint's condition in a run that is
/// recorded or replayed, where it cannot do `what`, and fails: what other tasks
/// did meanwhile would be of no recording, as the condition's own calls are not.
#[inline(always)]
pub(crate) fn alone_cannot(what: &'static str) -> bool {
    crate::replay::on() && fails_alone(what)
}

#[cold]
#[inline(never)]
fn fails_alone(what: &'static str) -> bool {
    let Some(task) = task().filter(|task| task.is_showing(crate::tasks::ALONE)) else { return false };
    evaluated_fails(task, format!("it {what}, which it cannot in a run that is recorded or replayed"));
    true
}

/// A wait that a passed deadline or a `recover`'s alarm ended, in a native
/// that then gives back nothing: the unwinding to the `within` or the
/// `recover` starts here, as the check after the call would start it, so
/// that check delivers it at once and the code after the call does not run
/// (language 11.15). A task's own cancellation marks the task, and the check
/// after the call stops it for that mark alone (`cancel_stops`): a native that
/// gives back nothing for a cancel has to leave it, here or as `given_nothing`
/// does, or the code after the call goes on with nothing. A `defer` was marked as
/// its wait ended (`is_told_to`).
pub(crate) fn start_noted() {
    let Some(task) = task() else { return };
    if task.told.is_none() && task.stops_at(Place::Before, None).is_some_and(|stop| stop.reason == Reason::Cancel) {
        task.is_cut_short();
        return;
    }
    starts(task, Place::Before);
}

/// Whether the running task unwinds: a native whose wait ended so may give
/// back null and make nothing. What it gives all the same, the way of the
/// unwinding after the call lets go of.
pub(crate) fn unwinds() -> bool {
    task().is_some_and(|task| task.unwinding.is_some())
}

/// Whether the running task is in the cleanups of a panic's unwinding, or
/// of a passed deadline's, which hold its record: what they let go of is
/// dropped by the unwinding, as a `Process` whose stages its release then
/// ends (19.2 of the library).
pub(crate) fn cleaning_up() -> bool {
    task().is_some_and(|task| matches!(task.paused.last(), Some(Some(_))))
}

/// Whether the running task already unwinds, asked by the check after a
/// statement that gave a counted value the unwinding's way does not
/// release: a panic of a task of its `recover`, or a passed deadline, waits
/// for the next check, by when the value is the frame's (language 15.9).
/// The reason to ask stays up until then.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unwinding_own() -> u8 {
    task().map_or(0, |task| u8::from(task.unwinding.is_some()))
}

/// `tondo_rt_unwinding`, asked after a statement that may have done what a `defer`
/// registered next undoes, as any of the library: the panic of a task of its
/// `recover` waits for a later check, but only so long (`Task::hears_late`).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unwinding_later() -> u8 {
    let Some(task) = task() else { return 0 };
    if !task.recovers.is_empty() {
        crate::tasks::asks();
    }
    if task.unwinding.is_none() && task.hears_late() {
        starts(task, Place::Other);
    }
    u8::from(task.unwinding.is_some())
}

/// At the start of a frame's cleanups on the way of a panic: the panic
/// waits, so that the cleanups run as code does.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unwind_hold() {
    let Some(task) = task() else { return };
    let held = task.unwinding.take();
    if held.is_some() {
        crate::tasks::attend(false);
    }
    pauses(task, held);
}

/// After the cleanups: the panic goes on, to the caller.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unwind_resume() {
    let Some(task) = task() else { return };
    settle(task);
    if let Some(held) = goes_again(task).flatten() {
        task.unwinding = Some(held);
        crate::tasks::attend(true);
    }
}

/// `tondo_rt_unwind_resume` where the function then returns: with the
/// frame of the compiled code that calls it, whose frame record holds the
/// caller's frame, then the return address.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unwind_return() {
    std::arch::naked_asm!("mov rdi, rbp", "jmp {resume}", resume = sym resume_returning)
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unwind_return() {
    std::arch::naked_asm!("mov x0, x29", "b {resume}", resume = sym resume_returning)
}

/// The function returns to its caller's way when the call was a
/// `try_call`: its return address becomes the call's handler, and the
/// caller unwinds from there without a check after each call.
unsafe extern "C" fn resume_returning(frame: *mut usize) {
    tondo_rt_unwind_resume();
    if task().is_some_and(|task| task.unwinding.is_some()) {
        let returns = unsafe { frame.add(1) };
        if let Some(handler) = crate::trace::handler(unsafe { *returns }) {
            unsafe { *returns = handler };
        }
    }
}

/// Where code with no cleanups of its own between two frames, as the thunk
/// of a function used as a value, returns when its callee unwinds: on to
/// its caller's way, as `tondo_rt_unwind_return` does, the panic untouched.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unwind_pass() {
    std::arch::naked_asm!("mov rdi, rbp", "jmp {pass}", pass = sym pass_returning)
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unwind_pass() {
    std::arch::naked_asm!("mov x0, x29", "b {pass}", pass = sym pass_returning)
}

unsafe extern "C" fn pass_returning(frame: *mut usize) {
    if task().is_some_and(|task| task.unwinding.is_some()) {
        let returns = unsafe { frame.add(1) };
        if let Some(handler) = crate::trace::handler(unsafe { *returns }) {
            unsafe { *returns = handler };
        }
    }
}

/// A cleanup is over: the first panic behind a deadline goes on from its
/// `within`, and any other, already reported as suppressed, is dropped.
#[inline]
fn settle(task: &mut crate::tasks::Task) {
    if !task.paused.is_empty() && task.unwinding.is_some() {
        settles(task);
    }
}

/// Out of line, as every `defer` asks and hardly one panicked.
#[cold]
#[inline(never)]
fn settles(task: &mut Task) {
    let Some(panic) = task.unwinding.take() else { return };
    crate::tasks::attend(false);
    let (panic, read) = (panic.goes_on(), reads(task));
    match task.paused.last_mut() {
        Some(Some(held)) if held.takes() && panic.deadline.is_none() => held.first = Some(panic),
        _ => _ = goes_with(&panic, read),
    }
}

/// Before a `defer` runs: one that ran before it and panicked is done. On
/// the way of a cancellation nothing follows a `defer` but the next, so its
/// panic waits for them here, as one that unwinds does (language 13.7).
#[inline]
pub(crate) fn defer_runs(task: &mut Task) {
    settle(task);
    if task.unwinding.is_some() {
        keeps(task);
    }
}

/// Out of line, as `settles` is.
#[cold]
#[inline(never)]
fn keeps(task: &mut Task) {
    let Some(panic) = task.unwinding.take() else { return };
    crate::tasks::attend(false);
    let kept = Some(task.blocks.defers());
    pauses(task, Some(Box::new(Record { kept, ..*panic })));
}

/// A function returns because its task is cancelled. Called in the block of
/// a `recover`, the panic of a `defer` of its stops there.
pub(crate) fn cancel_returns(task: &mut Task) {
    defers_ran(task);
    if task.blocks.innermost_recover_runs() {
        stop_unread(task);
    }
}

/// The program ends in the running task, with a panic that no `recover`
/// stops or a test's skip, and its frames never return. Its `recover`s are
/// over, also for the cleanups registered inside them, and the one it belongs
/// to stops nothing more of it: a panic of those cleanups ends each as one
/// outside any `recover`, which is told. That of a task of those `recover`s
/// goes on in whoever waits for the task, as a cleanup may do and recover it,
/// whether it came before or comes now. What the frames unwound from is over
/// too: no cleanup after them runs as one of that unwinding, which would
/// cancel the tasks it starts. A panic on its way to a `recover` is told here,
/// as that one never has it.
fn frames_left() {
    let Some(task) = task() else { return };
    let unwinding = task.unwinding.take();
    if unwinding.is_some() {
        crate::tasks::attend(false);
    }
    // One after the first was told as it came (`record`).
    let held = std::mem::take(&mut task.paused).into_iter().chain([unwinding]).map_while(|held| held);
    let first = held.map(Record::goes_on).find(|panic| panic.deadline.is_none());
    if let Some(panic) = first.filter(|panic| !panic.copy) {
        panic.tell(true);
    }
    task.free.store(true, Ordering::Release);
    for owner in std::mem::take(&mut task.recovers).into_iter().flatten() {
        owner.leave();
    }
    task.blocks.leave_all(Block::Recover);
    task.blocks.leave_all(Block::Unwinding);
    calm(task);
}

/// A cleanup that a panic nothing recovers runs has ended: what unwound out
/// of it stops here, as the deadline of a `within` that it was registered
/// inside.
pub(crate) fn cleanup_ran() {
    if let Some(task) = task() {
        stop_unread(task);
    }
}

/// The panic of a `defer` stops at a block that a cancellation leaves, whose
/// `err` nobody reads: it is reported as suppressed (language 15.9). In a
/// cleanup that holds another it was told as it came, and a deadline is no
/// panic.
fn stop_unread(task: &mut Task) {
    if let Some(panic) = task.unwinding.take().map(Record::goes_on) {
        crate::tasks::attend(false);
        if !behind(task) && !panic.copy && panic.deadline.is_none() {
            panic.stops_unread();
        }
    }
}

/// The function whose `defer`s a cancellation ran has run them all: the
/// panic of one goes on.
fn defers_ran(task: &mut Task) {
    if matches!(task.paused.last(), Some(Some(record)) if record.kept == Some(task.blocks.defers())) {
        settle(task);
        task.unwinding = goes_again(task).flatten().map(|panic| Box::new(Record { kept: None, ..*panic }));
        crate::tasks::attend(true);
    }
}

/// A live build ran the `defer`s of what starts again: the panic of one
/// goes on from there.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_defers_ran() {
    if let Some(task) = task() {
        defers_ran(task);
    }
}

/// The innermost `recover` of the task is over.
fn recover_over(task: &mut Task) -> Option<Arc<Owner>> {
    let owner = task.recovers.pop()?;
    task.blocks.leave(Block::Recover);
    owner
}

/// What unwinds waits while cleanups run, or as its `recover` reads it.
fn pauses(task: &mut Task, held: Option<Box<Record>>) {
    task.paused.push(held);
    task.blocks.enter(Block::Unwinding);
}

/// The last that waits does no more.
fn goes_again(task: &mut Task) -> Option<Option<Box<Record>>> {
    let held = task.paused.pop()?;
    task.blocks.leave(Block::Unwinding);
    Some(held)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_recover_enter() {
    if let Some(task) = task() {
        task.recovers.push(None);
        task.blocks.enter(Block::Recover);
    }
}

/// The block ends as code does, its tasks done: 1 if one of them ended
/// with a panic, which waits for the `recover` to stop it. That of a task of a
/// `recover` around it waits for a later check (`Task::hears_late`), as a `defer`
/// that comes next may close the block's value.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_recover_end() -> u8 {
    let Some(task) = task() else { return 0 };
    if let Some(panic) = task.recovers.last().and_then(|owner| owner.as_ref()?.close()) {
        match task.unwinding.is_some() {
            true => rethrow(panic, false),
            false => unwind_from(task, panic),
        }
    }
    if task.unwinding.is_some() || task.hears_late() {
        starts(task, Place::Other);
    }
    match task.unwinding.take() {
        Some(panic) => {
            crate::tasks::attend(false);
            pauses(task, Some(panic));
            1
        }
        None => {
            recover_over(task);
            calm(task);
            0
        }
    }
}

/// The block ends another way, by `return`, `break`, `?`, `fail` or a
/// cancellation: a panic of a task of it goes on from here. When the task
/// that runs the block is cancelled, it stops here, with that of a `defer`
/// of the block.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_recover_leave() {
    let Some(task) = task() else { return };
    // In the time that a cleanup gives itself, code goes on as if it were not, but
    // on the way out of a `defer` that a wait with nothing to give cut short.
    let cancelled = task.cancel_leaves();
    if cancelled {
        defers_ran(task);
        stop_unread(task);
    }
    let delivered = recover_over(task).and_then(|owner| owner.close());
    calm(task);
    match delivered {
        Some(panic) if cancelled => panic.stops_unread(),
        Some(panic) => rethrow(panic, false),
        None => {}
    }
}

/// Whether a panic goes on past the `recover` that the task has just left: a
/// deadline, to its `within`, and the panic of a task of a `recover` around it,
/// which are those of the task and the one it belongs to, as the tasks of a
/// block are inside it.
fn passes(task: &Task, record: &Record) -> bool {
    record.deadline.is_some()
        || task.recovers.iter().flatten().any(|owner| record.is_of(owner))
        || task.owner.as_ref().is_some_and(|owner| belongs(task) && record.is_around(owner))
}

/// Where a `recover` stops a panic, after the cleanups of what it
/// abandoned: 1 and the panic is the one the standard library reads; 0 for
/// a deadline, which goes on to its `within` (11.17), and for the panic of
/// a task of a `recover` around it, which goes on to that one (15.9).
/// Another panic that a task of it delivered meanwhile is reported as
/// suppressed.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_recover_catch() -> u8 {
    let Some(task) = task() else { return 0 };
    settle(task);
    let read = reads(task);
    let stopped = recover_over(task);
    let passes = matches!(task.paused.last(), Some(Some(record)) if passes(task, record));
    if passes {
        // The deadline leaves the block as a cancellation does, and the first
        // panic behind it stops here, unless it is of a `recover` around.
        let mut held = goes_again(task).flatten();
        let first = held.as_mut().and_then(|held| held.first.take_if(|first| !self::passes(task, first)));
        match first {
            Some(panic) if panic.copy || behind(task) => _ = goes_with(&panic, read),
            Some(panic) => panic.stops_unread(),
            None => {}
        }
        pauses(task, held);
    } else {
        task.caught = goes_again(task).flatten();
        let read = read && !unread(task);
        if let Some(unheard) = task.caught.as_ref().and_then(|panic| panic.unheard.as_ref()) {
            match read {
                true => unheard.heard(),
                false => _ = unheard.dropped(),
            }
        }
    }
    if let Some(other) = stopped.and_then(|owner| owner.close()) {
        other.suppressed(read);
    }
    calm(task);
    // One that goes on past the function that C called ends the program.
    if passes
        && below_c(task)
        && let Some(panic) = task.paused.pop_if(|held| held.as_ref().is_some_and(|held| !held.takes()))
    {
        end_with(panic.expect("a panic that passes").goes_on())
    }
    u8::from(!passes)
}

/// Whether nobody reads the panic that a `recover` of the task has stopped: that of
/// a task of the block, where a cancel of the one that runs it goes on (15.9). One of
/// the task's own code is read, cancelled or not.
fn unread(task: &Task) -> bool {
    task.caught.as_ref().is_some_and(|panic| panic.owner.is_some()) && task.cancel_goes_on()
}

/// Asked after a `recover` stopped a panic, before its `err` is made: 1 where nobody
/// reads it, which is then reported as suppressed, and the cancel goes on from here.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_recover_unread() -> u8 {
    let Some(task) = task().filter(|task| unread(task)) else { return 0 };
    task.is_cut_short();
    // A copy was told where its panic went.
    if let Some(panic) = task.caught.take().filter(|panic| !panic.copy) {
        panic.stops_unread();
    }
    1
}

/// Where a `within` stops what unwinds to it: 1 for its own deadline; 0
/// for a panic, also one of a `defer` that the deadline ran, or the deadline of
/// a `within` around it, which go on.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_within_catch() -> u8 {
    let Some(task) = task() else { return 0 };
    settle(task);
    let level = task.withins.len().saturating_sub(1);
    crate::tasks::within_ends(task);
    match task.paused.last_mut() {
        Some(Some(record)) if record.deadline == Some(level) => match record.first.take() {
            Some(panic) => {
                *record = panic;
                0
            }
            None => {
                goes_again(task);
                1
            }
        },
        _ => 0,
    }
}

fn caught<T>(read: impl FnOnce(&Record) -> T, otherwise: T) -> T {
    match task().and_then(|task| task.caught.as_deref()) {
        Some(record) => read(record),
        None => otherwise,
    }
}

/// A text of the caught panic, or an empty one.
fn caught_text(region: *mut crate::regions::Region, read: impl FnOnce(&Record) -> &str) -> *mut Str {
    str_of(region, caught(|r| read(r).to_string(), String::new()).as_str())
}

fn str_of(region: *mut crate::regions::Region, text: &str) -> *mut Str {
    crate::strings::str_in(region, text.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_code(region: *mut crate::regions::Region) -> *mut Str {
    caught_text(region, |r| &r.panic.code)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_message(region: *mut crate::regions::Region) -> *mut Str {
    caught_text(region, |r| &r.panic.message)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_location(region: *mut crate::regions::Region) -> *mut Str {
    caught_text(region, |r| &r.panic.location)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_stack(region: *mut crate::regions::Region) -> *mut Str {
    caught_text(region, |r| r.stack.trim_start_matches('\n'))
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_count() -> i64 {
    caught(|r| r.panic.data.len() as i64, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_key(index: i64, region: *mut crate::regions::Region) -> *mut Str {
    caught_text(region, |r| r.panic.data.get(index as usize).map_or("", |(k, _)| k))
}

/// The kind of a datum: 0 `Int`, 1 `Float`, 2 `Bool`, 3 `String`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_kind(index: i64) -> i64 {
    let kind = |datum: &Datum| match datum {
        Datum::Int(_) => 0,
        Datum::Float(_) => 1,
        Datum::Bool(_) => 2,
        Datum::Text(_) => 3,
    };
    caught(|r| r.panic.data.get(index as usize).map_or(3, |(_, d)| kind(d)), 3)
}

fn datum<T>(index: i64, read: impl FnOnce(&Datum) -> Option<T>, otherwise: T) -> T {
    caught(|r| r.panic.data.get(index as usize).and_then(|(_, d)| read(d)), None).unwrap_or(otherwise)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_int(index: i64) -> i64 {
    datum(index, |d| if let Datum::Int(n) = d { Some(*n) } else { None }, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_float(index: i64) -> f64 {
    datum(index, |d| if let Datum::Float(x) = d { Some(*x) } else { None }, 0.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_bool(index: i64) -> u8 {
    datum(index, |d| if let Datum::Bool(b) = d { Some(u8::from(*b)) } else { None }, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_caught_text(index: i64, region: *mut crate::regions::Region) -> *mut Str {
    let text = datum(index, |d| if let Datum::Text(t) = d { Some(t.clone()) } else { None }, String::new());
    str_of(region, &text)
}

/// The stable name of a code of the language, as `bounds`; empty for the
/// program's own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_name(code: *const Str, region: *mut crate::regions::Region) -> *mut Str {
    let code = text(code);
    let number = code.strip_prefix('P').and_then(|c| c.parse::<u32>().ok());
    str_of(region, number.map_or("", crate::panic_name))
}

/// `panic.resume()`: the next panic raised is this one again, with its
/// code, location and stack, and the data staged with it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_restage(code: *const Str, location: *const Str, stack: *const Str) {
    let (code, location, stack) = (text(code), text(location), text(stack));
    with_staged(|staged| {
        let mut staged = staged.borrow_mut();
        staged.resumed = Some((code, location, format!("\n{}", stack.trim_start_matches('\n'))));
    });
}

/// A panic the program recovered, written as a report of one, with the
/// data staged: as a server writes the panic of a request it answered.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_report(
    code: *const Str,
    message: *const Str,
    location: *const Str,
    stack: *const Str,
) {
    let staged = with_staged(|staged| std::mem::take(&mut *staged.borrow_mut()));
    let (code, message, location) = (text(code), text(message), text(location));
    let stack = format!("\n{}", text(stack).trim_start_matches('\n'));
    let number = code.strip_prefix('P').and_then(|c| c.parse::<u32>().ok());
    // Its data shows, with what the report adds, as which request it was.
    let (name, context) = (number.map(crate::panic_name), logged());
    let panic = Panic { code, name, message, data: staged.data, given: true, location, context };
    let frames = frames_of(&stack);
    Record::new(panic, frames, stack).print(true, false);
}

/// The frames of a stack as the report writes it, as JSON (toolchain 7.5).
pub(crate) fn frames_of(stack: &str) -> String {
    let mut task: Option<usize> = None;
    let mut out = String::from("[");
    for line in stack.lines() {
        match line {
            "stack:" => task = Some(0),
            "in a task spawned at:" => task = Some(task.map_or(1, |t| t + 1)),
            _ if line.starts_with("  ") => {
                let Some(task) = task else { continue };
                let (line, times) = match line.strip_suffix(" times)").and_then(|l| l.rsplit_once("  (")) {
                    Some((line, times)) => (line, times.parse().unwrap_or(1)),
                    None => (line, 1),
                };
                let Some((function, place)) = line.trim_start().rsplit_once("  ") else { continue };
                if out.len() > 1 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"function\":{},\"source\":{},\"task\":{task},\"times\":{times}}}",
                    crate::diagnostics::quoted(function.trim_end()),
                    source(place.trim()),
                );
            }
            _ => {}
        }
    }
    out.push(']');
    out
}

/// The stack of a panic `panic.resume()` raises again, as its report wrote
/// it, while it is staged.
pub(crate) fn resumed_stack() -> Option<String> {
    with_staged(|staged| staged.borrow().resumed.as_ref().map(|(_, _, stack)| stack.clone()))
}

// ---------------------------------------------------------------------------
// Raising a panic
// ---------------------------------------------------------------------------

/// Process exit status of a panic (spec 20.10: distinct from error exits).
pub const PANIC_EXIT_CODE: i32 = 101;

pub(crate) fn panic_name(code: u32) -> &'static str {
    match code {
        1 => "bounds",
        2 => "zero-slice-step",
        3 => "integer-division-by-zero",
        4 => "overlapping-borrow",
        5 => "checked-overflow",
        6 => "array-shape-mismatch",
        7 => "assertion-failed",
        8 => "explicit-panic",
        9 => "duplicate-dynamic-map-key",
        10 => "invalid-shift-count",
        11 => "invalid-repeat-count",
        12 => "closed-channel",
        13 => "deadlock",
        14 => "reentrant-lock",
        15 => "invalid-environment-name",
        16 => "nul-in-c-string",
        17 => "invalid-panic-code",
        18 => "negative-exponent",
        19 => "lock-order",
        2001 => "test-skip-during-cleanup",
        2002 => "test-tag-conflict",
        2003 => "test-virtual-time-deadlock",
        2004 => "overlapping-test-virtual-time",
        2005 => "test-virtual-time-range",
        2006 => "test-artifact-conflict",
        2007 => "test-snapshot-mismatch",
        2008 => "test-snapshot-conflict",
        2009 => "test-bench-conflict",
        2010 => "test-fuzz-conflict",
        2011 => "test-fuzz-input-invalid",
        _ => "unknown",
    }
}

/// Each task keeps the cleanups of the scopes it executes, innermost last
/// (13.7). Generated code pushes one when a `defer` registers and pops it
/// before running it on a normal exit; a panic runs the rest. Frames stay
/// alive meanwhile: a panic ends the process, so it never unwinds the
/// native stack.
pub(crate) static PANICKING: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_defer_push(code: tasks::Cleanup, closure: *mut u8) {
    tasks::push_cleanup(code, closure);
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_defer_pop() {
    tasks::pop_cleanup();
    let Some(task) = panics::task() else { return };
    // A `defer` that ran before this one and panicked while a panic
    // unwinds was reported as suppressed, and is done (language 15.7).
    panics::defer_runs(task);
    task.blocks.enter(tasks::Block::Defer(false));
}

/// After a `defer` ran.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_defer_end() {
    tasks::defer_ends();
}

/// Runs the cleanups of the running task as the program ends in it.
fn run_cleanups() {
    frames_left();
    tasks::run_cleanups();
}

/// Reports a language panic (spec 15.7, codes in 22.2), runs the pending
/// `defer` cleanups and terminates. A panic inside a cleanup is reported
/// as suppressed and the remaining cleanups still run. `message` may be
/// null; `location` is a static `file:line:column` string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic(code: u32, message: *const Str, location: *const Str) -> ! {
    unsafe { end_in_panic(code, message, location) }
}

/// A panic where compiled code unwinds when the call returns: one that a
/// `recover` of the running task stops is recorded, and the call returns
/// (language 15.9); any other ends the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_unwind(code: u32, message: *const Str, location: *const Str) {
    if unsafe { panics::record(code, message, location) } {
        return;
    }
    unsafe { end_in_panic(code, message, location) }
}

/// A panic of the runtime: recorded when a `recover` of the running task
/// stops it, and the caller returns at once with a value nobody uses;
/// otherwise the program ends here.
pub(crate) fn raise(code: u32, message: &str, location: *const Str) {
    let message = str_new(message.as_bytes());
    if unsafe { panics::record(code, message, location) } {
        unsafe { tondo_rt_str_release(message) };
        return;
    }
    unsafe { end_in_panic(code, message, location) }
}

/// Reports a panic nothing recovers and ends the program.
pub(crate) unsafe fn end_in_panic(mut code: u32, message: *const Str, location: *const Str) -> ! {
    tasks::stop_point();
    // `testing.failNow` reports as a failed assertion, which no `recover` stops.
    if code == panics::FAIL_NOW {
        code = 7;
    }
    // A test's skip is no panic: what ends the program cancels its cleanups.
    if code != testing::SKIP {
        tasks::panics_for_good();
    }
    flush_before_errors();
    terminal::give_back();
    let message = (!message.is_null()).then(|| String::from_utf8_lossy(unsafe { str_bytes(&message) }).into_owned());
    let mut location = String::from_utf8_lossy(unsafe { str_bytes(&location) }).into_owned();
    // A panic inside the standard library points at the program's call.
    if location.starts_with("<std>/") {
        location = trace::caller().unwrap_or(location);
    }
    // `testing.skip(reason)` ends a test as skipped, unless cleanup runs:
    // the compiler gives a `defer` that skips itself the code, and one that
    // calls a function that skips shows it here. The end of another task, by
    // a skip or a panic, is no cleanup of this one. It is no panic: one that
    // comes after it is what fails the test, and nothing suppresses that one.
    if code == testing::SKIP && tasks::in_defer() {
        code = 2001;
        // It is a panic from here, as any that ends the program.
        tasks::panics_for_good();
    } else if code == testing::SKIP {
        testing::skips(tasks::current_id(), &format!("{}\n --> {location}", message.unwrap_or_default()));
        run_cleanups();
        tasks::end_all(0)
    }
    let suppressed = PANICKING.fetch_add(1, Ordering::SeqCst) > 0;
    // An assertion's data are its condition and the sides it compared.
    if code == 7
        && let Some(message) = &message
    {
        let line = |prefix: &str| message.lines().find_map(|l| l.strip_prefix(prefix)).map(str::to_string);
        let condition = line("  condition: ")
            .or_else(|| line("condition: "))
            .unwrap_or_else(|| message.lines().next().unwrap_or_default().to_string());
        let mut data = vec![("condition", panics::Datum::Text(condition))];
        if let (Some(left), Some(right)) = (line("  left:  "), line("  right: ")) {
            data.push(("left", panics::Datum::Text(left)));
            data.push(("right", panics::Datum::Text(right)));
        }
        panics::language_data(data);
    }
    let resumed = panics::resumed_stack();
    let panic = panics::Panic::new(code, panic_name(code), message.unwrap_or_default(), location);
    let text = panic.headline();
    let location = &panic.location;
    let prefix = if suppressed { "suppressed while unwinding: " } else { "" };
    if recorder::on() {
        let task = tasks::current_id();
        recorder::record(recorder::Event::Panic { task, message: format!("{text}\n --> {location}") });
    }
    if events::on() {
        events::add(events::What::Panicked(format!("{text} at {location}")));
    }
    // A debugger sees where the program's code panicked first.
    if !suppressed {
        debugger::panicked(&text, None);
    }
    let frames = resumed.as_deref().map(panics::frames_of);
    let stack = resumed.unwrap_or_else(trace::report);
    let report = format!("{prefix}{text}{}{stack}", panic.place());
    // A test build reports it to `tondo test` instead, with its data.
    if !testing::terminal(&report, Some(&panic), None) {
        let said = match panics::json_reports() {
            true => panic.json(&frames.unwrap_or_else(trace::report_json), false, suppressed),
            false => report,
        };
        console::tell(format!("{said}\n").as_bytes());
        if !suppressed {
            // Where the walk of the stack starts, before the frames of the
            // dump, which may lose it.
            diagnostics::faulted_at(0, trace::frame_pointer(), tasks::stack_bounds().unwrap_or((0, 0)));
            diagnostics::crash_dump("panic", &format!("{text}\n --> {location}"), trace::here_frames(), true);
        }
    }
    tasks::ends_in_panic();
    run_cleanups();
    // The other tasks run their cleanups too, before the process ends.
    tasks::end_all(PANIC_EXIT_CODE)
}

/// Ends the program with `code` and a message the runtime writes, inside a
/// `recover` too: for what none stops. A panic that one may stop is `raise`.
pub(crate) fn panic_with(code: u32, message: &str, location: *const Str) -> ! {
    let message = str_new(message.as_bytes());
    unsafe { tondo_rt_panic(code, message, location) }
}

/// The message of `index` outside the `len` elements of a `noun` (`P0001`).
pub(crate) fn out_of_bounds(index: i64, len: usize, noun: &str) -> String {
    if len == 0 {
        return format!("index {index} is out of bounds: the {noun} is empty");
    }
    let article = if noun.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
    format!("index {index} is out of bounds for {article} {noun} of length {len}: {}", valid_indices(len - 1, len))
}

/// The indices from 0 to `last`, and those from the end of `len` elements.
pub(crate) fn valid_indices(last: usize, len: usize) -> String {
    match (last, len) {
        (0, 0) => "the only valid index is 0".into(),
        (0, 1) => "the only valid indices are 0 and -1".into(),
        (_, 0) => format!("valid indices are 0 to {last}"),
        (_, 1) => format!("valid indices are 0 to {last}, and -1 from the end"),
        _ => format!("valid indices are 0 to {last}, and -{len} to -1 from the end"),
    }
}

/// A panic of compiled code whose message the runtime writes from the
/// values involved. `detail` holds the operation from bit 16, the
/// signedness of the right operand in bit 9 and of the left one in bit 8,
/// and the width of the left one in bits below; `ty` names its type.
/// Operations: `+ - * / %`, negation, `<< >>` from 0; for `P0001`, 0
/// indexes an array, 1 a C array and 2 a deque.
/// The values come in memory, `[a, b]`: as arguments, they would ask the
/// code that checks to keep them in the registers of a call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_values(
    code: u32,
    detail: u32,
    values: *const [u64; 4],
    ty: *const Str,
    location: *const Str,
) -> ! {
    let message = unsafe { values_message(code, detail, values, ty) };
    panic_with(code, &message, location)
}

/// `tondo_rt_panic_values` where compiled code unwinds when it returns
/// (language 15.9).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_panic_values_unwind(
    code: u32,
    detail: u32,
    values: *const [u64; 4],
    ty: *const Str,
    location: *const Str,
) {
    let message = unsafe { values_message(code, detail, values, ty) };
    raise(code, &message, location)
}

/// The message of a panic of compiled code, from its values, whose data it
/// stages.
pub(crate) unsafe fn values_message(code: u32, detail: u32, values: *const [u64; 4], ty: *const Str) -> String {
    // Two values of 128 bits, each extended by its signedness.
    let [a_low, a_high, b_low, b_high] = unsafe { *values };
    let (a, b) = ((a_high as i128) << 64 | a_low as i128, (b_high as i128) << 64 | b_low as i128);
    let (bits, op) = (detail & 0xff, detail >> 16);
    let show = |value: i128, signed: bool| if signed { value.to_string() } else { (value as u128).to_string() };
    let (left, right) = (show(a, detail & 0x100 != 0), show(b, detail & 0x200 != 0));
    let (a, b) = (a as i64, b as i64);
    let ty = String::from_utf8_lossy(unsafe { str_bytes(&ty) });
    let operator =
        ["+", "-", "*", "/", "%", "-", "<<", ">>", "pow", "nextPowerOfTwo"].get(op as usize).copied().unwrap_or("?");
    let range = || {
        let unused = 128 - bits.clamp(1, 128);
        match detail & 0x100 != 0 {
            true => format!("{} to {}", i128::MIN >> unused, i128::MAX >> unused),
            false => format!("0 to {}", u128::MAX >> unused),
        }
    };
    let int = |value: &str| value.parse::<i64>().map_or(panics::Datum::Text(value.to_string()), panics::Datum::Int);
    let data = match code {
        1 => vec![("index", panics::Datum::Int(a)), ("length", panics::Datum::Int(b))],
        3 => vec![("left", int(&left))],
        5 => vec![
            ("operation", panics::Datum::Text(operator.to_string())),
            ("left", int(&left)),
            ("right", int(&right)),
            ("type", panics::Datum::Text(ty.to_string())),
        ],
        6 => vec![("left", panics::Datum::Int(a)), ("right", panics::Datum::Int(b))],
        10 => vec![("count", int(&right)), ("width", panics::Datum::Int(i64::from(bits)))],
        18 => vec![("exponent", int(&right))],
        _ => Vec::new(),
    };
    panics::language_data(data);
    match code {
        1 if op == 1 => {
            format!("index {a} is out of bounds for the C array {ty}: the index must be from 0 to {}", b - 1)
        }
        1 if op == 2 => out_of_bounds(a, b as usize, "deque"),
        1 => out_of_bounds(a, b as usize, "array"),
        3 => format!("{left} {operator} 0"),
        5 if op == 5 => format!("-({left}) does not fit in {ty} ({})", range()),
        5 if op == 8 => format!("{left}.pow({right}) does not fit in {ty} ({})", range()),
        5 if op == 9 => format!("{left}.nextPowerOfTwo() does not fit in {ty} ({})", range()),
        5 if op == 10 => format!("{left} does not fit in {ty}"),
        18 => format!("{left}.pow({right}): the exponent must be 0 or more"),
        5 => format!("{left} {operator} {right} does not fit in {ty} ({})", range()),
        6 => format!("an array of length {a} cannot become the C array {ty}: it needs exactly {b} elements"),
        10 => format!("{left} {operator} {right}: a shift of {ty} must be from 0 to {}", bits - 1),
        _ => String::new(),
    }
}

/// Reports the error a fallible `main` returned (spec 20.10), of the type
/// `ty`: its text, or with `TONDO_PANIC_FORMAT=json` a line of
/// `tondo-panic-0.1/1` (toolchain 7.5).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_report_error(description: *const Str, ty: *const Str) {
    flush_before_errors();
    // Its `Display` gives none when a signal ends its wait: its type says what
    // it was, as that of one with no `Display`.
    let text = if description.is_null() { &ty } else { &description };
    let text = String::from_utf8_lossy(unsafe { str_bytes(text) });
    if panics::json_reports() {
        let ty = String::from_utf8_lossy(unsafe { str_bytes(&ty) });
        let _ = writeln!(
            std::io::stderr(),
            "{{\"code\":null,\"data\":null,\"error_type\":{},\"format\":\"tondo-panic-0.1/1\",\"kind\":\"error\",\"message\":{},\"name\":null,\"recovered\":false,\"source\":null,\"stack\":[]}}",
            diagnostics::quoted(&ty),
            diagnostics::quoted(&text),
        );
        return;
    }
    let _ = writeln!(std::io::stderr(), "error: {text}");
}

/// An internal invariant of the runtime or the generated code was broken.
pub(crate) fn runtime_fault(message: &str) -> ! {
    let _outside = replay::Outside::enter();
    flush_before_errors();
    let _ = writeln!(std::io::stderr(), "tondo runtime fault: {message}{}", trace::report());
    diagnostics::crash_dump("fault", message, Vec::new(), false);
    terminal::give_back();
    flush_stdout();
    std::process::abort()
}

/// Exit status when `TONDO_RT_CHECK_LEAKS` finds live strings at exit.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub const LEAK_EXIT_CODE: i32 = 99;

/// The objects alive once a program ended: leaked, or not known to be, as what
/// is named was still under way and might have let go of them.
#[derive(Debug, PartialEq)]
pub enum Left {
    Leaked(usize),
    Unknown(usize, &'static str),
}

/// How long the check of leaks waits for what is under way: the cap of a hang.
const LEAKS_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

impl std::fmt::Display for Left {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Left::Leaked(live) => write!(f, "{live} object(s) leaked"),
            Left::Unknown(live, what) => write!(
                f,
                "{live} object(s) alive, and {what} still under way after {} seconds: whether they leaked is not known",
                LEAKS_WAIT.as_secs()
            ),
        }
    }
}

const A_CALL: &str = "a call from a thread of C";

/// What the program left under way as it ended, which lets go of what it holds
/// once it is over.
fn under_way() -> Option<&'static str> {
    match () {
        _ if tasks::foreign_calls() => Some(A_CALL),
        _ if tasks::live_tasks() > 0 => Some("a task"),
        _ if io::works() => Some("work on the host"),
        _ => None,
    }
}

#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub fn check_leaks() -> Option<Left> {
    config::config().check_leaks.as_ref()?;
    left_alive(LEAKS_WAIT)
}

fn left_alive(cap: std::time::Duration) -> Option<Left> {
    // How long these waits take is no part of a recording.
    let _outside = replay::Outside::enter();
    let cap = std::time::Instant::now() + cap;
    those_here_end(cap);
    let mut settles = std::time::Duration::from_millis(10);
    loop {
        // What goes from here on is what a call uses, and one that began would make
        // the contexts' values again.
        let held = hold_calls(cap)?;
        if let Some(left) = alive_while_held(cap, settles) {
            return left;
        }
        // One that waits may be the one that lets go of what is alive, as of a
        // message that C was given for it: those that wait go on, and it begins
        // again. With calls that never stop, it does until the cap.
        // They have as long as they were held at least, as one may start the next.
        drop(held);
        let until = std::time::Instant::now() + settles;
        while_any_is_alive(cap, || !tasks::a_call_waits() && std::time::Instant::now() >= until);
        settles *= 2;
    }
}

/// What is alive with the calls held, once what they may use is let go of; or
/// nothing where one waits, after `settles`, in which threads that nothing counts
/// may let go of what they hold.
fn alive_while_held(cap: std::time::Instant, settles: std::time::Duration) -> Option<Option<Left>> {
    let since = std::time::Instant::now();
    server::end();
    http::end();
    // They live as long as the program, as the contexts' initial values do.
    signals::end();
    terminal::end();
    io::end();
    // Garbage cycles are not leaks: the collector frees them. What is under way
    // is waited for. A thread that nothing here counts, as the HTTP client's,
    // may still be letting go of an object, as a read of a stream that a reply
    // had and a client closed: it gets a second since anything was, and some
    // looks, as all of the program may have stood for that second.
    const LOOKS: u32 = 20;
    let mut quiet = (std::time::Instant::now(), 0);
    let mut keeps_contexts = true;
    loop {
        // A call or a task left when the wait was over may use the contexts'
        // initial values still, and one of them may hold the task's `Join`, which
        // would wait for it here, on no task. It may end at any look, as one that
        // waited for a signal does by the end of its channel. The calls first, as
        // one may leave a task.
        if keeps_contexts && !tasks::foreign_calls() && tasks::live_tasks() == 0 {
            contexts::end();
            keeps_contexts = false;
            quiet = (std::time::Instant::now(), 0);
        }
        #[cfg(test)]
        tests::looked_at_the_contexts();
        // Before the collection and the count, which what ends meanwhile may miss.
        let busy = under_way();
        let waits = tasks::a_call_waits();
        let busy = busy.or(waits.then_some(A_CALL));
        let busy = if cycles::collect_all() { busy } else { busy.or(Some("a thread that does not stop")) };
        let live = LIVE_OBJECTS.live();
        let now = std::time::Instant::now();
        match busy {
            _ if live == 0 => return Some(None),
            Some(what) if now >= cap => return Some(Some(Left::Unknown(live, what))),
            Some(_) if waits && now - since >= settles => return None,
            Some(_) => quiet = (now, 0),
            None if !keeps_contexts && quiet.1 >= LOOKS && now - quiet.0 >= std::time::Duration::from_secs(1) => {
                return Some(Some(Left::Leaked(live)));
            }
            None => quiet.1 += 1,
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Waits until the tasks and the calls of C that are alive now have ended, before
/// what they may use is let go: a detached task that `main`'s end cancelled is
/// done before its thread lets go of what it held. Not those that begin
/// meanwhile, as a thread of C may call with no pause; and none is held yet, as
/// a task here may wait for a call that comes.
fn those_here_end(cap: std::time::Instant) {
    let here = tasks::every_id();
    while_any_is_alive(cap, || here.is_disjoint(&tasks::every_id()));
}

/// Holds the calls of threads of C that begin, with none under way, nor a task,
/// unless `cap` comes first. None once no object is alive.
///
/// One under way may wait for one that is held, as where C hands work to a thread
/// of its own that calls back. So they are held at a moment with none, looked for
/// during a second. Where none comes, as with calls with no pause, they are held
/// until those under way end, for a while that doubles, and let go in between.
/// With a thread that calls with no pause and waits for another call in each, every
/// while may find one that waits: then whether the program leaks is not known.
fn hold_calls(cap: std::time::Instant) -> Option<tasks::HeldCalls> {
    use std::time::{Duration, Instant};
    let moments = Instant::now() + Duration::from_secs(1);
    let mut round = Duration::ZERO;
    loop {
        let held = tasks::HeldCalls::new();
        let until = Instant::now() + round;
        loop {
            // While they are held. The calls first, as one may leave a task.
            let none = !tasks::foreign_calls() && tasks::live_tasks() == 0;
            let now = Instant::now();
            if LIVE_OBJECTS.live() == 0 {
                return None;
            }
            if none || now >= cap {
                return Some(held);
            }
            if now >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(held);
        std::thread::sleep(Duration::from_millis(1).max(round / 4));
        if Instant::now() >= moments {
            round = Duration::from_millis(50).max(round * 2);
        }
    }
}

/// Waits until `over`, for as long as an object is alive, as with none there is
/// no leak whatever goes on, and until `cap` at most.
fn while_any_is_alive(cap: std::time::Instant, over: impl Fn() -> bool) {
    while LIVE_OBJECTS.live() > 0 && !over() && std::time::Instant::now() < cap {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(outer: Option<Arc<Owner>>) -> Arc<Owner> {
        Arc::new(Owner(Mutex::new(Stop { task: None, panic: None, put_off: 0, level: 0, outer, left: false })))
    }

    /// What a program left under way is waited for, however long it takes, and
    /// what it holds is no leak; past the cap, whether it is is not known.
    #[test]
    fn what_is_under_way_as_a_program_ends_is_no_leak() {
        if !crate::passes_alone("panics::tests::what_is_under_way_as_a_program_ends_is_no_leak", None) {
            return;
        }
        use std::time::Duration;
        let task = tasks::a_task_in_no_place();
        LIVE_OBJECTS.made();
        assert_eq!(left_alive(Duration::ZERO), Some(Left::Unknown(1, "a task")));
        let ends = std::thread::spawn(move || {
            // Time is what is under test: longer than the second that a task had,
            // and the one that what is alive had after it.
            std::thread::sleep(Duration::from_millis(2500));
            LIVE_OBJECTS.gone();
            tasks::it_ended(task);
        });
        assert_eq!(left_alive(LEAKS_WAIT), None);
        ends.join().unwrap();
        LIVE_OBJECTS.made();
        assert_eq!(left_alive(LEAKS_WAIT), Some(Left::Leaked(1)));
    }

    /// The task that ends once the contexts were looked at, of the next look.
    static ENDS_NEXT: Mutex<Option<usize>> = Mutex::new(None);

    pub(super) fn looked_at_the_contexts() {
        let ends = ENDS_NEXT.lock().unwrap().take();
        if let Some(task) = ends {
            tasks::it_ended(task);
        }
    }

    /// The contexts' initial values are not let go of beside a task that never
    /// ends: one that held its `Join` waited for it with no task, and the program
    /// died with no report. Once it ended they are, also where that was just after
    /// they were looked at, and are never taken for a leak.
    #[test]
    fn the_contexts_stay_beside_a_task_that_never_ends() {
        if !crate::passes_alone("panics::tests::the_contexts_stay_beside_a_task_that_never_ends", None) {
            return;
        }
        use std::time::Duration;
        let task = tasks::a_task_in_no_place();
        LIVE_OBJECTS.made();
        contexts::tests::make_the_initial_values();
        assert_eq!(left_alive(Duration::ZERO), Some(Left::Unknown(1, "a task")));
        assert!(contexts::tests::has_initial_values(), "let go of beside a task");
        *ENDS_NEXT.lock().unwrap() = Some(task);
        assert_eq!(left_alive(Duration::ZERO), Some(Left::Leaked(1)));
        assert!(!contexts::tests::has_initial_values(), "kept with no task");
    }

    /// A thread of C that calls with no pause does not hold the end for as long
    /// as it may be held: the calls that there were are waited for.
    #[test]
    fn calls_with_no_pause_do_not_hold_the_check_of_leaks() {
        if !crate::passes_alone("panics::tests::calls_with_no_pause_do_not_hold_the_check_of_leaks", None) {
            return;
        }
        static ENOUGH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        LIVE_OBJECTS.made();
        let mut call = tasks::a_task_in_no_place();
        let calls = std::thread::spawn(move || {
            while !ENOUGH.load(Ordering::SeqCst) {
                // The next begins before this one ends, so there is always one.
                let next = tasks::a_task_in_no_place();
                tasks::it_ended(std::mem::replace(&mut call, next));
            }
            tasks::it_ended(call);
        });
        let cap = std::time::Instant::now() + std::time::Duration::from_secs(20);
        those_here_end(cap);
        let held = std::time::Instant::now() >= cap;
        ENOUGH.store(true, Ordering::SeqCst);
        calls.join().unwrap();
        assert!(!held, "it waited for a moment with no call");
    }

    /// The calls of threads of C are held with none under way, also where one waits
    /// for another, as where C hands work to a thread of its own, and where they
    /// come with no pause; and one that is held does not look like a call.
    #[test]
    fn calls_are_held_with_none_under_way() {
        if !crate::passes_alone("panics::tests::calls_are_held_with_none_under_way", None) {
            return;
        }
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};
        LIVE_OBJECTS.made();
        for (hands, threads) in [(true, 8), (false, 50)] {
            let enough = AtomicBool::new(false);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        while !enough.load(Ordering::SeqCst) {
                            tasks::a_call(|| {
                                if hands {
                                    std::thread::spawn(|| tasks::a_call(|| ())).join().unwrap();
                                }
                            });
                            if hands {
                                // Time is what is under test: calls with a pause.
                                std::thread::sleep(Duration::from_millis(20));
                            }
                        }
                    });
                }
                let mut wrong = None;
                for _ in 0..10 {
                    let cap = Instant::now() + Duration::from_secs(60);
                    let held = hold_calls(cap);
                    if held.is_none() || Instant::now() >= cap {
                        wrong = Some("not held with none under way");
                        break;
                    }
                    // Each looks like one once at most, if it read before the hold
                    // that there was none.
                    let mut before = false;
                    let began = |now: bool| !std::mem::replace(&mut before, now) && now;
                    let looks = std::iter::repeat_with(tasks::foreign_calls).take(200_000);
                    if looks.map(began).filter(|&began| began).count() > threads {
                        wrong = Some("a thread that waits looks like a call");
                        break;
                    }
                }
                enough.store(true, Ordering::SeqCst);
                assert_eq!(wrong, None, "hands: {hands}");
            });
        }
    }

    /// A call that comes once the calls are held may be the one that lets go of
    /// what is alive, as of a message given to C for it: it is no leak.
    #[test]
    fn a_call_that_waits_may_let_go_of_what_is_alive() {
        if !crate::passes_alone("panics::tests::a_call_that_waits_may_let_go_of_what_is_alive", None) {
            return;
        }
        LIVE_OBJECTS.made();
        // They are held before the check holds them, so that the call waits then,
        // however slow its thread is.
        std::mem::forget(tasks::HeldCalls::new());
        let call = std::thread::spawn(|| tasks::a_call(|| LIVE_OBJECTS.gone()));
        while !tasks::a_call_waits() {
            std::thread::yield_now();
        }
        assert_eq!(left_alive(LEAKS_WAIT), None);
        call.join().unwrap();
    }

    /// A call that came is seen as one that waits or one that runs until it ends, also
    /// where the calls are held again just as it was let go.
    #[test]
    fn a_call_that_came_is_always_seen() {
        if !crate::passes_alone("panics::tests::a_call_that_came_is_always_seen", None) {
            return;
        }
        for round in 0..200 {
            let mut held = tasks::HeldCalls::new();
            let ran = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| tasks::a_call(|| ran.store(true, Ordering::SeqCst)));
                while !tasks::a_call_waits() {
                    std::thread::yield_now();
                }
                let mut seen = true;
                while seen && !ran.load(Ordering::SeqCst) {
                    // For less than the pace at which one that waits looks.
                    drop(held);
                    let since = std::time::Instant::now();
                    while since.elapsed() < std::time::Duration::from_micros(100) {
                        std::hint::spin_loop();
                    }
                    held = tasks::HeldCalls::new();
                    for _ in 0..1000 {
                        seen &= tasks::foreign_calls() || tasks::a_call_waits() || ran.load(Ordering::SeqCst);
                    }
                }
                drop(held);
                assert!(seen, "round {round}: a call that came is in neither");
            });
        }
    }

    /// With calls that come with no pause, any that waits may yet let go of what
    /// is alive: it is never said to have leaked.
    #[test]
    fn what_is_alive_beside_calls_with_no_pause_is_not_known_to_leak() {
        if !crate::passes_alone("panics::tests::what_is_alive_beside_calls_with_no_pause_is_not_known_to_leak", None) {
            return;
        }
        LIVE_OBJECTS.made();
        let enough = std::sync::atomic::AtomicBool::new(false);
        let called = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while !enough.load(Ordering::SeqCst) {
                        tasks::a_call(|| _ = called.fetch_add(1, Ordering::SeqCst));
                    }
                });
            }
            while called.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            let left = left_alive(std::time::Duration::from_secs(5));
            enough.store(true, Ordering::SeqCst);
            assert_eq!(left, Some(Left::Unknown(1, A_CALL)));
        });
    }

    /// A `Join` keeps the copy of a panic, and with it the `recover` that has
    /// the panic, for as long as the program keeps the `Join`: that `recover`
    /// lets go of those around it as it ends, so the copy keeps none of them.
    #[test]
    fn a_recover_that_ended_keeps_none_around_it() {
        let outer = owner(None);
        let inner = owner(Some(outer.clone()));
        let (code, message, location) = (String::new(), String::new(), String::new());
        let (data, context) = (Vec::new(), Vec::new());
        let panic = Panic { code, name: None, message, data, given: false, location, context };
        let mut record = Record::new(panic, String::new(), String::new());
        record.owner = Some(outer.clone());
        assert!(record.is_around(&inner), "a task of the inner one is inside the outer one");
        record.owner = Some(inner.clone());
        assert!(!record.is_around(&outer), "and not the other way");
        drop(inner.close());
        drop(inner);
        assert_eq!(Arc::strong_count(&outer), 1, "the copy keeps the outer one");
    }
}

/// What the table of why a task stops (`tasks::stops::table`) does to the running
/// task as a program would: its `recover`s, and the panics of their tasks.
#[cfg(test)]
pub(crate) mod table {
    use super::*;

    /// A panic told already, so that it prints nothing.
    fn told() -> Box<Record> {
        let (code, message, location) = (String::from("P0008"), String::new(), String::new());
        let (data, context) = (Vec::new(), Vec::new());
        let panic = Panic { code, name: None, message, data, given: false, location, context };
        Box::new(Record { copy: true, ..Record::new(panic, String::new(), String::new()) })
    }

    /// It enters a `recover` that has tasks.
    pub(crate) fn enters() -> Arc<Owner> {
        tondo_rt_recover_enter();
        owner_of_new().expect("the task runs a `recover`")
    }

    /// It starts to unwind a frame, whose cleanups run.
    pub(crate) fn unwinds_frame() {
        panics_itself();
        tondo_rt_unwind_hold();
    }

    /// Its own code panics.
    pub(crate) fn panics_itself() {
        task().expect("a task runs").unwinding = Some(told());
        crate::tasks::attend(true);
    }

    /// A task of the `recover` of `owner` ends with a panic, as `deliver` says.
    pub(crate) fn panics(owner: &Arc<Owner>) {
        let mut state = owner.state();
        let at = state.task.expect("a task runs the `recover`");
        state.panic = Some(Box::new(Record { owner: Some(owner.clone()), ..*told() }));
        unsafe { crate::tasks::alarm(at as *mut Task, state.level, Reason::Panic) };
    }

    /// Each of those panics was left for a later check `checks` times.
    pub(crate) fn were_put_off(checks: u8) {
        for owner in task().expect("a task runs").recovers.iter().flatten() {
            owner.state().put_off = checks;
        }
    }

    /// Where it unwinds to: the `within` of a level, or a `recover`.
    pub(crate) fn unwinds_to() -> Option<Result<usize, Arc<Owner>>> {
        let record = task()?.unwinding.as_ref()?;
        Some(record.deadline.ok_or_else(|| record.owner.clone().expect("a panic of a `recover`")))
    }

    /// Its `recover`s and unwindings are over.
    pub(crate) fn over() {
        let task = task().expect("a task runs");
        if task.unwinding.take().is_some() {
            crate::tasks::attend(false);
        }
        task.paused.clear();
        for owner in std::mem::take(&mut task.recovers).into_iter().flatten() {
            drop(owner.close());
        }
        if task.alarm.swap(false, Ordering::AcqRel) {
            crate::tasks::attend(false);
        }
    }
}
