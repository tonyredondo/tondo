//! Dumps (docs/refactor.md, phase 6): what a program writes of itself when it
//! fails, when a tool asks, at `kill -QUIT`, or when `TONDO_DUMP_WHEN` says,
//! and the command that takes each one away.

use super::*;
use crate::tasks::wakes::{Did, waiting_on, woken_by};
use std::os::fd::IntoRawFd;

/// The contexts of a dump's task with a field a `with` set, with those
/// fields.
pub(super) fn contexts_json(described: Vec<crate::contexts::Described>) -> String {
    let contexts: Vec<String> = described
        .into_iter()
        .filter_map(|context| {
            let fields: Vec<String> = context
                .fields
                .iter()
                .filter(|field| field.set.is_some())
                .map(|field| format!("{}:{}", quoted(&field.name), quoted(&field.value)))
                .collect();
            (!fields.is_empty())
                .then(|| format!("{{\"name\":{},\"fields\":{{{}}}}}", quoted(&context.name), fields.join(",")))
        })
        .collect();
    format!("[{}]", contexts.join(","))
}

/// The dumps being written, asked by a signal or a schedule, and the answers
/// to a tool under way, which the end of the process waits for: one asked for
/// just before the program ends, or written slowly, as under emulation, is not
/// lost with the process, and a tool hears of what it did.
static WRITING: std::sync::Mutex<Writings> =
    std::sync::Mutex::new(Writings { now: Vec::new(), started: 0, no_answers: false, no_dumps: false });

struct Writings {
    now: Vec<Written>,
    /// How many started, which numbers them.
    started: u64,
    /// The end has begun, and no answer starts: a tool finds the program gone.
    no_answers: bool,
    /// The end is at its last step, and no dump starts: the process would cut
    /// it, and what it did meanwhile, as deleting the one before it, would stay.
    no_dumps: bool,
}

struct Written {
    number: u64,
    /// The thread it started on (`tasks::this_thread`), or 0 for one that is on a
    /// thread of its own (`Writing::elsewhere`).
    thread: usize,
    what: What,
}

#[derive(PartialEq)]
enum What {
    Dump,
    Answer,
    /// By a task, which gives none once the program's time is over.
    TaskAnswer,
}

/// Told when the last of them ends.
static WRITTEN: std::sync::Condvar = std::sync::Condvar::new();

/// How long the end of the process waits for them.
const FINISHING: std::time::Duration = std::time::Duration::from_secs(10);

/// A dump being written, or an answer to a tool, from its start to its end,
/// by its number.
pub(crate) struct Writing(u64);

impl Writing {
    /// A dump, or none at the last step of the end.
    pub(crate) fn start() -> Option<Writing> {
        Writing::on(crate::tasks::this_thread(), What::Dump)
    }

    /// An answer to a tool, or none once the program ends.
    pub(super) fn answer() -> Option<Writing> {
        Writing::on(crate::tasks::this_thread(), What::Answer)
    }

    /// `answer`, for the one that a task of the program gives.
    pub(crate) fn of_a_task() -> Option<Writing> {
        Writing::on(crate::tasks::this_thread(), What::TaskAnswer)
    }

    /// `start`, for a thread that this one starts to write it: the end waits for
    /// it also where this one ends the program.
    fn elsewhere() -> Option<Writing> {
        Writing::on(0, What::Dump)
    }

    fn on(thread: usize, what: What) -> Option<Writing> {
        let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let ended = if what == What::Dump { writing.no_dumps } else { writing.no_answers };
        if ended {
            return None;
        }
        writing.started += 1;
        let number = writing.started;
        writing.now.push(Written { number, thread, what });
        Some(Writing(number))
    }
}

/// As the program starts, before what else the runtime does at its end, but for a
/// recording's (`replay::start`), which closes after the dumps too: what runs then is
/// the last registered first, so the end takes dumps until the rest of it is done,
/// whoever wrote one before.
pub(super) fn the_end_waits() {
    crate::at_exit(finished);
}

/// A library that ended is called again: it dumps as before, and its next
/// end waits for its dumps.
pub(super) fn dump_again() {
    let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    (writing.no_answers, writing.no_dumps) = (false, false);
    drop(writing);
    the_end_waits();
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.lock().unwrap_or_else(|e| e.into_inner()).now.retain(|one| one.number != self.0);
        WRITTEN.notify_all();
    }
}

/// This thread stands for good where it ran the program's code for a tool: what
/// it was to write never comes, and the end does not wait for it.
pub(crate) fn none_comes() {
    let here = crate::tasks::this_thread();
    WRITING.lock().unwrap_or_else(|e| e.into_inner()).now.retain(|one| one.thread != here);
    WRITTEN.notify_all();
}

/// `none_comes` for a thread that a signal may have stopped as it held the lock: takes
/// it only if it is free, and says whether it did.
pub(crate) fn none_comes_if_free() -> bool {
    use std::sync::TryLockError;
    let here = crate::tasks::this_thread();
    let mut writing = match WRITING.try_lock() {
        Ok(writing) => writing,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    let before = writing.now.len();
    writing.now.retain(|one| one.thread != here);
    let left = writing.now.len() < before;
    drop(writing);
    if left {
        WRITTEN.notify_all();
    }
    true
}

/// Whether the locks that the end of the process takes come by `until`.
#[cfg(any(debug_assertions, feature = "heap-checks"))]
pub(crate) fn free(until: Instant) -> bool {
    use crate::tasks::soon_until;
    soon_until(&WRITING, until).is_some() && soon_until(&SESSION, until).is_some()
}

/// A replay that a checkpoint forked has none of what its parent's threads
/// write, as the answer to the command that asked for the copy.
pub(super) fn none_written() {
    WRITING.lock().unwrap_or_else(|e| e.into_inner()).now.clear();
}

/// The last step of the end of the process, however it ends but by a crash: waits
/// for the dumps that began after `answers_end`, and no other starts.
extern "C" fn finished(_: *mut u8) {
    under_way(|writing| writing.no_dumps = true);
}

/// The end begins, for the tools: no answer starts, and those under way end before
/// they hear that the program ended. So do the dumps, as an editor that hears it
/// gives the program a moment and then kills it.
pub(super) fn answers_end() {
    under_way(|writing| writing.no_answers = true);
}

/// Waits until the last of the dumps and the answers under way ends, once `closes`
/// kept others from starting; `FINISHING` only bounds those that never would, which
/// nothing waits for again. The answer that ends the program itself, as with the
/// `Display` of a value it shows or an expression that calls `env.exit`, is not
/// waited for: it is of this thread.
fn under_way(closes: impl FnOnce(&mut Writings)) {
    // The wait reads the clock, which is no call of the program's.
    let _outside = crate::replay::Outside::enter();
    let here = crate::tasks::this_thread();
    let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    closes(&mut writing);
    // Not one that starts meanwhile, or a schedule could keep the end.
    let last = writing.started;
    let waits = |one: &Written| {
        one.number <= last && one.thread != here && !(one.what == What::TaskAnswer && crate::tasks::over())
    };
    if !writing.now.iter().any(waits) {
        return;
    }
    crate::tasks::stalls::note_now("end-waits");
    let waited = WRITTEN.wait_timeout_while(writing, FINISHING, |writing| writing.now.iter().any(waits));
    let (mut writing, waited) = waited.unwrap_or_else(|e| e.into_inner());
    if waited.timed_out() {
        writing.now.retain(|one| !waits(one));
        drop(writing);
        let bound = FINISHING.as_secs();
        let cut = format!("tondo runtime: a dump, or an answer to a tool, had not ended after {bound} s, and is cut\n");
        crate::console::tell_in_time(cut);
    }
}

/// Whether a dump holds values: not with `TONDO_DUMP_VALUES=off`. A value
/// it does not know also turns them off, as a mistake must not show them.
pub(crate) fn values_shown() -> bool {
    config().dump_values.as_ref().is_none_or(|value| value == "on")
}

/// Set by a fault outside the program's own code on macOS, where the copy
/// that reads the values of the bindings is made by `fork`, which takes
/// the locks of C's allocator that such a fault may hold: the dump goes
/// without them, and says why (`crate::debugger::copy`).
static LEFT_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn leave_values_out() {
    LEFT_OUT.store(true, Ordering::Relaxed);
}

/// Why this dump has no values of the bindings, when it has none.
pub(crate) fn values_left_out() -> Option<&'static str> {
    LEFT_OUT.load(Ordering::Relaxed).then_some(
        "the fault is outside the program's own code, and on macOS reading the values could wait forever for a lock \
         the fault holds",
    )
}

/// What the system says of a copy of the process: its state, the
/// milliseconds of processor it had, and what it waits on.
pub(crate) type CopyState = (Option<char>, Option<u64>, Option<String>);

/// What the copy `pid` that reads the values does as its deadline ends it,
/// as Linux says in `/proc`; nothing elsewhere.
pub(crate) fn copy_state(pid: i32) -> CopyState {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // Past the name in parentheses: the state, and from the twelfth on
        // the user's and the system's time, in ticks of the clock.
        let fields: Vec<&str> = stat.rsplit_once(')').map_or(Vec::new(), |(_, rest)| rest.split_whitespace().collect());
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let time = |at: usize| fields.get(at).and_then(|field| field.parse::<u64>().ok());
        let cpu_ms = time(11).zip(time(12)).map(|(user, system)| (user + system) * 1000 / ticks);
        // Under an emulator, as qemu's, the calls are the emulator's: they
        // are told only when the copy's executable is this one.
        let own = std::fs::read_link(format!("/proc/{pid}/exe"))
            .is_ok_and(|exe| std::env::current_exe().is_ok_and(|this| exe == this));
        let call = match own {
            true => std::fs::read_to_string(format!("/proc/{pid}/syscall")).unwrap_or_default(),
            false => String::new(),
        };
        (fields.first().and_then(|state| state.chars().next()), cpu_ms, waited_on(&call))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        (None, None, None)
    }
}

