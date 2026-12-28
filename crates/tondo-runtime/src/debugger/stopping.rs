//! Stopping (docs/refactor.md, phase 6): breakpoints, steps and the events a
//! debugger asks to stop at, where a task stops, and every other task with it
//! at its next probe, until they all go on together.

use super::*;
use crate::panics::Owner;

/// How the debugger asked the program to go on: until a breakpoint, or for
/// one task, to the next line, the next one in its frame or an outer one,
/// or the first in an outer frame.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Run,
    /// One line on, in `frame` or in what it calls.
    Step {
        task: u64,
        frame: usize,
    },
    Next {
        task: u64,
        frame: usize,
    },
    Finish {
        task: u64,
        frame: usize,
    },
    /// A frame restarts: stop where its function's new call starts.
    Restarted {
        task: u64,
    },
    /// Into the call of a function of the name `INTO` holds that the frame
    /// makes, or on to its next line.
    Into {
        task: u64,
        frame: usize,
    },
}

/// The name `step into` goes into.
pub(super) static INTO: Mutex<String> = Mutex::new(String::new());

/// Whether a function is called `name`: by its whole name, as
/// `Stack.push`, or by its own, `push`, with a generic one's type
/// arguments or without; `loose`, also by the name after the last dot, as
/// a call `items.push` names `Array.push`.
pub(super) fn named(function: &Function, name: &str, loose: bool) -> bool {
    let mut plain = String::new();
    let mut depth = 0;
    for c in function.name.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let own = name.rsplit('.').next().unwrap_or(name);
    let by_own = loose || own == name;
    function.name == name || plain == name || (by_own && (plain == own || plain.ends_with(&format!(".{own}"))))
}

/// Where the task that stopped is: its probe, the frame of its function
/// and its stack's bounds, and its bindings.
#[derive(Clone)]
pub(super) struct Stop {
    pub(super) task: u64,
    pub(super) site: usize,
    pub(super) frame: usize,
    pub(super) bounds: (usize, usize),
    pub(super) addresses: usize,
    pub(super) alive: usize,
    /// Where in the function of `frame` a task inside a call of C called
    /// it, which no probe's site says; 0 for a task stopped otherwise.
    pub(super) pc: usize,
    /// Whether it stopped past its site's probe, in what the statement does,
    /// as where it panicked: no answer of a probe comes for it.
    pub(super) within: bool,
    pub(super) why: String,
}

pub(super) struct State {
    pub(super) mode: Mode,
    /// Where the code of each stopped task is at, when known.
    pub(super) code: Vec<(u64, usize)>,
    pub(super) stopped: Option<Stop>,
    /// Counts the times the program went on; a stopped task waits for it to
    /// change.
    pub(super) resumed: u64,
    /// Where each held task is, and its frame.
    pub(super) held: Vec<Stop>,
    /// The task and frame whose bindings `locals` and `print` show; the
    /// stopped task's own by default.
    pub(super) selected: Option<(u64, usize)>,
    pub(super) breakpoints: Vec<Breakpoint>,
    /// The breakpoints whose compiled condition a task runs now, each with the
    /// `recover` that it runs in.
    asking: Vec<(u32, Arc<Owner>)>,
    pub(super) watches: Vec<Watch>,
    pub(super) next_breakpoint: u32,
    /// The moment of the history shown instead of the present.
    pub(super) past: Option<usize>,
    /// The tasks that stay held while the program goes on.
    pub(super) frozen: Vec<u64>,
    /// The task that stopped at a panic whose function waits for a patch,
    /// which starts it again; and how many there were by then.
    pub(super) unmended: Option<(u64, u64)>,
}

/// Some task is frozen: probes look.
pub(super) static FREEZING: AtomicBool = AtomicBool::new(false);

/// An expression a task's frame watches: the task stops on the line after
/// the one that changed its value, in that frame or a call it makes, until
/// the frame returns. One of a `std.sync` cell's value watches it from
/// every task, for as long as the watch lasts.
pub(super) struct Watch {
    pub(super) id: u32,
    pub(super) task: u64,
    pub(super) expr: Expr,
    pub(super) text: String,
    /// The frame, and those that called it, which live while it does.
    pub(super) frames: Vec<Frame>,
    /// The value as it was, and the frame and site of the task's last
    /// probe in each frame from the watched one in, the outer first.
    pub(super) value: String,
    pub(super) last: Vec<(usize, usize)>,
    /// When a change stops: its condition holds, and its count of such
    /// changes reaches `hits`.
    pub(super) condition: Option<Expr>,
    pub(super) count: u64,
    pub(super) hits: Option<Hits>,
    /// The cell, which the watch keeps alive, the binding it was read from
    /// and how that shows it.
    pub(super) shared: Option<(usize, String, View)>,
}

impl Watch {
    /// Its value now, and whether its condition holds; `None` when it
    /// cannot be read now, as while a task changes a cell.
    pub(super) fn now(&self, table: &Table) -> Option<(String, bool)> {
        let evaluate = |e: &mut Evaluator| {
            let value = e.evaluate(&self.expr).ok()?.text;
            Some((value, self.condition.as_ref().is_none_or(|c| e.holds(c))))
        };
        match &self.shared {
            None => evaluating(table, &self.frames, 0, evaluate),
            Some((cell, root, glue)) => {
                let read = |name: &str| match name == root {
                    true => Ok(show(*glue, cell as *const usize as usize)),
                    false => Err(format!("a watch of a shared value reads `{root}` only")),
                };
                unsafe {
                    crate::sync::reading(*cell as *mut crate::sync::SyncObject, || evaluate(&mut Evaluator::new(&read)))
                }
                .flatten()
            }
        }
    }
}

/// Removes the watches `unwanted` says, letting go of the cells they kept.
pub(super) fn unwatch(state: &mut State, unwanted: impl Fn(&Watch) -> bool) {
    state.watches.retain(|watch| {
        let keep = !unwanted(watch);
        if let Some((cell, ..)) = watch.shared.as_ref().filter(|_| !keep) {
            unsafe { crate::sync::tondo_rt_sync_release(*cell as *mut crate::sync::SyncObject) };
        }
        keep
    });
    WATCHING.store(!state.watches.is_empty(), Ordering::Relaxed);
}

pub(super) struct Breakpoint {
    pub(super) id: u32,
    pub(super) sites: Vec<usize>,
    pub(super) condition: Option<Expr>,
    /// How many times its condition held here, and from which count on it
    /// stops; and the message it writes instead of stopping (a logpoint).
    pub(super) count: u64,
    pub(super) hits: Option<Hits>,
    pub(super) log: Option<String>,
    /// The task it stops alone, when it names one, and the request it stops
    /// in alone: a text its method and path have.
    pub(super) task: Option<u64>,
    pub(super) request: Option<String>,
    /// `until`'s: it goes at the next stop, wherever that is.
    pub(super) once: bool,
    /// The event it stops at, instead of a place.
    pub(super) event: Option<Event>,
    /// It captures the stack and the bindings and goes on, instead of
    /// stopping (`capture`).
    pub(super) capture: bool,
    /// Its condition, when only a compiled patch reads it.
    pub(super) unparsed: Option<String>,
    /// Its condition compiled by live patches: for each, the code, the
    /// bindings it reads, by name, in order, and the sites it is for, those
    /// of the code it was compiled with, whose types it knows.
    pub(super) compiled: Vec<(u64, Vec<String>, Vec<usize>)>,
    /// Its condition failed, which is told once.
    pub(super) failed: bool,
}

impl Breakpoint {
    /// Whether a task at a line is where this breakpoint asks its condition.
    fn reaches(&self, site: usize, task: u64) -> bool {
        self.sites.contains(&site) && self.task.is_none_or(|t| t == task) && in_request(&self.request, task)
    }
}

/// A breakpoint, the code of its compiled condition at a line, and where the
/// bindings that it reads are, or why it cannot be asked there.
type Asked = (u32, Result<(u64, Vec<u64>), String>);

/// The compiled conditions that a task asks at a line, or none where it is to be held
/// there, which asks nothing. One that reads a binding that is not there yet is left
/// out where the evaluator reads it too, which says so.
fn asked(table: &Table, here: &Stop) -> Option<Vec<Asked>> {
    let _outside = crate::replay::Outside::enter();
    let _quiet = crate::heap::Quiet::enter();
    let state = state();
    if state.stopped.is_some() || HOLD.load(Ordering::Relaxed) || state.frozen.contains(&here.task) {
        return None;
    }
    let frames = std::cell::OnceCell::new();
    let bound = std::cell::OnceCell::new();
    let address = |name: &String| {
        let frames = frames.get_or_init(|| self::frames(table, here));
        let bound: &Vec<_> = bound.get_or_init(|| visible(table, frames, 0));
        let found = bound.iter().find(|(b, ..)| b.name == *name);
        found.map(|(_, a, _)| *a as u64).ok_or_else(|| missing(name, bound))
    };
    let asks = state.breakpoints.iter().filter(|b| b.reaches(here.site, here.task)).filter_map(|breakpoint| {
        let (code, names, _) = breakpoint.compiled.iter().find(|(.., sites)| sites.contains(&here.site))?;
        let addresses = names.iter().map(address).collect::<Result<_, _>>();
        let left_out = addresses.is_err() && breakpoint.unparsed.is_none();
        (!left_out).then(|| (breakpoint.id, addresses.map(|addresses| (*code, addresses))))
    });
    Some(asks.collect())
}

impl State {
    /// The conditions that run for breakpoints that are gone, for `end_conditions`.
    pub(super) fn unasked(&self) -> Vec<Arc<Owner>> {
        let gone = |id: u32| !self.breakpoints.iter().any(|b| b.id == id);
        self.asking.iter().filter(|(id, _)| gone(*id)).map(|(_, asking)| asking.clone()).collect()
    }
}

/// Ends the conditions that `State::unasked` gave, once nothing holds the state:
/// one may never end by itself, and its task goes on as if it did not hold.
pub(super) fn end_conditions(unasked: Vec<Arc<Owner>>) {
    unasked.iter().for_each(|asking| crate::panics::ends_evaluated(asking, "its breakpoint is gone"));
}

/// A task starts to run the condition of breakpoint `id`, in the `recover` of
/// `asking`, which `delete` and `detach` end from here on; false if the breakpoint
/// is gone by now. Never inlined, as `condition_ends`: the condition may go on on
/// another thread, where an address of a thread-local taken before is the old one's.
#[inline(never)]
fn condition_starts(id: u32, asking: Option<&Arc<Owner>>) -> bool {
    let _quiet = crate::heap::Quiet::enter();
    let mut state = state();
    state.asking.extend(asking.map(|asking| (id, asking.clone())));
    state.breakpoints.iter().any(|b| b.id == id)
}

#[inline(never)]
fn condition_ends(asking: Option<&Arc<Owner>>) {
    let _quiet = crate::heap::Quiet::enter();
    state().asking.retain(|(_, other)| asking.is_none_or(|asking| !Arc::ptr_eq(asking, other)));
}

/// Whether the compiled condition of breakpoint `id` holds, or what it panicked
/// with: called on this task, its lines passing. It is the program's code and may
/// wait, so the debugger holds nothing meanwhile.
fn compiled_holds(id: u32, code: u64, addresses: &[u64]) -> Result<bool, String> {
    let _outside = crate::replay::Outside::enter();
    let _showing = Showing::enter();
    let alone = |now: bool| {
        crate::io::in_place(!now);
        if let Some(task) = unsafe { crate::tasks::current().as_mut() } {
            task.shows(crate::tasks::ALONE, now);
        }
    };
    alone(crate::replay::on());
    let held = crate::panics::evaluated(|| {
        // None on a thread of C's, which has no task to end it on.
        let asking = crate::panics::owner_of_new();
        let holds = condition_starts(id, asking.as_ref())
            && unsafe { crate::compiled::condition(code, addresses.as_ptr() as u64) };
        condition_ends(asking.as_ref());
        Ok(holds)
    });
    alone(false);
    held
}

/// When a breakpoint stops by its count of hits: at the `n`th, from it on,
/// past it, or at every `n`th.
pub(crate) struct Hits {
    pub(super) op: &'static str,
    pub(super) n: u64,
}

impl Hits {
    pub(crate) fn parse(text: &str) -> Result<Hits, String> {
        let text = text.trim();
        for op in [">=", ">", "==", "%"] {
            if let Some(n) = text.strip_prefix(op).and_then(|n| n.trim().parse().ok()) {
                return Ok(Hits { op, n });
            }
        }
        match text.parse() {
            Ok(n) => Ok(Hits { op: "==", n }),
            Err(_) => Err(format!("a count of hits is `n`, `== n`, `>= n`, `> n` or `% n`, not `{text}`")),
        }
    }

    pub(crate) fn reached(&self, count: u64) -> bool {
        match self.op {
            ">=" => count >= self.n,
            ">" => count > self.n,
            "%" => self.n > 0 && count.is_multiple_of(self.n),
            _ => count == self.n,
        }
    }
}

/// A logpoint's message: each `{expression}` in it replaced by its value
/// there, a text without its quotes.
pub(super) fn logged(table: &Table, frames: &[Frame], message: &str) -> String {
    let mut out = String::new();
    for (text, expr) in pieces(message) {
        match expr.map(|expr| evaluating(table, frames, 0, |e| e.evaluate(&expr?).map(|v| v.value.written()))) {
            None => out.push_str(text),
            Some(Ok(value)) => out.push_str(&value),
            Some(Err(_)) => out.push_str(&format!("{{{text}?}}")),
        }
    }
    out
}

/// A logpoint's message in pieces: a text, or an expression in braces with
/// its text.
pub(super) fn pieces(message: &str) -> Vec<(&str, Option<Result<Expr, String>>)> {
    let mut out = Vec::new();
    let mut rest = message;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        out.push((&rest[..open], None));
        let text = rest[open + 1..open + close].trim();
        out.push((text, Some(expression::parse(text))));
        rest = &rest[open + close + 1..];
    }
    out.push((rest, None));
    out
}

pub(super) static STATE: Mutex<State> = Mutex::new(State {
    code: Vec::new(),
    mode: Mode::Run,
    stopped: None,
    resumed: 0,
    held: Vec::new(),
    selected: None,
    breakpoints: Vec::new(),
    asking: Vec::new(),
    watches: Vec::new(),
    next_breakpoint: 1,
    past: None,
    frozen: Vec::new(),
    unmended: None,
});
pub(super) static RESUMED: Condvar = Condvar::new();
/// The tool that debugs the program, which hears when it stops, and the
/// descriptor of its connection to the diagnostics thread.
pub(super) static CLIENT: Mutex<Option<crate::diagnostics::Tool>> = Mutex::new(None);
pub(super) static CLIENT_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// The program started under `tondo debug`, which it waits for before
/// `main`; and it has not reached `main` yet.
pub(crate) static WAIT: AtomicBool = AtomicBool::new(false);

/// The debugger debugs the children the program starts too (`follow`).
pub(super) static FOLLOW: AtomicBool = AtomicBool::new(false);

/// Whether a child the program starts is for the debugger too: one that is
/// a debug build of Tondo waits for it before its `main`, as `tondo debug`
/// starts a program.
pub(crate) fn following() -> bool {
    follows_children() && !crate::replay::replaying()
}

/// The debugger asked to debug the children the program starts too.
pub(crate) fn follows_children() -> bool {
    attached() && FOLLOW.load(Ordering::Relaxed)
}

/// What gdb or lldb asks of the frame they show, of the program's function
/// at `pc` whose frame pointer is `fp`: `locals`, or `print <expression>`,
/// written to `path` as this debugger answers. The debugger calls it on
/// the thread it stopped; whether it could.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_to(
    path: *const std::ffi::c_char,
    command: *const std::ffi::c_char,
    pc: usize,
    fp: usize,
) -> i32 {
    let (Some(table), false, false) = (table(), path.is_null(), command.is_null()) else { return 0 };
    let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_string_lossy().into_owned();
    let command = unsafe { std::ffi::CStr::from_ptr(command) }.to_string_lossy().into_owned();
    std::fs::write(path, native_frame(&table, command.trim(), pc, fp)).is_ok() as i32
}

