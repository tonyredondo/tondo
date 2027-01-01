//! `std.process` (standard library 19.2): plans of commands and pipelines,
//! the processes they start, and how their streams connect. A plan is an
//! immutable shared object, so `Command` and `Pipeline` copy by reference.

use super::io::{Mode, Ready, StreamObject, host_cancellable, replaced_console, retain, run, stream};
use super::poll::{Direction, Registered};
use super::quiet::quietly;
use super::tasks::Wait;
use super::{ArrayHeader, LIVE_OBJECTS, Str, element, str_bytes, tondo_rt_array_new};
use crate::array_items;
use crate::byte_array;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const SIGPIPE: i32 = 13;

/// A stream of `std.io` a plan or a process holds a reference to.
struct Held(*mut StreamObject);

unsafe impl Send for Held {}
unsafe impl Sync for Held {}

impl Held {
    /// The same stream, for a future of the runtime or a thread.
    fn source(self) -> Arc<super::http::Source> {
        Arc::new(super::http::Source::new(std::mem::ManuallyDrop::new(self).0))
    }
}

impl Clone for Held {
    fn clone(&self) -> Held {
        Held(retain(self.0))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe { super::io::tondo_rt_stream_release(self.0) }
    }
}

#[derive(Clone)]
enum Input {
    Inherit,
    Null,
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
    Reader(Held),
    Pipe,
}

#[derive(Clone)]
enum Output {
    Inherit,
    Null,
    Capture,
    File(PathBuf),
    Append(PathBuf),
    Writer(Held),
    Stdout,
    Pipe,
}

#[derive(Clone)]
struct Stage {
    program: OsString,
    arguments: Vec<OsString>,
    directory: Option<PathBuf>,
    clear_env: bool,
    env: Vec<(OsString, Option<OsString>)>,
    stdin: Option<Input>,
    stdout: Option<Output>,
    stderr: Option<Output>,
    merge: bool,
    /// `group()`: the stages run in a process group of their own, which
    /// signals and `cancel` reach as a whole.
    group: bool,
    /// `grace(time)`: how long a cancelled process has between `SIGTERM`
    /// and `SIGKILL`, and its descendants to finish the output it captures.
    grace: Option<std::time::Duration>,
    /// `invokedAs(name)`: the program's `argv[0]`.
    invoked: Option<OsString>,
}

/// A `Command` (one stage) or a `Pipeline`.
#[repr(C)]
pub struct PlanObject {
    rc: AtomicUsize,
    stages: Vec<Stage>,
}

fn plan(stages: Vec<Stage>) -> *mut PlanObject {
    LIVE_OBJECTS.made();
    Box::into_raw(Box::new(PlanObject { rc: AtomicUsize::new(1), stages }))
}

fn os(text: *const Str) -> OsString {
    OsStr::from_bytes(unsafe { str_bytes(&text) }).to_owned()
}

fn stage(program: OsString, arguments: Vec<OsString>) -> Stage {
    Stage {
        program,
        arguments,
        directory: None,
        clear_env: false,
        env: Vec::new(),
        stdin: None,
        stdout: None,
        stderr: None,
        merge: false,
        group: false,
        grace: None,
        invoked: None,
    }
}

/// `process.command(program, arguments...)`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_command(program: *const Str, arguments: *mut ArrayHeader) -> *mut PlanObject {
    let arguments =
        (0..unsafe { (*arguments).len }).map(|i| os(unsafe { *(element(arguments, 8, i) as *const *const Str) }));
    plan(vec![stage(os(program), arguments.collect())])
}

/// A pipeline of the one stage of a command, as `process.parse` gives one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_alone(command: *mut PlanObject) -> *mut PlanObject {
    plan(unsafe { (*command).stages.clone() })
}

/// `process.shell(text)`: the system shell runs the text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_shell(text: *const Str) -> *mut PlanObject {
    plan(vec![stage("/bin/sh".into(), vec!["-c".into(), os(text)])])
}

/// `left | right`: the stages of both, in order.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_pipe(left: *mut PlanObject, right: *mut PlanObject) -> *mut PlanObject {
    let stages = unsafe { (*left).stages.iter().chain((*right).stages.iter()).cloned().collect() };
    plan(stages)
}

/// A copy of the plan changed by one setting: 0 `directory(a)`, 1
/// `env(a, b)`, 2 `removeEnv(a)`, 3 `clearEnv()`, 4 `stdin`, 5 `stdout` and
/// 6 `stderr` (with the tag of the `Input` or `Output` and its payload), 7
/// `mergeStderr()`, 8 `group()`, 9 `grace(nanoseconds)` and 10
/// `invokedAs(name)`. `stdin` is the first stage's, `stdout` the last's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_configure(
    plan_object: *mut PlanObject,
    setting: i64,
    a: *const u8,
    b: *const u8,
) -> *mut PlanObject {
    let mut stages = unsafe { (*plan_object).stages.clone() };
    let last = stages.len() - 1;
    let text = |p: *const u8| os(p as *const Str);
    match setting {
        0 => stages.iter_mut().for_each(|s| s.directory = Some(PathBuf::from(text(a)))),
        1 => stages.iter_mut().for_each(|s| s.env.push((text(a), Some(text(b))))),
        2 => stages.iter_mut().for_each(|s| s.env.push((text(a), None))),
        3 => stages.iter_mut().for_each(|s| {
            s.clear_env = true;
            s.env.clear();
        }),
        4 => stages[0].stdin = Some(unsafe { input(a as i64, b) }),
        5 => stages[last].stdout = Some(unsafe { output(a as i64, b) }),
        6 => stages[last].stderr = Some(unsafe { output(a as i64, b) }),
        7 => stages.iter_mut().for_each(|s| s.merge = true),
        8 => stages.iter_mut().for_each(|s| s.group = true),
        9 => {
            let grace = std::time::Duration::from_nanos((a as i64).max(0) as u64);
            stages.iter_mut().for_each(|s| s.grace = Some(grace));
        }
        _ => stages[0].invoked = Some(text(a)),
    }
    plan(stages)
}

/// An `Input` from its tag and payload.
unsafe fn input(tag: i64, payload: *const u8) -> Input {
    match tag {
        0 => Input::Inherit,
        1 => Input::Null,
        2 => {
            let text = payload as *const Str;
            Input::Bytes(Arc::new(unsafe { str_bytes(&text) }.to_vec()))
        }
        3 => Input::Bytes(Arc::new(unsafe { array_items::<u8>(payload as *mut ArrayHeader) }.to_vec())),
        4 => Input::File(PathBuf::from(os(payload as *const Str))),
        5 => Input::Reader(Held(retain(payload as *mut StreamObject))),
        _ => Input::Pipe,
    }
}

/// An `Output` from its tag and payload.
unsafe fn output(tag: i64, payload: *const u8) -> Output {
    match tag {
        0 => Output::Inherit,
        1 => Output::Null,
        2 => Output::Capture,
        3 => Output::File(PathBuf::from(os(payload as *const Str))),
        4 => Output::Append(PathBuf::from(os(payload as *const Str))),
        5 => Output::Writer(Held(retain(payload as *mut StreamObject))),
        6 => Output::Stdout,
        _ => Output::Pipe,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_plan_release(plan: *mut PlanObject) {
    if plan.is_null() {
        return;
    }
    unsafe {
        if (*plan).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(plan));
        LIVE_OBJECTS.gone();
    }
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

/// What each operation does with streams the plan leaves unset.
#[derive(Copy, Clone, PartialEq)]
enum Defaults {
    /// `run` and `start`: the program's streams.
    Inherit,
    /// `status`: none.
    Quiet,
    /// `output` and `check`: no input, and the output captured.
    Capture,
}

/// The output of a process gathered so far.
#[derive(Default)]
struct Captured {
    stdout: Vec<u8>,
    stderr: Vec<Vec<u8>>,
    combined: Vec<u8>,
}

/// Processes that started and the work that feeds and drains their
/// streams.
struct Running {
    children: Vec<Child>,
    pids: Vec<u32>,
    /// The process group of its own, `group()`'s: its first stage's id.
    group: Option<u32>,
    streams: [Option<Held>; 3],
    workers: Vec<Worker>,
    captured: Arc<Mutex<Captured>>,
    statuses: Option<Vec<(i64, bool)>>,
    detached: bool,
    /// The plan's `grace`, and which stages were waited for, which a late
    /// `SIGKILL` leaves out.
    grace: Option<std::time::Duration>,
    /// The most that what reads the pipes is waited for once the stages ended: the
    /// plan's `grace` too, or until they close.
    pipes: Option<std::time::Duration>,
    reaped: Arc<Reaped>,
}

/// How many stages of a run were reaped, which the job that waits for them
/// does from the first to the last; whether all were, before it reads what
/// their pipes still hold; and the tasks that wait for that: a task that ended
/// the stages at a cancel, a deadline or an alarm waits until they have ended,
/// not for their pipes, which what they started may keep open. The job alone
/// reaps a stage, and `done` and the waits change under `waiting`'s lock: a
/// task that finds the stages not reaped is in the list before the job takes it.
///
/// The first stage of a group is not reaped as it ends, but when the last that
/// may signal the group lets go of this: the group's number is its, and no other
/// program's while it is not reaped, whether or not a member lives.
#[derive(Default)]
struct Reaped {
    stages: AtomicUsize,
    /// The first stage of a group, once it ended; 0 before, and without a group.
    leader: AtomicU32,
    /// The end of the program took one of the stages, to end it.
    taken: AtomicBool,
    done: AtomicBool,
    waiting: Mutex<Vec<Arc<Wait>>>,
}

impl Reaped {
    /// Those of a run's stages that were not reaped: the id of one that was may
    /// name another process.
    fn left<'a>(&self, pids: &'a [u32]) -> &'a [u32] {
        &pids[self.stages.load(Ordering::Acquire)..]
    }

    /// Whether there is something to tell of how the run ended, to a wait that was
    /// asked for where the program `leaves` or not. Of a child that the end of the
    /// program took there is nothing, or a task would tell of its kill as of a failure
    /// where `exit` is late and the tasks go on (`tasks::goes_on_if_late`): its wait ends
    /// as a cancelled one (`given_nothing`), and who waits for that task hears so.
    fn tells(&self, leaves: bool) -> bool {
        leaves || !self.taken.load(Ordering::Acquire)
    }

    /// The job's, once it reaped every stage.
    fn set(&self) {
        let waiting = {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            self.done.store(true, Ordering::Release);
            std::mem::take(&mut *waiting)
        };
        for wait in waiting {
            Wait::fire(wait, 0);
        }
    }

    /// The task's, after it ended the stages: waits until the job reaped
    /// them, also in a task that is cancelled.
    fn wait(&self) {
        super::tasks::stalls::here(super::tasks::stalls::Point::Kill);
        let wait = Wait::new();
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            if self.done.load(Ordering::Acquire) {
                return;
            }
            waiting.push(wait.clone());
        }
        let _held = super::tasks::holds_clock(|| true);
        wait.block_fully();
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        let leader = *self.leader.get_mut() as i32;
        if leader != 0 {
            // It ended, unless C reaped it, as a handler of `SIGCHLD` that reaps
            // every child does, and the number is another child's by now: that one
            // is not waited for. If it ended too, it is reaped here, as nothing the
            // system says tells it from the first.
            unsafe { libc::waitpid(leader, std::ptr::null_mut(), libc::WNOHANG) };
        }
    }
}