/// What a line of `/proc/<pid>/syscall` says a process waits on: a lock of
/// the runtime by name, another by its address, or a call by its number;
/// nothing while it runs, or waits outside a call.
#[cfg(target_os = "linux")]
pub(crate) fn waited_on(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let number = words.next()?.parse::<i64>().ok().filter(|&number| number >= 0)?;
    let first = words.next().and_then(|word| usize::from_str_radix(word.trim_start_matches("0x"), 16).ok());
    Some(match first.filter(|_| number == libc::SYS_futex) {
        Some(address) => match crate::tasks::lock_named(address) {
            Some(name) => format!("{name}, which another thread held as the copy was made"),
            None => format!("a lock at {address:#x}"),
        },
        None => format!("the system call {number}"),
    })
}

/// Why a dump's values stop short: the copy that read them did not end
/// `within` its time, and was ended doing what `state` says.
pub(crate) fn cut_text(within: std::time::Duration, (state, cpu_ms, waiting): CopyState) -> String {
    let mut said: Vec<String> = Vec::new();
    said.extend(state.map(|state| match state {
        'R' => "was running or waiting for a processor".to_string(),
        'S' => "was asleep".to_string(),
        'D' => "was waiting in the kernel".to_string(),
        other => format!("was in the state {other}"),
    }));
    said.extend(cpu_ms.map(|ms| format!("had run {ms} ms")));
    said.extend(waiting.map(|waiting| format!("waited for {waiting}")));
    let ended =
        format!("the copy of the program that reads the values had not ended in {} s, and was ended", within.as_secs());
    match said.split_last() {
        None => ended,
        Some((last, [])) => format!("{ended}: it {last}"),
        Some((last, rest)) => format!("{ended}: it {} and {last}", rest.join(", ")),
    }
}

/// Why a dump has no values when a lock its copy takes stayed held as it
/// was to be made.
pub(crate) fn held_text(lock: &str, within: std::time::Duration) -> String {
    format!(
        "{lock} stayed held for {} ms as the copy of the program that reads the values was to be made, which would \
         have waited for it forever",
        within.as_millis()
    )
}

/// Why the dump of a fault has neither the tasks, nor their values, nor the
/// counters: a lock they are read with stayed held.
pub(crate) fn tasks_held_text(lock: &str, within: std::time::Duration) -> String {
    format!(
        "{lock} stayed held for {} ms, by the thread that faulted or by another, so neither the tasks, their values \
         nor the counters were read",
        within.as_millis()
    )
}

/// Why the dump of a fault goes without something: a lock it is read with
/// stayed held.
fn lock_held_text(lock: &str, within: std::time::Duration) -> String {
    format!("{lock} stayed held for {} ms, by the thread that faulted or by another", within.as_millis())
}

/// Why the dump of a fault has not all the counters: these locks stayed held.
fn counters_held_text(locks: &[&str], within: std::time::Duration) -> String {
    format!(
        "these locks did not come in {} ms, held by the thread that faulted or by another, and what they guard was \
         not read: {}",
        within.as_millis(),
        locks.join(", ")
    )
}

/// Why another dump has no objects: the program ran on.
fn not_stopped_text() -> String {
    format!(
        "the program did not stop for the dump within {} s, as reading its objects needs: {RAN_ON}; take another dump",
        OBJECTS_WAIT.as_secs()
    )
}

/// Why no copy of the program was made to read the values: the system's
/// `error`.
pub(crate) fn no_copy_text(error: &std::io::Error) -> String {
    format!("the system made no copy of the program to read the values: {error}")
}

/// Why no copy of the program was made to read the values: the system gave
/// no pipe to read them through, with its `error`.
pub(crate) fn no_pipe_text(error: &std::io::Error) -> String {
    format!("the system gave no pipe to read the values through: {error}")
}

/// Why no copy was made after one whose showing of a value broke it: the
/// time given to read the values, `within`, had passed.
pub(crate) fn out_of_time_text(within: std::time::Duration) -> String {
    format!("the {} ms given to read them had passed", within.as_millis())
}

/// Why the values are missing from a copy on: all of them, or, `later`,
/// those after one whose showing broke the copy before, which gave the
/// values until then.
pub(crate) fn missing_text(why: String, later: bool) -> String {
    match later {
        false => why,
        true => format!("the values after one that broke the copy reading them are missing: {why}"),
    }
}

/// How long the dump of a fault waits for what it reads with a lock, which
/// this thread may hold and other threads take in turns: long enough for the
/// turns of a busy machine, and little of the 30 s its report has.
const FAULT_LOCKS: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a dump of a debug build waits for the program to stop.
const OBJECTS_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Why a program does not stop for what needs all of it to stand.
pub(crate) const RAN_ON: &str = "a thread ran on without a safe point, or the machine was too busy to run it";

/// A dump of the program, as JSON: its counters, every task and where it
/// is, and the samples of its live memory. The workers stop for it a while
/// when `wait` says, so that the running tasks show where they are; `here`
/// is the stack of this thread's own task.
pub(super) fn dump(reason: &str, message: &str, here: Option<Vec<usize>>, wait: Option<std::time::Duration>) -> String {
    // A debug build's objects need the program stopped: it waits longer for
    // a thread that a busy machine has not run.
    let wait = wait.map(|wait| match crate::heap::tracks_objects() {
        true => wait.max(OBJECTS_WAIT),
        false => wait,
    });
    // At a fault this thread may hold what the tasks are read with, as the
    // scheduler's queue, and would wait for itself until the report's time
    // ends, with no dump: this one goes without them, and says why.
    let fault = reason == "fault";
    if fault && let Err(lock) = crate::tasks::come(FAULT_LOCKS, false) {
        let why = tasks_held_text(&crate::tasks::lock_name(lock), FAULT_LOCKS);
        let nothing = Gathered {
            stopped: false,
            tasks: Vec::new(),
            contexts: Vec::new(),
            contexts_missing: None,
            values: (Vec::new(), Some(crate::debugger::Missing::LeftOut(why))),
            objects: Ok(None),
            ready: std::collections::BTreeMap::new(),
            scheduler: None,
            unread: Ok(Vec::new()),
            until: None,
        };
        return written(reason, message, nothing);
    }
    // On demand, from a thread of its own, the scheduler is looked at again
    // and again before the world stops: a task that stays ready where it is
    // while a worker sleeps is a wake lost (`views`).
    let unmoved = match reason {
        "request" | "signal" | "schedule" => crate::tasks::views::unmoved_looks(),
        _ => Vec::new(),
    };
    // Only what runs the program's code is here, as that code may switch the
    // task to another thread: what reads thread-locals after it is `written`.
    let gather = |collects: bool| {
        // Those that wait for memory as the program ends for lack of it stand.
        let still = wait.map(match fault {
            true => crate::tasks::hold_still_even_short,
            false => crate::tasks::hold_still,
        });
        let stopped = still.as_ref().is_some_and(crate::tasks::Still::whole);
        let current = here.is_some();
        let others = match (wait, reason) {
            (Some(_), _) => crate::tasks::Others::Asked,
            (None, "debugger") => crate::tasks::Others::Halted,
            (None, _) => crate::tasks::Others::Free,
        };
        let tasks = crate::tasks::snapshot(here, others);
        // The times a slot keeps, but under a debugger, whose stop the clock
        // ran through.
        let viewed = crate::tasks::views::viewed(&tasks, reason != "debugger", &unmoved, reason == "scheduler-rule");
        // The bindings of the frames, while nothing moves.
        let shown = values_shown();
        let (values, unread) = match fault {
            true => {
                let (values, unread) = values_at_fault(current.then(here_now), shown);
                (values, Some(unread))
            }
            false if shown => (crate::debugger::values(current.then(here_now), crate::debugger::COPY_LOCKS, &[]), None),
            false => ((Vec::new(), None), None),
        };
        // Each task's contexts (language 11.16), the fields a `with` set:
        // not at a fault, where showing them could not allocate, nor of a
        // task that may run meanwhile. Those not read are left out, and the
        // dump says why, but for a program that has none.
        let contexts_missing = match (shown, fault) {
            _ if !crate::contexts::any() => None,
            (false, _) => Some("the program ran with TONDO_DUMP_VALUES=off"),
            (_, true) => Some("showing them runs the program's code, which a fault leaves in no state to run"),
            _ => None,
        };
        let contexts: Vec<Option<String>> = tasks
            .iter()
            .map(|task| {
                if !crate::contexts::any() {
                    return Some("[]".to_string());
                }
                let read = crate::tasks::by_id(task.id).filter(|_| contexts_missing.is_none() && task.still);
                read.map(|pointer| contexts_json(unsafe { crate::contexts::described(pointer) }))
            })
            .collect();
        // The objects of a debug build, read while no task frees one: a
        // dump that could not stop the program, which may free an object
        // and give its memory back while it is read, goes without them.
        // At a fault this thread may hold their lock, as that of the tasks,
        // and a collection that is not over may free them meanwhile.
        let held = match fault && crate::heap::tracks_objects() {
            true if collects => Some("the collector's lock (COLLECTING)".to_string()),
            true => crate::tasks::come(FAULT_LOCKS, true).err().map(crate::tasks::lock_name),
            false => None,
        };
        let objects = match held {
            Some(lock) => Err(lock_held_text(&lock, FAULT_LOCKS)),
            None if stopped || wait.is_none() => Ok(crate::heap::objects()),
            None if crate::heap::tracks_objects() => Err(not_stopped_text()),
            None => Ok(None),
        };
        drop(still);
        (stopped, tasks, (contexts, contexts_missing), values, unread, objects, viewed)
    };
    let (stopped, tasks, (contexts, contexts_missing), values, unread, objects, (ready, scheduler)) = match fault {
        true => crate::cycles::without_collections_at_fault(Instant::now() + FAULT_LOCKS, gather),
        false => crate::cycles::without_collections(|| gather(false)),
    };
    // The tasks that ended with an error nobody read: what a program that
    // waits for them shows of its cause.
    let unread = unread.unwrap_or_else(|| {
        let unread = crate::tasks::unread_failures().into_iter();
        Ok(unread.map(|(task, spawned, result)| (task, spawned, Some(quoted(&result)))).collect())
    });
    let until = fault.then(|| Instant::now() + FAULT_LOCKS);
    let scheduler = Some(scheduler);
    let gathered =
        Gathered { stopped, tasks, contexts, contexts_missing, values, objects, ready, scheduler, unread, until };
    written(reason, message, gathered)
}