/// The answer to `command` in the frame of another debugger.
pub(super) fn native_frame(table: &Table, command: &str, pc: usize, fp: usize) -> String {
    let error = |message: &str| format!("{{\"error\":{}}}", quoted(message));
    let Some(code) = crate::trace::describe(pc + 1) else { return error("this frame is not the program's code") };
    let Some(function) = table.function_at(pc + 1) else {
        return error(&format!("`{}` is not a function of the program", code.function));
    };
    let offsets = table.offsets.get(function).map(|(a, l)| (a.load(Ordering::Relaxed), l.load(Ordering::Relaxed)));
    let Some((addressed, living)) = offsets.filter(|&(a, _)| a != UNKNOWN) else {
        return error("the function has reached none of its lines yet: step to one");
    };
    let place = code.at.map_or(String::new(), |(file, line)| format!("{file}:{line} in {}", code.function));
    let at = |offset: isize| (fp as isize + offset) as usize;
    let frames =
        [Frame { place, function: Some(function), pointer: fp, addresses: at(addressed), alive: at(living), pc }];
    let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
    match word {
        "locals" => format!("{{\"locals\":[{}]}}", locals_of(table, &frames, 0, crate::tasks::current_id()).join(",")),
        "print" => match expression::parse(rest).and_then(|e| evaluating(table, &frames, 0, |ev| ev.evaluate(&e))) {
            Ok(evaluated) => format!("{{\"name\":{},{}}}", quoted(rest), described(&evaluated.text)),
            Err(message) => error(&message),
        },
        _ => error("gdb and lldb ask `locals` or `print <expression>`"),
    }
}

/// The program started a child the debugger follows, which a replay
/// replays from its own `recording`.
pub(crate) fn child_started(pid: u32, program: &str, recording: Option<&std::path::Path>) {
    let recording = recording.map_or(String::new(), |r| format!(",\"recording\":{}", quoted(&r.to_string_lossy())));
    tell(&format!("{{\"child\":{{\"pid\":{pid},\"program\":{}{recording}}}}}", quoted(program)));
}
pub(super) static BEFORE_MAIN: AtomicBool = AtomicBool::new(true);
/// A debugger came before `main`, whether or not it is still there.
pub(super) static CAME: AtomicBool = AtomicBool::new(false);

pub(super) fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn tell(event: &str) {
    let _outside = crate::replay::Outside::enter();
    if let Some(client) = CLIENT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        // One write of the whole line, which no answer of the serving
        // thread comes between.
        let line = format!("{event}\n");
        let _sending = sending();
        let _ = client.write_all(line.as_bytes());
    }
}

/// Whether what `tell` takes comes by `until`.
#[cfg(any(debug_assertions, feature = "heap-checks"))]
pub(crate) fn free(until: std::time::Instant) -> bool {
    use crate::tasks::soon_until;
    soon_until(&CLIENT, until).is_some() && soon_until(&SENDING, until).is_some()
}

/// Held while a line goes to the debugger: the events this module tells it
/// and the answers the diagnostics' thread sends on another handle of the
/// same socket. A line cut by another's would be one the debugger cannot
/// read, and the program's end, told so, would never reach it.
static SENDING: Mutex<()> = Mutex::new(());

pub(crate) fn sending() -> std::sync::MutexGuard<'static, ()> {
    SENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The probe where a line starts: stops the task when the debugger asked
/// for it here. In a live build, whether the frame is to restart: the
/// statement after the probe then returns and calls its function again;
/// and `begins` says that a statement starts there, as a line may start in
/// the middle of one, where a reload stops nobody: a word, as a `bool`
/// takes the program one instruction more to pass. One probe for both, as
/// with two copies of this code the calls it makes were not inlined, and a
/// debug build ran up to 29% more instructions.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_line(site: i64, addresses: *const usize, alive: *const u64, begins: i64) -> u8 {
    // The probes the program passes place a replay's calls: not those of
    // the code the debugger runs, to show a value or make a call.
    if crate::replay::on() && !calling_here() {
        crate::replay::tick();
    }
    // A reload that converts values with identity stops every task at a
    // statement first: the rest of one under way would go on with the old
    // code, over what the reload converted.
    if begins != 0 && crate::live::barrier() {
        crate::live::park(site);
    }
    // A stop of the world, as a dump's, takes the thread here, where the
    // task's bindings are as its last line left them.
    crate::tasks::stop_point();
    // A recording of the last minutes keeps a copy of the program now and
    // then, which a replay goes on from.
    if crate::replay::copy_due() {
        let frame = unsafe { *(crate::trace::frame_pointer() as *const usize) };
        if let Some(stop) = copied(site as usize, frame, addresses as usize, alive as usize) {
            hold(state(), stop, Some(CHECKPOINT.into()));
        }
    }
    if VALUES_ON.load(Ordering::Relaxed) {
        let frame = unsafe { *(crate::trace::frame_pointer() as *const usize) };
        line_values(site as usize, frame, addresses as usize, alive as usize);
    }
    if crate::live::holds_panics() {
        let frame = unsafe { *(crate::trace::frame_pointer() as *const usize) };
        let (site, addresses, alive) = (site as usize, addresses as usize, alive as usize);
        crate::tasks::note_probe(crate::tasks::Probe { frame, site, addresses, alive });
    }
    if !attached() {
        return crate::live::moving(site);
    }
    // A call the debugger makes runs to its end, as a view's code does.
    let calling = CALLING.load(Ordering::Relaxed);
    if (calling != 0 && calling == crate::tasks::current_id()) || showing() {
        return 0;
    }
    let site = site as usize;
    crate::live::forget_goto(crate::tasks::current_id());
    // The frame of the function that has the probe.
    let frame = unsafe { *(crate::trace::frame_pointer() as *const usize) };
    let mut again = false;
    loop {
        if let Some(answer) = at_line(site, frame, addresses, alive, again) {
            return answer;
        }
        again = true;
        if !attached() {
            return restarting(frame, crate::tasks::current_id(), site);
        }
    }
}

/// What the debugger does where a line starts, for its probe: the probe's answer, or
/// none where the task was held for another's stop, or frozen, or was to be as its
/// conditions were to be asked. No breakpoint of the line counted it then, so it looks
/// `again` once the program goes on, but for what counts the probe itself. Never
/// inlined: the task may go on in another thread, and the probe's loop would keep the
/// address of a thread-local of the one it left.
#[inline(never)]
fn at_line(site: usize, frame: usize, addresses: *const usize, alive: *const u64, again: bool) -> Option<u8> {
    let Some(mut table) = table() else { return Some(0) };
    let task = crate::tasks::current_id();
    // Where this function keeps its bindings, for the stacks it is in.
    if let Some((addressed, living)) = table.sites.get(site).and_then(|s| table.offsets.get(s.function))
        && addressed.load(Ordering::Relaxed) == UNKNOWN
    {
        addressed.store(addresses as isize - frame as isize, Ordering::Relaxed);
        living.store(alive as isize - frame as isize, Ordering::Relaxed);
    }
    let marked = table.marked.get(site).is_some_and(|m| m.load(Ordering::Relaxed));
    let watching = WATCHING.load(Ordering::Relaxed);
    let recording = RECORDING.load(Ordering::Relaxed) > 0 && !again;
    let waiting = STARTED.load(Ordering::Relaxed) || FREEZING.load(Ordering::Relaxed);
    let aiming = AIM.load(Ordering::Relaxed) != u64::MAX;
    // A replay that runs keeps a checkpoint now and then, looked at every
    // so many probes.
    let every = EVERY.load(Ordering::Relaxed);
    if every > 0 && !again && crate::replay::look_at(&CHECKPOINT_LOOK, 1 << 14) {
        let _outside = crate::replay::Outside::enter();
        let here = Stop {
            task,
            site,
            frame,
            bounds: (0, 0),
            addresses: addresses as usize,
            alive: alive as usize,
            pc: 0,
            within: false,
            why: String::new(),
        };
        if let Some(stop) = periodic(&table, here, every) {
            let Some(again) = at_checkpoint(table, stop) else { return Some(0) };
            table = again;
        }
    }
    if !marked
        && !watching
        && !recording
        && !waiting
        && !aiming
        && !HOLD.load(Ordering::Relaxed)
        && state().mode == Mode::Run
    {
        return Some(restarting(frame, task, site));
    }
    let (mut said, mut unasked) = (Vec::new(), false);
    if marked && !aiming && crate::live::on() {
        let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
        let (addresses, alive) = (addresses as usize, alive as usize);
        let here = Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: false, why: String::new() };
        let asked = asked(&table, &here);
        unasked = asked.is_none();
        if let Some(asked) = asked.filter(|asked| !asked.is_empty()) {
            drop(table);
            said.extend(
                asked
                    .into_iter()
                    .map(|(id, asked)| (id, asked.and_then(|(code, addresses)| compiled_holds(id, code, &addresses)))),
            );
            let Some(again) = self::table() else { return Some(0) };
            table = again;
        }
    }
    // What the debugger does here is not the program's, until the task
    // stops, when what the debugger asks it to run may be.
    let _outside = crate::replay::Outside::enter();
    let quiet = crate::heap::Quiet::enter();
    if recording {
        let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
        let (addresses, alive) = (addresses as usize, alive as usize);
        record(&table, &Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: false, why: String::new() });
    }
    if marked {
        crate::tasks::stalls::here(crate::tasks::stalls::Point::Stops);
    }
    let mut state = state();
    // A replay going to a probe (`seek`), or through the run to it, keeping
    // where breakpoints would stop and where a task's lines start (`scan`).
    if aiming {
        let tick = crate::replay::ticks();
        let scanning = SCANNING.load(Ordering::Relaxed);
        // Breakpoints count their hits, as they would have, and stop
        // nowhere before the probe it goes to.
        scanned(&table, &mut state, task, site, frame, (addresses as usize, alive as usize), tick);
        let at = (addresses as usize, alive as usize);
        tracking(
            &table,
            Stop {
                task,
                site,
                frame,
                bounds: (0, 0),
                addresses: at.0,
                alive: at.1,
                pc: 0,
                within: false,
                why: String::new(),
            },
            tick,
        );
        if AIM.load(Ordering::Relaxed) == tick {
            AIM.store(u64::MAX, Ordering::Relaxed);
            SCANNING.store(false, Ordering::Relaxed);
            drop(table);
            let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
            let (addresses, alive) = (addresses as usize, alive as usize);
            let stop = Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: false, why: String::new() };
            drop(quiet);
            hold(state, stop, Some(if scanning { "scanned" } else { "replayed" }.to_string()));
            return Some(restarting(frame, task, site));
        }
        return Some(restarting(frame, task, site));
    }
    // Another task stopped, or this one stays where it is.
    let held = state.stopped.is_some() || state.frozen.contains(&task);
    // The program went on since: the conditions are still to be asked.
    if unasked && !held && !HOLD.load(Ordering::Relaxed) {
        return None;
    }
    // A task that started while a breakpoint stops tasks as they start, at
    // its first line of the program's code.
    let function = table.sites.get(site).map(|s| table.functions[s.function].name.as_str());
    let starts = !held && STARTED.load(Ordering::Relaxed) && function.is_some_and(|f| !f.starts_with("spawn "));
    let started = starts.then(|| {
        let own = table.sites.get(site).is_some_and(|s| !s.generated());
        let mut starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        let at = starting.iter().position(|(t, why)| *t == task && (why.is_none() || own));
        let found = at.map(|at| starting.swap_remove(at).1);
        STARTED.store(!starting.is_empty(), Ordering::Relaxed);
        found
    });
    let why = if held {
        None
    } else if HOLD.load(Ordering::Relaxed) {
        // The debugger asked all to stop.
        Some("pause".to_string())
    } else if let Some(Some(told)) = started {
        let from = spawned(task).first().map_or(String::new(), |at| format!(", spawned at {at}"));
        Some(told.unwrap_or_else(|| format!("task {task} starts{from}")))
    } else {
        // A step goes over code the program's files do not have, the
        // standard library's and the derived, unless it started there.
        let standard = || table.sites.get(site).is_some_and(Site::generated);
        let goes_on = table.sites.get(site).is_some_and(|s| s.goes_on);
        let stepped = match state.mode {
            // The call asked for, made by the frame itself, or the frame's
            // next line.
            Mode::Into { task: t, frame: f } if t == task => {
                let function = table.sites.get(site).map(|s| &table.functions[s.function]);
                let caller = unsafe { *(frame as *const usize) };
                let into = INTO.lock().unwrap_or_else(|e| e.into_inner());
                (frame >= f && !standard() && !(frame == f && goes_on))
                    || (caller == f && function.is_some_and(|f| named(f, &into, true)))
            }
            Mode::Into { .. } => false,
            Mode::Step { .. } | Mode::Next { .. } | Mode::Finish { .. }
                if !STEPS_STD.load(Ordering::Relaxed) && standard() =>
            {
                false
            }
            Mode::Run => false,
            // The line it stepped from going on is no new line.
            Mode::Step { task: t, frame: f } => t == task && !(frame == f && goes_on),
            Mode::Next { task: t, frame: f } => t == task && frame >= f && !(frame == f && goes_on),
            Mode::Finish { task: t, frame: f } => t == task && frame > f,
            // The first line of the call that restarted the frame, whose own
            // cleanups run before it.
            Mode::Restarted { task: t } if frame == RESTART_FRAME.load(Ordering::Relaxed) && t == task => false,
            Mode::Restarted { task: t } => {
                let function = table.sites.get(site).map(|s| table.functions[s.function].name.as_str());
                t == task && function == Some(RESTARTED.lock().unwrap_or_else(|e| e.into_inner()).as_str())
            }
        };
        // A breakpoint whose condition holds counts the hit; it stops when
        // its count says so, or writes its message and goes on. Both read
        // what the code here can use, as `locals` shows it.
        let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
        let here = Stop {
            task,
            site,
            frame,
            bounds,
            addresses: addresses as usize,
            alive: alive as usize,
            pc: 0,
            within: false,
            why: String::new(),
        };
        let stack = std::cell::OnceCell::new();
        let stack = || stack.get_or_init(|| frames(&table, &here));
        let mut hit = None;
        for breakpoint in state.breakpoints.iter_mut() {
            let evaluated = || match &breakpoint.condition {
                Some(c) => evaluating(&table, stack(), 0, |e| e.held(c)),
                None => Ok(breakpoint.unparsed.is_none()),
            };
            if !breakpoint.reaches(site, task) {
                continue;
            }
            // One that fails does not hold.
            let held = match said.iter().find(|(id, _)| *id == breakpoint.id) {
                Some((_, held)) => held.clone(),
                None => evaluated(),
            };
            if let Err(why) = &held
                && !std::mem::replace(&mut breakpoint.failed, true)
            {
                let id = breakpoint.id;
                tell(&format!(
                    "{{\"logged\":{},\"task\":{task},\"at\":{}}}",
                    quoted(&format!("the condition of breakpoint {id} failed: {why}")),
                    quoted(&place_in(&table, site))
                ));
            }
            if held != Ok(true) {
                continue;
            }
            breakpoint.count += 1;
            if !breakpoint.hits.as_ref().is_none_or(|hits| hits.reached(breakpoint.count)) {
                continue;
            }
            // A capture: the stack and the bindings, as the program goes on.
            if breakpoint.capture {
                let frames = stack();
                let locals = locals_of(&table, frames, 0, task).join(",");
                let places: Vec<String> = frames.iter().map(|f| quoted(&f.place)).collect();
                tell(&format!(
                    "{{\"captured\":{{\"id\":{},\"task\":{task},\"at\":{},\"locals\":[{locals}],\"stack\":[{}]}}}}",
                    breakpoint.id,
                    quoted(&place_in(&table, site)),
                    places.join(",")
                ));
                continue;
            }
            match &breakpoint.log {
                Some(message) => {
                    let text = logged(&table, stack(), message);
                    tell(&format!(
                        "{{\"logged\":{},\"task\":{task},\"at\":{}}}",
                        quoted(&text),
                        quoted(&place_in(&table, site))
                    ));
                }
                None => {
                    hit.get_or_insert(breakpoint.id);
                }
            }
        }
        let changed = if watching { watched(&table, &mut state, task, frame, site) } else { None };
        let until = hit.is_some_and(|id| state.breakpoints.iter().any(|b| b.id == id && b.once));
        match (hit, stepped) {
            (Some(_), _) if until => Some("until".to_string()),
            (Some(id), _) => Some(format!("breakpoint {id}")),
            _ if changed.is_some() => changed,
            (None, true) if matches!(state.mode, Mode::Restarted { .. }) => {
                RESTART_FRAME.store(0, Ordering::Relaxed);
                Some("restart".to_string())
            }
            (None, true) => Some("step".to_string()),
            (None, false) => return Some(restarting(frame, task, site)),
        }
    };
    // `until`'s breakpoint goes at the stop.
    if why.is_some() && state.breakpoints.iter().any(|b| b.once) {
        state.breakpoints.retain(|b| !b.once);
        remark(&table, &state);
    }
    // A patch may come while the task waits.
    drop(table);
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let stop = Stop {
        task,
        site,
        frame,
        bounds,
        addresses: addresses as usize,
        alive: alive as usize,
        pc: 0,
        within: false,
        why: String::new(),
    };
    drop(quiet);
    hold(state, stop, why);
    // A held one looks at this line before it goes to the new code of a reload, which it
    // enters past the line's probe.
    (!held).then(|| restarting(frame, task, site))
}