/// What ends the processes of a run: their ids, their group, the plan's
/// grace and which stages were reaped. It is fixed once they started,
/// so a `Process` keeps it beside its lock, which a wait holds.
#[derive(Clone)]
struct Stop {
    pids: Vec<u32>,
    group: Option<u32>,
    grace: Option<std::time::Duration>,
    reaped: Arc<Reaped>,
}

impl Stop {
    fn of(running: &Running) -> Stop {
        Stop { pids: running.pids.clone(), group: running.group, grace: running.grace, reaped: running.reaped.clone() }
    }

    fn now(&self) {
        stop_all(&self.pids, self.group, self.grace, &self.reaped);
    }

    /// What a cancel, a deadline or an alarm does to a wait for the run: it
    /// ends the stages and waits until they have ended, at once after a
    /// kill and after the grace at most, but not for their pipes.
    fn ended(&self) {
        self.now();
        self.reaped.wait();
    }
}

/// Where a child's output goes.
enum Sink {
    Inherit,
    Null,
    Fd(OwnedFd),
}

impl Sink {
    fn stdio(self) -> Stdio {
        match self {
            Sink::Inherit => Stdio::inherit(),
            Sink::Null => Stdio::null(),
            Sink::Fd(fd) => Stdio::from(fd),
        }
    }

    /// The same destination again, for a stream merged into it.
    fn copy(&self, standard: i32) -> std::io::Result<Sink> {
        match self {
            Sink::Inherit => {
                let fd = if standard == 1 {
                    std::io::stdout().as_fd().try_clone_to_owned()
                } else {
                    std::io::stderr().as_fd().try_clone_to_owned()
                };
                fd.map(Sink::Fd)
            }
            Sink::Null => Ok(Sink::Null),
            Sink::Fd(fd) => fd.try_clone().map(Sink::Fd),
        }
    }
}

/// What drains or feeds a child's pipe: a thread, or in a recorded run, and
/// its replay, a task of the runtime its worker drives, whose calls the
/// recording has.
enum Worker {
    Thread(super::tasks::RuntimeThread),
    Task(tokio::task::JoinHandle<()>),
}

impl Worker {
    /// Waits for it to end, or until `until`.
    fn join(self, until: Option<std::time::Instant>) {
        match self {
            Worker::Thread(handle) => {
                if let Some(until) = until {
                    while !handle.is_finished() && std::time::Instant::now() < until {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    if !handle.is_finished() {
                        return;
                    }
                }
                handle.join();
            }
            Worker::Task(handle) => {
                super::http::wait(async move {
                    match until {
                        Some(until) => drop(tokio::time::timeout_at(until.into(), handle).await),
                        None => drop(handle.await),
                    }
                });
            }
        }
    }
}

/// In a recorded run, and its replay, the runtime its worker drives, where
/// the work around children goes.
fn recorded() -> Option<&'static tokio::runtime::Runtime> {
    super::replay::on().then(super::http::runtime)
}

/// A child's pipe as the recorded run's runtime reads it.
fn receiver(runtime: &tokio::runtime::Runtime, pipe: std::io::PipeReader) -> std::io::Result<pipe::Receiver> {
    let _entered = runtime.enter();
    pipe::Receiver::from_owned_fd(pipe.into())
}

/// Copies what a child writes into the captured output and `combined`.
fn collect(mut pipe: std::io::PipeReader, captured: Arc<Mutex<Captured>>, stage: Option<usize>) -> Worker {
    let keep = move |chunk: &[u8]| {
        let mut captured = captured.lock().unwrap_or_else(|e| e.into_inner());
        match stage {
            None => captured.stdout.extend_from_slice(chunk),
            Some(stage) => captured.stderr[stage].extend_from_slice(chunk),
        }
        captured.combined.extend_from_slice(chunk);
    };
    if let Some(runtime) = recorded() {
        let receiver = receiver(runtime, pipe);
        return Worker::Task(runtime.spawn(async move {
            let Ok(mut receiver) = receiver else { return };
            let mut buffer = vec![0; 64 * 1024];
            while let Ok(count) = receiver.read(&mut buffer).await
                && count > 0
            {
                keep(&buffer[..count]);
            }
        }));
    }
    Worker::Thread(super::tasks::spawn_thread(None, move || {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(count) = pipe.read(&mut buffer) {
            if count == 0 {
                break;
            }
            keep(&buffer[..count]);
        }
    }))
}

/// Copies what a child writes into a stream of `std.io`.
fn forward(mut pipe: std::io::PipeReader, target: Held) -> Worker {
    let target = target.source();
    if let Some(runtime) = recorded() {
        let receiver = receiver(runtime, pipe);
        return Worker::Task(runtime.spawn(async move {
            if let Ok(mut receiver) = receiver {
                let mut buffer = vec![0; 64 * 1024];
                while let Ok(count) = receiver.read(&mut buffer).await
                    && count > 0
                {
                    let chunk = buffer[..count].to_vec();
                    match super::http::on_stream(target.clone(), move |s| s.write(&chunk)).await {
                        Ok(()) => {}
                        // The end of the program cut it, and would not cut a flush that
                        // began after.
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return,
                        // One of several streams may still take what it was given.
                        Err(_) => break,
                    }
                }
            }
            let _ = super::http::on_stream(target, |s| s.flush()).await;
        }));
    }
    Worker::Thread(super::tasks::spawn_thread(None, move || {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(count) = pipe.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let chunk = buffer[..count].to_vec();
            if run(target.0, move |s| s.write(&chunk)).is_err() {
                break;
            }
        }
        let _ = run(target.0, |s| s.flush());
    }))
}