/// The values that the dump of a fault shows, if they are, and the failures
/// nobody read, whose results the same copy of the program shows: the
/// program's own code writes them, and what broke the program could break it
/// here, and the report with it. Their list is held only as the copies are
/// made and read, which wait for no lock without a deadline: another thread
/// may have one of those as it waits for the list.
fn values_at_fault(here: Option<Here>, shown: bool) -> (Values, Unread) {
    let unread = crate::tasks::soon_until(&crate::tasks::UNREAD, Instant::now() + FAULT_LOCKS);
    let failures = unread.as_ref().map_or(&[][..], |unread| &unread[..]);
    let (mut lines, missing) = match shown {
        true => crate::debugger::values(here, FAULT_LOCKS, failures),
        false => (Vec::new(), None),
    };
    // They come in the list's order, but for one that broke its copy.
    let mut results = lines.extract_if(.., |line| line.starts_with("{\"unread\":")).peekable();
    let failures = failures.iter().map(|unread| {
        let start = crate::debugger::unread_line(unread.task);
        let line = results.next_if(|line| line.starts_with(&start));
        (unread.task, unread.spawned.clone(), line.map(|line| line[start.len()..line.len() - 1].to_string()))
    });
    let failures = failures.collect();
    drop(results);
    let unread = match unread {
        Some(_) => Ok(failures),
        None => Err(lock_held_text("the list of the failures nobody read (UNREAD)", FAULT_LOCKS)),
    };
    ((lines, missing), unread)
}

/// The values of the bindings, a line of JSON each, and why some are missing.
type Values = (Vec<String>, Option<crate::debugger::Missing>);

/// Each failure nobody read: its task, where it was spawned, and its result as
/// JSON, unless the copy that was to show it did not. Or why they could not be
/// read.
type Unread = Result<Vec<(u64, Vec<usize>, Option<String>)>, String>;

/// Where a task stands: the code of a fault, its frame and its stack.
type Here = (Option<usize>, usize, (usize, usize));

/// What a dump gathers, running the program's code that shows its values,
/// the contexts of its tasks and the failures nobody read.
struct Gathered {
    stopped: bool,
    tasks: Vec<crate::tasks::Shot>,
    /// None for a task whose contexts were not read.
    contexts: Vec<Option<String>>,
    /// Why no task's were.
    contexts_missing: Option<&'static str>,
    values: Values,
    /// Those of a debug build, or why they could not be read.
    objects: Result<Option<crate::heap::Objects>, String>,
    ready: std::collections::BTreeMap<u64, crate::tasks::views::Ready>,
    /// None when a lock the tasks are read with stayed held, which the
    /// counters take too.
    scheduler: Option<String>,
    unread: Unread,
    /// Until when the counters wait for their locks, at a fault.
    until: Option<Instant>,
}

/// A dump's JSON, of what `dump` gathered: never inlined, so that the
/// thread-locals it reads, as the keys of its hash maps, are those of the
/// thread the task is on after the program's code that `dump` ran, which
/// may have switched it (toolchain 7.19).
#[inline(never)]
fn written(reason: &str, message: &str, gathered: Gathered) -> String {
    let Gathered { stopped, tasks, contexts, contexts_missing, values, objects, ready, scheduler, unread, until } =
        gathered;
    let (counters, held) = match scheduler {
        Some(_) => sample(until),
        None => (Vec::new(), Vec::new()),
    };
    let (samples, dropped) = crate::heap::alive(false);
    let (region_samples, region_dropped) = crate::heap::alive(true);
    let mut frames = Frames::default();
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let mut out = format!(
        "{{\"dump\":1,\"reason\":{},\"message\":{},\"info\":{},\"time_ms\":{time},\"stopped\":{stopped},\"counters\":{},\"tasks\":[",
        quoted(reason),
        quoted(message),
        info(),
        counter_list(&counters)
    );
    for (index, task) in tasks.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        // Left out of a task that may have run meanwhile, as it was not read.
        let kept = match task.still {
            true => {
                let locks: Vec<String> = task.locks.iter().map(|l| quoted(l)).collect();
                let contexts = contexts[index].as_ref().map_or(String::new(), |all| format!(",\"contexts\":{all}"));
                format!(",\"locks\":[{}]{contexts}", locks.join(","))
            }
            false => String::new(),
        };
        let serving = task.request.as_ref().filter(|_| values_shown());
        let serving = serving.map_or(String::new(), |request| format!(",\"request\":{}", quoted(request)));
        let wait = task.wait.as_ref().map_or(serving.clone(), |(text, on, object, ms)| {
            let on: Vec<String> = on.iter().map(u64::to_string).collect();
            format!(
                "{serving},\"wait\":{{\"for\":{},\"on\":[{}],\"object\":\"{object:#x}\",\"ms\":{ms}}}",
                quoted(text),
                on.join(",")
            )
        });
        let woken = task.woken.map_or(String::new(), |woken| format!(",\"woken\":{woken}"));
        let wakes: Vec<String> = task
            .wakes
            .iter()
            .map(|(ago, did)| match did {
                Did::Parked { on, frames: stack } => format!(
                    "{{\"did\":\"parked\",\"ms\":{ago},\"for\":{},\"stack\":{}}}",
                    quoted(waiting_on(*on)),
                    frames.list(stack)
                ),
                Did::Ran { by } => match woken_by(*by) {
                    Some(by) => format!("{{\"did\":\"ran\",\"ms\":{ago},\"by\":{}}}", quoted(by)),
                    None => format!("{{\"did\":\"ran\",\"ms\":{ago}}}"),
                },
                Did::Handed { from } => format!("{{\"did\":\"handed\",\"ms\":{ago},\"from\":{from}}}"),
            })
            .collect();
        let wakes = if wakes.is_empty() { String::new() } else { format!(",\"wakes\":[{}]", wakes.join(",")) };
        let ready = ready.get(&task.id).map_or(String::new(), |at| format!(",\"ready\":{}", at.json()));
        let _ = write!(
            out,
            "{comma}{{\"id\":{},\"main\":{},\"state\":\"{}\",\"cancelled\":{},\"stack\":{},\"spawned\":{}{kept}{wait}{woken}{wakes}{ready}}}",
            task.id,
            task.main,
            task.state,
            task.cancelled,
            frames.list(&task.stack),
            frames.list(&task.spawned)
        );
    }
    let (unread, unread_missing) = match unread {
        Ok(unread) => (unread, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let unread: Vec<String> = unread
        .into_iter()
        .map(|(task, spawned, result)| {
            let result = result.filter(|_| values_shown());
            let result = result.map_or(String::new(), |result| format!(",\"result\":{result}"));
            format!("{{\"task\":{task},\"spawned\":{}{result}}}", frames.list(&spawned))
        })
        .collect();
    let _ = write!(out, "],\"scheduler\":{},\"unread\":[{}", scheduler.as_deref().unwrap_or("null"), unread.join(","));
    let _ = write!(out, "],\"heap\":{{\"rate\":{},\"dropped\":{dropped},\"samples\":[", crate::heap::rate());
    for (index, (size, stack)) in samples.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ = write!(out, "{comma}{{\"size\":{size},\"stack\":{}}}", frames.list(stack));
    }
    // What regions hold, sampled apart.
    let _ = write!(out, "],\"region_dropped\":{region_dropped},\"region_samples\":[");
    for (index, (size, stack)) in region_samples.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ = write!(out, "{comma}{{\"size\":{size},\"stack\":{}}}", frames.list(stack));
    }
    out.push_str("]}");
    // A debug build knows every object, and the dump who holds each.
    if let Ok(Some(objects)) = &objects {
        out.push_str(",\"objects\":{\"list\":[");
        for (index, (address, size, site, text)) in objects.list.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            let text = text.as_ref().map_or(String::new(), |t| format!(",\"text\":{}", quoted(t)));
            let _ = write!(
                out,
                "{comma}{{\"address\":\"{address:#x}\",\"size\":{size},\"site\":{}{text}}}",
                frames.list(&[*site])
            );
        }
        let edges: Vec<String> = objects.edges.iter().map(|(from, to)| format!("[{from},{to}]")).collect();
        let roots: Vec<String> = objects.roots.iter().map(|(task, to)| format!("[{task},{to}]")).collect();
        let _ = write!(out, "],\"edges\":[{}],\"roots\":[{}]}}", edges.join(","), roots.join(","));
    }
    if let Err(why) = &objects {
        let _ = write!(out, ",\"objects_missing\":{}", quoted(why));
    }
    if let Some(why) = contexts_missing {
        let _ = write!(out, ",\"contexts_missing\":{}", quoted(why));
    }
    if let Some(why) = unread_missing {
        let _ = write!(out, ",\"unread_missing\":{}", quoted(&why));
    }
    if !held.is_empty() {
        let why = counters_held_text(&held, FAULT_LOCKS);
        let _ = write!(out, ",\"counters_missing\":{}", quoted(&why));
    }
    match values_shown() {
        true => {
            let flights = flights_json(&mut frames);
            out.push_str(&flights);
            let _ = write!(out, ",\"events\":{}", crate::events::json(|address| frames.list(&[address])));
        }
        false => out.push_str(",\"values_off\":true"),
    }
    let _ = write!(out, ",\"sources\":{}", quoted(&roots()));
    let orders: Vec<String> = crate::lockorder::found().iter().map(|text| quoted(text)).collect();
    let _ = write!(out, ",\"lock_order\":[{}]", orders.join(","));
    let (values, missing) = values;
    let _ = write!(out, ",\"values\":[{}]", values.join(","));
    // What befell the copy that read these values, or, with none, a fault
    // that left them out before it was made: one reason, and one field.
    if let Some(missing) = missing {
        let (field, why) = match missing {
            crate::debugger::Missing::Cut(why) => ("values_cut", why),
            crate::debugger::Missing::LeftOut(why) => ("values_left_out", why),
        };
        let _ = write!(out, ",\"{field}\":{}", quoted(&why));
    } else if let Some(why) = values_left_out().filter(|_| values.is_empty()) {
        let _ = write!(out, ",\"values_left_out\":{}", quoted(why));
    }
    let _ = write!(out, ",\"frames\":{{{}}}}}", frames.json);
    out
}