/// In a replay, the probe of the program's thread a `seek` or a `scan` goes
/// to; while scanning, the probes where breakpoints would have stopped,
/// and those where the lines of one task start.
pub(super) static AIM: AtomicU64 = AtomicU64::new(u64::MAX);
pub(super) static SCANNING: AtomicBool = AtomicBool::new(false);
pub(super) static SCANNED: Mutex<(u64, std::collections::VecDeque<u64>, std::collections::VecDeque<u64>)> =
    Mutex::new((0, std::collections::VecDeque::new(), std::collections::VecDeque::new()));

/// What a scan keeps of each list, the last: what going back needs.
pub(super) const KEPT: usize = 10_000;

pub(super) fn kept_last(list: &mut std::collections::VecDeque<u64>, tick: u64) {
    if list.len() == KEPT {
        list.pop_front();
    }
    list.push_back(tick);
}

/// Forks the replay where its task stopped, on that task: the copy keeps
/// the program as it is here, without the debugger, and waits on a socket
/// of its own; each `resume <probe>` there forks it again into a replay
/// stopped here, which shows what the program writes from that probe on.
pub(super) fn checkpoint(table: &Table) -> Result<u32, String> {
    if crate::replay::threaded() {
        return Err("a copy of the replay would lose its threads of C".into());
    }
    // What the debugger's thread may hold is held across the fork, so that
    // the copy, without that thread, has it free: it asks for this one by
    // `on_task`, and may still be on its way to wait for it.
    let locks = (state(), CLIENT.lock(), WORKED.lock(), WORK.lock());
    let forked = crate::tasks::fork_copy();
    drop(locks);
    match forked {
        Err(error) => Err(format!("cannot fork the replay: {error}")),
        Ok(0) => {
            kept(table, None);
            crate::diagnostics::listen_again();
            Ok(0)
        }
        Ok(pid) => Ok(pid as u32),
    }
}

/// In a replay, a copy of the process where its task stopped, which the
/// debugger goes back to rather than to the start. This thread holds no
/// lock of the table meanwhile: the copy, without it, could never add a
/// patch's.
pub(super) fn take_checkpoint() -> String {
    let Some(stop) = state().stopped.clone().filter(|s| s.site < WAITING) else {
        return "{\"error\":\"the program runs: `pause` stops it, or a breakpoint\"}".to_string();
    };
    let tick = crate::replay::ticks();
    let taken = on_task(stop.task, || match table() {
        Some(table) => checkpoint(&table),
        None => Err("the program is not a debug build".to_string()),
    });
    match taken {
        Some(Ok(pid)) => format!("{{\"checkpoint\":{{\"pid\":{pid},\"tick\":{tick}}}}}"),
        Some(Err(message)) => format!("{{\"error\":{}}}", quoted(&message)),
        None => "{\"error\":\"the stopped task did not take the checkpoint\"}".into(),
    }
}

/// In a replay, how often, in milliseconds, a program that runs keeps a
/// checkpoint at a probe (`checkpoints <ms>`), or never; and when it last
/// did.
pub(super) static EVERY: AtomicU64 = AtomicU64::new(0);
pub(super) static LAST: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);
/// The probe at which to see next if a checkpoint is due.
pub(super) static CHECKPOINT_LOOK: AtomicU64 = AtomicU64::new(0);
/// So many probes make a checkpoint due too, as a replay may run them
/// faster than the time does.
pub(super) const PROBES: u64 = 1 << 22;

/// How far into a value a dump keeps its parts, and how many of each.
pub(super) const DUMPED_DEPTH: usize = 4;
pub(super) const DUMPED_PARTS: usize = 100;
/// How long a dump takes to show the bindings, and how many that break it
/// it goes past.
pub(crate) const DUMPING: std::time::Duration = std::time::Duration::from_secs(3);
pub(super) const BROKEN: usize = 16;

/// This process is the copy of the program that shows a dump's bindings.
pub(super) static RENDERING: AtomicBool = AtomicBool::new(false);

pub(crate) fn rendering() -> bool {
    RENDERING.load(Ordering::Relaxed)
}

/// The parts of a value as a dump keeps them, to open it afterwards.
pub(super) fn dumped_parts(text: &str, depth: usize) -> String {
    let part = |(name, part): &(String, crate::shown::Part)| {
        let parts = dumped_parts(part.text, depth - 1);
        format!("{{\"name\":{},\"value\":{},\"parts\":{parts}}}", quoted(name), quoted(&clipped(part.text)))
    };
    let parts = match depth {
        0 => Vec::new(),
        _ => crate::shown::parse(text).parts.iter().take(DUMPED_PARTS).map(part).collect(),
    };
    format!("[{}]", parts.join(","))
}

/// The frame of the code at `pc`, whose frame pointer is `fp`.
pub(super) fn frame_at(table: &Table, pc: usize, fp: usize) -> Option<Frame> {
    let code = crate::trace::describe(pc + 1)?;
    let (file, line) = code.at?;
    let function = table.function_at(pc + 1)?;
    let (addressed, living) =
        table.offsets.get(function).map(|(a, l)| (a.load(Ordering::Relaxed), l.load(Ordering::Relaxed)))?;
    let (addresses, alive) = match addressed {
        UNKNOWN => (0, 0),
        _ => ((fp as isize + addressed) as usize, (fp as isize + living) as usize),
    };
    let place = format!("{file}:{line} in {}", code.function);
    Some(Frame { place, function: Some(function), pointer: fp, addresses, alive, pc })
}

/// The bindings of every frame of every task, for a dump: a line of JSON
/// each. Showing a value reads memory that may be broken, at a crash above
/// all, and takes locks others may hold: a copy of the program does it,
/// which may crash or hang without harm, and one that crashes goes on from
/// the next binding. `here` is where this thread's task stands. With the
/// lines, why there are none or they stop short. Before the bindings, a line of
/// `unread_line` for each of `unread`, whose list the caller holds.
pub(crate) fn values(
    here: Option<(Option<usize>, usize, (usize, usize))>,
    locks: std::time::Duration,
    unread: &[crate::tasks::Unread],
) -> (Vec<String>, Option<Missing>) {
    rendered(here, false, locks, unread)
}

/// The start of the line that a copy writes of the failure of `task` that
/// nobody read: its result follows, as JSON, and a brace.
pub(crate) fn unread_line(task: u64) -> String {
    format!("{{\"unread\":{task},\"result\":")
}

/// How long a dump waits for the debugger's table, which a reload holds while
/// it adds a patch's.
const TABLE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Why a dump's values are missing, or fewer than its frames hold: the
/// copy that read them was ended at its deadline (`values_cut`), or none
/// was made to read them, with no values or after those a copy before it
/// gave (`values_left_out`).
pub(crate) enum Missing {
    Cut(String),
    LeftOut(String),
}

/// How long the locks a copy of a dump takes may keep it from being made.
pub(crate) const COPY_LOCKS: std::time::Duration = std::time::Duration::from_millis(50);

/// What the frame at the site `pc` holds, for a logpoint: as `values`, of
/// that frame alone, whose registers are all known.
pub(crate) fn frame_values(
    pc: usize,
    fp: usize,
    bounds: (usize, usize),
    registers: &[usize; 32],
    floats: &[usize; 32],
    condition: Option<String>,
) -> Vec<String> {
    *CONDITION.lock().unwrap_or_else(|e| e.into_inner()) = condition;
    site_registers(registers, floats, true);
    let (found, _) = rendered(Some((Some(pc), fp, bounds)), true, COPY_LOCKS, &[]);
    site_registers(registers, floats, false);
    found
}

/// While a logpoint shows what its site holds, the registers there are known.
pub(crate) fn site_registers(registers: &[usize; 32], floats: &[usize; 32], known: bool) {
    crate::diagnostics::fault_registers(&registers.map(|value| known.then_some(value)));
    FLOATS.iter().zip(floats).for_each(|(slot, &value)| slot.store(value, Ordering::Relaxed));
    LOGGING.store(known, Ordering::Relaxed);
}

/// Whether an expression reads.
pub(crate) fn valid_expression(text: &str) -> Result<(), String> {
    expression::parse(text).map(drop)
}

/// What must hold for the frame a logpoint shows to be shown.
pub(super) static CONDITION: Mutex<Option<String>> = Mutex::new(None);

/// While a logpoint shows a frame, the low half of each register of numbers.
pub(super) static LOGGING: AtomicBool = AtomicBool::new(false);
pub(super) static FLOATS: [std::sync::atomic::AtomicUsize; 32] = [const { std::sync::atomic::AtomicUsize::new(0) }; 32];

/// A place of the code where a logpoint can go.
pub(crate) struct LatentSite {
    pub(crate) address: usize,
    pub(crate) length: usize,
    pub(crate) file: String,
    pub(crate) line: u32,
    /// Where its function starts.
    pub(crate) start: usize,
    /// The next site of its block, and the bindings the code between the
    /// two gives values: a logpoint takes there what this one did not know.
    pub(crate) next: Option<usize>,
    pub(crate) assigned: Vec<String>,
}

/// Each place of the code where a logpoint can go.
pub(crate) fn latent_sites() -> Vec<LatentSite> {
    let raw = DUMP_TABLE.load(Ordering::Relaxed);
    if raw.is_null() {
        return Vec::new();
    }
    let text = table_text(unsafe { str_bytes(&(*raw).text) });
    let (mut sites, mut function) = (Vec::new(), None);
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields[..] {
            ["F", index] => function = index.parse().ok().and_then(crate::trace::function_start),
            ["P", at, length, file, line, ..] => {
                let next = fields.get(5).and_then(|next| next.parse::<usize>().ok());
                let assigned = fields.get(6).map_or(Vec::new(), |names| {
                    names.split(',').filter(|name| !name.is_empty()).map(str::to_string).collect()
                });
                if let (Some(start), Ok(at), Ok(length), Ok(line)) =
                    (function, at.parse::<usize>(), length.parse(), line.parse())
                {
                    let next = next.map(|next| start + next);
                    let file = file.to_string();
                    sites.push(LatentSite { address: start + at, length, file, line, start, next, assigned });
                }
            }
            _ => {}
        }
    }
    sites
}

/// A copy of the process, for work that may meet a lock the asking thread
/// holds, as at a fault (`crate::trace::fault` says why). On Linux it is
/// made by `_Fork`, which takes none of libc's locks and runs no handler of
/// `fork`'s: `fork` takes them, and waits forever for one the thread holds,
/// as the dynamic linker's while `exit` runs destructors, or the arena's
/// while `free` checks a block. `_Fork` gives the copy its own thread id,
/// which a bare `clone` would not: musl's `raise` signals by it, and an
/// abort in the copy would reach this thread. macOS has `fork` alone.
pub(crate) fn copy() -> libc::pid_t {
    // It is the runtime's, in a recorded run too, and not a child of the program's.
    let outside = crate::replay::Outside::enter();
    #[cfg(target_os = "linux")]
    let pid = {
        unsafe extern "C" {
            fn _Fork() -> libc::pid_t;
        }
        unsafe { _Fork() }
    };
    #[cfg(not(target_os = "linux"))]
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // All that it does until it ends is the runtime's too.
        std::mem::forget(outside);
        crate::tasks::copied();
    }
    pid
}

pub(super) fn rendered(
    here: Option<(Option<usize>, usize, (usize, usize))>,
    alone: bool,
    locks: std::time::Duration,
    unread: &[crate::tasks::Unread],
) -> (Vec<String>, Option<Missing>) {
    use std::io::Read;
    use std::os::fd::{FromRawFd, IntoRawFd};
    let Ok(table) = table_within(TABLE_WAIT) else {
        let why = crate::diagnostics::held_text("the debugger's table (TABLE)", TABLE_WAIT);
        return (Vec::new(), Some(Missing::LeftOut(why)));
    };
    if table.is_none() && DUMP_TABLE.load(Ordering::Relaxed).is_null() {
        return (Vec::new(), None);
    }
    if crate::diagnostics::values_left_out().is_some() {
        return (Vec::new(), None);
    }
    let _outside = crate::replay::Outside::enter();
    crate::diagnostics::hold_block();
    let mut deadline = std::time::Instant::now() + DUMPING;
    let (mut lines, mut skipped, mut missing) = (Vec::new(), 0, None);
    for _ in 0..BROKEN {
        // Not of what the program starts meanwhile, which would keep it open.
        let ends = match std::io::pipe() {
            Ok((reader, writer)) => [reader.into_raw_fd(), writer.into_raw_fd()],
            Err(error) => {
                let why = crate::diagnostics::no_pipe_text(&error);
                missing = Some(Missing::LeftOut(crate::diagnostics::missing_text(why, skipped > 0)));
                break;
            }
        };
        // What the copy takes before its first line or at a free, held
        // while it is made so that it finds them free. A logpoint's copy
        // shows its own frame alone, and waits for none of the lists: what it
        // shows runs while the other threads run, as the program at that
        // line would. What a free takes it does take, as a debug build's
        // frees each take a shard of the objects: one held by another
        // thread as the copy was made would keep the copy, and the program's
        // thread that waits for it, until the deadline. One that stays held
        // gives a logpoint no values, as a copy that gives none.
        let asked = std::time::Instant::now();
        let held = match crate::tasks::copy_locks(locks, !alone) {
            Ok(held) => held,
            Err(lock) => {
                unsafe { (libc::close(ends[0]), libc::close(ends[1])) };
                let why = crate::diagnostics::held_text(&crate::tasks::lock_name(lock), locks);
                missing = Some(Missing::LeftOut(crate::diagnostics::missing_text(why, skipped > 0)));
                break;
            }
        };
        // The copy has its time whole, however long they took to come.
        deadline += asked.elapsed();
        match copy() {
            -1 => {
                let error = std::io::Error::last_os_error();
                drop(held);
                unsafe { (libc::close(ends[0]), libc::close(ends[1])) };
                let why = crate::diagnostics::no_copy_text(&error);
                missing = Some(Missing::LeftOut(crate::diagnostics::missing_text(why, skipped > 0)));
                break;
            }
            0 => {
                drop(held);
                unsafe { libc::close(ends[0]) };
                render(table.as_deref(), here, lines.len() + skipped, ends[1], alone, unread);
                unsafe { libc::_exit(0) };
            }
            pid => {
                drop(held);
                unsafe { libc::close(ends[1]) };
                unsafe { libc::fcntl(ends[0], libc::F_SETFL, libc::O_NONBLOCK) };
                let mut pipe = unsafe { std::fs::File::from_raw_fd(ends[0]) };
                let (mut text, mut part, mut ended) = (Vec::new(), [0u8; 8192], false);
                while !ended && std::time::Instant::now() < deadline {
                    match pipe.read(&mut part) {
                        Ok(0) => ended = true,
                        Ok(read) => text.extend_from_slice(&part[..read]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            let mut ready = libc::pollfd { fd: ends[0], events: libc::POLLIN, revents: 0 };
                            unsafe { libc::poll(&mut ready, 1, 50) };
                        }
                        Err(_) => ended = true,
                    }
                }
                // It may have ended as the deadline passed, while this
                // thread waited for the pipe: what it left there is read to
                // the end, which its end closed.
                let mut status = 0;
                let reaped = !ended && unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == pid;
                if reaped {
                    while let Ok(read @ 1..) = pipe.read(&mut part) {
                        text.extend_from_slice(&part[..read]);
                    }
                    ended = true;
                }
                // Still at it past the deadline: what it does says why, but
                // to a logpoint, which shows what came and nothing more.
                if !ended && !alone {
                    let state = crate::diagnostics::copy_state(pid);
                    missing = Some(Missing::Cut(crate::diagnostics::cut_text(DUMPING, state)));
                }
                if !reaped {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                        libc::waitpid(pid, &mut status, 0);
                    }
                }
                // What came whole: a line cut short has no end.
                let end = text.iter().rposition(|&b| b == b'\n').map_or(0, |at| at + 1);
                let whole = text[..end].split(|&b| b == b'\n').filter(|line| !line.is_empty());
                lines.extend(whole.map(|line| String::from_utf8_lossy(line).into_owned()));
                // It ended by itself, or it stands at the binding that
                // broke it: on past that one.
                let done = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
                if done || !ended {
                    break;
                }
                skipped += 1;
                // Broken as its time ended: no copy starts past it.
                if std::time::Instant::now() >= deadline {
                    let why = crate::diagnostics::out_of_time_text(DUMPING);
                    missing = Some(Missing::LeftOut(crate::diagnostics::missing_text(why, true)));
                    break;
                }
            }
        }
    }
    (lines, missing)
}

/// Where a task stands in a dump: its id, the code of a fault, its frame,
/// its stack, and for one switched out, its registers and where it was.
pub(super) type TaskStop = (u64, Option<usize>, usize, (usize, usize), Option<crate::unwinding::Switched>);