/// Feeds a child's input from bytes or a stream of `std.io`, until the child has
/// it all or is gone: one may end before it reads it, and its status is its own.
fn feed(mut pipe: std::io::PipeWriter, input: Input) -> Worker {
    let (bytes, source) = match input {
        Input::Bytes(bytes) => (bytes, None),
        Input::Reader(source) => (Arc::default(), Some(source.source())),
        _ => Default::default(),
    };
    if let Some(runtime) = recorded() {
        let sender = {
            let _entered = runtime.enter();
            pipe::Sender::from_owned_fd(pipe.into())
        };
        return Worker::Task(runtime.spawn(async move {
            let Ok(mut sender) = sender else { return };
            let Some(source) = source else { return drop(sender.write_all(&bytes).await) };
            while let Ok(Some(chunk)) = super::http::on_stream(source.clone(), |s| s.read(64 * 1024)).await {
                if sender.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        }));
    }
    Worker::Thread(super::tasks::spawn_thread(None, move || {
        let Some(source) = source else {
            let _ = quietly(pipe.as_raw_fd(), || pipe.write_all(&bytes));
            return;
        };
        while let Ok(Some(chunk)) = run(source.0, |s| s.read(64 * 1024)) {
            if quietly(pipe.as_raw_fd(), || pipe.write_all(&chunk)).is_err() {
                break;
            }
        }
    }))
}

/// Where output set to `Inherit` goes: the console's stream when the
/// program replaced it. `standard` is 1 for stdout and 2 for stderr; the
/// console numbers its output and error 0 and 1.
fn inherited(standard: usize) -> Output {
    match replaced_console(standard - 1) {
        Some(stream) => Output::Writer(Held(stream)),
        None => Output::Inherit,
    }
}

/// The sink for an output, starting the work that drains it.
fn sink(out: Output, stage: Option<usize>, running: &mut Running, standard: usize) -> std::io::Result<Sink> {
    let out = if matches!(out, Output::Inherit) { inherited(standard) } else { out };
    Ok(match out {
        Output::Inherit => Sink::Inherit,
        Output::Null => Sink::Null,
        Output::File(path) => Sink::Fd(std::fs::File::create(path)?.into()),
        Output::Append(path) => Sink::Fd(std::fs::OpenOptions::new().append(true).create(true).open(path)?.into()),
        Output::Capture => {
            let (reader, writer) = std::io::pipe()?;
            running.workers.push(collect(reader, running.captured.clone(), stage));
            Sink::Fd(writer.into())
        }
        Output::Writer(target) => {
            let (reader, writer) = std::io::pipe()?;
            running.workers.push(forward(reader, target));
            Sink::Fd(writer.into())
        }
        Output::Pipe => {
            let (reader, writer) = std::io::pipe()?;
            running.streams[standard] = Some(Held(reading_end(reader)?));
            Sink::Fd(writer.into())
        }
        Output::Stdout => unreachable!("merged by the caller"),
    })
}

/// Starts every stage of a plan, connected by pipes.
fn spawn(plan: &PlanObject, defaults: Defaults) -> std::io::Result<Running> {
    if super::panics::alone_cannot("starts a process") {
        return Err(std::io::ErrorKind::Other.into());
    }
    let stages = &plan.stages;
    let mut running = Running {
        children: Vec::new(),
        pids: Vec::new(),
        group: None,
        streams: [None, None, None],
        workers: Vec::new(),
        captured: Arc::new(Mutex::new(Captured { stderr: vec![Vec::new(); stages.len()], ..Captured::default() })),
        statuses: None,
        detached: false,
        grace: stages.iter().find_map(|stage| stage.grace),
        pipes: stages.iter().find_map(|stage| stage.grace),
        reaped: Arc::default(),
    };
    // Output written so far reaches the terminal before the children's.
    super::flush_stdout();
    // The child's environment and the `PATH` its program is looked up on,
    // from one hold of the program's copy.
    let environment = super::env::for_child();
    let mut previous: Option<std::io::PipeReader> = None;
    let started = (|| {
        for (index, stage) in stages.iter().enumerate() {
            let last = index + 1 == stages.len();
            let path = child_path(stage, &environment.list);
            let found = located(&stage.program, path.as_deref(), stage.directory.as_deref())?;
            let mut command =
                std::process::Command::new(found.as_deref().map_or(stage.program.as_os_str(), Path::as_os_str));
            command.args(&stage.arguments);
            // Its `argv[0]`, which `ps` shows, stays the name the plan gave.
            command.arg0(stage.invoked.as_ref().unwrap_or(&stage.program));
            // The first stage leads the group, and the others join it.
            if stage.group {
                command.process_group(running.group.map_or(0, |group| group as i32));
            }
            given_environment(&mut command, stage, &environment);
            for (name, value) in &stage.env {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            if let Some(directory) = &stage.directory {
                command.current_dir(directory);
            }
            // Input: the previous stage's output, or the first stage's.
            let stdin = match previous.take() {
                Some(pipe) => Stdio::from(pipe),
                None => {
                    let default = if defaults == Defaults::Inherit { Input::Inherit } else { Input::Null };
                    match stage.stdin.clone().unwrap_or(default) {
                        Input::Inherit => match replaced_console(2) {
                            Some(stream) => {
                                let (reader, writer) = std::io::pipe()?;
                                running.workers.push(feed(writer, Input::Reader(Held(stream))));
                                Stdio::from(reader)
                            }
                            None => Stdio::inherit(),
                        },
                        Input::Null => Stdio::null(),
                        Input::File(path) => Stdio::from(std::fs::File::open(path)?),
                        Input::Pipe => {
                            let (reader, writer) = std::io::pipe()?;
                            running.streams[0] = Some(Held(writing_end(writer)?));
                            Stdio::from(reader)
                        }
                        fed => {
                            let (reader, writer) = std::io::pipe()?;
                            running.workers.push(feed(writer, fed));
                            Stdio::from(reader)
                        }
                    }
                }
            };
            command.stdin(stdin);
            // Output: the next stage's input, or the last stage's.
            let stdout = if last {
                let default = match defaults {
                    Defaults::Inherit => Output::Inherit,
                    Defaults::Quiet => Output::Null,
                    Defaults::Capture => Output::Capture,
                };
                sink(stage.stdout.clone().unwrap_or(default), None, &mut running, 1)?
            } else {
                let (reader, writer) = std::io::pipe()?;
                previous = Some(reader);
                Sink::Fd(writer.into())
            };
            let error = stage.stderr.clone().unwrap_or(match defaults {
                Defaults::Inherit => Output::Inherit,
                Defaults::Quiet => Output::Null,
                Defaults::Capture => Output::Capture,
            });
            let stderr = if stage.merge || matches!(error, Output::Stdout) {
                stdout.copy(1)?
            } else {
                sink(error, Some(index), &mut running, 2)?
            };
            command.stdout(stdout.stdio()).stderr(stderr.stdio());
            let followed = super::debugger::following();
            let authentication = if followed {
                command.env("TONDO_DEBUG", "1");
                Some(super::diagnostics::authenticates(&mut command)?)
            } else {
                None
            };
            if let Some(children) = super::replay::children() {
                command.env("TONDO_RT_RECORD_CHILDREN", children);
            }
            let starting = Starting::begins()?;
            let child = command.spawn()?;
            drop(authentication);
            super::tasks::stalls::here(super::tasks::stalls::Point::Child);
            if stage.group && running.group.is_none() {
                running.group = Some(child.id());
            }
            starting.started(child.id(), running.group);
            let program = stage.program.to_string_lossy();
            if followed {
                super::debugger::child_started(child.id(), &program, None);
            } else if super::debugger::follows_children()
                && let Some(recording) = super::replay::recorded_child(child.id())
            {
                super::debugger::child_started(child.id(), &program, Some(&recording));
            }
            super::diagnostics::PROCESSES_STARTED.add(1);
            running.pids.push(child.id());
            running.children.push(child);
            // `command` drops here, closing this side's copies of the pipes.
        }
        Ok(())
    })();
    if let Err(error) = started {
        kill_all(&running.pids, running.group);
        let _ = finish(&mut running);
        return Err(error);
    }
    Ok(running)
}

/// The `PATH` a stage's program is looked up on: its environment's, from
/// the same copy the child is given.
fn child_path(stage: &Stage, environment: &[(OsString, OsString)]) -> Option<OsString> {
    for (name, value) in stage.env.iter().rev() {
        if name == "PATH" {
            return value.clone();
        }
    }
    if stage.clear_env {
        return None;
    }
    environment.iter().find(|(name, _)| name == "PATH").map(|(_, value)| value.clone())
}

/// What a stage's child is given of the program's environment: none when
/// its plan clears it, the system's as it is when that is the program's
/// copy byte for byte and the stage fixes no variable of its own, and
/// otherwise the copy, on which its own variables are then set.
fn given_environment(command: &mut std::process::Command, stage: &Stage, environment: &super::env::ForChild) {
    if stage.clear_env {
        command.env_clear();
    } else if !environment.inherit || !stage.env.is_empty() {
        command.env_clear();
        command.envs(environment.list.iter().map(|(k, v)| (k, v)));
    }
}

/// What `execvp` looks on when the child's environment has no `PATH`: the
/// C library's own.
#[cfg(target_os = "macos")]
const DEFAULT_PATH: &str = "/usr/bin:/bin";
#[cfg(all(target_os = "linux", target_env = "musl"))]
const DEFAULT_PATH: &str = "/usr/local/bin:/bin:/usr/bin";
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
const DEFAULT_PATH: &str = "/bin:/usr/bin";

/// The file a child runs for `program`, looked up as `execvp` would in the
/// child: a name with a `/` is not looked up; an entry of `path` that is
/// empty, or not absolute, is from the child's `directory`; an entry where
/// nothing it may run is found is passed over; with no `PATH`, the C
/// library's own. Nothing to run is `NotFound`, and only files it may not
/// run `PermissionDenied`, as `execvp` says.
///
/// Given its path, std starts a child with `posix_spawn`; by a name looked
/// up on a `PATH` set for the child, as every start sets its environment,
/// it forks and execs, copying the parent's map of memory, which with the
/// regions' checks took a third of a second on macOS where `posix_spawn`
/// takes a millisecond. `None` starts it by its name as before: one with a
/// `/`, or a file that only `execvp` runs, a script with no `#!` that it
/// hands to the shell.
fn located(program: &OsStr, path: Option<&OsStr>, directory: Option<&Path>) -> std::io::Result<Option<PathBuf>> {
    let program = program.as_bytes();
    if program.is_empty() || program.contains(&b'/') {
        return Ok(None);
    }
    // No file has a NUL in its name, so none is found, as the lookup by
    // paths answered before.
    if program.contains(&0) {
        return Err(ErrorKind::NotFound.into());
    }
    let path = path.map_or(DEFAULT_PATH.as_bytes(), OsStr::as_bytes);
    let mut base: Option<PathBuf> = None;
    let mut buf = Vec::with_capacity(128);
    let mut denied = false;
    for entry in path.split(|&byte| byte == b':') {
        if entry.contains(&0) {
            continue;
        }
        buf.clear();
        if entry.first() == Some(&b'/') {
            buf.extend_from_slice(entry);
        } else {
            let root = match &base {
                Some(root) => root,
                None => {
                    let here = std::env::current_dir()?;
                    let resolved = directory.map_or(here.clone(), |dir| here.join(dir));
                    base.insert(resolved)
                }
            };
            buf.extend_from_slice(root.as_os_str().as_bytes());
            if !entry.is_empty() {
                if buf.last() != Some(&b'/') {
                    buf.push(b'/');
                }
                buf.extend_from_slice(entry);
            }
        }
        if buf.last() != Some(&b'/') {
            buf.push(b'/');
        }
        buf.extend_from_slice(program);
        buf.push(0);
        let cpath = buf.as_ptr().cast();
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::stat(cpath, &mut st) } == 0 {
            if (st.st_mode & libc::S_IFMT) == libc::S_IFREG && unsafe { libc::access(cpath, libc::X_OK) } == 0 {
                return Ok(started_by_path_cstr(&buf));
            }
            denied = true;
        } else if matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
            // As std's `metadata` read both: a file the process may not see.
            denied = true;
        }
    }
    Err(if denied { ErrorKind::PermissionDenied } else { ErrorKind::NotFound }.into())
}