/// Where a crash stopped the program: the code of a fault, its frame and its
/// stack.
pub(super) static FAULTED: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

pub(crate) fn faulted_at(pc: usize, fp: usize, (low, high): (usize, usize)) {
    for (slot, value) in FAULTED.iter().zip([pc, fp, low, high]) {
        slot.store(value, Ordering::SeqCst);
    }
}

/// The registers at a fault that are the program's code's, by number.
pub(super) static FAULT_REGISTERS: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];

/// Which of them are known, a bit each.
static FAULT_KNOWN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn fault_registers(registers: &crate::unwinding::Registers) {
    let mut known = 0;
    for (number, (slot, value)) in FAULT_REGISTERS.iter().zip(registers).enumerate() {
        slot.store(value.unwrap_or(0), Ordering::SeqCst);
        known |= usize::from(value.is_some()) << number;
    }
    FAULT_KNOWN.store(known, Ordering::SeqCst);
}

pub(crate) fn faulted_registers() -> crate::unwinding::Registers {
    let known = FAULT_KNOWN.load(Ordering::SeqCst);
    std::array::from_fn(|number| (known & 1 << number != 0).then(|| FAULT_REGISTERS[number].load(Ordering::SeqCst)))
}

/// Where the code of a fault returns to, when its frame does not say as it is
/// still its caller's.
static FAULTED_FROM: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn faulted_from(caller: Option<usize>) {
    FAULTED_FROM.store(caller.unwrap_or(0), Ordering::SeqCst);
}

pub(crate) fn fault_caller() -> Option<usize> {
    Some(FAULTED_FROM.load(Ordering::SeqCst)).filter(|&caller| caller != 0)
}

/// Where the task of this thread stands: at the fault that stopped it, or
/// here. The code of a fault, its frame and its stack.
pub(super) fn here_now() -> Here {
    match FAULTED.each_ref().map(|slot| slot.load(Ordering::SeqCst)) {
        [pc, fp, low, high] if fp != 0 => ((pc != 0).then_some(pc), fp, (low, high)),
        _ => (None, crate::trace::frame_pointer(), crate::tasks::stack_bounds().unwrap_or((0, 0))),
    }
}

/// `TONDO_DUMP` as the program was started with: the directory it asked its
/// dumps in, which also has it record what a dump of a running program
/// shows; none with `off`.
pub(crate) fn asked_dump() -> Option<std::ffi::OsString> {
    config().dump.clone().filter(|dir| dir != "off" && dir != "0")
}

/// Whether `TONDO_DUMP=stderr` asks for dumps in the error output, which
/// the logs of a container or of CI keep when its files are gone.
pub(crate) fn to_log() -> bool {
    config().dump.as_deref().is_some_and(|dir| dir == "stderr")
}

/// A dump written to the error output whole, in one write.
pub(super) fn logged(text: &str) {
    crate::console::tell(for_a_log(text).as_bytes());
}

/// A dump as a log holds it: compressed, in base64, between marks `tondo
/// dump read` finds there.
fn for_a_log(text: &str) -> String {
    let encoded = crate::codec::base64_encode(&compressed(text), false);
    let mut out =
        String::from("tondo runtime: a dump of the program follows; `tondo dump read <log>` reads it from the log\n");
    out.push_str("-----BEGIN TONDO DUMP-----\n");
    for line in encoded.chunks(76) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str("-----END TONDO DUMP-----\n");
    out
}

/// Whether the program runs in a container, whose files go with it: as
/// Docker, Podman and Kubernetes mark it.
fn contained() -> bool {
    ["/.dockerenv", "/run/.containerenv"].iter().any(|mark| std::path::Path::new(mark).exists()) || config().in_pod
}

/// What says where a dump is, and in a container how it leaves it: `docker
/// cp` does not reach a tmpfs, which goes with the container.
fn announced(path: &std::path::Path) -> String {
    let mut said = format!("tondo runtime: a dump of the program is in {}\n", path.display());
    if contained() && on_tmpfs(path) {
        said.push_str(
            "tondo runtime: it is on a tmpfs, which `docker cp` does not reach and which goes with the container; \
             TONDO_DUMP on a volume, or TONDO_DUMP=stderr into the logs, keeps the next one\n",
        );
    } else if contained() {
        said.push_str(&format!(
            "tondo runtime: it leaves the container with `docker cp <container>:{} .`, or as it is written with \
             TONDO_DUMP on a volume, or in the logs with TONDO_DUMP=stderr\n",
            path.display()
        ));
    }
    said
}

/// Whether a file is on a tmpfs, a file system in memory.
fn on_tmpfs(path: &std::path::Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
        let mut found: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(path.as_ptr(), &mut found) } != 0 {
            return false;
        }
        // Each libc types them its own way, as glibc both `long`.
        #[allow(clippy::unnecessary_cast)]
        let tmpfs = found.f_type as i64 == libc::TMPFS_MAGIC as i64;
        tmpfs
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// How many dumps of crashes the cache keeps, the latest.
pub(super) const KEPT_DUMPS: usize = 20;

/// What to give `TONDO_DUMP` where no cache can be made, first what a container
/// whose files are read-only has.
const INSTEAD: &str = "give TONDO_DUMP `stderr`, which writes it into the logs, a directory the program can write, \
                       as a volume of its container, or `off`";

/// The directory `TONDO_DUMP` names, made when it is missing, as the cache is,
/// as only its user reads.
fn made(dir: std::ffi::OsString) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let dir = PathBuf::from(dir);
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    dir
}

/// Where a crash leaves its dump: where `TONDO_DUMP` says, or, unless it is
/// `off`, in the user's cache of Tondo, which only the user can read, as a
/// dump holds the program's values; and whether it is that cache. Or why
/// there is no such place.
fn crash_dir() -> Result<Option<(PathBuf, bool)>, String> {
    use std::os::unix::fs::DirBuilderExt;
    if let Some(dir) = asked_dump().filter(|_| !to_log()) {
        return Ok(Some((made(dir), false)));
    }
    if config().dump.is_some() {
        return Ok(None);
    }
    let dir = config()
        .cache
        .cache()
        .map_err(|why| format!("tondo runtime: no dump: {why}; {INSTEAD}; or set XDG_CACHE_HOME or HOME\n"))?
        .join("dumps");
    let made = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    if !crate::user_cache::alone(&dir) {
        // Said, as a dump that is not left otherwise goes unnoticed: as a
        // container's file system that is read-only.
        let why = match made {
            Err(error) if !dir.is_dir() => format!("no dump: {} cannot be made ({error}); {INSTEAD}", dir.display()),
            _ => format!(
                "no dump: {} is not this user's alone; make it so with `chmod 700`, or give TONDO_DUMP a directory",
                dir.display()
            ),
        };
        return Err(format!("tondo runtime: {why}\n"));
    }
    Ok(Some((dir, true)))
}