/// In the copy of the program, shows the failures of `unread` and then the
/// bindings, from the `from`th of them all on, a line each on `out`.
pub(super) fn render(
    table: Option<&Table>,
    here: Option<(Option<usize>, usize, (usize, usize))>,
    from: usize,
    out: i32,
    alone: bool,
    unread: &[crate::tasks::Unread],
) {
    RENDERING.store(true, Ordering::Relaxed);
    // A value that breaks this copy only skips that binding: at once, as
    // a core takes seconds, and without a word on the program's stderr.
    extern "C" fn broke(_: i32) {
        unsafe { libc::_exit(1) };
    }
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = broke as *const () as usize;
        action.sa_flags = libc::SA_ONSTACK;
        for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
        libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 });
        libc::dup2(libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY), 2);
    }
    let _quiet = crate::heap::Quiet::enter();
    let mut stops: Vec<TaskStop> =
        here.into_iter().map(|(pc, fp, bounds)| (crate::tasks::current_id(), pc, fp, bounds, None)).collect();
    if !alone {
        stops.extend(crate::tasks::standing().into_iter().map(|(id, fp, bounds, saved)| (id, None, fp, bounds, saved)));
    }
    let mut index = 0;
    // First, as the frames of a stack that overflowed take all the time there is.
    for unread in unread {
        index += 1;
        if index > from {
            let result = crate::indirect::text(&mut || unread.result());
            let line = format!("{}{}}}\n", unread_line(unread.task), quoted(&result));
            unsafe { libc::write(out, line.as_ptr().cast(), line.len()) };
        }
    }
    // A logpoint's condition reads all the frame has, so what it shows
    // waits for that.
    let condition = alone.then(|| CONDITION.lock().unwrap_or_else(|e| e.into_inner()).clone()).flatten();
    let mut waiting: Vec<(String, String, String)> = Vec::new();
    let mut show = |task: u64, frame: usize, place: &str, name: &str, ty: &str, text: &mut dyn FnMut() -> String| {
        index += 1;
        if index <= from {
            return;
        }
        let text = crate::indirect::text(text);
        let line = format!(
            "{{\"task\":{task},\"frame\":{frame},\"at\":{},\"name\":{},\"type\":{},\"value\":{}{},\"parts\":{}}}\n",
            quoted(place),
            quoted(name),
            quoted(ty),
            quoted(&clipped(&text)),
            hashed(&text),
            dumped_parts(&text, DUMPED_DEPTH),
        );
        match condition.is_some() {
            true => waiting.push((name.to_string(), text, line)),
            false => drop(unsafe { libc::write(out, line.as_ptr().cast(), line.len()) }),
        }
    };
    let release = table.is_none().then(dump_functions);
    for (task, pc, frame, bounds, switched) in stops {
        // Past the frames of the Rust library, which may have no pointers.
        let frame = if pc.is_none() { crate::trace::through(frame, bounds) } else { frame };
        if let Some(table) = table {
            let stop = Stop {
                task,
                site: WAITING,
                frame,
                bounds,
                addresses: 0,
                alive: 0,
                pc: 0,
                within: false,
                why: String::new(),
            };
            let mut stack = frames(table, &stop);
            stack.splice(0..0, pc.and_then(|pc| frame_at(table, pc, frame)));
            for at in 0..stack.len() {
                for (binding, address, _) in visible(table, &stack, at) {
                    let glue = binding.show;
                    show(task, at, &stack[at].place, &binding.name, &binding.ty, &mut || shown_here(glue, address));
                }
            }
        } else if let Some(functions) = &release {
            let top = pc.map(|pc| (frame, pc + 1));
            let (mut at, mut registers): (_, Registers) = (0, [None; 32]);
            // A fault says all of them, for the frame it stopped.
            if pc.is_some() {
                registers = crate::diagnostics::faulted_registers();
            }
            // Code that had no frame yet stopped in that of its caller.
            let caller = pc.and_then(|_| crate::diagnostics::fault_caller());
            let top = top.into_iter().chain(caller.map(|address| (frame, address)));
            // One that switched out left them where it did, in the
            // runtime's frame that called the switch.
            if let Some((saved, address)) = switched {
                registers = crate::unwinding::restored(address, frame, &saved, bounds);
            }
            let (kept_at, kept_pc, kept) = PANIC_REGISTERS.get();
            let callers = crate::tasks::callers(frame, bounds)
                .into_iter()
                .map(|caller| (caller.fp, caller.address, caller.apart));
            for (fp, address, apart) in top.map(|(fp, address)| (fp, address, false)).chain(callers) {
                if apart {
                    registers = [None; 32];
                }
                // The runtime's frames saved what the program's code had.
                let Some((function, start)) = crate::trace::function_at(address) else {
                    // Where a fault stopped one, macOS's tables do not say
                    // whether it had yet.
                    registers = match cfg!(target_os = "macos") && pc.is_some_and(|pc| address == pc + 1) {
                        true => [None; 32],
                        false => crate::unwinding::restored(address, fp, &registers, bounds),
                    };
                    continue;
                };
                // The frame that panicked is read where it kept its
                // registers, all of them.
                let address = if fp == kept_at && kept_pc > start { kept_pc } else { address };
                if fp == kept_at {
                    for (register, &value) in kept.iter().enumerate() {
                        registers[register] = Some(value);
                    }
                }
                let offset = (address - 1 - start) as u32;
                let found = functions.get(&function);
                // What a panic kept is in this frame, if it panicked.
                let numbers = PANIC_NUMBERS.get().addr();
                let numbers = (fp == kept_at && numbers != 0).then_some(numbers);
                let scopes = crate::trace::scopes_at(address);
                for (record, place) in scopes.iter().filter(|(_, place)| !place.contains(" in spawn")) {
                    let line = place.split(" in ").next().and_then(|at| at.rsplit(':').next());
                    let line: u32 = line.and_then(|line| line.parse().ok()).unwrap_or(u32::MAX);
                    let bound: Vec<(usize, &DumpBinding)> = found
                        .iter()
                        .flat_map(|f| f.bindings.iter().enumerate())
                        .filter(|(_, b)| b.scope == *record && b.from <= line)
                        .collect();
                    // Where a binding is, in what a panic kept or as the
                    // code left it; a register's copy goes in `word`.
                    let address_of = |binding: &DumpBinding, word: &mut usize| {
                        let kept = numbers.zip(binding.keep).and_then(|(numbers, index)| {
                            let bits = unsafe { *(numbers as *const u64) };
                            (bits & (1 << index) != 0).then_some(numbers + (index + 1) * 8)
                        });
                        kept.or_else(|| binding.found(fp, offset, &registers, word))
                    };
                    // A record kept as fields is shown whole, where its
                    // binding was, its fields not on their own.
                    let records: Vec<&DumpRecord> =
                        found.iter().flat_map(|f| &f.records).filter(|r| r.scope == *record).collect();
                    let held = |name: &str| records.iter().any(|r| r.holds(name));
                    let value = |path: &str| {
                        let (_, binding) = bound.iter().find(|(_, b)| b.name == path)?;
                        let mut word = 0usize;
                        let address = address_of(binding, &mut word)?;
                        Some(shown_here(binding.show, address))
                    };
                    let mut shown: Vec<(usize, Result<&DumpBinding, &DumpRecord>)> =
                        bound.iter().filter(|(_, b)| !held(&b.name)).map(|&(index, b)| (index, Ok(b))).collect();
                    shown.extend(records.iter().filter(|r| !held(&r.name)).map(|&r| (r.at, Err(r))));
                    shown.sort_by_key(|(index, entry)| (*index, entry.is_ok()));
                    for (_, entry) in shown {
                        let mut word = 0usize;
                        match entry {
                            Ok(binding) => {
                                if let Some(address) = address_of(binding, &mut word) {
                                    let glue = binding.show;
                                    show(task, at, place, &binding.name, &binding.ty, &mut || {
                                        shown_here(glue, address)
                                    });
                                }
                            }
                            // Shown when the code holds a field of it here.
                            Err(top) => {
                                let holds_one =
                                    bound.iter().any(|(_, b)| top.holds(&b.name) && address_of(b, &mut word).is_some());
                                if holds_one {
                                    let text =
                                        &mut || composed(top, &records, &mut |path| value(path)).unwrap_or_default();
                                    show(task, at, place, &top.name, &top.ty, text);
                                }
                            }
                        }
                    }
                    at += 1;
                }
                if alone {
                    break;
                }
                let saved = found.map_or(&[][..], |f| &f.saved);
                registers = caller_registers(&registers, fp, offset, saved);
            }
        }
    }
    let Some(condition) = &condition else { return };
    let read = |name: &str| {
        let found = waiting.iter().find(|(binding, ..)| binding == name);
        found.map(|(_, text, _)| text.clone()).ok_or(format!("no binding `{name}` holds a value here"))
    };
    if expression::parse(condition).is_ok_and(|expr| Evaluator::new(&read).holds(&expr)) {
        for (.., line) in &waiting {
            unsafe { libc::write(out, line.as_ptr().cast(), line.len()) };
        }
    }
}

/// What a build without probes says of a binding, for its dumps.
pub(super) struct DumpBinding {
    pub(super) name: String,
    pub(super) ty: String,
    pub(super) show: View,
    /// Where it is from the frame pointer, when it has a slot there.
    pub(super) slot: Option<isize>,
    /// Behind what the ranges find, a pointer to it.
    pub(super) pointer: bool,
    /// A constant the code keeps nowhere, as a register would hold it.
    pub(super) constant: Option<usize>,
    /// Over which code it is where.
    pub(super) ranges: Vec<(u32, u32, Place)>,
    /// Its place among what an explicit panic keeps.
    pub(super) keep: Option<usize>,
    /// The inlined call it is of, or `u32::MAX`.
    pub(super) scope: u32,
    /// The first line that gives a slot its value: before it, what is there
    /// is not the binding's.
    pub(super) from: u32,
}

/// Where a value is: at an offset from the canonical frame address, or in
/// a register, by its number.
#[derive(Clone, Copy)]
pub(super) enum Place {
    Frame(isize),
    Register(usize),
    /// A register of numbers, which only a logpoint saves.
    Float(usize),
}

/// A record the code keeps as a local for each field: a dump shows it whole
/// from the bindings named after its fields, `order.id`, or after those of
/// a record inside it.
pub(super) struct DumpRecord {
    pub(super) name: String,
    pub(super) ty: String,
    pub(super) scope: u32,
    /// Each field, and whether it is `@secret`, which has no binding.
    pub(super) fields: Vec<(String, bool)>,
    /// How many of the function's bindings come before it.
    pub(super) at: usize,
}

impl DumpRecord {
    /// Whether a binding is a field of it, or of a record inside it.
    fn holds(&self, name: &str) -> bool {
        name.len() > self.name.len() && name.starts_with(&self.name) && name.as_bytes()[self.name.len()] == b'.'
    }
}

/// A record's text from its fields', as its type shows it, by `value` of a
/// field's binding; none when the code holds none of them there.
pub(super) fn composed(
    record: &DumpRecord,
    records: &[&DumpRecord],
    value: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut any = false;
    let mut parts = Vec::new();
    for (field, secret) in &record.fields {
        let path = format!("{}.{field}", record.name);
        let inner = || records.iter().find(|r| r.name == path).copied();
        let text = match (secret, crate::indirect::value(value, &path)) {
            (true, _) => Some("<secret>".to_string()),
            (false, Some(text)) => Some(text),
            (false, None) => inner().and_then(|inner| composed(inner, records, value)),
        };
        any |= text.is_some() && !secret;
        parts.push((field, text.unwrap_or_else(|| "<gone>".to_string())));
    }
    if !any {
        return None;
    }
    if record.fields.iter().all(|(field, _)| field.bytes().all(|b| b.is_ascii_digit())) {
        let items: Vec<&str> = parts.iter().map(|(_, text)| text.as_str()).collect();
        return Some(format!("({})", items.join(", ")));
    }
    let fields: Vec<String> = parts.iter().map(|(field, text)| format!("{field}: {text}")).collect();
    Some(format!("{} {{ {} }}", record.ty, fields.join(", ")))
}

/// What a dump reads of a function of a build without probes.
#[derive(Default)]
pub(super) struct DumpFunction {
    pub(super) bindings: Vec<DumpBinding>,
    pub(super) records: Vec<DumpRecord>,
    /// Where it saves its caller's registers, from the canonical frame
    /// address, by number, and from where in its code on.
    pub(super) saved: Vec<(usize, isize, u32)>,
}

/// The registers of a frame, those known.
use crate::unwinding::Registers;

/// The callee-saved registers, as the ABI says.
#[cfg(target_arch = "x86_64")]
pub(crate) const CALLEE_SAVED: &[usize] = &[3, 12, 13, 14, 15];
#[cfg(target_arch = "aarch64")]
pub(crate) const CALLEE_SAVED: &[usize] = &[19, 20, 21, 22, 23, 24, 25, 26, 27, 28];

thread_local! {
    /// The frame pointer, the place and every register before a panic.
    pub(super) static PANIC_REGISTERS: std::cell::Cell<(usize, usize, [usize; 32])> = const { std::cell::Cell::new((0, 0, [0; 32])) };
}

thread_local! {
    /// What an explicit panic kept: the bits of those it holds, then each.
    pub(super) static PANIC_NUMBERS: std::cell::Cell<*const u64> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// Called before a panic the program wrote, with what it keeps.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_keep_numbers(kept: *const u64) {
    PANIC_NUMBERS.set(kept);
}

/// Called by what keeps the registers, with where it saved them.
extern "C" fn registers_kept(saved: *const usize) {
    let (registers, _, pc, fp) = unsafe { crate::logpoints::registers_of(saved) };
    PANIC_REGISTERS.set((fp, pc, registers));
}

/// Keeps every register of the code that is about to panic, which the
/// runtime's own frames would overwrite on the way to a dump, and where it
/// was: the values a failed check leaves in them, whose code keeps them
/// there as the call says it keeps every register.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn tondo_rt_keep_registers() {
    crate::logpoints::keeping_every_register!(registers_kept)
}

impl DumpBinding {
    /// Where the binding is at a place of the code of the frame at `fp`:
    /// in memory, or a copy of a register in `word`.
    pub(super) fn found(&self, fp: usize, offset: u32, registers: &Registers, word: &mut usize) -> Option<usize> {
        if let Some(slot) = self.slot {
            return Some((fp as isize + slot) as usize);
        }
        if let Some(constant) = self.constant {
            *word = constant;
            return Some(word as *mut usize as usize);
        }
        let &(.., place) = self.ranges.iter().find(|&&(start, end, _)| start <= offset && offset < end)?;
        let value = match place {
            Place::Frame(at) => {
                let address = (fp as isize + 16 + at) as usize;
                if !self.pointer {
                    return Some(address);
                }
                peek(address, 8).try_into().ok().map(usize::from_ne_bytes)?
            }
            Place::Register(number) => (*registers.get(number)?)?,
            Place::Float(number) => {
                let known = LOGGING.load(Ordering::Relaxed);
                known.then(|| FLOATS.get(number).map(|float| float.load(Ordering::Relaxed)))??
            }
        };
        if self.pointer {
            return Some(value);
        }
        *word = value;
        Some(word as *mut usize as usize)
    }
}

/// The registers of the caller of the frame at `fp`, of a function that
/// saves these and stands at `offset`: one it has not saved yet, as where the
/// stack ends while it takes its frame, still has the caller's.
pub(super) fn caller_registers(
    registers: &Registers,
    fp: usize,
    offset: u32,
    saved: &[(usize, isize, u32)],
) -> Registers {
    let mut caller: Registers = [None; 32];
    for &register in CALLEE_SAVED {
        caller[register] = registers[register];
    }
    for &(register, at, _) in saved.iter().filter(|&&(.., from)| from <= offset) {
        let word = peek((fp as isize + 16 + at) as usize, 8).try_into().ok().map(usize::from_ne_bytes);
        if let Some(slot) = caller.get_mut(register) {
            *slot = word;
        }
    }
    caller
}

/// The table of what the dumps of a build without probes show.
pub(super) static DUMP_TABLE: AtomicPtr<Raw> = AtomicPtr::new(std::ptr::null_mut());