/// The file when the system runs it by itself, as its first bytes say: a
/// `#!` line, or an executable of ELF or Mach-O. Another goes to `execvp`.
fn started_by_path_cstr(nul_path: &[u8]) -> Option<PathBuf> {
    let mut head = [0u8; 4];
    // A signal that comes during a call is no answer of the file's: the
    // call is made again, as std's `File::open` and `read` do.
    let interrupted = || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
    let fd = loop {
        let fd = unsafe { libc::open(nul_path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd >= 0 || !interrupted() {
            break fd;
        }
    };
    let read = if fd >= 0 {
        let mut got = 0usize;
        while got < head.len() {
            let n = unsafe { libc::read(fd, head[got..].as_mut_ptr().cast(), head.len() - got) };
            if n < 0 && interrupted() {
                continue;
            }
            if n <= 0 {
                break;
            }
            got += n as usize;
        }
        unsafe { libc::close(fd) };
        got
    } else {
        0
    };
    let shebang = read >= 2 && head.starts_with(b"#!");
    let binary = read == 4
        && (head == *b"\x7fELF"
            || matches!(
                u32::from_be_bytes(head),
                0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe | 0xcafe_babe | 0xbeba_feca
            ));
    (shebang || binary).then(|| PathBuf::from(OsStr::from_bytes(&nul_path[..nul_path.len() - 1])))
}

/// The children of processes that started and were not reaped, which the end of
/// the program ends, each with its group; and the first of a group until what
/// waits for it all is done, as it is not reaped before.
pub(crate) static LIVE: Mutex<Vec<(u32, Option<u32>)>> = Mutex::new(Vec::new());

/// How many processes the program started are running, unless their lock does
/// not come by `until`.
pub(crate) fn running(until: Option<std::time::Instant>) -> Option<usize> {
    Some(super::tasks::lock_until(&LIVE, until)?.len())
}

/// Ends the processes: at once, or with `grace`, `SIGTERM` first and then
/// `SIGKILL` when it passes, as `docker stop` does. The group gets them
/// whenever there is one, as `reaped` keeps its number, and each stage only
/// while it is not reaped.
fn stop_all(all: &[u32], group: Option<u32>, grace: Option<std::time::Duration>, reaped: &Arc<Reaped>) {
    let pids = reaped.left(all);
    let Some(grace) = grace else { return kill_all(pids, group) };
    match group {
        Some(group) => unsafe {
            kill(-(group as i32), SIGTERM);
        },
        None => pids.iter().for_each(|&pid| unsafe {
            kill(pid as i32, SIGTERM);
        }),
    }
    let (pids, reaped) = (all.to_vec(), reaped.clone());
    let late = move || kill_all(reaped.left(&pids), group);
    match recorded() {
        Some(runtime) => drop(runtime.spawn(async move {
            tokio::time::sleep(grace).await;
            late();
        })),
        None => drop(super::tasks::spawn_thread(None, move || {
            std::thread::sleep(grace);
            late();
        })),
    }
}

/// Ends the processes, and every process of their group when they have
/// one of their own: what they started too.
fn kill_all(pids: &[u32], group: Option<u32>) {
    signal_all(pids, group, |target| unsafe {
        kill(target, SIGKILL);
    });
}

/// Signals each of the processes by `send`, and then their group: a leader
/// signalled after its group could run once more when a child died, reap
/// it and end by itself, as a shell that says `Killed: 9` of its `sleep`
/// and ends with 0.
fn signal_all(pids: &[u32], group: Option<u32>, mut send: impl FnMut(i32)) {
    for &pid in pids {
        send(pid as i32);
    }
    if let Some(group) = group {
        send(-(group as i32));
    }
}

/// Ends the processes still running as a library's runtime stops.
pub(crate) fn cancel_live() {
    cancel(std::mem::take(&mut *LIVE.lock().unwrap_or_else(|e| e.into_inner())));
}

/// The program leaves, on this thread: no process starts from here on. Whether
/// there is one that `end_live` is to end.
pub(crate) fn none_starts() -> bool {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    // The first that leaves, if two do.
    let _ = LEFT.compare_exchange(0, super::tasks::this_thread(), Ordering::Relaxed, Ordering::Relaxed);
    !live.is_empty() || STARTING.load(Ordering::Relaxed) > 0
}

/// After `none_starts`: the processes still running end, and those that a task was
/// starting too. Those let go of with `detach` are not among them.
pub(crate) fn end_live() {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    // The cap of a start that the disk of its program holds.
    let by = std::time::Instant::now() + super::tasks::PANIC_GRACE;
    loop {
        cancel(std::mem::take(&mut *live));
        let left = by.saturating_duration_since(std::time::Instant::now());
        if STARTING.load(Ordering::Relaxed) == 0 || left.is_zero() {
            return;
        }
        live = STARTED.wait_timeout(live, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The thread on which the program leaves, or 0, and how many processes are being
/// started, which `LIVE` does not have yet: written and read with it held.
/// `STARTED` tells of one less.
static LEFT: AtomicUsize = AtomicUsize::new(0);
static STARTING: AtomicUsize = AtomicUsize::new(0);
static STARTED: std::sync::Condvar = std::sync::Condvar::new();

/// Whether who asks is who leaves. A handler of `exit`, which may be C's, may call the
/// program there, and what it waits for is told whole, as the end waits for it: its task
/// stays on this thread, which runs no other. Asked before the job of a wait goes to a
/// thread of the pool.
fn leaves_here() -> bool {
    LEFT.load(Ordering::Relaxed) == super::tasks::this_thread()
}

/// A process being started.
struct Starting;

impl Starting {
    /// None starts once the program leaves, as nothing would end it. The task that asks
    /// stands, and is not told where the tasks go on; who leaves is told.
    fn begins() -> std::io::Result<Starting> {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if LEFT.load(Ordering::Relaxed) == 0 {
            STARTING.fetch_add(1, Ordering::Relaxed);
            return Ok(Starting);
        }
        drop(live);
        if !leaves_here() {
            super::tasks::stands_as_it_ends();
            super::tasks::given_nothing();
        }
        Err(std::io::Error::other("the program is ending"))
    }

    /// It runs. Where the program leaves meanwhile, it ends, and the task that asked
    /// for it stands.
    fn started(self, pid: u32, group: Option<u32>) {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if LEFT.load(Ordering::Relaxed) == 0 {
            live.push((pid, group));
            return;
        }
        // The end may have waited as long as it does.
        kill_all(&[pid], group);
        drop(live);
        // Not counted while it stands, as the end waits for those that start.
        drop(self);
        super::tasks::stands_as_it_ends();
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        let _live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        STARTING.fetch_sub(1, Ordering::Relaxed);
        STARTED.notify_all();
    }
}

fn cancel(live: Vec<(u32, Option<u32>)>) {
    for (pid, group) in live {
        kill_all(&[pid], group);
    }
}

/// Whether the list of the processes comes by `until`.
#[cfg(any(debug_assertions, feature = "heap-checks"))]
pub(crate) fn live_free(until: std::time::Instant) -> bool {
    super::tasks::soon_until(&LIVE, until).is_some()
}

/// Waits for every stage and the work around them; the statuses as
/// `(code, success)`.
fn finish(running: &mut Running) -> Vec<(i64, bool)> {
    if let Some(statuses) = &running.statuses {
        return statuses.clone();
    }
    // The program's side of a piped input closes, so the child sees its end.
    running.streams[0] = None;
    let ends = Stop::of(running);
    let stop = || ends.now();
    let statuses: Vec<(i64, bool)> = running
        .children
        .iter_mut()
        .map(|child| {
            let (pid, leads) = (child.id(), running.group == Some(child.id()));
            let status = exited(child, leads, &stop);
            if leads && status.is_ok() {
                running.reaped.leader.store(pid, Ordering::Relaxed);
            }
            running.reaped.stages.fetch_add(1, Ordering::Release);
            // At once: its number may be another process's from here on, and the
            // output of the stages may take long to end.
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            // Nothing else takes one that was not reaped yet nor let go of.
            if !running.detached && LEFT.load(Ordering::Relaxed) != 0 && !live.iter().any(|&(live, _)| live == pid) {
                running.reaped.taken.store(true, Ordering::Release);
            }
            live.retain(|&(live, _)| live != pid || leads);
            drop(live);
            match status {
                Ok(status) => match (status.code(), status.signal()) {
                    (Some(code), _) => (code as i64, code == 0),
                    (None, Some(signal)) => (128 + signal as i64, false),
                    _ => (1, false),
                },
                Err(_) => (1, false),
            }
        })
        .collect();
    running.reaped.set();
    // With `grace`, descendants that keep the captured output open get
    // that long to finish it.
    let until = running.pipes.map(|most| std::time::Instant::now() + most);
    for worker in running.workers.drain(..) {
        worker.join(until);
    }
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(pid, _)| !running.pids.contains(pid));
    running.statuses = Some(statuses.clone());
    statuses
}

/// Waits for a child to end. In a recorded run, the worker drives its
/// runtime meanwhile, which polls the child's pidfd: what drains the
/// child's pipes runs there. A task cancelled meanwhile `stop`s the child,
/// as `host_cancellable` does elsewhere, and the worker goes on driving
/// what ends it after its grace. The one that `leads` a group is left for
/// `Reaped` to reap.
fn exited(child: &mut Child, leads: bool, stop: &dyn Fn()) -> std::io::Result<ExitStatus> {
    let pid = child.id();
    let mut wait = || match leads {
        true => unreaped(pid, 0).map(|status| status.expect("it waited")),
        false => child.wait(),
    };
    let (Some(runtime), Some(fd)) = (recorded(), pidfd(pid)) else { return wait() };
    let waited = super::http::wait(async move {
        let interest = tokio::io::Interest::READABLE;
        // The pidfd, open until the wait ends.
        if let Ok(fd) = unsafe { tokio::io::unix::AsyncFd::register_with_interest(fd, interest) } {
            let _ = fd.readable().await;
        }
    });
    if waited.is_some() {
        return wait();
    }
    stop();
    loop {
        if let Some(status) = if leads { unreaped(pid, libc::WNOHANG)? } else { child.try_wait()? } {
            return Ok(status);
        }
        super::http::drive(runtime, false, None);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The status of the child `pid` once it ended, which stays to be reaped; none
/// with `WNOHANG` while it runs.
fn unreaped(pid: u32, options: i32) -> std::io::Result<Option<ExitStatus>> {
    let mut ended: libc::siginfo_t = unsafe { std::mem::zeroed() };
    while unsafe { libc::waitid(libc::P_PID, pid, &mut ended, libc::WEXITED | libc::WNOWAIT | options) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    let (which, status) = unsafe { (ended.si_pid(), ended.si_status()) };
    // As `wait` gives it: a code in the second byte, or a signal in the first.
    let status = if ended.si_code == libc::CLD_EXITED { (status & 0xff) << 8 } else { status };
    Ok((which != 0).then(|| ExitStatus::from_raw(status)))
}

/// A program started with `SIGCHLD` ignored, which goes through `exec`, has the
/// system reap its children with no status for it: the signal does what it does
/// by default from here on, as in what the program starts. An executable's own,
/// as the signals of a library's host are the host's.
#[cfg(tondo_staticlib)]
pub(crate) fn children_are_waited_for() {
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_IGN {
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        }
    }
}

/// A descriptor that becomes readable when the child `pid` ends, where a
/// run is recorded: a pidfd, or a kqueue that has only that event; none
/// when the child ended already.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        (fd >= 0).then(|| unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd as i32) })
    }
    #[cfg(target_os = "macos")]
    {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return None;
        }
        let queue = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let mut change: libc::kevent = unsafe { std::mem::zeroed() };
        change.ident = pid as usize;
        change.filter = libc::EVFILT_PROC;
        change.flags = libc::EV_ADD;
        change.fflags = libc::NOTE_EXIT;
        let added = unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        (added == 0).then_some(queue)
    }
}

/// The status of the whole plan: success when every stage succeeds, and
/// the code of the last stage that fails, or of the last. A stage ended by
/// a closed pipe before a later stage succeeded did not fail.
fn overall(statuses: &[(i64, bool)]) -> (i64, bool) {
    let last = statuses.len() - 1;
    let failed = |index: usize, &(code, success): &(i64, bool)| {
        !success && !(index < last && code == 128 + SIGPIPE as i64 && statuses[last].1)
    };
    match statuses.iter().enumerate().rev().find(|(i, s)| failed(*i, s)) {
        Some((_, &(code, _))) => (code, false),
        None => (statuses[last].0, true),
    }
}

/// `ProcessError` statuses.
const NOT_FOUND: i64 = 1;
const PERMISSION_DENIED: i64 = 2;
const INVALID_DATA: i64 = 3;
const FAILED: i64 = 4;
const HOST: i64 = 5;

fn error_status(error: &std::io::Error) -> i64 {
    match error.kind() {
        ErrorKind::NotFound => NOT_FOUND,
        ErrorKind::PermissionDenied => PERMISSION_DENIED,
        _ => HOST,
    }
}

/// The layout of an `ExitStatus` element: its size and where `success` is.
#[derive(Copy, Clone)]
struct StatusLayout {
    size: usize,
    success: usize,
}

/// What a run that ended gave: the status of each stage, and what was
/// captured, which no thread writes any more.
type Ended = (Vec<(i64, bool)>, Option<Arc<Mutex<Captured>>>);

/// What a run gave, on the thread of the host that waited for it to end:
/// nothing captured when `failed_only` and every stage succeeded.
fn ended(running: &mut Running, failed_only: bool) -> Ended {
    let statuses = finish(running);
    let captured = (!failed_only || !overall(&statuses).1).then(|| running.captured.clone());
    (statuses, captured)
}

/// What the task that waited for a run goes on with: nothing where the wait was cut, or
/// where the run has nothing to tell (`Reaped::tells`), and then the task stops as the
/// call returns.
fn told<R>(gave: Option<R>, reaped: &Reaped, leaves: bool) -> Option<R> {
    if gave.is_none() {
        super::panics::start_noted();
    } else if !reaped.tells(leaves) {
        super::tasks::given_nothing();
        return None;
    }
    gave
}

/// Writes a `ProcessOutput` as four words, then the overall status as two:
/// stdout, stderr, combined, statuses, code and success; nothing without
/// `captured`. The task makes its arrays, not the thread that waited.
unsafe fn write_output(
    statuses: &[(i64, bool)],
    captured: Option<Arc<Mutex<Captured>>>,
    layout: StatusLayout,
    out: *mut i64,
) {
    let Some(captured) = captured else { return };
    let captured = captured.lock().unwrap_or_else(|e| e.into_inner());
    let (code, success) = overall(statuses);
    let array = tondo_rt_array_new(layout.size, statuses.len());
    for (index, &(code, success)) in statuses.iter().enumerate() {
        unsafe {
            let at = element(array, layout.size, index);
            *(at as *mut i64) = code;
            *at.add(layout.success) = success as u8;
        }
    }
    let words = [
        byte_array(&captured.stdout) as i64,
        byte_array(&captured.stderr.concat()) as i64,
        byte_array(&captured.combined) as i64,
        array as i64,
        code,
        success as i64,
    ];
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), out, words.len()) };
}

fn plan_ref<'a>(plan: *mut PlanObject) -> &'a PlanObject {
    unsafe { &*plan }
}