/// The latest dumps of the cache, and no more.
pub(super) fn prune_dumps(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut dumps: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| {
            // As `leave` names one, after its program and its process.
            let name = entry.file_name().to_string_lossy().into_owned();
            let process = name.strip_suffix(".dump.json").and_then(|name| name.rsplit_once('-'));
            process.is_some_and(|(_, id)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    dumps.sort();
    let extra = dumps.len().saturating_sub(KEPT_DUMPS);
    for (_, path) in dumps.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
}

/// A program that panics, faults or deadlocks leaves a dump before it ends,
/// named after it and its process: where `TONDO_DUMP` says, or in the cache.
///
/// At a fault this thread may hold any lock, and nothing here waits for
/// one without a deadline (`crate::trace::fault` has the rule): what may
/// meet one, reading the values and the directory of the dumps, whose
/// `opendir` allocates with C's malloc, runs in a copy of the process,
/// which ends at its deadline.
pub(crate) fn crash_dump(reason: &str, message: &str, here: Vec<usize>, stop: bool) {
    if crate::debugger::rendering() {
        return;
    }
    // What a dump reads, and so its length, is another in every run. A
    // recorded run makes it apart and keeps what it says of it, which its
    // replay says too, with no dump of its own.
    let mut left = None;
    let said = crate::replay::kept(|| {
        let (said, dump) = leave(reason, message, here, stop);
        left = dump;
        said.into_bytes()
    });
    match reason {
        "fault" => crate::console::tell_if_read(&said),
        _ => crate::console::tell(&said),
    }
    let Some((path, cache)) = left else { return };
    let _outside = crate::replay::Outside::enter();
    if cache && let Some(dir) = path.parent() {
        in_a_copy(|| prune_dumps(dir), crate::debugger::DUMPING);
    }
    dumped(&path);
}

/// Leaves the dump of a crash: what to say of it in the error output, and,
/// when it goes to a file, which one and whether it is in the cache.
fn leave(reason: &str, message: &str, here: Vec<usize>, stop: bool) -> (String, Option<(PathBuf, bool)>) {
    let text = || {
        // This thread stands still too while the others stop.
        let paused = crate::tasks::pause_here(crate::trace::frame_pointer());
        let text = dump(reason, message, Some(here), stop.then_some(std::time::Duration::from_millis(100)));
        if paused {
            crate::tasks::go_on_here();
        }
        text
    };
    if to_log() {
        return (for_a_log(&text()), None);
    }
    let (dir, cache) = match crash_dir() {
        Ok(Some(place)) => place,
        Ok(None) => return (String::new(), None),
        Err(why) => return (why, None),
    };
    let program = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
    let name = format!("{}-{}.dump.json", program.unwrap_or_else(|| "tondo".into()), std::process::id());
    let path = dir.join(name);
    let said = match std::fs::write(&path, text()) {
        Ok(()) => announced(&path),
        Err(e) => format!("tondo runtime: cannot write a dump to {}: {e}\n", path.display()),
    };
    (said, Some((path, cache)))
}

/// Runs `work` in a copy of the process (`crate::debugger::copy`), and
/// waits for it until `within` has passed, then ends it: its end closes a
/// pipe, which says so.
fn in_a_copy(work: impl FnOnce(), within: std::time::Duration) {
    // Not of what the program starts meanwhile, which would keep it open.
    let Ok((reader, writer)) = std::io::pipe() else { return };
    let ends = [reader.into_raw_fd(), writer.into_raw_fd()];
    match crate::debugger::copy() {
        -1 => unsafe {
            libc::close(ends[0]);
            libc::close(ends[1]);
        },
        0 => {
            unsafe { libc::close(ends[0]) };
            work();
            unsafe { libc::_exit(0) }
        }
        pid => unsafe {
            libc::close(ends[1]);
            let deadline = Instant::now() + within;
            let mut ready = libc::pollfd { fd: ends[0], events: libc::POLLIN, revents: 0 };
            let ended = loop {
                let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
                match libc::poll(&mut ready, 1, left) {
                    -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => continue,
                    answer => break answer > 0,
                }
            };
            if !ended {
                libc::kill(pid, libc::SIGKILL);
            }
            libc::waitpid(pid, &mut 0, 0);
            libc::close(ends[0]);
        },
    }
}

/// A dump at a logpoint, of the program as it stands where this thread is:
/// at the site `at`, its frame and its stack, with every register known.
pub(crate) fn dump_here(
    here: Vec<usize>,
    at: (usize, usize, (usize, usize)),
    registers: &[usize; 32],
    floats: &[usize; 32],
) -> String {
    let paused = crate::tasks::pause_here(crate::trace::frame_pointer());
    let (pc, fp, bounds) = at;
    faulted_at(pc, fp, bounds);
    crate::debugger::site_registers(registers, floats, true);
    let text = dump("logpoint", "a logpoint was reached", Some(here), Some(std::time::Duration::from_millis(100)));
    crate::debugger::site_registers(registers, floats, false);
    faulted_at(0, 0, (0, 0));
    if paused {
        crate::tasks::go_on_here();
    }
    text
}

/// How long `TONDO_DUMP_COMMAND` has: a program that falls waits for it, or
/// a restart would take the dump with its container.
pub(super) const COMMAND_TIME: std::time::Duration = std::time::Duration::from_secs(60);

/// `TONDO_DUMP_COMMAND`: a shell command that takes a dump just written
/// elsewhere, with its path in `TONDO_DUMP_FILE`.
pub(super) fn dumped(path: &std::path::Path) {
    let Some(command) = &config().dump_command else { return };
    let _outside = crate::replay::Outside::enter();
    let say = |what: &str| crate::console::tell_if_read(format!("tondo runtime: {what}\n").as_bytes());
    // At a fault, the command's own time is the report's too.
    crate::trace::watch_longer(COMMAND_TIME);
    let started = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .env("TONDO_DUMP_FILE", path)
        .env_remove("TONDO_DUMP")
        .env_remove("TONDO_DUMP_COMMAND")
        .stdin(std::process::Stdio::null())
        .spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            say(&format!("cannot run TONDO_DUMP_COMMAND: {e}"));
            return;
        }
    };
    let deadline = Instant::now() + COMMAND_TIME;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return,
            Ok(Some(status)) => {
                say(&format!("TONDO_DUMP_COMMAND ended with {status}"));
                return;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                say("TONDO_DUMP_COMMAND took too long, and it is stopped");
                return;
            }
        }
    }
}

/// `TONDO_DUMP_WHEN`: dumps by themselves in `TONDO_DUMP`: `every=5m`, or
/// past `memory=512m` resident or `cpu=90` percent of a core, with no more
/// than one a minute of those, keeping the `keep=10` last. Parts go by
/// commas.
pub(super) struct Schedule {
    pub(super) every: Option<std::time::Duration>,
    pub(super) memory: Option<i64>,
    pub(super) cpu: Option<f64>,
    pub(super) keep: usize,
    /// How many bytes all of them may take.
    pub(super) room: Option<u64>,
    /// How long work may wait with nothing moving, and a request take.
    pub(super) stall: Option<std::time::Duration>,
    pub(super) request: Option<std::time::Duration>,
}

impl Schedule {
    pub(super) fn parse(text: &str) -> Result<Schedule, String> {
        let mut schedule =
            Schedule { every: None, memory: None, cpu: None, keep: 10, room: None, stall: None, request: None };
        for part in text.split(',').map(str::trim) {
            let wrong = || {
                format!(
                    "TONDO_DUMP_WHEN: `{part}` is not every=5m, memory=512m, memory=90%, cpu=90, stall=30s, request=5s, keep=10 or size=1g"
                )
            };
            let (name, value) = part.split_once('=').ok_or_else(wrong)?;
            match name {
                "every" => schedule.every = Some(interval(value).ok_or_else(wrong)?),
                "memory" => schedule.memory = Some(memory_limit(value).ok_or_else(wrong)?),
                "cpu" => schedule.cpu = Some(value.parse().map_err(|_| wrong())?),
                "keep" => schedule.keep = value.parse().map_err(|_| wrong())?,
                "size" => schedule.room = Some(size(value).ok_or_else(wrong)? as u64),
                "stall" => schedule.stall = Some(interval(value).ok_or_else(wrong)?),
                "request" => schedule.request = Some(interval(value).ok_or_else(wrong)?),
                _ => return Err(wrong()),
            }
        }
        Ok(schedule)
    }
}

/// `30s`, `5m` or `2h`.
pub(super) fn interval(text: &str) -> Option<std::time::Duration> {
    let (count, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let seconds = match unit {
        "ms" => return Some(std::time::Duration::from_millis(count.parse().ok()?)),
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return None,
    };
    Some(std::time::Duration::from_secs(count.parse::<u64>().ok()? * seconds))
}

/// `512m`, or `90%` of what the program may hold: the limit of its cgroup,
/// past which the kernel kills it without a dump, or the machine's memory.
pub(super) fn memory_limit(text: &str) -> Option<i64> {
    let Some(percent) = text.strip_suffix('%') else { return size(text) };
    let percent: f64 = percent.parse().ok().filter(|p| *p > 0.0 && *p <= 100.0)?;
    Some((available_memory() as f64 * percent / 100.0) as i64)
}

/// What the program may hold: the lowest of its cgroup's limits, from its
/// own up to the root, or all the machine has.
pub(super) fn available_memory() -> i64 {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) } as i64;
    let machine = pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as i64;
    let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    cgroup_limit(&membership, std::path::Path::new("/sys/fs/cgroup")).map_or(machine, |limit| limit.min(machine))
}

/// The lowest limit of the cgroups `/proc/self/cgroup` names, under `root`.
pub(super) fn cgroup_limit(membership: &str, root: &std::path::Path) -> Option<i64> {
    let mut lowest = None;
    let mut look = |file: PathBuf| {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if let Ok(limit) = text.trim().parse::<i64>() {
            lowest = Some(lowest.map_or(limit, |known: i64| known.min(limit)));
        }
    };
    for line in membership.lines() {
        let mut parts = line.splitn(3, ':');
        let (_, controllers, path) = (parts.next()?, parts.next()?, parts.next()?);
        let path = path.trim_start_matches('/');
        // Version 2 has a line of no controllers; version 1, one for memory.
        let (base, name) = match controllers {
            "" => (root.to_path_buf(), "memory.max"),
            list if list.split(',').any(|c| c == "memory") => (root.join("memory"), "memory.limit_in_bytes"),
            _ => continue,
        };
        let mut dir = base.join(path);
        loop {
            look(dir.join(name));
            if dir == base || !dir.pop() {
                break;
            }
        }
    }
    lowest
}