/// Its text, which a build deflates after a mark as only a dump reads it.
fn table_text(bytes: &[u8]) -> String {
    match bytes.strip_prefix(b"TONDOBINDINGS3\n") {
        Some(deflated) => {
            use std::io::Read;
            let mut text = String::new();
            let _ = flate2::read::DeflateDecoder::new(deflated).read_to_string(&mut text);
            text
        }
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Called by a program without probes before anything else.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_dump_table(raw: *mut Raw) {
    DUMP_TABLE.store(raw, Ordering::Relaxed);
}

/// A program that has a table, of no function, until what this gives is let
/// go: a dump then makes the copy that reads the values, with `COPY_TESTS`
/// held.
#[cfg(test)]
pub(crate) fn with_a_table() -> impl Drop {
    struct Given;
    impl Drop for Given {
        fn drop(&mut self) {
            DUMP_TABLE.store(std::ptr::null_mut(), Ordering::Relaxed);
        }
    }
    let text = crate::strings::str_new(b"");
    let glues = std::ptr::NonNull::dangling().as_ptr();
    DUMP_TABLE.store(Box::leak(Box::new(Raw { text, glues, count: 0 })), Ordering::Relaxed);
    Given
}

/// The bindings of each function, by its number, as `tondo_rt_dump_table`
/// has them, which only a dump reads.
pub(super) fn dump_functions() -> std::collections::BTreeMap<usize, DumpFunction> {
    let mut functions: std::collections::BTreeMap<usize, DumpFunction> = Default::default();
    let raw = DUMP_TABLE.load(Ordering::Relaxed);
    if raw.is_null() {
        return functions;
    }
    let raw = unsafe { &*raw };
    let text = table_text(unsafe { str_bytes(&raw.text) });
    let glues = unsafe { std::slice::from_raw_parts(raw.glues, raw.count as usize) };
    let (mut current, mut next) = (0, 0);
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let function = functions.entry(current).or_default();
        match fields[..] {
            ["F", index] => current = index.parse().unwrap_or(0),
            ["C", register, at, from] => {
                if let (Ok(register), Ok(at), Ok(from)) = (register.parse(), at.parse(), from.parse()) {
                    function.saved.push((register, at, from));
                }
            }
            ["B", name, ty, kind, value, keep, scope, from, _] => {
                let (name, ty) = (name.to_string(), ty.to_string());
                let show = glues[next];
                next += 1;
                // A constant's bits, or its number among the static
                // objects the trace table names.
                let constant = match kind {
                    "k" => value.parse::<u64>().ok().map(|bits| bits as usize),
                    "d" => value.parse().ok().and_then(crate::trace::dump_word),
                    _ => None,
                };
                let value: isize = value.parse().unwrap_or(0);
                let (slot, pointer) =
                    if kind == "s" { (Some(value), false) } else { (None, kind == "v" && value == 1) };
                let keep = keep.parse().ok();
                let scope = scope.parse().unwrap_or(u32::MAX);
                let from = from.parse().unwrap_or(0);
                let ranges = Vec::new();
                function.bindings.push(DumpBinding {
                    name,
                    ty,
                    show,
                    slot,
                    pointer,
                    constant,
                    ranges,
                    keep,
                    scope,
                    from,
                });
            }
            ["G", name, ty, scope, fields] => {
                let fields = fields
                    .split(',')
                    .filter(|field| !field.is_empty())
                    .map(|field| (field.trim_end_matches('!').to_string(), field.ends_with('!')))
                    .collect();
                let scope = scope.parse().unwrap_or(u32::MAX);
                let (name, ty, at) = (name.to_string(), ty.to_string(), function.bindings.len());
                function.records.push(DumpRecord { name, ty, scope, fields, at });
            }
            ["R", start, end, kind, at] => {
                let place = match kind {
                    "f" => at.parse().ok().map(Place::Frame),
                    "x" => at.parse().ok().map(Place::Float),
                    _ => at.parse().ok().map(Place::Register),
                };
                if let (Some(binding), Ok(start), Ok(end), Some(place)) =
                    (function.bindings.last_mut(), start.parse(), end.parse(), place)
                {
                    binding.ranges.push((start, end, place));
                }
            }
            _ => {}
        }
    }
    functions
}

/// A checkpoint at a probe of a replay that runs, when one is due: the
/// debugger's state and connection held across the fork, so that the copy
/// has none another thread held; the debugger hears where it is. A replay
/// forked from it later stops at that probe.
pub(super) fn periodic(table: &Table, mut here: Stop, every: u64) -> Option<Stop> {
    if crate::replay::threaded() {
        return None;
    }
    let (now, tick) = (std::time::Instant::now(), crate::replay::ticks());
    let due = |(at, probe): (std::time::Instant, u64)| {
        now.duration_since(at).as_millis() >= every as u128 || tick - probe >= PROBES
    };
    if LAST.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|last| !due(last)) {
        return None;
    }
    let busy = idle_threads()?;
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((now, tick));
    let state = state();
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    // A debugger that left would never hear of it.
    if client.is_none() {
        return None;
    }
    match crate::tasks::fork_copy() {
        Ok(0) => {
            drop((busy, client, state));
            kept(table, None);
            here.bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
            Some(here)
        }
        Err(_) => None,
        Ok(pid) => {
            drop((busy, client, state));
            tell(&format!("{{\"checkpointed\":{{\"pid\":{pid},\"tick\":{}}}}}", crate::replay::ticks()));
            None
        }
    }
}

/// While a thread of the runtime's own works, it may hold a lock, which a
/// copy could never have back: the tools' thread as it does anything but wait
/// for a request; and, in a recorded run that keeps its end, the one that
/// takes the signals, as it looks for who takes each, and the one that drains
/// `std.profile`'s samples. No other lives where a copy is taken: a recorded
/// or replayed run has one worker, with no monitor, network's watch, checker
/// nor collector beside it, and starts no dumps on a schedule.
///
/// A copy waits for them to be idle, and they for a copy that is being taken.
/// The copy says it is taken (`COPYING`), then looks whether any works; a
/// thread says it works (`WORKING`), then waits while a copy is taken:
/// whichever comes second sees the other. The copy passes first, and only
/// then takes `state`, `CLIENT` and the locks of `fork_copy`. A thread waits
/// here with no lock, and for no longer than a fork takes: a signal the
/// program waits for is no later than that. A crash's dump, written by the
/// thread that crashed, does not pass here. Not a lock: the copy that a
/// command itself asks for has to be able to clear it. That one is taken as
/// the tools' thread waits for the stopped task (`on_task`), in the middle of
/// the command: it holds none there but `state`, `WORKED` and `WORK`, which
/// `checkpoint` holds as it forks; the trace's session it takes only between
/// two requests, and for the requests of a trace.
static WORKING: AtomicUsize = AtomicUsize::new(0);
static COPYING: AtomicBool = AtomicBool::new(false);

pub(crate) struct Working;

impl Working {
    pub(crate) fn enter() -> Working {
        WORKING.fetch_add(1, Ordering::SeqCst);
        while COPYING.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        Working
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        WORKING.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) struct Copying;

impl Drop for Copying {
    fn drop(&mut self) {
        COPYING.store(false, Ordering::SeqCst);
    }
}

/// How long a copy waits for those threads: the tools' ends what it does in
/// microseconds when it just told the program to go on. One that answers for
/// longer, as with a dump, may wait for this thread: the copy is for later,
/// looked for again once ten times this went by, so that a program which
/// passes many probes meanwhile does not wait at each.
const IDLE: std::time::Duration = std::time::Duration::from_millis(20);
/// When a copy was last put off.
static PUT_OFF: Mutex<Option<std::time::Instant>> = Mutex::new(None);

pub(super) fn idle_threads() -> Option<Copying> {
    let mut put_off = PUT_OFF.lock().unwrap_or_else(|e| e.into_inner());
    if put_off.is_some_and(|at| at.elapsed() < 10 * IDLE) {
        return None;
    }
    let until = std::time::Instant::now() + IDLE;
    loop {
        COPYING.store(true, Ordering::SeqCst);
        let copying = Copying;
        if WORKING.load(Ordering::SeqCst) == 0 {
            *put_off = None;
            return Some(copying);
        }
        drop(copying);
        if std::time::Instant::now() >= until {
            *put_off = Some(until);
            return None;
        }
        std::thread::yield_now();
    }
}

/// Stands a copy at its checkpoint, without the table its caller read: a
/// patch may come, which needs it. Gives it back.
pub(super) fn at_checkpoint(
    table: std::sync::RwLockReadGuard<'static, Table>,
    stop: Stop,
) -> Option<std::sync::RwLockReadGuard<'static, Table>> {
    drop(table);
    hold(state(), stop, Some(CHECKPOINT.into()));
    self::table()
}

/// Why a replay forked from a checkpoint is stopped.
pub(super) const CHECKPOINT: &str = "checkpoint";

/// A copy of a run being recorded, at a probe: as a checkpoint, held until
/// a replay goes on from here, of what was recorded after it.
pub(super) fn copied(site: usize, frame: usize, addresses: usize, alive: usize) -> Option<Stop> {
    let table = table()?;
    let _outside = crate::replay::Outside::enter();
    let task = crate::tasks::current_id();
    let busy = idle_threads()?;
    let state = state();
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let mut parent = Some((busy, client, state));
    let mut here = None;
    let run = std::process::id() as i32;
    crate::replay::copy(|segment| {
        drop(parent.take());
        let debugger = kept(&table, Some(run));
        crate::replay::replay_from(segment, debugger);
        let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
        here = Some(Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: false, why: String::new() });
    });
    here
}

/// A checkpoint, until a replay forked from it goes on from here, which
/// returns. Only this thread is left: the tools' connections, and what they
/// asked for, were the parent's, and are forgotten here. A descriptor's
/// number above all: the first tool that connects to the copy gets the one
/// the parent's debugger had. `run` is the recorded run that this is a copy of.
/// Gives the process of the debugger that asked.
pub(super) fn kept(table: &Table, run: Option<i32>) -> i32 {
    use std::io::Write;
    WORKING.store(0, Ordering::SeqCst);
    *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    CLIENT_FD.store(-1, Ordering::Relaxed);
    tools::listen(tools::DEBUGGER | tools::FOLLOWING, false);
    {
        let mut state = state();
        state.breakpoints.clear();
        state.watches.clear();
        state.frozen.clear();
        state.next_breakpoint = 1;
        remark(table, &state);
    }
    WATCHING.store(false, Ordering::Relaxed);
    FREEZING.store(false, Ordering::Relaxed);
    AIM.store(u64::MAX, Ordering::Relaxed);
    SCANNING.store(false, Ordering::Relaxed);
    *TRACKED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    EVERY.store(0, Ordering::Relaxed);
    RECORDING.store(0, Ordering::Relaxed);
    HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CATCH.store(true, Ordering::Relaxed);
    CATCH_ERRORS.store(false, Ordering::Relaxed);
    *CAUGHT.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    STEPS_ALL.store(false, Ordering::Relaxed);
    STEPS_STD.store(false, Ordering::Relaxed);
    FOLLOW.store(false, Ordering::Relaxed);
    VALUES_ON.store(false, Ordering::Relaxed);
    *LINE_VALUES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::diagnostics::untraced();
    // The replays it forks end without it waiting for them. What it has
    // open but its standard streams is its parent's: the sockets of the
    // tools, which would seem to listen once the parent ended.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    let open = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }.clamp(1024, 1 << 16) as i32;
    for fd in 3..open {
        unsafe { libc::close(fd) };
    }
    // Nor does it keep its parent's output open: each replay it forks
    // writes where the one that asks for it says.
    unsafe {
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        libc::dup2(null, 0);
        libc::dup2(null, 1);
        libc::dup2(null, 2);
        libc::close(null);
    }
    let path = crate::diagnostics::sockets().join(format!("{}.checkpoint", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else { unsafe { libc::_exit(0) } };
    // One the debugger never heard of, or forgot, ends after an hour
    // unused, or what `--hold` says; any, once the debugger is gone. The run
    // it is a copy of needs it until it ends, and a replay forked from it for
    // as long as it runs: with the ends of its children ignored, asking for one
    // gives 0 while there is any.
    let needed = || {
        run == Some(unsafe { libc::getppid() })
            || unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } == 0
    };
    let [least, most] = [100, 10_000].map(std::time::Duration::from_millis);
    let look = crate::replay::hold_for().clamp(least, most);
    let mut idle = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&listener), events: libc::POLLIN, revents: 0 };
    let mut unused = std::time::Duration::ZERO;
    loop {
        match unsafe { libc::poll(&mut idle, 1, look.as_millis() as i32) } {
            0 => {
                unused = if needed() { std::time::Duration::ZERO } else { unused + look };
                if unused >= crate::replay::hold_for() || crate::replay::orphaned() {
                    let _ = std::fs::remove_file(&path);
                    unsafe { libc::_exit(0) };
                }
                continue;
            }
            // A signal came.
            ..0 => continue,
            _ => unused = std::time::Duration::ZERO,
        }
        let Ok((mut stream, _)) = listener.accept() else { continue };
        let (line, given) = received(&stream);
        let asked = line.trim().strip_prefix("resume ").and_then(|asked| asked.split_once(' '));
        let Some((shown, debugger)) = asked.and_then(|(s, d)| Some((s.parse::<u64>().ok()?, d.parse::<i32>().ok()?)))
        else {
            let _ = std::fs::remove_file(&path);
            unsafe { libc::_exit(0) };
        };
        match unsafe { libc::fork() } {
            0 => {
                drop(listener);
                unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
                // Its output, where the one that asked for it said.
                if let [out, error] = given[..] {
                    unsafe {
                        libc::dup2(out, 1);
                        libc::dup2(error, 2);
                    }
                }
                given.iter().for_each(|&fd| unsafe {
                    libc::close(fd);
                });
                crate::replay::goes_on_from(shown);
                return debugger;
            }
            pid => {
                given.iter().for_each(|&fd| unsafe {
                    libc::close(fd);
                });
                // With the probe it is at, which the debugger checks
                // against the one it took it at.
                let _ = writeln!(stream, "{pid} {}", crate::replay::ticks());
            }
        }
    }
}