/// `run()` (`quiet` 0) and `status()` (1): the overall status into `out`
/// as code and success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_run(plan: *mut PlanObject, quiet: u8, out: *mut i64) -> i64 {
    if super::tasks::refused_if_told() {
        unsafe { std::ptr::write_bytes(out, 0, 2) };
        return 0;
    }
    let defaults = if quiet != 0 { Defaults::Quiet } else { Defaults::Inherit };
    let mut running = match spawn(plan_ref(plan), defaults) {
        Ok(running) => running,
        Err(error) => return error_status(&error),
    };
    let (stop, leaves) = (Stop::of(&running), leaves_here());
    let gave = host_cancellable(move || finish(&mut running), || stop.ended(), false);
    let Some(statuses) = told(gave, &stop.reaped, leaves) else {
        unsafe { std::ptr::write_bytes(out, 0, 2) };
        return 0;
    };
    let (code, success) = overall(&statuses);
    unsafe { std::ptr::copy_nonoverlapping([code, success as i64].as_ptr(), out, 2) };
    0
}

/// `output()` (`check` 0) and `check()` (1): a `ProcessOutput` into `out`
/// (see `write_output`); `check` fails with `Failed` when a stage did. And
/// `run()` (2): the program's streams, and nothing into `out` unless it
/// fails so, with the status of each stage and nothing captured. `text()`
/// (3) and `lines()` (4) are `check()`, then its standard output as text
/// without the new lines at its end, or by lines, into `out`: `InvalidData`
/// when it is not UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_output(
    plan: *mut PlanObject,
    check: u8,
    size: i64,
    success_offset: i64,
    out: *mut i64,
    region: *mut crate::regions::Region,
) -> i64 {
    let layout = StatusLayout { size: size as usize, success: success_offset as usize };
    let run = check == 2;
    if super::tasks::refused_if_told() {
        unsafe { std::ptr::write_bytes(out, 0, 6) };
        return 0;
    }
    let mut running = match spawn(plan_ref(plan), if run { Defaults::Inherit } else { Defaults::Capture }) {
        Ok(running) => running,
        Err(error) => return error_status(&error),
    };
    let (stop, leaves) = (Stop::of(&running), leaves_here());
    unsafe { std::ptr::write_bytes(out, 0, 6) };
    let gave = host_cancellable(move || ended(&mut running, run), || stop.ended(), false);
    let Some((statuses, captured)) = told(gave, &stop.reaped, leaves) else { return 0 };
    let success = overall(&statuses).1;
    if check < 3 || !success {
        unsafe { write_output(&statuses, captured, layout, out) };
        return if check != 0 && !success { FAILED } else { 0 };
    }
    // The text of standard output, and no arrays of the output.
    let Some(captured) = captured else { return INVALID_DATA };
    let captured = captured.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(text) = simdutf8::basic::from_utf8(&captured.stdout) else { return INVALID_DATA };
    let text = text.trim_end_matches(['\n', '\r']);
    unsafe {
        *out = if check == 3 {
            crate::strings::str_in(region, text.as_bytes()) as i64
        } else {
            crate::arrays::texts_array_in(region, || text.lines().map(str::as_bytes)) as i64
        };
    }
    0
}

/// A started process. The job of each wait for it holds a count of it.
#[repr(C)]
pub struct ProcessObject {
    rc: AtomicUsize,
    stop: Stop,
    running: Mutex<Running>,
}

struct Process(*mut ProcessObject);

unsafe impl Send for Process {}

impl Process {
    fn running(&self) -> MutexGuard<'_, Running> {
        unsafe { (*self.0).running.lock().unwrap_or_else(|e| e.into_inner()) }
    }
}

/// `start()`: the process into `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_start(plan: *mut PlanObject, out: *mut *mut ProcessObject) -> i64 {
    crate::status(
        spawn(plan_ref(plan), Defaults::Inherit),
        |error| error_status(&error),
        |running| {
            LIVE_OBJECTS.made();
            let process =
                ProcessObject { rc: AtomicUsize::new(1), stop: Stop::of(&running), running: Mutex::new(running) };
            unsafe { *out = Box::into_raw(Box::new(process)) };
        },
    )
}

/// `stdin()`, `stdout()` and `stderr()` (0, 1, 2): the piped stream, or a
/// closed one when the plan did not pipe it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_stream(process: *mut ProcessObject, which: i64) -> *mut StreamObject {
    let running = Process(process);
    let running = running.running();
    match &running.streams[which as usize] {
        Some(held) => retain(held.0),
        None => super::io::closed_stream(),
    }
}

/// `id()`: the system's id of the last stage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_id(process: *mut ProcessObject) -> i64 {
    unsafe { (*process).stop.pids.last() }.map_or(0, |&pid| pid as i64)
}

/// `Process.signal`: sends the signal of `process.Signal`'s variant `tag`
/// to each stage of the process, and to its whole group when it has one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_signal(process: *mut ProcessObject, tag: i64) {
    if super::panics::alone_cannot("signals a process") {
        return;
    }
    let Some(&signal) = super::signals::SIGNALS.get(tag as usize) else { return };
    let stop = unsafe { &(*process).stop };
    if let Some(group) = stop.group {
        unsafe { libc::kill(-(group as i32), signal) };
    }
    for &pid in &stop.pids {
        unsafe { libc::kill(pid as i32, signal) };
    }
}

/// `process.which(name)`: the file a shell runs for `name`, with the
/// program's `PATH`, in a directory whose path is a text, as the path it
/// gives must be; empty for none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_which(name: *const Str, region: *mut crate::regions::Region) -> *mut Str {
    let name = os(name);
    let runnable = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)
    };
    let found = if name.as_bytes().contains(&b'/') {
        Some(PathBuf::from(&name)).filter(|path| runnable(path))
    } else {
        let path = super::env::path_var();
        path.unwrap_or_default().as_bytes().split(|&b| b == b':').find_map(|directory| {
            let directory = if directory.is_empty() { OsStr::new(".") } else { OsStr::from_bytes(directory) };
            Some(std::path::Path::new(directory).join(&name)).filter(|path| path.to_str().is_some() && runnable(path))
        })
    };
    crate::strings::str_in(region, found.map_or(Vec::new(), |path| path.into_os_string().into_vec()).as_slice())
}

/// `process.signal(pid, signal)`, to a process the program did not start:
/// 0, or 1 when there is none and 2 when the program may not signal it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_process_kill(pid: i64, tag: i64) -> i64 {
    if super::panics::alone_cannot("signals a process") {
        return 1;
    }
    let Some(&signal) = super::signals::SIGNALS.get(tag as usize) else { return 1 };
    let Ok(pid) = i32::try_from(pid) else { return 1 };
    if pid <= 0 || unsafe { libc::kill(pid, signal) } == 0 {
        // To the program itself, the signal arrives while it goes on: a
        // window of `--schedules` (testing 8.10).
        if pid == std::process::id() as i32 {
            crate::tasks::window();
        }
        return (pid <= 0) as i64;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => 2,
        _ => 1,
    }
}

/// Waits for the process, with `cancel` killing it first; a cancelled task
/// ends it too and goes on once its stages have ended, and `give_up` does
/// so at once. The job holds a count of the process until it ends, so a
/// cancelled task may let go of its own. In a recorded run, and its replay,
/// the task does the job itself, so what it gives up ends before, and what
/// something else may still write in its pipes is not waited for.
fn settle<R: Send + 'static>(
    process: *mut ProcessObject,
    cancel: bool,
    give_up: bool,
    then: impl FnOnce(&mut Running) -> R + Send + 'static,
) -> Option<R> {
    let stop = unsafe { (*process).stop.clone() };
    let given_up = give_up && super::replay::on();
    if cancel || given_up {
        stop.now();
    }
    unsafe { (*process).rc.fetch_add(1, Ordering::Relaxed) };
    let held = Process(process);
    host_cancellable(
        move || {
            let mut running = held.running();
            if given_up {
                running.pipes = Some(std::time::Duration::ZERO);
            }
            let value = then(&mut running);
            drop(running);
            unsafe { let_go(held.0) };
            value
        },
        move || stop.ended(),
        give_up,
    )
}

/// `wait()` and `cancel()` (`cancel` 1): the overall status into `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_wait(process: *mut ProcessObject, cancel: u8, out: *mut i64) -> i64 {
    if super::panics::alone_cannot("waits") {
        unsafe { std::ptr::write_bytes(out, 0, 2) };
        return 0;
    }
    let (reaped, leaves) = (unsafe { &(*process).stop.reaped }, leaves_here());
    let Some(statuses) = told(settle(process, cancel != 0, false, finish), reaped, leaves) else {
        unsafe { std::ptr::write_bytes(out, 0, 2) };
        return 0;
    };
    let (code, success) = overall(&statuses);
    unsafe { std::ptr::copy_nonoverlapping([code, success as i64].as_ptr(), out, 2) };
    0
}

/// `Process.output()` and `check()`, like `tondo_rt_process_output`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_collect(
    process: *mut ProcessObject,
    check: u8,
    size: i64,
    success_offset: i64,
    out: *mut i64,
) -> i64 {
    let layout = StatusLayout { size: size as usize, success: success_offset as usize };
    unsafe { std::ptr::write_bytes(out, 0, 6) };
    if super::panics::alone_cannot("waits") {
        return 0;
    }
    let (reaped, leaves) = (unsafe { &(*process).stop.reaped }, leaves_here());
    let gave = settle(process, false, false, |running| ended(running, false));
    let Some((statuses, captured)) = told(gave, reaped, leaves) else { return 0 };
    unsafe { write_output(&statuses, captured, layout, out) };
    if check != 0 && !overall(&statuses).1 { FAILED } else { 0 }
}

/// `detach()`: the processes run on; a thread of their own reaps them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_detach(process: *mut ProcessObject) {
    if super::panics::alone_cannot("lets go of a process") {
        return;
    }
    let process = Process(process);
    let mut running = process.running();
    if running.statuses.is_some() {
        return;
    }
    running.detached = true;
    let mut gone = Running {
        children: std::mem::take(&mut running.children),
        pids: running.pids.clone(),
        group: running.group,
        streams: [running.streams[0].take(), running.streams[1].take(), running.streams[2].take()],
        workers: std::mem::take(&mut running.workers),
        captured: running.captured.clone(),
        statuses: None,
        detached: true,
        grace: running.grace,
        pipes: running.pipes,
        reaped: running.reaped.clone(),
    };
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(pid, _)| !gone.pids.contains(pid));
    // The program's side of a piped input closes first.
    drop(std::mem::take(&mut gone.streams));
    match recorded() {
        // A recorded run waits for each child as it ends, on its worker.
        Some(runtime) => {
            for child in std::mem::take(&mut gone.children) {
                let fd = pidfd(child.id());
                let mut child = child;
                let _entered = runtime.enter();
                let ready = fd.map(|fd| unsafe {
                    tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
                });
                drop(runtime.spawn(async move {
                    if let Some(Ok(ready)) = &ready {
                        let _ = ready.readable().await;
                    }
                    let _ = child.wait();
                }));
            }
        }
        None => drop(super::tasks::spawn_thread(None, move || {
            for child in &mut gone.children {
                let _ = child.wait();
            }
            for worker in gone.workers.drain(..) {
                worker.join(None);
            }
        })),
    }
}