/// `512m` or `2g`.
pub(super) fn size(text: &str) -> Option<i64> {
    let (count, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let scale = match unit.to_ascii_lowercase().as_str() {
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        _ => return None,
    };
    Some(count.parse::<i64>().ok()? * scale)
}

/// The processor time the program used so far.
pub(super) fn processor_time() -> std::time::Duration {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let of = |time: libc::timeval| std::time::Duration::new(time.tv_sec as u64, time.tv_usec as u32 * 1000);
    of(usage.ru_utime) + of(usage.ru_stime)
}

/// The stack of a thread that writes dumps, which it compresses.
pub(super) const DUMPING_STACK: usize = 512 * 1024;

/// A dump as a program that goes on writes it, which takes a tenth of the
/// room; one at a crash stays as it is, as little as possible runs there.
pub(super) fn compressed(text: &str) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let written = encoder.write_all(text.as_bytes());
    written.and_then(|()| encoder.finish()).unwrap_or_default()
}

/// Writes a dump that a thread makes while the program goes on: aside, then
/// renamed, so that a program that ends meanwhile leaves no dump half
/// written, only, at worst, the hidden file it wrote aside.
fn write_whole(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let aside = path.with_file_name(format!(".{name}.part"));
    std::fs::write(&aside, bytes)?;
    std::fs::rename(&aside, path)
}

/// `kill -QUIT` without `TONDO_DUMP`: where each task is, for whoever asks a
/// program that seems stuck, with nothing set up beforehand. It may be stuck as
/// it prints where nobody reads, holding the output or the error output: what
/// it left to print and this wait for neither, or the program would not end,
/// whose signals come one after the other. An end that comes meanwhile waits for it.
pub(crate) fn tasks_to_stderr() {
    let _writing = Writing::start();
    // What the reader has not taken goes after this, where no order shows.
    if crate::console::errors_come_after() {
        crate::tasks::flush_what_goes();
    } else {
        crate::console::flush_before_errors();
    }
    let tasks = crate::cycles::without_collections(|| {
        let _still = crate::tasks::hold_still(std::time::Duration::from_millis(200));
        // The program ends after this, so nobody waits for it to go on, as after a
        // dump: a thread that a busy machine does not run has ten times as long to
        // say where it is, some five seconds, and more with thousands of tasks to
        // read each time, with the others still meanwhile.
        let mut asked = 0;
        loop {
            let tasks = crate::tasks::snapshot(None, crate::tasks::Others::Asked);
            asked += 1;
            if asked == 10 || !tasks.iter().any(crate::tasks::Shot::unsaid) {
                return tasks;
            }
        }
    });
    let mut report = String::from("SIGQUIT: where the tasks are");
    for task in tasks {
        let main = if task.main { " (main)" } else { "" };
        let title = format!("task {}{main} {}", task.id, task.state);
        match crate::trace::running(&task.stack, None, &title) {
            // Left out, it would seem to have ended. The machine may not have run
            // the thread since it was asked.
            none if none.is_empty() && task.unsaid() => {
                report.push_str(&format!("\n{title}, and its thread did not say where"));
            }
            // Of a thread that was not asked, or a stack whose bounds are not told.
            none if none.is_empty() && task.state == "runs" => {
                report.push_str(&format!("\n{title}, and where is not known"));
            }
            // As one that has not run yet.
            none if none.is_empty() => report.push_str(&format!("\n{title}, at no place of the program")),
            stack => report.push_str(&stack),
        }
    }
    report.push('\n');
    let written = report.clone();
    static STEPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let writes = move || {
        for mut part in written.as_bytes().chunks(4096) {
            while !part.is_empty() {
                // Straight to the descriptor, without the lock.
                match unsafe { libc::write(2, part.as_ptr().cast(), part.len()) } {
                    count @ 1.. => part = &part[count as usize..],
                    -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                    _ => return,
                }
            }
            STEPS.fetch_add(1, Ordering::SeqCst);
        }
    };
    if !crate::tasks::while_it_goes(|| STEPS.load(Ordering::SeqCst), writes) {
        crate::console::write_asking(2, report.as_bytes());
    }
}

/// `kill -QUIT`, with `TONDO_DUMP`: a dump of the program, which goes on.
pub(crate) fn dump_on_signal() {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    if asked_dump().is_some() {
        let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
        dump_apart(format!("quit-{number}"), "signal", "SIGQUIT".into());
    }
}

/// The time of the cleanups ran out, and the program ends once it has said who
/// is `left`: a dump of it as it was then, with `TONDO_DUMP`. One in the cache
/// would come of each Ctrl-C of a program whose cleanup is stuck.
pub(crate) fn dump_of_cleanups(left: String) {
    dump_apart("cleanups".into(), "cleanups", left);
}

/// Dumps the program where `TONDO_DUMP` says, on a thread of its own, which the
/// end of the process waits for (`finished`).
fn dump_apart(name: String, reason: &'static str, message: String) {
    let Some(dir) = asked_dump() else { return };
    // Counted from here on, before its thread starts.
    let Some(writing) = Writing::elsewhere() else { return };
    let _ = crate::tasks::try_spawn_thread(Some(DUMPING_STACK), move || {
        let _writing = writing;
        serve_here();
        let program = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
        let program = program.unwrap_or_else(|| "tondo".into());
        let name = format!("{program}-{}-{name}.dump.json.gz", std::process::id());
        let text = dump(reason, &message, None, Some(std::time::Duration::from_millis(100)));
        if to_log() {
            return crate::console::tell_if_read(for_a_log(&text).as_bytes());
        }
        let path = made(dir).join(name);
        match write_whole(&path, &compressed(&text)) {
            Ok(()) => {
                crate::console::tell_in_time(announced(&path));
                dumped(&path);
            }
            Err(e) => {
                crate::console::tell_in_time(format!(
                    "tondo runtime: cannot write a dump to {}: {e}\n",
                    path.display()
                ));
            }
        }
    });
}

/// Starts the thread of `TONDO_DUMP_WHEN`, when it is set with `TONDO_DUMP`.
pub(super) fn schedule_dumps() {
    let (Some(when), Some(dir)) = (config().dump_when.clone(), asked_dump()) else {
        return;
    };
    let schedule = match Schedule::parse(&when) {
        Ok(schedule) => schedule,
        Err(message) => {
            crate::console::tell(format!("tondo runtime: {message}\n").as_bytes());
            return;
        }
    };
    let _ =
        crate::tasks::try_spawn_thread(Some(DUMPING_STACK), move || dumps_on_schedule(schedule, PathBuf::from(dir)));
}

pub(super) fn dumps_on_schedule(schedule: Schedule, dir: PathBuf) {
    serve_here();
    let tick = std::time::Duration::from_secs(1).min(schedule.every.unwrap_or(std::time::Duration::MAX));
    let least = std::time::Duration::from_secs(60);
    let program = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
    let program = program.unwrap_or_else(|| "tondo".into());
    let mut written: std::collections::VecDeque<(PathBuf, u64)> = Default::default();
    let (mut number, mut used, mut measured) = (0, processor_time(), Instant::now());
    let (mut last_timed, mut last_over) = (Instant::now(), None::<Instant>);
    let (mut turns, mut still_from, mut slow_seen) = (crate::tasks::turns(), Instant::now(), None::<u64>);
    loop {
        std::thread::sleep(tick);
        if crate::tasks::stopping() {
            return;
        }
        let now = Instant::now();
        // Nothing moved while there was work: tasks that wait for a worker,
        // or requests no task answers.
        let requests = flights_now();
        let turned = crate::tasks::turns();
        if turned != turns || (crate::tasks::ready_tasks() == 0 && requests.is_empty()) {
            (turns, still_from) = (turned, now);
        }
        let stalled = schedule.stall.filter(|&stall| now.duration_since(still_from) >= stall).map(|stall| {
            still_from = now;
            let (ready, flying) = (crate::tasks::ready_tasks(), requests.len());
            format!("nothing moved for {stall:?}, with {ready} tasks ready and {flying} requests in flight")
        });
        // A request past its limit, once each.
        let slow = schedule.request.and_then(|limit| {
            let past = |(id, ..): &&(u64, String, std::time::Duration)| slow_seen.is_none_or(|seen| *id > seen);
            let found = requests.iter().filter(past).find(|(.., took)| *took >= limit)?;
            slow_seen = Some(found.0);
            Some(format!("{} took {:?}", found.1, found.2))
        });
        let spent = processor_time();
        let busy = (spent - used).as_secs_f64() / now.duration_since(measured).as_secs_f64().max(0.001) * 100.0;
        (used, measured) = (spent, now);
        let over = match (schedule.memory, schedule.cpu) {
            (Some(most), _) if resident() > most => Some(format!("{} bytes resident, over {most}", resident())),
            (_, Some(most)) if busy > most => Some(format!("{busy:.0}% of a core, over {most}%")),
            _ => None,
        };
        let over = over.filter(|_| last_over.is_none_or(|at| now.duration_since(at) >= least));
        let over = stalled.or(slow).or(over);
        let timed =
            schedule.every.filter(|&every| now.duration_since(last_timed) >= every).map(|_| "on time".to_string());
        let Some(why) = over.clone().or(timed) else { continue };
        if over.is_some() {
            last_over = Some(now);
        } else {
            last_timed = now;
        }
        number += 1;
        let Some(_writing) = Writing::start() else { return };
        if to_log() {
            logged(&dump("schedule", &why, None, Some(std::time::Duration::from_millis(100))));
            continue;
        }
        let path = dir.join(format!("{program}-{}-{number}.dump.json.gz", std::process::id()));
        let text = compressed(&dump("schedule", &why, None, Some(std::time::Duration::from_millis(100))));
        if kept(&mut written, &path, &text, &schedule) {
            dumped(&path);
        }
    }
}