/// A line a checkpoint was sent, with the descriptors that came with it.
pub(super) fn received(stream: &std::os::unix::net::UnixStream) -> (String, Vec<i32>) {
    let fd = std::os::fd::AsRawFd::as_raw_fd(stream);
    let mut data = [0u8; 256];
    let mut control = [0u8; 64];
    let mut part = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = control.len() as _;
    let read = unsafe { libc::recvmsg(fd, &mut message, 0) };
    let mut given = Vec::new();
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while let Some(found) = header.as_ref() {
            if found.cmsg_level == libc::SOL_SOCKET && found.cmsg_type == libc::SCM_RIGHTS {
                // musl's length is a `u32`.
                #[allow(clippy::unnecessary_cast)]
                let count = (found.cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<i32>();
                let fds = libc::CMSG_DATA(header).cast::<i32>();
                given.extend((0..count).map(|i| fds.add(i).read_unaligned()));
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    (String::from_utf8_lossy(&data[..read.max(0) as usize]).into_owned(), given)
}

/// What a scan follows as it goes (`track`, `count`): expressions, each in
/// a frame, whose values it keeps when they change, each change with the
/// probe and the line before it, which gave it, whatever task ran it; and
/// for one line, each time a task starts it, with an expression's value
/// then, the last ones.
#[derive(Default)]
pub(super) struct Tracked {
    pub(super) followed: Vec<Followed>,
    pub(super) before: Option<(u64, usize)>,
    /// The frame of the last line, as its probe's frame pointer.
    pub(super) before_frame: usize,
    /// Where a line went on after a call returned to it, and its frame:
    /// what that frame changes from there is the line's, while what the
    /// call made and the next call takes stays the call's.
    pub(super) resumed: Option<(u64, usize, usize)>,
    pub(super) line: Option<Counted>,
    /// Each task's last line of the program's code, by probe and site.
    pub(super) lines: std::collections::BTreeMap<u64, (u64, usize)>,
    /// Where each value a channel holds was sent from, the oldest first:
    /// a line and its task; `None` for one sent before the scan began.
    pub(super) messages: std::collections::BTreeMap<usize, std::collections::VecDeque<Option<Origin>>>,
    /// The line each task ended on, by its join.
    pub(super) ends: std::collections::BTreeMap<usize, Origin>,
    /// What a line received, by its probe and site: where it was sent from,
    /// or where the task it waited for ended; the last ones.
    pub(super) received: std::collections::VecDeque<((u64, usize), Origin)>,
    /// Where each line of the program's code that runs goes: its task, its
    /// probe and its site, which another run of the program compares.
    pub(super) trail: Option<std::io::BufWriter<std::fs::File>>,
    /// The last line of the program's code that ran: its probe and its task.
    pub(super) ended: Option<(u64, u64)>,
    /// What went wrong writing the trail, which the scan says when it ends.
    pub(super) trail_failed: Option<String>,
    /// The calls of a function, as `calls` asks.
    pub(super) calls: Option<Calls>,
}

/// The calls of a function a scan measures, by the lines each runs in its
/// task: the open one of each task, outermost when it calls itself, and
/// those that ended, the longest kept; and the one that ran at a probe.
#[derive(Default)]
pub(super) struct Calls {
    pub(super) function: usize,
    pub(super) at: Option<u64>,
    /// By task: its frame, its first probe, its last and how many lines.
    pub(super) open: std::collections::BTreeMap<u64, (usize, u64, u64, u64)>,
    /// Its first probe, how many lines, and its task.
    pub(super) ended: Vec<(u64, u64, u64)>,
    pub(super) found: Option<(u64, u64, u64)>,
}

impl Calls {
    /// The probe of `task`, in the frame at `frame`, of the function or not.
    fn line(&mut self, task: u64, frame: usize, ours: bool, tick: u64) {
        match self.open.get(&task).copied() {
            // Deeper than the call, or its own frame: still in it.
            Some((open, first, _, lines)) if frame < open || (frame == open && ours) => {
                self.open.insert(task, (open, first, tick, lines + 1));
            }
            // It returned: its task runs in a caller.
            Some((_, first, last, lines)) => {
                self.end(task, first, last, lines);
                self.open.remove(&task);
                if ours {
                    self.open.insert(task, (frame, tick, tick, 1));
                }
            }
            None if ours => drop(self.open.insert(task, (frame, tick, tick, 1))),
            None => {}
        }
    }

    fn end(&mut self, task: u64, first: u64, last: u64, lines: u64) {
        if self.at.is_some_and(|at| first <= at && at <= last) {
            self.found = Some((first, lines, task));
        }
        self.ended.push((first, lines, task));
        if self.ended.len() > 2 * LISTED {
            self.ended.sort_by_key(|&(first, lines, _)| (std::cmp::Reverse(lines), first));
            self.ended.truncate(LISTED);
        }
    }
}

/// A line of a task: its probe, its site and the task.
pub(super) type Origin = (u64, usize, u64);

/// What a scan keeps of a value that changes hands: `from` is the task
/// whose line it comes from, `to` the one whose line takes it; `None` when
/// what was sent before the scan began.
pub(super) fn handed_over(from: impl FnOnce(&mut Tracked) -> Option<Origin>, to: u64) {
    // The scan's own work, which the recording does not have.
    let _outside = crate::replay::Outside::enter();
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(tracked) = tracked.as_mut() else { return };
    let (Some(origin), Some(&line)) = (from(tracked), tracked.lines.get(&to)) else { return };
    if tracked.received.len() == LISTED {
        tracked.received.pop_front();
    }
    tracked.received.push_back((line, origin));
}

pub(super) fn origin_of(tracked: &Tracked, task: u64) -> Option<Origin> {
    tracked.lines.get(&task).map(|&(tick, site)| (tick, site, task))
}

/// The task `from` sent a value into the channel, which held `held`.
pub(crate) fn sent(channel: usize, held: usize, from: u64) {
    let _outside = crate::replay::Outside::enter();
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(tracked) = tracked.as_mut() else { return };
    let origin = origin_of(tracked, from);
    tracked.messages.entry(channel).or_insert_with(|| vec![None; held].into()).push_back(origin);
}

/// A task ended, and its stack goes: a scan follows its frames no longer.
pub(crate) fn task_ended(task: u64) {
    let _outside = crate::replay::Outside::enter();
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    for followed in tracked.iter_mut().flat_map(|t| &mut t.followed).filter(|f| f.anchor.task == task) {
        followed.anchor.live = None;
    }
}

/// The task `by` took the oldest value of the channel, which held `held`.
pub(crate) fn taken(channel: usize, held: usize, by: u64) {
    let take = |t: &mut Tracked| t.messages.entry(channel).or_insert_with(|| vec![None; held].into()).pop_front()?;
    handed_over(take, by);
}

/// The task `from` gave a value to `to`, which waited for it.
pub(crate) fn handed(from: u64, to: u64) {
    handed_over(|t| origin_of(t, from), to);
}

/// The current task ends, its result in `join`.
pub(crate) fn ended(join: usize) {
    let _outside = crate::replay::Outside::enter();
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tracked) = tracked.as_mut()
        && let Some(origin) = origin_of(tracked, crate::tasks::current_id())
    {
        tracked.ends.insert(join, origin);
    }
}

/// The current task takes the result in `join`.
pub(crate) fn joined(join: usize) {
    handed_over(|t| t.ends.get(&join).copied(), crate::tasks::current_id());
}

/// A frame as another replay of the same run finds it, where addresses
/// may differ: its task, how far its frame is from the top of the task's
/// stack, and its function; and where it is while it lives. One of a task whose
/// stack did not read as the scan began may have been there already (`unread`): it is
/// followed only once a line of the task shows that it is not.
pub(super) struct Anchor {
    pub(super) task: u64,
    pub(super) depth: usize,
    pub(super) function: usize,
    pub(super) live: Option<usize>,
    pub(super) unread: bool,
}

impl Anchor {
    pub(super) fn parse(text: &str) -> Option<Anchor> {
        let mut parts = text.split(':').map(str::parse::<u64>);
        let (Some(Ok(task)), Some(Ok(depth)), Some(Ok(function)), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        Some(Anchor { task, depth: depth as usize, function: function as usize, live: None, unread: false })
    }

    /// Finds the frame where the program is stopped, as a scan begins: what it holds
    /// there came before the scan, also when the first line that runs is of a call it
    /// is in.
    fn find(&mut self, table: &Table) {
        let state = state();
        let held = stop_of(&state, self.task);
        self.unread = held.is_none() && state.stopped.is_some() && crate::tasks::alive_ids().contains(&self.task);
        drop(state);
        let Some(held) = held else { return };
        let there =
            |f: &Frame| f.function == Some(self.function) && held.bounds.1.checked_sub(f.pointer) == Some(self.depth);
        self.live = frames(table, &held).iter().find(|frame| there(frame)).map(|frame| frame.pointer);
    }
}

/// `anchor [<expression>]`: the frame `locals` looks at, as `track` takes
/// it; or the one further down the stack that has the binding the
/// expression reads, as a closure's maker.
pub(super) fn anchor(table: &Table, text: &str) -> Result<String, String> {
    let (frames, mut index) = selected(table)?;
    if !text.is_empty() {
        let expr = expression::parse(text).map_err(|m| format!("the expression: {m}"))?;
        let mut read = Vec::new();
        expression::names(&expr, &mut read);
        let name = |frame: &Frame| frame.function.map(|f| table.functions[f].name.as_str());
        let has = |frame: &Frame| read.first().is_some_and(|r| bound(table, frame).iter().any(|(b, _)| &b.name == r));
        // As `visible` finds it.
        while !has(&frames[index]) {
            let Some((outer, prefix)) = name(&frames[index]).and_then(written_in) else { break };
            let below = (index + 1..frames.len()).find(|&below| {
                name(&frames[below]).is_some_and(|n| if prefix { n.starts_with(outer) } else { n == outer })
            });
            let Some(below) = below else { break };
            index = below;
        }
    }
    let state = state();
    let task = state.selected.map_or(state.stopped.as_ref().map_or(0, |s| s.task), |(task, _)| task);
    let high = stop_of(&state, task).map_or(0, |held| held.bounds.1);
    let frame = &frames[index];
    match (frame.function, high.checked_sub(frame.pointer)) {
        (Some(function), Some(depth)) if high != 0 => Ok(format!("{{\"anchor\":\"{task}:{depth}:{function}\"}}")),
        _ => Err("this frame is not one of the program's that a replay finds again".into()),
    }
}

/// An expression a scan follows in a frame: its text, its last value, and
/// its last changes, each with the probe and the site of the line that
/// gave it.
pub(super) struct Followed {
    pub(super) anchor: Anchor,
    pub(super) expr: Expr,
    pub(super) text: String,
    pub(super) last: Option<String>,
    pub(super) changes: std::collections::VecDeque<(Option<(u64, usize)>, String)>,
    /// The first change to each value, as the first time a condition held,
    /// which the last changes may no longer have.
    pub(super) firsts: Vec<(Option<(u64, usize)>, String)>,
    /// The changes in this call of the frame's function: the frame of an
    /// earlier call at the same depth held values of its own.
    pub(super) current: usize,
}

/// A line a scan counts: its sites, the expression it shows, and its last
/// runs, each with the probe, the task and the value.
pub(super) struct Counted {
    pub(super) sites: Vec<usize>,
    pub(super) expr: Option<Expr>,
    pub(super) runs: std::collections::VecDeque<(u64, u64, Option<String>)>,
    pub(super) times: u64,
}

pub(super) static TRACKED: Mutex<Option<Tracked>> = Mutex::new(None);

/// At a probe of a scan, what it follows.
pub(super) fn tracking(table: &Table, here: Stop, tick: u64) {
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(tracked) = tracked.as_mut() else { return };
    let (task, site) = (here.task, here.site);
    // The innermost frame alone, which is what a line's expression reads:
    // not the callers, whose names are looked up.
    let function = table.sites.get(site).map(|s| s.function);
    if let Some(calls) = tracked.calls.as_mut() {
        let ours = function == Some(calls.function);
        calls.line(task, here.frame, ours, tick);
    }
    if let Some(line) = tracked.line.as_mut()
        && line.sites.contains(&site)
    {
        let innermost = [Frame {
            place: String::new(),
            function,
            pointer: here.frame,
            addresses: here.addresses,
            alive: here.alive,
            pc: 0,
        }];
        let value =
            line.expr.as_ref().and_then(|e| evaluating(table, &innermost, 0, |ev| ev.evaluate(e)).ok().map(|v| v.text));
        line.times += 1;
        if line.runs.len() == LISTED {
            line.runs.pop_front();
        }
        line.runs.push_back((tick, task, value));
    }
    // A followed frame lives from a probe of its own until its task runs
    // in a caller, or another call takes its place.
    let mut depth = None;
    for followed in tracked.followed.iter_mut().filter(|f| f.anchor.task == task) {
        let anchor = &mut followed.anchor;
        let depth = *depth
            .get_or_insert_with(|| crate::tasks::stack_bounds().map_or(0, |(_, high)| high).wrapping_sub(here.frame));
        if depth == anchor.depth && function == Some(anchor.function) {
            if anchor.unread {
                continue;
            }
            // Another call: what it holds is its own, though it is the same.
            if anchor.live.is_none() {
                (followed.current, followed.last) = (0, None);
            }
            anchor.live = Some(here.frame);
        } else if depth <= anchor.depth {
            (anchor.live, anchor.unread) = (None, false);
        }
    }
    // A value changes between two lines of the program's code, of any task:
    // the first of them gave it, or a call it made.
    if table.sites.get(site).is_none_or(Site::generated) {
        return;
    }
    tracked.ended = Some((tick, task));
    if let Some(trail) = tracked.trail.as_mut() {
        let _outside = crate::replay::Outside::enter();
        let line = [task, tick, site as u64].map(u64::to_le_bytes).concat();
        if let Err(wrong) = trail.write_all(&line) {
            tracked.trail_failed = Some(wrong.to_string());
        }
    }
    // A probe where a line goes on is of that line: what it did by then and
    // does next is one change of the line, as the next line's start tells.
    // Not after another task ran, as after a wait: the changes that task
    // made since its own last probe are its line's. After a call, the
    // line's frame changes from here on its own.
    // A scan that starts at such a probe has seen no line before it: what
    // the values are there came before the scan.
    if table.sites.get(site).is_some_and(|site| site.goes_on) && tracked.lines.get(&task).copied() == tracked.before {
        if tracked.before.is_some() && tracked.before_frame != here.frame {
            tracked.resumed = Some((tick, site, here.frame));
        }
        return;
    }
    let before = tracked.before.replace((tick, site));
    let resumed = tracked.resumed.take();
    tracked.before_frame = here.frame;
    tracked.lines.insert(task, (tick, site));
    for followed in tracked.followed.iter_mut() {
        let anchor = &followed.anchor;
        let Some(pointer) = anchor.live else { continue };
        let before = match resumed {
            Some((tick, site, frame)) if frame == pointer => Some((tick, site)),
            _ => before,
        };
        let Some((addressed, living)) = table.offsets.get(anchor.function) else { continue };
        if addressed.load(Ordering::Relaxed) == UNKNOWN {
            continue;
        }
        let at = |offset: &AtomicIsize| (pointer as isize + offset.load(Ordering::Relaxed)) as usize;
        let frame = [Frame {
            place: String::new(),
            function: Some(anchor.function),
            pointer,
            addresses: at(addressed),
            alive: at(living),
            pc: 0,
        }];
        let now = evaluating(table, &frame, 0, |ev| ev.evaluate(&followed.expr)).ok().map(|v| v.text);
        if let Some(value) = now.as_ref().filter(|now| Some(*now) != followed.last.as_ref()) {
            if followed.changes.len() == LISTED {
                followed.changes.pop_front();
            }
            followed.changes.push_back((before, value.clone()));
            followed.current += 1;
            if followed.firsts.len() < LISTED && !followed.firsts.iter().any(|(_, v)| v == value) {
                followed.firsts.push((before, value.clone()));
            }
        }
        followed.last = now;
    }
}

/// `track <frame> <expression>`, `count <file>:<line> [<expression>]` and
/// `tracked`: what the next scan follows, and what it found.
pub(super) fn track(table: &Table, word: &str, rest: &str) -> Result<String, String> {
    // Found before the lock below, which a thread may hold as it asks for the state's.
    let mut anchor = rest.split_once(' ').filter(|_| word == "track").and_then(|(anchor, _)| Anchor::parse(anchor));
    if let Some(anchor) = anchor.as_mut() {
        anchor.find(table);
    }
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    match word {
        // Where the values tasks receive come from, as the next scan goes.
        "track" if rest.trim().is_empty() => {
            tools::listen(tools::FOLLOWING, true);
            tracked.get_or_insert_with(Tracked::default);
            Ok("{\"tracking\":true}".into())
        }
        "track" => {
            let (_, text) =
                rest.split_once(' ').ok_or("track takes a frame, as `anchor` gives it, and an expression")?;
            let anchor = anchor.ok_or("track takes a frame first, as `anchor` gives it")?;
            let expr = expression::parse(text.trim()).map_err(|m| format!("the expression: {m}"))?;
            tools::listen(tools::FOLLOWING, true);
            tracked.get_or_insert_with(Tracked::default).followed.push(Followed {
                anchor,
                expr,
                text: text.trim().to_string(),
                last: None,
                changes: Default::default(),
                firsts: Vec::new(),
                current: 0,
            });
            Ok("{\"tracking\":true}".into())
        }
        // With no file, the last line alone (`ended`).
        "trail" if rest.is_empty() => {
            tracked.get_or_insert_with(Tracked::default);
            Ok("{\"trailing\":true}".into())
        }
        "trail" => {
            let _outside = crate::replay::Outside::enter();
            let file = std::fs::File::create(rest).map_err(|e| format!("cannot write {rest}: {e}"))?;
            tracked.get_or_insert_with(Tracked::default).trail = Some(std::io::BufWriter::new(file));
            Ok("{\"trailing\":true}".into())
        }
        // The calls of a function, by the lines each runs, and the one that
        // ran at a probe.
        "calls" => {
            let mut words = rest.split_whitespace();
            let name = words.next().ok_or("calls takes a function's name, and a probe")?;
            let function = table
                .functions
                .iter()
                .position(|f| f.name == name)
                .ok_or(format!("the program has no function `{name}` with lines"))?;
            let at = words
                .next()
                .map(|tick| tick.parse::<u64>().map_err(|_| "calls takes a probe's tick, as `ran` gives it"))
                .transpose()?;
            tracked.get_or_insert_with(Tracked::default).calls = Some(Calls { function, at, ..Calls::default() });
            Ok("{\"counting\":true}".into())
        }
        "count" => {
            let (at, text) = rest.split_once(' ').map_or((rest, None), |(at, text)| (at, Some(text.trim())));
            let sites = line_sites(table, at)?;
            let expr = text.map(expression::parse).transpose().map_err(|m| format!("the expression: {m}"))?;
            tracked.get_or_insert_with(Tracked::default).line =
                Some(Counted { sites, expr, runs: Default::default(), times: 0 });
            Ok("{\"counting\":true}".into())
        }
        _ => {
            tools::listen(tools::FOLLOWING, false);
            let mut found = tracked.take().unwrap_or_default();
            if let Some(mut trail) = found.trail.take() {
                let _outside = crate::replay::Outside::enter();
                std::io::Write::flush(&mut trail).map_err(|e| format!("cannot write the lines of the run: {e}"))?;
                if let Some(wrong) = found.trail_failed.take() {
                    return Err(format!("cannot write the lines of the run: {wrong}"));
                }
            }
            let received: Vec<String> = found
                .received
                .iter()
                .map(|&((line, here), (tick, site, task))| {
                    let (here, at) = (quoted(&place_in(table, here)), quoted(&place_in(table, site)));
                    format!(
                        "{{\"tick\":{line},\"at\":{here},\"from\":{{\"tick\":{tick},\"at\":{at},\"task\":{task}}}}}"
                    )
                })
                .collect();
            let followed: Vec<String> = found
                .followed
                .iter()
                .map(|Followed { text, changes, firsts, current, last, .. }| {
                    let whole = last.as_deref().is_none_or(crate::shown::whole);
                    let wrong = if whole { String::new() } else { format!(",\"wrong\":{}", quoted(&not_whole(text))) };
                    let shown = |(before, value): &(Option<(u64, usize)>, String)| {
                        let (at, tick) = match before {
                            Some((tick, site)) => (quoted(&place_in(table, *site)), tick.to_string()),
                            None => ("null".into(), "null".into()),
                        };
                        format!(
                            "{{\"at\":{at},\"tick\":{tick},\"value\":{}{}}}",
                            quoted(&clipped(value)),
                            hashed(value)
                        )
                    };
                    let changes: Vec<String> = changes.iter().map(shown).collect();
                    let firsts: Vec<String> = firsts.iter().map(shown).collect();
                    format!(
                        "{{\"expression\":{},\"changes\":[{}],\"firsts\":[{}],\"current\":{current}{wrong}}}",
                        quoted(text),
                        changes.join(","),
                        firsts.join(",")
                    )
                })
                .collect();
            let line = found.line.map_or(String::new(), |Counted { sites, runs, times, .. }| {
                let runs: Vec<String> = runs
                    .iter()
                    .map(|(tick, task, value)| {
                        let value =
                            value.as_ref().map_or(String::new(), |v| format!(",\"value\":{}", quoted(&clipped(v))));
                        format!("{{\"task\":{task},\"tick\":{tick}{value}}}")
                    })
                    .collect();
                format!(",\"ran\":[{}],\"times\":{times},\"at\":{}", runs.join(","), quoted(&place_in(table, sites[0])))
            });
            // The calls still open when the scan ended end there.
            let calls = found.calls.map_or(String::new(), |mut calls| {
                for (task, (_, first, last, lines)) in std::mem::take(&mut calls.open) {
                    calls.end(task, first, last, lines);
                }
                calls.ended.sort_by_key(|&(first, lines, _)| (std::cmp::Reverse(lines), first));
                let call = |&(first, lines, task): &(u64, u64, u64)| {
                    format!("{{\"tick\":{first},\"lines\":{lines},\"task\":{task}}}")
                };
                let listed: Vec<String> = calls.ended.iter().take(LISTED).map(call).collect();
                let at = calls.found.as_ref().map_or("null".to_string(), call);
                format!(",\"calls\":[{}],\"call_at\":{at}", listed.join(","))
            });
            let ended = found
                .ended
                .map_or(String::new(), |(tick, task)| format!(",\"ended\":{{\"tick\":{tick},\"task\":{task}}}"));
            Ok(format!(
                "{{\"tracked\":[{}]{line}{calls}{ended},\"received\":[{}]}}",
                followed.join(","),
                received.join(",")
            ))
        }
    }
}

/// What a scan keeps at a probe: the tick, when the scanned task's line
/// starts there or a breakpoint that stops would stop there.
pub(super) fn scanned(
    table: &Table,
    state: &mut State,
    task: u64,
    site: usize,
    frame: usize,
    (addresses, alive): (usize, usize),
    tick: u64,
) {
    let mut scan = SCANNED.lock().unwrap_or_else(|e| e.into_inner());
    if scan.0 == task && table.sites.get(site).is_some_and(|s| !s.generated()) {
        kept_last(&mut scan.2, tick);
    }
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let here = Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: false, why: String::new() };
    let stack = std::cell::OnceCell::new();
    let stack = || stack.get_or_init(|| frames(table, &here));
    for breakpoint in state.breakpoints.iter_mut().filter(|b| b.log.is_none() && !b.capture && b.event.is_none()) {
        let here = breakpoint.sites.contains(&site)
            && breakpoint.task.is_none_or(|t| t == task)
            && in_request(&breakpoint.request, task)
            && breakpoint.condition.as_ref().is_none_or(|c| evaluating(table, stack(), 0, |e| e.holds(c)));
        if here {
            breakpoint.count += 1;
            if breakpoint.hits.as_ref().is_none_or(|hits| hits.reached(breakpoint.count)) {
                kept_last(&mut scan.1, tick);
            }
        }
    }
}

/// At a probe of a task, its watches: one whose frame returned ends, and
/// the first whose value changed gives why the task stops: its expression,
/// its values, and the line that changed it.
pub(super) fn watched(table: &Table, state: &mut State, task: u64, frame: usize, site: usize) -> Option<String> {
    let mut changed = None;
    let mut ended = Vec::new();
    for watch in state.watches.iter_mut() {
        if watch.shared.is_none() {
            if watch.task != task {
                continue;
            }
            // The frame returned when the task runs in an outer one, or
            // another call took its place.
            let watched = &watch.frames[0];
            let function = table.sites.get(site).map(|s| s.function);
            if frame > watched.pointer || (frame == watched.pointer && function != watched.function) {
                tell(&format!("{{\"unwatched\":{},\"why\":\"its frame returned\"}}", watch.id));
                ended.push(watch.id);
                continue;
            }
        }
        // A cell's change stops the task that made it, at its next probe,
        // not another that runs meanwhile.
        if let Some((cell, ..)) = watch.shared
            && ![0, task].contains(&crate::sync::last_writer(cell))
        {
            continue;
        }
        if let Some((now, holds)) = watch.now(table).filter(|(now, _)| *now != watch.value) {
            let (before, after) = (clipped(&watch.value), clipped(&now));
            watch.value = now;
            watch.count += u64::from(holds);
            if holds && watch.hits.as_ref().is_none_or(|hits| hits.reached(watch.count)) {
                // A shared value changes in some task: the line is that of
                // the frame's own changes only.
                let at = match watch.shared {
                    None => format!(" at {}", place_in(table, changer(table, &watch.last, frame, site))),
                    Some(_) => String::new(),
                };
                changed
                    .get_or_insert(format!("watch {}: {} changed from {before} to {after}{at}", watch.id, watch.text));
            }
        }
        // The frames below the one the task runs in now returned.
        watch.last.retain(|&(outer, _)| outer > frame);
        watch.last.push((frame, site));
    }
    unwatch(state, |watch| ended.contains(&watch.id));
    changed
}

/// The site of the line that changed a value since the last probes of each
/// frame, `last`, with the task now at `site` in `frame`: that of the last
/// probe, but of a call that returned and could not change it, as one of
/// the standard library's or one with no loan, the line that called it.
fn changer(table: &Table, last: &[(usize, usize)], frame: usize, site: usize) -> usize {
    let function = |site: usize| table.sites.get(site).map(|s| s.function);
    let could = |&&(at, probe): &&(usize, usize)| {
        let alive = at > frame || (at == frame && function(probe) == function(site));
        alive || table.sites.get(probe).is_none_or(|s| !s.generated() && table.functions[s.function].lends)
    };
    last.iter().rev().find(could).or(last.last()).map_or(usize::MAX, |&(_, probe)| probe)
}

/// Holds the task until the program goes on: as the one that stopped,
/// `why`, or as one of those the stop holds.
pub(super) fn hold(mut state: std::sync::MutexGuard<'static, State>, mut stop: Stop, why: Option<String>) {
    // What the debugger has the task do meanwhile is not the program's.
    let _outside = crate::replay::Outside::enter();
    let task = stop.task;
    let frozen = |state: &State| state.frozen.contains(&task);
    // Where its code is: the call of the probe that stopped it.
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let code = crate::trace::own_callers(crate::trace::frame_pointer(), bounds).find(|caller| caller.fp == stop.frame);
    state.code.retain(|&(held, _)| held != task);
    state.code.extend(code.map(|caller| (task, caller.address)));
    if let Some(why) = why {
        stop.why = why;
        crate::console::flush_stdout_ready();
        tell(&stopped_event(&stop));
        state.stopped = Some(stop.clone());
        state.mode = Mode::Run;
        HOLD.store(true, Ordering::Relaxed);
        STOPPED.store(true, Ordering::Relaxed);
        // A replay forked from a checkpoint listens once it is there, so
        // that the debugger finds it stopped.
        if stop.why == CHECKPOINT {
            crate::diagnostics::listen_again();
        }
    }
    state.held.push(stop);
    // Out of Tondo code while it waits, so collections and dumps go on.
    let paused = crate::tasks::pause_here(crate::trace::frame_pointer());
    let resumed = state.resumed;
    let mut aside = false;
    // A frozen task stays while the others go on. What the debugger's thread
    // asks is looked at before each wait, with `state`, which it holds to ask:
    // the next request may come while the last one ends.
    while state.resumed == resumed || frozen(&state) {
        // The others go on: another worker takes this one's place. Only then,
        // since every task a stop holds would ask for one.
        if state.resumed != resumed && !aside {
            crate::tasks::step_aside();
            aside = true;
        }
        // Work the debugger's thread asks of this task, as showing a value
        // through a view.
        let work = WORK.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(t, _)| *t == task);
        if let Some((_, work)) = work {
            drop(state);
            if paused {
                crate::tasks::go_on_here();
            }
            crate::indirect::run(work);
            if paused {
                crate::tasks::pause_here(crate::trace::frame_pointer());
            }
            *WORKED.lock().unwrap_or_else(|e| e.into_inner()) = true;
            WORK_DONE.notify_all();
            state = self::state();
            continue;
        }
        // A call the debugger asks this task to make, on its own stack.
        let asked = CALL.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(t, ..)| *t == task);
        if let Some((_, code, addresses)) = asked {
            drop(state);
            if paused {
                crate::tasks::go_on_here();
            }
            CALLING.store(task, Ordering::Relaxed);
            let said = crate::panics::expression(code, &addresses);
            CALLING.store(0, Ordering::Relaxed);
            if paused {
                crate::tasks::pause_here(crate::trace::frame_pointer());
            }
            *CALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
            CALLED_DONE.notify_all();
            state = self::state();
            continue;
        }
        state = RESUMED.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    state.held.retain(|held| held.task != task);
    drop(state);
    if aside {
        crate::tasks::step_back();
    }
    if paused {
        crate::tasks::go_on_here();
    }
}

/// Whether a panic stops the program while a debugger is attached
/// (`catch panic`, the default, or `catch none`), and whether an error does
/// (`catch error`).
pub(super) static CATCH: AtomicBool = AtomicBool::new(true);
pub(super) static CATCH_ERRORS: AtomicBool = AtomicBool::new(false);
/// The panics `catch panic` names, by code or name, and the errors `catch
/// error` names, by type; none names, all.
pub(super) static CAUGHT: Mutex<(Vec<String>, Vec<String>)> = Mutex::new((Vec::new(), Vec::new()));

/// Whether a panic's headline, `panic[P0001]: bounds: ...`, is of a code
/// or name `catch` named.
pub(super) fn caught_panic(headline: &str) -> bool {
    let wanted = &CAUGHT.lock().unwrap_or_else(|e| e.into_inner()).0;
    let Some((code, rest)) = headline.strip_prefix("panic[").and_then(|h| h.split_once("]: ")) else {
        return wanted.is_empty();
    };
    let name = rest.split(':').next().unwrap_or_default();
    wanted.is_empty() || wanted.iter().any(|w| w == code || w == name)
}

/// Whether an error of the type `ty`, shown as `shown`, is of one `catch`
/// named: by the type's name, with its module or without, or for a union,
/// by the member it is.
pub(super) fn caught_error(ty: &str, shown: &str) -> bool {
    let wanted = &CAUGHT.lock().unwrap_or_else(|e| e.into_inner()).1;
    let ty = match ty.contains(" | ") {
        true => shown.split_once(": ").map_or(ty, |(member, _)| member),
        false => ty,
    };
    let own = ty.rsplit('.').next().unwrap_or(ty);
    wanted.is_empty() || wanted.iter().any(|w| w == ty || w == own)
}

/// In a debug build, an error leaves a function where it starts: a `fail`
/// of the program's code, or a `?` that passes one on from the standard
/// library. With a debugger that catches errors, the task stops there, the
/// error as why, and the others at their next probe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_debug_failed(
    site: i64,
    addresses: *const usize,
    alive: *const u64,
    glue: View,
    error: *const u8,
    ty: *const Str,
) {
    if !attached() || !CATCH_ERRORS.load(Ordering::Relaxed) {
        return;
    }
    if calling_here() {
        return;
    }
    let shown = show(glue, error as usize);
    if !caught_error(&String::from_utf8_lossy(unsafe { str_bytes(&ty) }), &shown) {
        return;
    }
    let frame = unsafe { *(crate::trace::frame_pointer() as *const usize) };
    let task = crate::tasks::current_id();
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let (addresses, alive) = (addresses as usize, alive as usize);
    let stop =
        Stop { task, site: site as usize, frame, bounds, addresses, alive, pc: 0, within: true, why: String::new() };
    stops(stop, format!("error: {}", clipped(&shown)), None);
}