/// Releases a `Process`: the last reference closes its input and waits for
/// it, unless it was detached. Dropped by a panic's unwinding, or in a task
/// whose wait for it is cut, it ends the stages and waits for them, not for
/// their pipes, and the job lets go of the process (19.2 of the library). A
/// task whose wait was cut stops there, as after the release of a `Join`
/// (`join::finish_owned`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_release(process: *mut ProcessObject) {
    if process.is_null() {
        return;
    }
    unsafe {
        if (*process).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if Process(process).running().detached {
            drop(Box::from_raw(process));
            LIVE_OBJECTS.gone();
            return;
        }
        // A collection waits for nothing: the process's input closes, and
        // its end is waited for, once it is over.
        if crate::cycles::collecting_here() {
            (*process).rc.store(1, Ordering::Relaxed);
            let held = Process(process);
            crate::cycles::apart(true, move || {
                let held = held;
                super::io::host(true, move || {
                    let held = held;
                    let_go(held.0)
                })
            });
            return;
        }
        // Waited for already, it leaves no wait for a cancel to cut.
        if Process(process).running().statuses.is_some() {
            (*process).rc.store(1, Ordering::Relaxed);
            return let_go(process);
        }
        // An operation that panics lets go of what it was given before the
        // way of the panic begins, which is a drop by the panic too.
        let dropped = super::panics::cleaning_up() || super::panics::unwinds();
        // No count is left, and no job runs: `settle` gives its job the
        // only one, whose end lets go of the process.
        let (reaped, leaves) = ((*process).stop.reaped.clone(), leaves_here());
        let gave = settle(process, false, dropped, finish);
        if dropped {
            return;
        }
        // In a recorded run the job waits in the task itself, and gives what
        // it has after a cut too.
        if told(gave, &reaped, leaves).is_some() && super::replay::on() && super::tasks::cancelled() {
            super::panics::start_noted();
        }
    }
}

/// Lets go of a count of a `Process` that a job held: the last waits for
/// it, unless it was detached, and frees it.
unsafe fn let_go(process: *mut ProcessObject) {
    unsafe {
        if (*process).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        let mut running = (*process).running.lock().unwrap_or_else(|e| e.into_inner());
        if !running.detached {
            finish(&mut running);
        }
        drop(running);
        drop(Box::from_raw(process));
        LIVE_OBJECTS.gone();
    }
}

/// `ProcessOutput.text()`: the stdout as UTF-8 into `out`, or `InvalidData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_text(
    bytes: *mut ArrayHeader,
    out: *mut *mut Str,
    region: *mut crate::regions::Region,
) -> i64 {
    let text = simdutf8::basic::from_utf8(unsafe { array_items::<u8>(bytes) });
    crate::status(text, |_| INVALID_DATA, |text| unsafe { *out = crate::strings::str_in(region, text.as_bytes()) })
}

/// `process.exit(code)`: delivers the console's output and ends the program.
/// `exec()`: the program becomes the command's, with its environment,
/// directory and redirections to files; it returns only when it cannot,
/// with a `ProcessError` status. A body being copied over a file is whole
/// before (`server::NoCopies`): a cancel ends that wait, as a signal's, and
/// the program goes on to its cleanups rather than to the command.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_process_exec(plan: *mut PlanObject, _out: *mut i64) -> i64 {
    if super::panics::alone_cannot("starts a process") || super::tasks::refused() {
        return HOST;
    }
    let Some(stage) = plan_ref(plan).stages.first() else { return HOST };
    let mut command = std::process::Command::new(&stage.program);
    command.args(&stage.arguments);
    if let Some(invoked) = &stage.invoked {
        command.arg0(invoked);
    }
    if stage.group {
        command.process_group(0);
    }
    given_environment(&mut command, stage, &super::env::for_child());
    for (name, value) in &stage.env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    if let Some(directory) = &stage.directory {
        command.current_dir(directory);
    }
    // Only what outlives this program: the terminal, nothing, or a file.
    let file = |path: &PathBuf, append: bool| {
        std::fs::OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(path)
    };
    let opened = (|| {
        match &stage.stdin {
            None | Some(Input::Inherit) => {}
            Some(Input::Null) => _ = command.stdin(Stdio::null()),
            Some(Input::File(path)) => _ = command.stdin(Stdio::from(std::fs::File::open(path)?)),
            Some(_) => return Err(std::io::Error::from(ErrorKind::InvalidData)),
        }
        for (output, standard) in [(&stage.stdout, 1), (&stage.stderr, 2)] {
            let stdio = match output {
                None | Some(Output::Inherit) => continue,
                Some(Output::Null) => Stdio::null(),
                Some(Output::File(path)) => Stdio::from(file(path, false)?),
                Some(Output::Append(path)) => Stdio::from(file(path, true)?),
                Some(_) => return Err(std::io::Error::from(ErrorKind::InvalidData)),
            };
            if standard == 1 {
                command.stdout(stdio);
            } else {
                command.stderr(stdio);
            }
        }
        Ok(())
    })();
    if let Err(error) = opened {
        return error_status(&error);
    }
    let none = super::server::NoCopies::begin();
    if !none.wait() {
        super::panics::start_noted();
        return HOST;
    }
    // After the wait, in which other tasks may print.
    let _ = super::console::told(super::io::flushed());
    // The program that takes the process's place finds the terminal as this
    // one did; when it cannot start, this one goes on with it taken again.
    error_status(&super::terminal::around(|| {
        let before = Before::of(stage);
        let error = command.exec();
        let Err((what, why)) = before.put_back() else { return error };
        // Changed as it is, the program is not told that all that happened is
        // that the command is not there; and `Host` says nothing of either.
        let said = format!("error: exec: {error}; the program's {what} could not be put back: {why}\n");
        super::console::tell(said.as_bytes());
        ErrorKind::Other.into()
    }))
}

/// What `Command::exec` sets on this process, and on the thread that calls it,
/// before it starts the program, to put back when it cannot. What cannot be
/// kept refuses no command: why is said if the command fails.
struct Before {
    /// Those of the standard streams that the command redirects; none for one
    /// that was closed.
    streams: Vec<(i32, std::io::Result<Option<OwnedFd>>)>,
    /// The directory and its path, when the command has one of its own.
    directory: Option<(std::io::Result<OwnedFd>, Option<PathBuf>)>,
    group: Option<libc::pid_t>,
    /// What SIGPIPE does, which the command has by default.
    pipe: libc::sigaction,
    /// The thread's blocked signals, which the command has none of.
    blocked: libc::sigset_t,
}

impl Before {
    fn of(stage: &Stage) -> Before {
        let redirected = [
            !matches!(stage.stdin, None | Some(Input::Inherit)),
            !matches!(stage.stdout, None | Some(Output::Inherit)),
            !matches!(stage.stderr, None | Some(Output::Inherit)),
        ];
        let copy = |fd| match unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) } {
            -1 => match std::io::Error::last_os_error() {
                closed if closed.raw_os_error() == Some(libc::EBADF) => Ok(None),
                error => Err(error),
            },
            copy => Ok(Some(unsafe { OwnedFd::from_raw_fd(copy) })),
        };
        let streams = (0..3).filter(|&fd| redirected[fd as usize]).map(|fd| (fd, copy(fd))).collect();
        let directory = stage.directory.is_some().then(|| (here(), std::env::current_dir().ok()));
        let group = stage.group.then(|| unsafe { libc::getpgrp() });
        unsafe {
            let (mut pipe, mut blocked) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut pipe);
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut blocked);
            Before { streams, directory, group, pipe, blocked }
        }
    }

    /// Puts everything back, or all but what could not be, and says the first
    /// of that and why.
    fn put_back(self) -> Result<(), (&'static str, std::io::Error)> {
        let call = |call: &dyn Fn() -> i32| {
            while call() == -1 {
                let error = std::io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EBUSY)) {
                    return Err(error);
                }
            }
            Ok(())
        };
        let mut outcome = Ok(());
        let mut put = |what, done: std::io::Result<()>| {
            if let (Ok(()), Err(error)) = (&outcome, done) {
                outcome = Err((what, error));
            }
        };
        unsafe {
            // First, as another task may be writing to who left.
            libc::sigaction(libc::SIGPIPE, &self.pipe, std::ptr::null_mut());
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.blocked, std::ptr::null_mut());
            for (fd, kept) in self.streams {
                let what = ["standard input", "standard output", "standard error"][fd as usize];
                match kept {
                    Ok(Some(kept)) => put(what, call(&|| libc::dup2(kept.as_raw_fd(), fd))),
                    // Not there when the command failed before this one.
                    Ok(None) => _ = libc::close(fd),
                    Err(error) => put(what, Err(error)),
                }
            }
            match self.directory {
                Some((Ok(kept), _)) => put("directory", call(&|| libc::fchdir(kept.as_raw_fd()))),
                // The command may have failed before it changed it. One with no
                // path, as one deleted has none, is the same while it has none.
                Some((Err(error), path)) if path != std::env::current_dir().ok() => put("directory", Err(error)),
                _ => {}
            }
            // The leader of a session keeps its own, and may not even ask for it.
            if let Some(group) = self.group.filter(|&group| group != libc::getpgrp()) {
                put("process group", call(&|| libc::setpgid(0, group)));
            }
        }
        outcome
    }
}

/// The program's directory, to come back to. Linux needs no permission to read
/// it for that; without the one to enter it nothing opens it.
fn here() -> std::io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let access = libc::O_PATH;
    #[cfg(not(target_os = "linux"))]
    let access = libc::O_RDONLY;
    match unsafe { libc::open(c".".as_ptr(), access | libc::O_DIRECTORY | libc::O_CLOEXEC) } {
        -1 => Err(std::io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_process_exit(code: i64) -> ! {
    super::tasks::out_of_tondo(super::terminal::give_back);
    super::console::finish_the_programs();
    super::tasks::leave(code as i32, super::tasks::Leaves::AsTheyAre)
}

/// A `ProcessError` in words, with the code of `Failed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sb_process_error(b: *mut super::Builder, tag: i64, code: i64) {
    let text = match tag {
        0 => "not found".to_string(),
        1 => "permission denied".to_string(),
        2 => "invalid data".to_string(),
        3 => format!("exited with code {code}"),
        // `InvalidCommand`, whose text is what `code` points to.
        5 => {
            let text = code as *const Str;
            String::from_utf8_lossy(unsafe { str_bytes(&text) }).into_owned()
        }
        _ => "host".to_string(),
    };
    unsafe { (*b).extend(text.as_bytes()) }
}

// ---------------------------------------------------------------------------
// The program's ends of a started process's pipes
// ---------------------------------------------------------------------------

/// The stream of the end of an output pipe the program reads: on the
/// workers' poller, where a read that would wait leaves its task, so that a
/// deadline or a cancel ends the wait and what the child writes stays in the
/// pipe for the next read; on a thread of the pool where nothing polls.
fn reading_end(reader: std::io::PipeReader) -> std::io::Result<*mut StreamObject> {
    if super::poll::started().is_none() {
        return Ok(stream(Box::new(reader), Mode::Long, false));
    }
    // Ours alone: the child's end is another open file description, which
    // stays as it was.
    let pipe = mio::unix::pipe::Receiver::from(OwnedFd::from(reader));
    pipe.set_nonblocking(true)?;
    let pipe = Registered::with(pipe, mio::Interest::READABLE)?;
    Ok(stream(Box::new(PipeIn { pipe, waiting: false }), Mode::Ready, false))
}

/// The stream of the end of an input pipe the program writes, as
/// `reading_end`; see `PipeOut`.
fn writing_end(writer: std::io::PipeWriter) -> std::io::Result<*mut StreamObject> {
    if super::poll::started().is_none() {
        return Ok(stream(Box::new(writer), Mode::Long, false));
    }
    let pipe = mio::unix::pipe::Sender::from(OwnedFd::from(writer));
    pipe.set_nonblocking(true)?;
    let pipe = Registered::with(pipe, mio::Interest::WRITABLE)?;
    let outgoing = Arc::new(Outgoing { pipe, unsent: Mutex::new(Unsent::default()) });
    let weak = Arc::downgrade(&outgoing);
    outgoing.pipe.on_writable(Arc::new(move || {
        if let Some(outgoing) = weak.upgrade() {
            outgoing.writable();
        }
    }));
    let input = stream(Box::new(PipeOut { outgoing, waiting: false }), Mode::Ready, false);
    unsafe { (*input).child_input = true };
    Ok(input)
}

/// The end of a child's output pipe that the program reads.
struct PipeIn {
    pipe: Registered<mio::unix::pipe::Receiver>,
    waiting: bool,
}

impl super::io::Host for PipeIn {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self.pipe.attempt(Direction::Read, |pipe| (&*pipe).read(buffer)) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => Err(super::net::would_block(&mut self.waiting)),
            read => read,
        }
    }

    fn blocked(&mut self) -> Option<Ready> {
        std::mem::take(&mut self.waiting).then(|| Ready::Socket(self.pipe.ready(Direction::Read)))
    }
}