/// Writes the schedule's next dump and lets go of the oldest it keeps, past
/// how many or how much room: whether it could write it. What it keeps goes
/// only once the new one is there, as the program may be killed at any
/// moment, and the last ones are what is wanted of a program that ended: for
/// the time of a write, the directory holds one more than fits.
fn kept(
    written: &mut std::collections::VecDeque<(PathBuf, u64)>,
    path: &std::path::Path,
    text: &[u8],
    schedule: &Schedule,
) -> bool {
    if write_whole(path, text).is_err() {
        return false;
    }
    written.push_back((path.to_path_buf(), text.len() as u64));
    let room = schedule.room.unwrap_or(u64::MAX);
    let past = |written: &std::collections::VecDeque<(PathBuf, u64)>| {
        written.len() > schedule.keep.max(1) || written.iter().map(|(_, size)| size).sum::<u64>() > room
    };
    // The newest stays, whatever it takes.
    while written.len() > 1 && past(written) {
        if let Some((oldest, _)) = written.pop_front() {
            let _ = std::fs::remove_file(oldest);
        }
    }
    true
}

/// Writes a dump of the program to `path`, as a debugger asks with the
/// program stopped, gdb's or lldb's: whether it could. Its threads stand
/// still, so it waits for none of them. The debugger calls it on a thread
/// it stopped, whose task stopped at `pc` with the frame pointer `fp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_dump_to(path: *const std::ffi::c_char, pc: usize, fp: usize) -> i32 {
    if path.is_null() {
        return 0;
    }
    let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_string_lossy().into_owned();
    let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
    let here = std::iter::once(pc + 1).chain(crate::trace::interrupted(pc, fp, bounds)).collect();
    let text = dump("debugger", "asked by a debugger", Some(here), None);
    std::fs::write(path, text).is_ok() as i32
}

/// The sets of labels a document's samples refer to by number, each
/// described once: `"number": [["name", "value"], ...]`.
#[derive(Default)]
pub(crate) struct Labels {
    pub(super) described: std::collections::BTreeSet<u32>,
    pub(crate) json: String,
}

impl Labels {
    /// The number of a sample's set, describing it if it is new; `0`, for
    /// none or for a set no longer kept.
    pub(crate) fn number(&mut self, set: u32) -> u32 {
        let Some(labels) = crate::labels::get(set) else { return 0 };
        if self.described.insert(set) {
            let pairs: Vec<String> =
                labels.iter().map(|(name, value)| format!("[{},{}]", quoted(name), quoted(value))).collect();
            let comma = if self.json.is_empty() { "" } else { "," };
            let _ = write!(self.json, "{comma}\"{set}\":[{}]", pairs.join(","));
        }
        set
    }
}

/// The frames a document refers to by address, each described once.
#[derive(Default)]
pub(crate) struct Frames {
    pub(super) described: std::collections::BTreeSet<usize>,
    pub(crate) json: String,
}

impl Frames {
    /// The addresses as a JSON array, describing the new ones.
    pub(crate) fn list(&mut self, addresses: &[usize]) -> String {
        let mut out = String::from("[");
        for (index, &address) in addresses.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            let _ = write!(out, "{comma}\"{address:x}\"");
            if self.described.insert(address) {
                let comma = if self.json.is_empty() { "" } else { "," };
                let _ = write!(self.json, "{comma}\"{address:x}\":{}", frame(address));
            }
        }
        out.push(']');
        out
    }
}

pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second thread that ends the program as it answers a tool stands before
    /// `exit`, and the first does not wait for its answer, which never comes.
    #[test]
    fn the_end_waits_for_no_answer_of_a_thread_that_ends_too() {
        extern "C" fn says(_: *mut u8) {
            eprintln!("still written: {}", WRITING.lock().unwrap_or_else(|e| e.into_inner()).now.len());
        }
        extern "C" fn answers(_: *mut u8) {
            let (tells, comes) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _both = (Writing::start(), Writing::answer());
                let _ = tells.send(());
                crate::tasks::leave(8, crate::tasks::Leaves::Ended)
            });
            let _ = comes.recv();
            answers_end();
        }
        let read = |status: std::process::ExitStatus, _: &str, err: &str| {
            assert_eq!(status.code(), Some(7), "{err}");
            assert!(err.contains("still written: 0"), "{err}");
        };
        let path = "diagnostics::dumps::tests::the_end_waits_for_no_answer_of_a_thread_that_ends_too";
        if !crate::alone_in_process(path, read) {
            return;
        }
        // The last registered runs first: `answers`, the wait of `finished`, `says`.
        crate::at_exit(says);
        the_end_waits();
        crate::at_exit(answers);
        crate::tasks::leave(7, crate::tasks::Leaves::Ended)
    }

    /// A plain `kill -QUIT` that comes just before the end is told all the same: the end
    /// waits for its text, which here waits for a collection.
    #[test]
    fn the_end_waits_for_the_text_of_where_the_tasks_are() {
        let read = |status: std::process::ExitStatus, _: &str, err: &str| {
            assert_eq!(status.code(), Some(7), "{err}");
            assert!(err.contains("SIGQUIT: where the tasks are"), "{err}");
        };
        let path = "diagnostics::dumps::tests::the_end_waits_for_the_text_of_where_the_tasks_are";
        if !crate::alone_in_process(path, read) {
            return;
        }
        the_end_waits();
        // The cap of a hang.
        let until = |comes: fn(&Writings) -> bool| {
            let since = Instant::now();
            while !comes(&WRITING.lock().unwrap()) && since.elapsed().as_secs() < 20 {
                std::thread::yield_now();
            }
        };
        let (tells, begun) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            crate::cycles::without_collections(|| {
                std::thread::spawn(tasks_to_stderr);
                until(|writing| !writing.now.is_empty());
                tells.send(()).unwrap();
                until(|writing| writing.no_dumps);
            });
        });
        begun.recv().unwrap();
        crate::tasks::leave(7, crate::tasks::Leaves::Ended)
    }

    /// What a dump says of a copy that its deadline ended, from what the
    /// system said of it, all or nothing of it.
    #[test]
    fn a_cut_copy_is_told_by_what_it_was_doing() {
        let within = std::time::Duration::from_secs(3);
        let waiting = Some("the scheduler's queue (QUEUE), which another thread held as the copy was made".to_string());
        assert_eq!(
            cut_text(within, (Some('S'), Some(2), waiting)),
            "the copy of the program that reads the values had not ended in 3 s, and was ended: it was asleep, had \
             run 2 ms and waited for the scheduler's queue (QUEUE), which another thread held as the copy was made"
        );
        assert_eq!(
            cut_text(within, (Some('R'), None, None)),
            "the copy of the program that reads the values had not ended in 3 s, and was ended: it was running or \
             waiting for a processor"
        );
        assert_eq!(
            cut_text(within, (None, None, None)),
            "the copy of the program that reads the values had not ended in 3 s, and was ended"
        );
    }

    /// A thread that faults with the scheduler's queue in its hands, as the
    /// test holds it here, leaves its dump in a moment, which says that the
    /// tasks could not be read.
    #[test]
    fn a_fault_that_holds_the_queue_leaves_a_dump() {
        let _one = crate::tasks::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let held = crate::tasks::hold_queue();
        let (tell, told) = std::sync::mpsc::channel();
        let faulted = std::thread::spawn(move || tell.send(dump("fault", "", None, None)));
        let text = told.recv_timeout(std::time::Duration::from_secs(20));
        drop(held);
        faulted.join().unwrap().unwrap();
        let text = text.expect("the dump waited for the queue");
        let why = "the scheduler's queue (QUEUE) stayed held for 2000 ms, by the thread that faulted or by another";
        assert!(text.contains("\"counters\":[],\"tasks\":[]") && text.contains(why), "{text}");
    }

    /// A thread that faults with a lock in its hands that its dump reads with,
    /// each of them as the test holds it here, leaves the dump all the same,
    /// with the rest, and says what it goes without.
    #[test]
    fn a_fault_that_holds_a_lock_leaves_the_rest() {
        let path = "diagnostics::dumps::tests::a_fault_that_holds_a_lock_leaves_the_rest";
        if !crate::alone_in_process(path, |status, out, err| assert!(status.success(), "{status}: {out}{err}")) {
            return;
        }
        crate::heap::track_objects();
        let whole = |held: Box<dyn std::any::Any>, lock: &str, missing: &str| {
            let (tell, told) = std::sync::mpsc::channel();
            std::thread::spawn(move || tell.send(dump("fault", "", None, None)));
            let text = told.recv_timeout(std::time::Duration::from_secs(20));
            drop(held);
            let text = text.unwrap_or_else(|_| panic!("the dump waited for {lock}"));
            let json: Vec<&str> = ["values_left_out", "objects_missing", "unread_missing", "counters_missing"]
                .into_iter()
                .filter(|field| text.contains(&format!("\"{field}\":")))
                .collect();
            assert_eq!(json, [missing], "{lock}: {text}");
            assert!(text.contains(lock) && text.contains("\"tasks.live\""), "{lock}: {text}");
            text
        };
        fn held<T: 'static>(lock: &'static std::sync::Mutex<T>) -> Box<dyn std::any::Any> {
            Box::new(lock.lock().unwrap_or_else(|e| e.into_inner()))
        }
        whole(held(&crate::cycles::COLLECTING), "(COLLECTING)", "objects_missing");
        whole(held(&crate::tasks::UNREAD), "(UNREAD)", "unread_missing");
        let counters = [
            whole(held(&SOCKET), "(SOCKET)", "counters_missing"),
            whole(held(&crate::process::LIVE), "(LIVE)", "counters_missing"),
            whole(held(&METRICS), "(METRICS)", "counters_missing"),
        ];
        for (text, name) in counters.iter().zip(["\"sockets.tcp\"", "\"processes.running\"", "\"program."]) {
            assert!(!text.contains(name), "{text}");
        }
        let chunks = crate::regions::shared_held(crate::tasks::Waiting::Each).ok().unwrap();
        let text = whole(Box::new(chunks), "(FREE)", "counters_missing");
        assert!(!text.contains("\"memory.regions_kept\""), "{text}");
        whole(Box::new(crate::debugger::hold_table()), "(TABLE)", "values_left_out");
    }

    /// A thread that faults with the list of the threads in its hands, where the
    /// stack of a call from a thread of C is found, leaves its dump, with that
    /// call and no frames of it: it does not look for them again and again, nor
    /// waits for the list at each look that another task makes it take.
    #[test]
    fn a_fault_that_holds_the_threads_list_leaves_a_dump() {
        use std::sync::mpsc::{Sender, channel};
        let path = "diagnostics::dumps::tests::a_fault_that_holds_the_threads_list_leaves_a_dump";
        if !crate::passes_alone(path, None) {
            return;
        }
        static INSIDE: std::sync::Mutex<Option<Sender<()>>> = std::sync::Mutex::new(None);
        // A call of the program's function that calls C, which does not return.
        unsafe extern "C" fn calls_c(_: *mut u8) {
            crate::tasks::tondo_rt_foreign_enter();
            INSIDE.lock().unwrap().take().unwrap().send(()).unwrap();
            loop {
                std::thread::park();
            }
        }
        let (inside, is_inside) = channel();
        *INSIDE.lock().unwrap() = Some(inside);
        std::thread::spawn(|| unsafe {
            crate::tasks::tondo_rt_callback(crate::compiled::Run::new(calls_c), std::ptr::null_mut(), None)
        });
        is_inside.recv().unwrap();
        crate::tasks::a_task_in_no_place();
        let (tell, told) = channel();
        std::thread::spawn(move || {
            // As the thread of a program that faults, it is in the list.
            crate::tasks::kept();
            let _held = crate::tasks::hold_threads();
            tell.send(dump("fault", "", None, None))
        });
        let text = told.recv_timeout(std::time::Duration::from_secs(20));
        let text = text.expect("the dump looked for the call's frames until the report's time ended");
        // The call and the task in no place.
        let frameless = text.matches("\"state\":\"runs\",\"cancelled\":false,\"stack\":[]").count();
        assert_eq!(frameless, 2, "{text}");
    }

    /// The dump of a fault on a thread that waits for what `held` keeps for
    /// twice the time a copy's locks have, by a clock that a stall of the
    /// machine does not move, and gets it at its next try; and whether it
    /// waited.
    fn faulted_while(held: impl Sized) -> (String, bool) {
        let (ask, asked) = std::sync::mpsc::channel();
        let (let_go, gone) = std::sync::mpsc::channel::<()>();
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            crate::tasks::once_waited(2 * crate::debugger::COPY_LOCKS, move || {
                let _ = ask.send(());
                let _ = gone.recv();
            });
            tell.send(dump("fault", "", None, None))
        });
        // An error is a dump that ended with it held.
        let waited = asked.recv().is_ok();
        drop(held);
        drop(let_go);
        // By a clock that stopped, the wait for another lock has no end.
        let text = told.recv_timeout(std::time::Duration::from_secs(60));
        (text.expect("the dump waited for a lock besides the one let go"), waited)
    }

    /// A queue that another thread lets go of only after the time a copy's
    /// locks have costs a fault's dump nothing it reads, nor does a lock that
    /// only the values need, held all along.
    #[test]
    fn a_fault_waits_for_a_queue_that_others_let_go() {
        let _one = crate::tasks::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let _positions = crate::strings::POSITIONS[0].lock().unwrap_or_else(|e| e.into_inner());
        let (text, waited) = faulted_while(crate::tasks::hold_queue());
        assert!(waited && !text.contains("\"scheduler\":null") && !text.contains("\"counters\":[]"), "{text}");
    }

    /// A lock that only the values need, which another thread lets go of after
    /// the time a copy's locks have, costs a fault's dump none of them.
    #[test]
    fn a_faults_values_wait_for_a_lock_that_others_let_go() {
        let _one = crate::tasks::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let _table = crate::debugger::with_a_table();
        let held = crate::strings::POSITIONS[0].lock().unwrap_or_else(|e| e.into_inner());
        let (text, waited) = faulted_while(held);
        assert!(waited && !text.contains("stayed held") && !text.contains("\"values_left_out\""), "{text}");
    }

    /// What a dump says when a lock its copy takes stayed held, or the
    /// system made no copy; and, after a copy that one value broke gave the
    /// values before it, that those after it are what is missing.
    #[test]
    fn a_lock_that_kept_the_copy_from_being_made_is_told() {
        let held = held_text("shard 0 of the list of the tasks (TASKS)", std::time::Duration::from_millis(50));
        assert_eq!(
            held,
            "shard 0 of the list of the tasks (TASKS) stayed held for 50 ms as the copy of the program that reads the \
             values was to be made, which would have waited for it forever"
        );
        assert_eq!(missing_text(held.clone(), false), held);
        assert_eq!(
            missing_text(no_copy_text(&std::io::Error::from_raw_os_error(libc::EAGAIN)), true),
            format!(
                "the values after one that broke the copy reading them are missing: the system made no copy of the \
                 program to read the values: {}",
                std::io::Error::from_raw_os_error(libc::EAGAIN)
            )
        );
        assert_eq!(
            missing_text(out_of_time_text(std::time::Duration::from_secs(3)), true),
            "the values after one that broke the copy reading them are missing: the 3000 ms given to read them had \
             passed"
        );
        assert_eq!(
            no_pipe_text(&std::io::Error::from_raw_os_error(libc::EMFILE)),
            format!(
                "the system gave no pipe to read the values through: {}",
                std::io::Error::from_raw_os_error(libc::EMFILE)
            )
        );
    }

    /// A line of `/proc/<pid>/syscall`: a lock not the runtime's by its
    /// address (tasks::inspect's tests name the runtime's), another call
    /// by its number, and nothing while the process runs or waits outside
    /// a call.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_call_a_copy_waits_in_is_told() {
        let futex = libc::SYS_futex;
        assert_eq!(waited_on(&format!("{futex} 0x10 0x80 0x2 0x0 0x0 0x0 0x7ffc 0x7f00")).unwrap(), "a lock at 0x10");
        assert_eq!(waited_on("7 0x1 0x2 0x3 0x0 0x0 0x0 0x7ffc 0x7f00").unwrap(), "the system call 7");
        assert_eq!(waited_on("running"), None);
        assert_eq!(waited_on("-1 0x7ffc 0x7f00"), None);
    }

    /// The end of the process waits for a dump being written, as one a
    /// signal asked for just before the end is.
    #[test]
    fn the_end_waits_for_a_dump_being_written() {
        static ENDED: AtomicBool = AtomicBool::new(false);
        // One of this thread's own is not waited for.
        let own = Writing::start().unwrap();
        let (started, starts) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let writing = Writing::start().unwrap();
            started.send(()).unwrap();
            // Time is what is under test: an end that did not wait for the
            // dump would come before this one does.
            std::thread::sleep(std::time::Duration::from_millis(200));
            ENDED.store(true, Ordering::SeqCst);
            drop(writing);
        });
        starts.recv().unwrap();
        finished(std::ptr::null_mut());
        assert!(ENDED.load(Ordering::SeqCst));
        thread.join().unwrap();
        drop(own);
        assert!(WRITING.lock().unwrap().now.is_empty());
        // What would start after it, the process would cut.
        assert!(Writing::start().is_none());
        // But in a library that is called again.
        dump_again();
        drop(Writing::start().unwrap());
    }

    /// Each end of a library that is called again waits for its dumps: here for one
    /// that began on another thread.
    #[test]
    fn each_end_of_a_library_waits_for_its_dumps() {
        let read = |status: std::process::ExitStatus, _: &str, err: &str| assert!(status.success(), "{err}");
        let path = "diagnostics::dumps::tests::each_end_of_a_library_waits_for_its_dumps";
        if !crate::alone_in_process(path, read) {
            return;
        }
        the_end_waits();
        for _ in 0..3 {
            let (starts, started) = std::sync::mpsc::channel();
            let writes = std::thread::spawn(move || {
                let writing = Writing::start();
                starts.send(writing.is_some()).unwrap();
                while !WRITING.lock().unwrap().no_dumps {
                    std::thread::yield_now();
                }
                drop(writing);
            });
            assert!(started.recv().unwrap());
            crate::run_at_exit();
            assert!(WRITING.lock().unwrap().now.is_empty() && Writing::start().is_none());
            writes.join().unwrap();
            dump_again();
        }
    }

    /// The dumps a schedule keeps go only once the next one is there: one
    /// that cannot be written leaves those before it, however little room
    /// they have.
    #[test]
    fn a_dump_goes_only_once_the_next_is_there() {
        let dir = std::env::temp_dir().join(format!("tondo-kept-dumps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut written = Default::default();
        let mut keep =
            |name: &str, when: &str| kept(&mut written, &dir.join(name), &[0; 700], &Schedule::parse(when).unwrap());
        let there = || {
            let mut names: Vec<String> =
                std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        assert!(keep("1", "every=1s,size=1k"));
        assert_eq!(there(), ["1"]);
        assert!(!keep("missing/2", "every=1s,size=1k"));
        assert_eq!(there(), ["1"]);
        assert!(keep("3", "every=1s,size=1k"));
        assert_eq!(there(), ["3"]);
        // Two fit, and a third does not; then only one may stay.
        assert!(keep("4", "every=1s,size=2k") && keep("5", "every=1s,size=2k"));
        assert_eq!(there(), ["4", "5"]);
        assert!(keep("6", "every=1s,keep=1"));
        assert_eq!(there(), ["6"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