/// A task panics: with a debugger attached that catches panics, it stops
/// where the program's own code panicked, before it unwinds, the panic's
/// text as why, and the others at their next probe. `patches` says how many
/// there are when its function waits for one more.
pub(crate) fn panicked(message: &str, patches: Option<u64>) {
    if calling_here() {
        return;
    }
    if !attached() || !CATCH.load(Ordering::Relaxed) || !caught_panic(message) {
        return;
    }
    stop_here(message.to_string(), patches);
}

/// A panic a `recover` will stop, which ends nothing: a breakpoint on that
/// stops where the program's code panicked.
pub(crate) fn recovering(message: &str) {
    if attached() && EVENTS.load(Ordering::Relaxed) & ON_RECOVER != 0 && !calling_here() {
        stop_here(message.to_string(), None);
    }
}

/// The events breakpoints stop at (`break on ...`), a bit each, and the
/// least wait in milliseconds that stops: a task's start, a channel's send
/// or receive, a long wait.
pub(super) static EVENTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub(super) static LONGEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
pub(super) const ON_SPAWN: u8 = 1;
pub(super) const ON_SEND: u8 = 2;
pub(super) const ON_RECEIVE: u8 = 4;
pub(super) const ON_WAIT: u8 = 8;
pub(super) const ON_LOCK: u8 = 16;
pub(super) const ON_REQUEST: u8 = 32;
pub(super) const ON_RECOVER: u8 = 64;

/// An event a breakpoint stops at.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Event {
    Spawn,
    Send,
    Receive,
    Wait(u64),
    Lock,
    Request,
    Recover,
}

/// The tasks that started while a breakpoint stops tasks as they start,
/// which stop at their first line; those that took a request, at their
/// first of the program's own, saying which.
pub(super) static STARTING: Mutex<Vec<(u64, Option<String>)>> = Mutex::new(Vec::new());
pub(super) static STARTED: AtomicBool = AtomicBool::new(false);

/// A task starts.
pub(crate) fn began(task: u64) {
    if EVENTS.load(Ordering::Relaxed) & ON_SPAWN != 0 {
        STARTING.lock().unwrap_or_else(|e| e.into_inner()).push((task, None));
        STARTED.store(true, Ordering::Relaxed);
    }
}

/// A task sends on a channel, or receives from one: a breakpoint on that
/// stops it there, before.
pub(crate) fn channel_used(kind: u8, channel: usize) {
    let event = if kind == crate::tasks::SENDING { ON_SEND } else { ON_RECEIVE };
    if EVENTS.load(Ordering::Relaxed) & event == 0 || calling_here() {
        return;
    }
    let (count, capacity) = crate::tasks::channel_fill(channel);
    let filled = capacity.map_or(format!("{count}"), |capacity| format!("{count} of {capacity}"));
    let verb = if event == ON_SEND { "sends on" } else { "receives from" };
    stop_here(format!("{verb} a channel that holds {filled}"), None);
}

/// A task finds a lock taken: a breakpoint on that stops it, before it waits.
pub(crate) fn lock_taken(object: usize) {
    if !attached() || EVENTS.load(Ordering::Relaxed) & ON_LOCK == 0 || calling_here() {
        return;
    }
    // Those that wait do not go on as they are read. In another's stop, which
    // waits for this thread, only who changes the lock is said.
    let still = crate::tasks::hold_still(std::time::Duration::ZERO);
    let held: Vec<String> = crate::tasks::holders(object, still.held())
        .iter()
        .map(|(t, _, at)| format!("task {t} holds, taken at {at}"))
        .collect();
    drop(still);
    stop_here(format!("wants a std.sync lock {}", held.join(" and ")), None);
}

/// A task takes a request to answer: a breakpoint on that stops it where
/// the program's handler starts.
pub(crate) fn serving(method: &str, path: &str) {
    if attached() && EVENTS.load(Ordering::Relaxed) & ON_REQUEST != 0 {
        let told = Some(format!("serves {method} {path}"));
        STARTING.lock().unwrap_or_else(|e| e.into_inner()).push((crate::tasks::current_id(), told));
        STARTED.store(true, Ordering::Relaxed);
    }
}