/// The end of a child's input pipe that the program writes. What the pipe
/// does not take at once waits here, as a socket's bytes do, and goes when
/// the pipe takes more: at the next write or flush, or at the poller's
/// event, also once the stream is gone, after which the pipe closes. A
/// write that finds bytes still waiting waits for the pipe itself.
struct PipeOut {
    outgoing: Arc<Outgoing>,
    waiting: bool,
}

struct Outgoing {
    pipe: Registered<mio::unix::pipe::Sender>,
    unsent: Mutex<Unsent>,
}

#[derive(Default)]
struct Unsent {
    bytes: Vec<u8>,
    /// Sending failed, as to a child that is gone: every write after says
    /// so.
    failed: Option<ErrorKind>,
    /// The stream let go of the pipe with bytes to send: the pipe closes
    /// after them, and is held until then.
    keep: Option<Arc<Outgoing>>,
}

impl Outgoing {
    /// How much of `data` the pipe takes now.
    fn send(&self, data: &[u8]) -> std::io::Result<usize> {
        let mut sent = 0;
        while sent < data.len() {
            let left = &data[sent..];
            match self.pipe.attempt(Direction::Write, |pipe| quietly(pipe.as_raw_fd(), || (&*pipe).write(left))) {
                Ok(count) => sent += count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(sent)
    }

    /// Sends what waits while the pipe takes it.
    fn push(&self, unsent: &mut Unsent) -> std::io::Result<()> {
        if let Some(kind) = unsent.failed {
            return Err(kind.into());
        }
        match self.send(&unsent.bytes) {
            Ok(sent) => {
                unsent.bytes.drain(..sent);
                Ok(())
            }
            Err(error) => {
                unsent.bytes.clear();
                unsent.failed = Some(error.kind());
                Err(error)
            }
        }
    }

    /// When the pipe can take more: sends what waits, and closes a pipe
    /// whose stream went once nothing does.
    fn writable(&self) {
        let mut unsent = self.unsent.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.push(&mut unsent);
        if unsent.keep.is_some() && (unsent.bytes.is_empty() || unsent.failed.is_some()) {
            let keep = unsent.keep.take();
            drop(unsent);
            drop(keep);
        }
    }
}

impl super::io::Host for PipeOut {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        let mut unsent = self.outgoing.unsent.lock().unwrap_or_else(|e| e.into_inner());
        self.outgoing.push(&mut unsent)?;
        if !unsent.bytes.is_empty() {
            return Err(super::net::would_block(&mut self.waiting));
        }
        match self.outgoing.send(data) {
            Ok(sent) => {
                unsent.bytes.extend_from_slice(&data[sent..]);
                Ok(())
            }
            Err(error) => {
                unsent.failed = Some(error.kind());
                Err(error)
            }
        }
    }

    /// Waits until the pipe took everything.
    fn flush(&mut self) -> std::io::Result<()> {
        let mut unsent = self.outgoing.unsent.lock().unwrap_or_else(|e| e.into_inner());
        self.outgoing.push(&mut unsent)?;
        if unsent.bytes.is_empty() {
            return Ok(());
        }
        Err(super::net::would_block(&mut self.waiting))
    }

    fn blocked(&mut self) -> Option<Ready> {
        std::mem::take(&mut self.waiting).then(|| Ready::Socket(self.outgoing.pipe.ready(Direction::Write)))
    }
}

impl Drop for PipeOut {
    fn drop(&mut self) {
        let mut unsent = self.outgoing.unsent.lock().unwrap_or_else(|e| e.into_inner());
        if !unsent.bytes.is_empty() && unsent.failed.is_none() {
            unsent.keep = Some(self.outgoing.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that `exec` cannot start leaves this process its streams, one
    /// of them closed, its directory, its group, what SIGPIPE does and what its
    /// thread blocks. Alone, as they are the whole process's.
    #[test]
    fn an_exec_that_fails_leaves_the_process_as_it_was() {
        const NAME: &str = "process::tests::an_exec_that_fails_leaves_the_process_as_it_was";
        if !crate::passes_alone(NAME, None) {
            return;
        }
        let state = || unsafe {
            let of = |fd| {
                let mut stat: libc::stat = std::mem::zeroed();
                (libc::fstat(fd, &mut stat) == 0).then_some((stat.st_dev, stat.st_ino))
            };
            let (mut pipe, mut blocked): (libc::sigaction, libc::sigset_t) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut pipe);
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut blocked);
            let signals = (pipe.sa_sigaction, libc::sigismember(&blocked, libc::SIGUSR2));
            ([of(0), of(1), of(2)], std::env::current_dir().unwrap(), libc::getpgrp(), signals)
        };
        let stage = Stage {
            program: "/no-such-program".into(),
            arguments: Vec::new(),
            directory: Some("/".into()),
            clear_env: false,
            env: Vec::new(),
            stdin: Some(Input::Null),
            stdout: Some(Output::File("/dev/null".into())),
            stderr: Some(Output::Null),
            merge: false,
            group: true,
            grace: None,
            invoked: None,
        };
        let before = unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            let mut usr2: libc::sigset_t = std::mem::zeroed();
            libc::sigaddset(&mut usr2, libc::SIGUSR2);
            libc::pthread_sigmask(libc::SIG_BLOCK, &usr2, std::ptr::null_mut());
            libc::close(0);
            state()
        };
        let plan = plan(vec![stage.clone()]);
        let status = unsafe { tondo_rt_process_exec(plan, std::ptr::null_mut()) };
        let after = state();
        assert_eq!(status, error_status(&ErrorKind::NotFound.into()));
        assert_eq!(after, before);

        // One that cannot be put back is said, and the others are: with no
        // descriptor allowed, none can be made again.
        let stage = Stage { stdin: None, ..stage };
        let kept = Before::of(&stage);
        std::env::set_current_dir("/").unwrap();
        let outcome = unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
            let none = libc::rlimit { rlim_cur: 0, ..limit };
            libc::setrlimit(libc::RLIMIT_NOFILE, &none);
            let outcome = kept.put_back();
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            outcome
        };
        assert_eq!(outcome.unwrap_err().0, "standard output");
        assert_eq!(state(), before);
    }

    /// The leader of a session, as a service of systemd is, cannot have a group
    /// of its own again: `exec` changes none, and says why it failed.
    #[test]
    fn an_exec_that_fails_in_the_leader_of_a_session_says_why() {
        const NAME: &str = "process::tests::an_exec_that_fails_in_the_leader_of_a_session_says_why";
        if !crate::passes_alone(NAME, None) {
            return;
        }
        assert_ne!(unsafe { libc::setsid() }, -1);
        let stage = Stage {
            program: "/no-such-program".into(),
            arguments: Vec::new(),
            directory: None,
            clear_env: false,
            env: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            merge: false,
            group: true,
            grace: None,
            invoked: None,
        };
        let status = unsafe { tondo_rt_process_exec(plan(vec![stage]), std::ptr::null_mut()) };
        assert_ne!(status, HOST);
        assert_eq!(unsafe { libc::getpgrp() }, std::process::id() as i32);
    }

    /// A directory that the program may not enter, as root's is for who `sudo -u`
    /// makes it, refuses no command. One that fails says that the program is not
    /// there any more, and only when it is not.
    #[test]
    fn a_directory_that_may_not_be_entered_refuses_no_exec() {
        const NAME: &str = "process::tests::a_directory_that_may_not_be_entered_refuses_no_exec";
        if !crate::passes_alone(NAME, None) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let shut = std::env::temp_dir().join(format!("tondo-shut-{}", std::process::id()));
        std::fs::create_dir(&shut).unwrap();
        std::env::set_current_dir(&shut).unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let root = unsafe { libc::geteuid() } == 0;
        if root {
            // Who may enter any is made one who may not.
            assert_eq!(unsafe { libc::seteuid(65534) }, 0);
        }
        let stage = |directory: &str| Stage {
            program: "/no-such-program".into(),
            arguments: Vec::new(),
            directory: Some(directory.into()),
            clear_env: false,
            env: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            merge: false,
            group: false,
            grace: None,
            invoked: None,
        };
        let unchanged = Before::of(&stage("/no-such-directory")).put_back();
        let changed = Before::of(&stage("/"));
        std::env::set_current_dir("/").unwrap();
        let changed = changed.put_back();
        if root {
            unsafe { libc::seteuid(0) };
        }
        std::fs::remove_dir(&shut).unwrap();
        assert!(unchanged.is_ok(), "{unchanged:?}");
        let (what, why) = changed.unwrap_err();
        assert_eq!((what, why.raw_os_error()), ("directory", Some(libc::EACCES)));
    }
    use std::collections::BTreeMap;
    use std::ffi::CString;

    /// Each process is signalled before its group, so that no leader runs
    /// on after its children die.
    #[test]
    fn each_process_is_signalled_before_its_group() {
        let mut sent = Vec::new();
        signal_all(&[7, 8], Some(7), |target| sent.push(target));
        assert_eq!(sent, [7, 8, -7]);
        sent.clear();
        signal_all(&[7], None, |target| sent.push(target));
        assert_eq!(sent, [7]);
    }

    fn until(what: &str, came: impl Fn() -> bool) {
        let since = std::time::Instant::now();
        while !came() {
            assert!(since.elapsed() < std::time::Duration::from_secs(60), "{what}");
            std::thread::yield_now();
        }
    }

    /// A stop names no stage that was reaped, while a later one goes on: its id
    /// may be another process's by then.
    #[test]
    fn a_stop_leaves_out_each_stage_that_was_reaped() {
        let stage = |program: &str, arguments: &[&str]| Stage {
            program: program.into(),
            arguments: arguments.iter().map(Into::into).collect(),
            directory: None,
            clear_env: false,
            env: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            merge: false,
            group: false,
            grace: None,
            invoked: None,
        };
        let plan = plan(vec![stage("true", &[]), stage("sleep", &["1000"])]);
        let mut running = spawn(plan_ref(plan), Defaults::Quiet).unwrap();
        unsafe { tondo_rt_process_plan_release(plan) };
        let ends = Stop::of(&running);
        let waits = std::thread::spawn(move || finish(&mut running));
        // The job takes a stage out of the list once it reaped it.
        until("the first stage to be reaped", || !LIVE.lock().unwrap().iter().any(|&(pid, _)| pid == ends.pids[0]));
        let named = ends.reaped.left(&ends.pids).to_vec();
        ends.now();
        assert_eq!(waits.join().unwrap(), [(0, true), (137, false)]);
        assert_eq!(named, ends.pids[1..]);
        assert!(ends.reaped.left(&ends.pids).is_empty());
    }

    /// A group's number stays its own, though no member lives, while what stops
    /// it may still signal it, and no longer.
    #[test]
    fn a_groups_number_is_kept_while_it_may_be_signalled() {
        let stage = Stage {
            program: "sleep".into(),
            arguments: vec!["1000".into()],
            directory: None,
            clear_env: false,
            env: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            merge: false,
            group: true,
            grace: Some(std::time::Duration::from_millis(20)),
            invoked: None,
        };
        let plan = plan(vec![stage]);
        let mut running = spawn(plan_ref(plan), Defaults::Quiet).unwrap();
        unsafe { tondo_rt_process_plan_release(plan) };
        let ends = Stop::of(&running);
        let group = ends.group.unwrap() as i32;
        // macOS says it may not signal a group whose members all ended.
        let free = || {
            let sent = unsafe { kill(-group, 0) };
            sent < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        };
        ends.now();
        assert_eq!(finish(&mut running), [(143, false)]);
        drop(running);
        assert!(!free(), "the group's number is another's to take");
        drop(ends);
        // The kill at the end of the grace is the last that may signal it.
        until("the group to be let go of", free);
    }

    /// C may reap the first stage of a group itself, and its number be another
    /// child's before the run lets go of it: that child is not waited for.
    #[test]
    fn a_groups_end_waits_for_no_other_child() {
        let mut other = std::process::Command::new("sleep").arg("20").spawn().unwrap();
        let group = Reaped::default();
        group.leader.store(other.id(), Ordering::Relaxed);
        drop(group);
        let runs = other.try_wait();
        let _ = other.kill();
        let _ = other.wait();
        assert!(matches!(runs, Ok(None)), "{runs:?}");
    }

    const ENVIRONMENT_TEST: &[&str] = &[
        "--exact",
        "process::tests::a_child_gets_the_programs_copy_whatever_the_system_does",
        "--test-threads",
        "1",
        "--nocapture",
    ];
    /// What makes the test, run again, print its environment: a pattern of
    /// tests to skip that skips none, given as an argument, as nothing on
    /// the way to the child may change its name or its environment.
    const PRINT_ENVIRONMENT: [&str; 2] = ["--skip", "tondo-test-print-environment"];

    /// Whether the arguments, the program's name first, ask to print the
    /// environment: the pair of `PRINT_ENVIRONMENT` after the name, which a
    /// launcher may write as it likes.
    fn printing(arguments: impl Iterator<Item = OsString>) -> bool {
        let arguments: Vec<OsString> = arguments.skip(1).collect();
        arguments.windows(2).any(|pair| pair[0] == PRINT_ENVIRONMENT[0] && pair[1] == PRINT_ENVIRONMENT[1])
    }

    /// NUL separates whole entries even when a value contains a newline.
    /// Frame them with NULs to leave the test runner's output outside,
    /// and write them all before it writes anything more.
    fn print_environment(out: &mut impl Write) {
        out.write_all(&[0]).unwrap();
        for (name, value) in std::env::vars_os() {
            out.write_all(name.as_bytes()).unwrap();
            out.write_all(b"=").unwrap();
            out.write_all(value.as_bytes()).unwrap();
            out.write_all(&[0]).unwrap();
        }
        out.flush().unwrap();
    }

    /// The environment's entries in what `print_environment` wrote.
    fn entries(printed: &[u8]) -> BTreeMap<Vec<u8>, Vec<u8>> {
        let mut entries = printed.split(|&b| b == 0);
        entries.next();
        assert!(entries.next_back().is_some(), "the child printed no environment");
        entries
            .map(|entry| {
                let at = entry.iter().skip(1).position(|&b| b == b'=').expect("a name=value entry") + 1;
                (entry[..at].to_vec(), entry[at + 1..].to_vec())
            })
            .collect()
    }

    /// The marker is the option pair after the program's name, and nothing
    /// else: not the name, which a launcher may rewrite, nor the pattern
    /// alone.
    #[test]
    fn the_environment_is_printed_for_the_pair_after_the_name() {
        let given = |arguments: &[&str]| printing(arguments.iter().map(OsString::from));
        let [skip, marker] = PRINT_ENVIRONMENT;
        assert!(given(&["test", "--exact", "name", skip, marker]));
        assert!(given(&["test", skip, marker, "--nocapture"]));
        assert!(!given(&[marker, "--exact", "name"]));
        assert!(!given(&[skip, marker]));
        assert!(!given(&["test", marker]));
        assert!(!given(&["test", marker, skip]));
    }

    /// The printer flushes what it wrote: the test runner writes to the
    /// same output as it returns, and an entry it holds back would come
    /// after that, or never.
    #[test]
    fn the_environment_printer_shows_its_last_entry() {
        /// Bytes that show only once flushed.
        #[derive(Default)]
        struct Held {
            shown: Vec<u8>,
            held: Vec<u8>,
        }
        impl Write for Held {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.held.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.shown.append(&mut self.held);
                Ok(())
            }
        }
        let mut out = Held::default();
        print_environment(&mut out);
        assert!(out.held.is_empty() && out.shown.ends_with(&[0]), "the printer left its last entry unshown");
        // Other tests may change the environment meanwhile: the entries are
        // read whole, whatever they are.
        entries(&out.shown);
    }

    /// What a child started now prints of its environment, given it as a
    /// stage that fixes nothing is.
    fn childs_environment() -> BTreeMap<Vec<u8>, Vec<u8>> {
        let stage = Stage {
            program: std::env::current_exe().unwrap().into_os_string(),
            arguments: Vec::new(),
            directory: None,
            clear_env: false,
            env: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            merge: false,
            group: false,
            grace: None,
            invoked: None,
        };
        let mut command = std::process::Command::new(&stage.program);
        // Under a name of its own, as a launcher may give it.
        command.arg0("tondo-test-launched").args(ENVIRONMENT_TEST).args(PRINT_ENVIRONMENT);
        given_environment(&mut command, &stage, &super::super::env::for_child());
        let printed = command.output().unwrap();
        assert!(printed.status.success(), "environment child failed: {}", printed.status);
        entries(&printed.stdout)
    }

    /// Compare all bytes, keeping the values out of a failure report.
    fn check_copy(what: &str) {
        let child = childs_environment();
        let copy = super::super::env::copy();
        for name in copy.keys().chain(child.keys()) {
            if child.get(name) != copy.get(name) {
                panic!(
                    "{what}: {:?} differs, child {:?} bytes, copy {:?} bytes",
                    String::from_utf8_lossy(name),
                    child.get(name).map(Vec::len),
                    copy.get(name).map(Vec::len)
                );
            }
        }
    }

    fn set_in_copy(name: &str, value: &str) {
        let text = |bytes: &str| crate::strings::str_in(std::ptr::null_mut(), bytes.as_bytes());
        unsafe { super::super::env::tondo_rt_env_set(text(name), text(value), text("here")) };
    }

    fn fast() -> bool {
        super::super::env::for_child().inherit
    }

    fn c(text: &str) -> CString {
        CString::new(text).unwrap()
    }

    /// Whatever C code does to the system's environment, a child gets the
    /// program's copy (standard library 14.3.5), and gets the system's as it
    /// is only while that is the copy byte for byte. It changes the process's
    /// environment, so it runs alone in a process of its own.
    #[test]
    fn a_child_gets_the_programs_copy_whatever_the_system_does() {
        if printing(std::env::args_os()) {
            print_environment(&mut std::io::stdout().lock());
            return;
        }
        // A child asked to print that ran the test instead would start one
        // of its own, and that one another: it fails here, which its parent
        // reports.
        assert!(
            !std::env::args_os().any(|argument| argument == PRINT_ENVIRONMENT[1]),
            "a child asked to print its environment ran the test instead"
        );
        if std::env::var_os("TONDO_ENVIRONMENT_ALONE").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(ENVIRONMENT_TEST)
                .env("TONDO_ENVIRONMENT_ALONE", "1")
                .env("TONDO_MULTILINE", "first\nNOT_A_KEY=more=value\n")
                .status()
                .unwrap();
            assert!(status.success(), "the test in its own process failed");
            return;
        }
        assert!(fast(), "nothing changed: the child inherits the system's, which is the copy");
        check_copy("inherited");
        set_in_copy("TONDO_TRIED", "abc");
        assert!(!fast(), "the program changed its copy");
        check_copy("changed copy");
        super::super::env::tondo_rt_env_sync_native();
        assert!(fast(), "syncNative made the system's the copy");
        type Change = Box<dyn Fn()>;
        let changes: [(&str, Change); 5] = [
            (
                "a new variable",
                Box::new(|| unsafe {
                    libc::setenv(c("TONDO_NEW").as_ptr(), c("1").as_ptr(), 1);
                }),
            ),
            (
                "a longer value",
                Box::new(|| unsafe {
                    libc::setenv(c("TONDO_TRIED").as_ptr(), c("abcdef").as_ptr(), 1);
                }),
            ),
            (
                "a value as long",
                Box::new(|| unsafe {
                    libc::setenv(c("TONDO_TRIED").as_ptr(), c("xyz").as_ptr(), 1);
                }),
            ),
            (
                "a variable removed",
                Box::new(|| unsafe {
                    libc::unsetenv(c("TONDO_TRIED").as_ptr());
                }),
            ),
            (
                "a byte written in place",
                Box::new(|| unsafe {
                    let entry = super::super::env::system_entry(b"TONDO_TRIED");
                    *entry.add("TONDO_TRIED=".len()) = b'z' as libc::c_char;
                }),
            ),
        ];
        for (what, change) in &changes {
            change();
            assert!(!fast(), "{what}: the system's is no longer the copy");
            check_copy(what);
            assert!(!fast(), "{what}: the copy goes on going to children");
            super::super::env::tondo_rt_env_sync_native();
            assert!(fast(), "{what}: syncNative made them equal again");
            check_copy("after syncNative");
        }
        // A harness that gives the system back its environment after
        // `syncNative`, behind the program's copy.
        set_in_copy("TONDO_KEPT", "1");
        super::super::env::tondo_rt_env_sync_native();
        unsafe { libc::unsetenv(c("TONDO_KEPT").as_ptr()) };
        assert_eq!(childs_environment().get(b"TONDO_KEPT".as_slice()), Some(&b"1".to_vec()));
    }
}