/// A task's wait ended after `waited`: a breakpoint on waits longer stops
/// it there.
pub(crate) fn waited(task: u64, waited: std::time::Duration) {
    let longest = LONGEST.load(Ordering::Relaxed);
    if waited.as_millis() < u128::from(longest) || calling_here() {
        return;
    }
    use crate::tasks::{BARRIER, GROUP, GROUP_NEXT, JOIN, LOCK, PERMIT, RECEIVING, SENDING};
    // What `waits_for` counts of these, as the tasks at a barrier, is no
    // longer what it was while the task waited.
    let what = match crate::tasks::blocked_of(task) {
        Some((LOCK, _)) => "for a std.sync lock".to_string(),
        Some((RECEIVING, _)) => "to receive from a channel".to_string(),
        Some((SENDING, _)) => "to send on a channel".to_string(),
        Some((JOIN, object)) => {
            crate::tasks::joined(object).map_or("for a task to end".into(), |t| format!("for task {t} to end"))
        }
        Some((PERMIT, _)) => "for a permit of a semaphore".to_string(),
        Some((BARRIER, _)) => "for the tasks of a barrier".to_string(),
        Some((GROUP | GROUP_NEXT, _)) => "for tasks of a group to end".to_string(),
        _ => waits_for(task).map_or("in a wait".into(), |(text, _)| format!("for {text}")),
    };
    stop_here(format!("waited {} ms {what}", waited.as_millis()), None);
}

/// Whether the running task makes a call the debugger asked for, or runs
/// a view's code. The scheduler, which runs no task, does neither.
pub(crate) fn calling_here() -> bool {
    let calling = CALLING.load(Ordering::Relaxed);
    (calling != 0 && calling == crate::tasks::current_id()) || showing()
}

#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
/// Stops the running task where it is for good: each `continue` stops it
/// there again. Without a debugger the program ends, saying why.
pub(crate) fn stop_for_good(why: String) -> ! {
    stops_for_good(&why);
    // Straight to the descriptor: the program may be writing to its
    // standard error, whose lock it holds.
    let message = format!("tondo: {why}\n");
    unsafe { libc::write(crate::replay::own_error(), message.as_ptr().cast(), message.len()) };
    // Out of Tondo code for good, as `tasks::leave`, whose exit is Rust's.
    crate::tasks::pause_here(crate::trace::frame_pointer());
    crate::replay::ends_with_its_status(70);
    crate::tasks::exits_alone();
    // The C library's exit runs what the runtime registered for the end,
    // and not Rust's, which takes standard output's buffer again: a replay
    // that ends inside a write to it would panic there.
    unsafe { libc::exit(70) }
}

/// `stop_for_good`, which comes back once no debugger holds the task.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
pub(crate) fn stops_for_good(why: &str) {
    // Each stop holds the task until the debugger lets it go.
    while attached() && stop_here(why.into(), None) {}
}

/// Stops the program in the call of C it is in, where it called, until the
/// debugger goes on; gives whether it did. With no such place, as in a query
/// of SQLite, it cannot.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
pub(crate) fn stops_in_c(why: &str) -> bool {
    if !attached() {
        return false;
    }
    let calling = crate::tasks::staying().into_iter().find(|&(.., called, _)| called != 0);
    let (Some(table), Some((task, _, frame, pc, bounds))) = (table(), calling) else { return false };
    stands(
        table,
        Stop { task, site: WAITING, frame, bounds, addresses: 0, alive: 0, pc, within: false, why: why.into() },
    );
    true
}

/// Tells who debugs the program why it ends, when it cannot stop it there.
#[cfg_attr(not(all(tondo_staticlib, any(target_os = "linux", target_os = "macos"))), allow(dead_code))]
pub(crate) fn says(why: &str) {
    if attached() {
        let message = format!("tondo: {why}\n");
        unsafe { libc::write(crate::replay::own_error(), message.as_ptr().cast(), message.len()) };
    }
}

/// Stops the running task, from inside the runtime, where the program's
/// own code called it, `why` as why, and the others at their next probe;
/// gives whether it did, which it cannot outside the program's code.
/// `patches` is as in `panicked`.
pub(super) fn stop_here(why: String, patches: Option<u64>) -> bool {
    let Some(table) = table() else { return false };
    let task = crate::tasks::current_id();
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let mut found = None;
    for crate::trace::Caller { fp: frame, address, .. } in
        crate::trace::own_callers(crate::trace::frame_pointer(), bounds)
    {
        let Some(described) = crate::trace::describe(address) else { continue };
        let Some((file, line)) = described.at else { continue };
        let function = table.function_at(address);
        let Some(function) = function.filter(|_| !file.starts_with("<std>/") && frame != 0) else { continue };
        let (addressed, living) = &table.offsets[function];
        let (addressed, living) = (addressed.load(Ordering::Relaxed), living.load(Ordering::Relaxed));
        // The probe of the statement that panicked, where the stop shows.
        let site = table.sites.iter().enumerate().filter(|(_, s)| s.function == function && s.line <= line);
        let Some((site, _)) = site.max_by_key(|(_, s)| s.line) else { continue };
        if addressed == UNKNOWN {
            continue;
        }
        let (addresses, alive) = ((frame as isize + addressed) as usize, (frame as isize + living) as usize);
        found = Some(Stop { task, site, frame, bounds, addresses, alive, pc: 0, within: true, why: String::new() });
        break;
    }
    drop(table);
    let Some(stop) = found else { return false };
    stops(stop, why, patches);
    true
}

/// Stops the task at `stop`, `why` as why, in its turn: where another task stopped,
/// which the debugger's commands act on, this one is held with it and stops once the
/// program goes on. `patches` is as in `panicked`.
fn stops(stop: Stop, why: String, patches: Option<u64>) {
    crate::tasks::stalls::here(crate::tasks::stalls::Point::Stops);
    loop {
        let mut state = state();
        // Asked with the lock held, as who leaves lets go of all it holds under it.
        if !attached() {
            return;
        }
        if state.stopped.is_none() {
            state.unmended = patches.map(|patches| (stop.task, patches));
            return hold(state, stop, Some(why));
        }
        hold(state, stop.clone(), None);
    }
}

/// What a task waits for, in words, and the tasks that keep it waiting:
/// those that hold the lock it wants, or that it waits to finish, each of
/// which must do its part.
pub(crate) fn waits_for(task: u64) -> Option<(String, Vec<u64>)> {
    let (kind, object) = crate::tasks::blocked_of(task)?;
    waits_on(kind, object)
}

/// The same of a wait of `kind` on `object`, which lives while a task waits.
pub(crate) fn waits_on(kind: u8, object: usize) -> Option<(String, Vec<u64>)> {
    use crate::tasks::{
        BARRIER, CHANGE, GROUP, GROUP_NEXT, INITIAL, JOIN, LOCK, PERMIT, PLACE, RECEIVING, SELECT, SENDING, TURN,
    };
    let filled = |object: usize| {
        let (count, capacity) = crate::tasks::channel_fill(object);
        capacity.map_or(format!("{count}"), |capacity| format!("{count} of {capacity}"))
    };
    Some(match kind {
        LOCK => {
            let holders = crate::tasks::holders(object, true);
            let held: Vec<String> = holders.iter().map(|(t, _, at)| format!("task {t} holds, taken at {at}")).collect();
            let text = match held.is_empty() {
                true => "a std.sync lock".to_string(),
                false => format!("a std.sync lock {}", held.join(" and ")),
            };
            (text, holders.iter().map(|(t, ..)| *t).collect())
        }
        RECEIVING => (format!("a value of a channel that holds {}", filled(object)), Vec::new()),
        SENDING => (format!("room in a channel that holds {}", filled(object)), Vec::new()),
        PLACE => (crate::tasks::described(object), Vec::new()),
        JOIN => match crate::tasks::joined(object) {
            Some(joined) => (format!("task {joined} to end"), vec![joined]),
            None => ("a task to end".to_string(), Vec::new()),
        },
        SELECT => (crate::tasks::awaited(object), Vec::new()),
        GROUP | GROUP_NEXT => {
            let left = crate::tasks::grouped(object);
            let next = if kind == GROUP_NEXT && left.len() > 1 { "the first of " } else { "" };
            let text = format!("{next}{} of a group to end", counted(&left));
            // Any of them may be the next to end, and none keeps it alone.
            (text, if next.is_empty() { left } else { Vec::new() })
        }
        PERMIT => ("a permit of a semaphore, all taken".to_string(), Vec::new()),
        BARRIER => {
            let (arrived, parties) = crate::sync::barrier_fill(object);
            (format!("a barrier that {arrived} of {parties} tasks reached"), Vec::new())
        }
        CHANGE => ("a std.sync value to change, in `updateWhen`".to_string(), Vec::new()),
        TURN => ("its turn at a reader or a writer that another task uses".to_string(), Vec::new()),
        INITIAL => match crate::contexts::computing(object) {
            (name, Some(task)) => (format!("the initial value of `{name}`, which task {task} computes"), vec![task]),
            (name, None) => (format!("the initial value of `{name}`"), Vec::new()),
        },
        _ => return None,
    })
}

/// Some tasks by their numbers, the first of many.
fn counted(tasks: &[u64]) -> String {
    const SHOWN: usize = 5;
    let ids: Vec<String> = tasks.iter().take(SHOWN).map(u64::to_string).collect();
    match tasks {
        [] => "the tasks".to_string(),
        [one] => format!("task {one}"),
        _ if tasks.len() > SHOWN => format!("tasks {} and {} more", ids.join(", "), tasks.len() - SHOWN),
        _ => format!("tasks {} and {}", ids[..ids.len() - 1].join(", "), ids[ids.len() - 1]),
    }
}

/// A cycle of tasks that wait for each other, through locks, joins and
/// groups, in words: a deadlock's cause.
pub(crate) fn cycle(tasks: &[u64]) -> Option<String> {
    // From the lowest task, so that the same cycle reads the same.
    let mut tasks = tasks.to_vec();
    tasks.sort_unstable();
    let edges: std::collections::BTreeMap<u64, (String, Vec<u64>)> =
        tasks.iter().filter_map(|&t| waits_for(t).map(|waits| (t, waits))).collect();
    // Each path from a task, as far as a task seen before: one on the path
    // closes a cycle. With no recursion, as this runs on any stack.
    let mut seen = std::collections::BTreeSet::new();
    for &start in edges.keys() {
        let mut path = vec![(start, 0)];
        seen.insert(start);
        while let Some((at, tried)) = path.last_mut() {
            let next = edges.get(at).and_then(|(_, on)| on.get(*tried)).copied();
            *tried += 1;
            let Some(next) = next else {
                path.pop();
                continue;
            };
            if let Some(from) = path.iter().position(|&(t, _)| t == next) {
                let mut cycle: Vec<u64> = path[from..].iter().map(|&(t, _)| t).collect();
                let lowest = cycle.iter().enumerate().min_by_key(|(_, t)| **t).map_or(0, |(i, _)| i);
                cycle.rotate_left(lowest);
                let told: Vec<String> = cycle.iter().map(|t| format!("task {t} waits for {}", edges[t].0)).collect();
                return Some(told.join("; "));
            }
            if seen.insert(next) {
                path.push((next, 0));
            }
        }
    }
    None
}

/// Every task waits and none can wake the others (`P0013`): with a
/// debugger attached that catches it, the program stops first, where the
/// main task waits, so that `tasks`, `stack` and `locals` show what each
/// one waits for; it ends when the debugger goes on.
pub(crate) fn deadlocked(headline: &str) {
    if !attached() || !CATCH.load(Ordering::Relaxed) || !caught_panic(headline) {
        return;
    }
    let Some(table) = table() else { return };
    let waiting = crate::tasks::waiting();
    let Some(&(task, _, frame, bounds)) = waiting.first() else { return };
    // The tasks that wait for each other, when locks or joins tie them.
    let ids: Vec<u64> = waiting.iter().map(|(id, ..)| *id).collect();
    let headline = match cycle(&ids) {
        Some(cycle) => format!("{headline}: {cycle}"),
        None => headline.to_string(),
    };
    stands(
        table,
        Stop { task, site: WAITING, frame, bounds, addresses: 0, alive: 0, pc: 0, within: false, why: headline },
    );
}

/// The program stops where a task that runs no line stands, until the debugger
/// goes on.
fn stands(table: std::sync::RwLockReadGuard<'static, Table>, stop: Stop) {
    let at = frames(&table, &stop).first().map_or(String::new(), |f| f.place.clone());
    drop(table);
    let mut state = state();
    let (why, task) = (quoted(&stop.why), stop.task);
    tell(&format!("{{\"stopped\":{{\"why\":{why},\"task\":{task},\"at\":{}}}}}", quoted(&at)));
    state.stopped = Some(stop);
    HOLD.store(true, Ordering::Relaxed);
    STOPPED.store(true, Ordering::Relaxed);
    let resumed = state.resumed;
    while state.resumed == resumed {
        state = RESUMED.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

/// The frame the debugger asked to restart, and its task; and the function
/// whose new call stops at its first line.
pub(super) static RESTART_FRAME: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) static RESTART_TASK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) static RESTARTED: Mutex<String> = Mutex::new(String::new());

/// The frame that panicked is gone, and its caller calls its function again:
/// the new call may be where that one was, and is none to restart.
pub(crate) fn called_again() {
    if RESTART_TASK.load(Ordering::Relaxed) == crate::tasks::current_id() {
        RESTART_FRAME.store(0, Ordering::Relaxed);
    }
}

/// Whether the frame at a probe is the one to restart (1), or moves to new
/// code (2).
pub(super) fn restarting(frame: usize, task: u64, site: usize) -> u8 {
    let asked = RESTART_FRAME.load(Ordering::Relaxed);
    match asked != 0 && asked == frame && RESTART_TASK.load(Ordering::Relaxed) == task {
        true => 1,
        // The frame the debugger moves to another line.
        false if crate::live::going(task, frame, site as i64) => 2,
        false => crate::live::moving(site as i64),
    }
}

pub(super) fn stopped_event(stop: &Stop) -> String {
    format!(
        "{{\"stopped\":{{\"why\":{},\"task\":{},\"at\":{}{}}}}}",
        quoted(&stop.why),
        stop.task,
        quoted(&place(stop.site)),
        returned(stop)
    )
}

/// What a function returned in the step that stopped, as an answer's
/// field.
pub(super) fn returned(stop: &Stop) -> String {
    match RETURNED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some((task, function, value)) if *task == stop.task && stop.why == "step" => {
            format!(",\"returned\":{{\"function\":{},\"value\":{}}}", quoted(function), quoted(value))
        }
        _ => String::new(),
    }
}

/// A probe's place: `file:line in function`.
pub(crate) fn place(site: usize) -> String {
    let Some(table) = table() else { return String::new() };
    place_in(&table, site)
}

pub(super) fn place_in(table: &Table, site: usize) -> String {
    let Some(at) = table.sites.get(site) else { return "the start of the program".into() };
    format!("{}:{} in {}", at.file, at.line, table.functions[at.function].name)
}

/// How the program goes on once the debugger has the answer that says it
/// runs: a program that ends at once would end before the answer went.
pub(super) static AFTER_ANSWER: Mutex<Option<Mode>> = Mutex::new(None);

pub(super) fn go_after_answer(mode: Mode) {
    *AFTER_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(mode);
}

/// Called once an answer went to the debugger.
pub(crate) fn answered() {
    if let Some(event) = TELL_AFTER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        tell(&event);
    }
    let mode = AFTER_ANSWER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mode) = mode {
        resume(mode);
    }
}

/// Goes on as `mode` says.
pub(super) fn resume(mode: Mode) {
    if !matches!(mode, Mode::Restarted { .. }) {
        RESTART_FRAME.store(0, Ordering::Relaxed);
    }
    let stepping = match mode {
        Mode::Step { task, .. } | Mode::Next { task, .. } | Mode::Finish { task, .. } | Mode::Into { task, .. } => task,
        Mode::Run | Mode::Restarted { .. } => 0,
    };
    STEPPING.store(stepping, Ordering::Relaxed);
    *RETURNED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *MOVED_TO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let mut state = state();
    state.mode = mode;
    state.stopped = None;
    state.selected = None;
    state.past = None;
    state.unmended = None;
    HOLD.store(false, Ordering::Relaxed);
    STOPPED.store(false, Ordering::Relaxed);
    state.resumed += 1;
    RESUMED.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the scheduler does, on a thread that runs no task, is the program's:
    /// a replay counts what it allocates (`short_here`), as its recording did.
    #[test]
    fn the_scheduler_is_not_the_debuggers_own() {
        assert_eq!(crate::tasks::current_id(), 0);
        assert!(!calling_here());
    }

    /// No copy is taken while a thread of the runtime works, whose locks it
    /// would have for good; one is once they all are idle, at a probe a while
    /// after.
    #[test]
    fn a_copy_waits_for_the_threads_that_work() {
        let (tools, signals) = (Working::enter(), Working::enter());
        drop(tools);
        assert!(idle_threads().is_none());
        drop(signals);
        // Put off to a while after, which the test moves instead of waiting.
        let last = |at| PUT_OFF.lock().unwrap_or_else(|e| e.into_inner()).replace(at);
        let now = std::time::Instant::now();
        assert!(last(now + std::time::Duration::from_secs(3600)).is_some());
        assert!(idle_threads().is_none());
        last(now - 10 * IDLE);
        assert!(idle_threads().is_some());
    }
}
