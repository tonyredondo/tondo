//! The worker processes that run tests (testing 7.1). A worker runs the
//! tests of its plan one after another (see the runtime's `testing`
//! module) and reports each entry through frames on stderr. A panic, a
//! skip, a timeout or a crash ends the worker; another starts with the
//! rest of the plan and runs again the setups its suites need.

use super::interrupt;
use super::store::{Artifacts, Snapshots};
use super::{
    Artifact, Attempt, Benchmark, Context, FuzzInput, Fuzzed, Hooked, Options, Searched, Snapshot, Status, Tree,
    VirtualClock,
};
use std::collections::{BTreeSet, VecDeque};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Where attachments go, the snapshots to check, the file the workers
/// read them from, and whether this run updates them.
pub(super) struct Stores<'a> {
    pub artifacts: &'a Artifacts,
    pub snapshots: &'a Snapshots,
    pub entries: &'a Path,
    /// The inputs of the fuzz store, for the worker.
    pub fuzzed: &'a Path,
    pub update: bool,
    /// With coverage, where each worker writes its counts.
    pub counts: Option<&'a Path>,
    /// With profiles, what of and where each worker writes them.
    pub profiles: Option<(crate::profile::Kind, &'a Path)>,
}

/// What every worker of a run shares: the executable, the project it runs
/// in, the tree, the timeout and the stores.
pub(super) struct Run<'a> {
    pub executable: &'a Path,
    pub dir: &'a Path,
    pub tree: &'a Tree,
    pub options: &'a Options,
    pub stores: Stores<'a>,
    /// How long each benchmark measures for, under `--bench`.
    pub bench: Option<std::time::Duration>,
    /// Under `--fuzz`, the calls the workers search in, and when the
    /// search ends, as milliseconds of the system's monotonic clock, or `0`
    /// for never.
    pub targets: &'a [Target],
    pub until: u64,
    /// While reducing an input that failed: the inputs to try instead.
    pub replay: Option<&'a Replay>,
    /// Under `--schedules all`: the choices of this order, and what the run
    /// says it did.
    pub order: Option<&'a super::shared::Ordered>,
    /// What was said of the programs that tests left running.
    pub held: &'a Mutex<BTreeSet<String>>,
}

/// The inputs a worker tries in a call, as `tondo test` reduces one that
/// failed there: a file of one input a line.
pub(super) struct Replay {
    pub test: u32,
    pub call: String,
    pub file: std::path::PathBuf,
}

/// A call of `testing.fuzz` the search runs in: its test, its name, its
/// corpus directory and the file that stops its workers.
pub(super) struct Target {
    pub test: u32,
    pub call: String,
    pub corpus: std::path::PathBuf,
    pub stop: std::path::PathBuf,
}

/// What the workers tell as they run: a suite or test that started, in a
/// pass, what it wrote (to stdout or not), the outcome of an attempt, or
/// how the search of a call of `testing.fuzz` goes.
pub(super) enum Note {
    Started(u32, Context),
    Wrote(u32, Context, bool, Vec<u8>),
    Ended(Box<Attempt>),
    Fuzzing(u32, String, super::Searched),
}

impl Note {
    /// The entry that ended.
    fn ended(&self) -> Option<&u32> {
        match self {
            Note::Ended(outcome) => Some(&outcome.node),
            _ => None,
        }
    }
}

/// Runs each unit's tests, starting each unit in a new worker, `--jobs`
/// units at a time; `report` sees each start and attempt as it is known.
pub(super) fn execute(run: &Run, units: Vec<(Vec<u32>, Context)>, mut report: impl FnMut(&Note)) -> Vec<Attempt> {
    // A search runs each of its workers at once.
    let threads = match run.targets.is_empty() {
        true => run.options.jobs.max(1).min(units.len()),
        false => units.len(),
    };
    let queue = Mutex::new(VecDeque::from(units));
    // The lock goes as the unit leaves the queue, not after it ran.
    let next = || queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
    let (sender, receiver) = mpsc::channel();
    let mut attempts = Vec::new();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let (sender, next) = (sender.clone(), &next);
            scope.spawn(move || {
                while let Some((plan, context)) = next()
                    && !interrupt::requested()
                {
                    lane(run, plan, context, &sender);
                }
            });
        }
        drop(sender);
        for note in receiver {
            report(&note);
            if let Note::Ended(attempt) = note {
                attempts.push(*attempt);
            }
        }
    });
    attempts
}

/// Runs a plan in workers, one after another, until each test has an
/// outcome.
fn lane(run: &Run, plan: Vec<u32>, context: Context, sender: &mpsc::Sender<Note>) {
    let mut remaining: VecDeque<u32> = plan.into();
    while !remaining.is_empty() && !interrupt::requested() {
        let before = remaining.len();
        let started = worker(run, &mut remaining, context, sender);
        if interrupt::requested() {
            break;
        }
        if let Err(message) = started {
            // The worker could not start: every test fails alike.
            for test in remaining.drain(..) {
                let _ =
                    sender.send(Note::Ended(Box::new(Attempt::new(test, Status::Crashed(message.clone()), context))));
            }
        }
        if remaining.len() == before
            && let Some(test) = remaining.pop_front()
        {
            let message = "the test process ended before it ran a test".to_string();
            let _ = sender.send(Note::Ended(Box::new(Attempt::new(test, Status::Crashed(message), context))));
        }
    }
}

enum Event {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// All that the process wrote to one of them was read, as it ended.
    Read,
    Closed,
}

/// A worker's state while `tondo test` reads it.
struct Session<'a> {
    tree: &'a Tree,
    stores: &'a Stores<'a>,
    nonce: Vec<u8>,
    context: Context,
    /// Entries started and not ended, innermost last: each with its outcome
    /// so far, whether a suite reached its members, and when its current
    /// phase began, if it is timed.
    running: Vec<(Attempt, bool, Option<Instant>)>,
    /// The entry that was running after each frame, by its sequence number.
    owners: Vec<Option<u32>>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// Output the frames have not yet assigned, by the frame it precedes.
    pending: Vec<(u64, Vec<u8>)>,
    stdout_frames: u64,
    /// Starts and outcomes told by a frame, until stdout reaches that
    /// frame.
    done: Vec<(Note, u64)>,
    /// Once a skip ended an entry, the panics that nobody is known to have: what is
    /// here as the entry ends, however it does, is what it failed with (testing 7.4).
    held: Vec<Held>,
    /// The cleanups after a skip are over, which confirms it.
    cleaned: bool,
    /// The entries that reached outside the program, as one that starts
    /// another does.
    outside: Vec<u32>,
}

/// A panic that a task of `node` ended with, by the number the process gives it.
struct Held {
    number: String,
    node: u32,
    data: Option<String>,
    text: String,
    /// It came behind another, and this line of the entry's stderr says so.
    line: Option<String>,
}

/// How long the output of a process that ended is waited for, once what it
/// wrote was read: a program that it started may hold it open for as long as
/// that runs.
const HELD: Duration = Duration::from_secs(2);
/// How long a process may take outside its tests, unless one of them may take
/// longer.
const OUTSIDE: Duration = Duration::from_secs(300);
/// How often a process whose output stays open is looked at for its end.
const LOOK: Duration = Duration::from_millis(250);

/// What the readers of a process know of it: it runs, it ended, or nobody
/// waits for its output any more.
const RUNS: u8 = 0;
const ENDED: u8 = 1;
const LEFT: u8 = 2;

/// Reads one output of a process to its end, or until nobody waits for it. Says
/// `Event::Read` once after the process ended, when all that it wrote was read:
/// the pipe was empty then, or gave more than any pipe holds.
fn reads(stream: OwnedFd, stdout: bool, state: &AtomicU8, events: &mpsc::Sender<Event>) {
    const HOLDS: usize = 1 << 20;
    let mut stream = std::fs::File::from(stream);
    let mut buffer = [0u8; 8192];
    let mut owed = Some(0);
    loop {
        let state = state.load(Ordering::Acquire);
        if state == LEFT {
            break;
        }
        let wait = if state == ENDED && owed.is_some() { 0 } else { LOOK.as_millis() as i32 };
        let mut ready = libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        match unsafe { libc::poll(&mut ready, 1, wait) } {
            0 if state == ENDED && owed.take().is_some() => {
                let _ = events.send(Event::Read);
            }
            ..=0 => {}
            _ => match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let bytes = buffer[..n].to_vec();
                    let _ = events.send(if stdout { Event::Stdout(bytes) } else { Event::Stderr(bytes) });
                    if state == ENDED
                        && let Some(read) = &mut owed
                    {
                        *read += n;
                        if *read > HOLDS {
                            owed = None;
                            let _ = events.send(Event::Read);
                        }
                    }
                }
            },
        }
    }
    if owed.is_some() {
        let _ = events.send(Event::Read);
    }
    let _ = events.send(Event::Closed);
}

/// How long a process may take before its first test, between two or after the
/// last, where one may take `timeout`: more than a test, as a busy machine may
/// be long in starting a program.
fn outside(timeout: Duration) -> Duration {
    timeout.saturating_mul(30).min(OUTSIDE.max(timeout))
}

/// Which of the tests that `remain` a process runs: `alone`, recorded, or all.
fn given(remain: &VecDeque<u32>, alone: Option<u32>) -> impl Iterator<Item = u32> + Clone + '_ {
    remain.iter().copied().filter(move |&test| alone.is_none_or(|alone| alone == test))
}

fn worker(
    run: &Run,
    remaining: &mut VecDeque<u32>,
    context: Context,
    sender: &mpsc::Sender<Note>,
) -> Result<(), String> {
    let (executable, dir, tree, mut timeout, stores) =
        (run.executable, run.dir, run.tree, run.options.timeout, &run.stores);
    // Recorded, each test runs alone, its plan kept with its recording: a
    // whole path, as the test starts in its package's directory.
    let recorded = match run.options.record.as_ref().zip(remaining.front()) {
        Some((recordings, &test)) => {
            let recording = recordings.join(recording(tree, test, context.iteration, context.round));
            Some((std::path::absolute(&recording).map_err(|e| format!("{}: {e}", recording.display()))?, test))
        }
        None => None,
    };
    let alone = recorded.as_ref().map(|&(_, test)| test);
    let plan = match &recorded {
        Some((dir, _)) => {
            crate::debug::make_recording(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            dir.join("plan")
        }
        None => crate::driver::temporary(&format!("plan-{:?}", std::thread::current().id())),
    };
    let mut text: Vec<String> = given(remaining, alone).map(|t| t.to_string()).collect();
    // How long a test may take, which bounds the wait for the tasks it left.
    text.push(format!("timeout={}", timeout.as_millis()));
    std::fs::write(&plan, text.join("\n")).map_err(|e| format!("cannot write {}: {e}", plan.display()))?;
    let nonce = crate::driver::fingerprint(&[
        &std::process::id().to_le_bytes(),
        format!("{:?}{:?}", Instant::now(), std::thread::current().id()).as_bytes(),
    ]);
    // `--exec`'s words, then qemu for another machine, then the executable.
    let mut words: Vec<std::ffi::OsString> = run.options.exec.iter().map(Into::into).collect();
    words.extend(run.options.launcher.iter().map(Into::into));
    words.push(executable.into());
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]);
    command
        .current_dir(dir)
        .env("TONDO_TEST_PLAN", &plan)
        // Locks taken in orders that can deadlock warn; `--lock-order` fails.
        // A benchmark measures the program as it runs outside the tests,
        // without the watches the tests add on their own (toolchain 8).
        .envs(match (run.options.lock_order, run.bench.is_none()) {
            (true, _) => Some(("TONDO_LOCK_ORDER", "fail")),
            (false, true) => Some(("TONDO_LOCK_ORDER", "1")),
            (false, false) => None,
        })
        .envs(run.bench.is_none().then_some(("TONDO_RACE", "1")))
        .envs(run.options.workers.map(|workers| ("TONDO_WORKERS", workers.to_string())))
        .envs(run.options.heap_check.then_some(("TONDO_HEAP_CHECK", "1")))
        .envs(run.options.checks.then_some(("TONDO_CHECKS", "1")))
        // What a test that does not end was doing, unless it measures.
        .envs((run.bench.is_none() && stores.profiles.is_none()).then_some(("TONDO_DIAGNOSTICS", "1")))
        .env("TONDO_TEST_NONCE", &nonce)
        .env("TONDO_TEST_SNAPSHOTS", stores.entries)
        .env("TONDO_TEST_FUZZ", stores.fuzzed)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stores.update {
        command.env("TONDO_TEST_UPDATE", "1");
    }
    if let Some(counts) = stores.counts {
        command.env("TONDO_TEST_COVERAGE", counts);
    }
    if let Some((kind, dir)) = stores.profiles {
        command.env("TONDO_TEST_PROFILE", format!("{}:{}", kind.name(), dir.display()));
    }
    if let Some(time) = run.bench {
        command.env("TONDO_TEST_BENCH", time.as_secs_f64().to_string());
    }
    if matches!(run.options.baseline, Some(super::Baseline::Compiler { .. })) {
        command.env(super::REGIONS_UNCOUNTED, "1");
    }
    // A worker that searches runs its test until the search ends.
    if let Some(target) = context.target.and_then(|t| run.targets.get(t as usize)) {
        let call = super::fuzz::directory(&target.call);
        let (corpus, stop) = (target.corpus.display(), target.stop.display());
        let literals = executable.with_file_name("dictionary");
        let (test, until, literals) = (tree.id(target.test), run.until, literals.display());
        let fuzz = run.options.fuzz.as_ref();
        let (limit, memory) = (fuzz.map_or(1000, |f| f.timeout.as_millis()), fuzz.map_or(2048, |f| f.memory));
        let fields = format!("{test}\t{call}\t{corpus}\t{stop}\t{until}\t{literals}\t{limit}\t{memory}");
        command.env("TONDO_FUZZ", fields);
        // A crash is an input that fails, which the runner reports: no core
        // dump, which would take long and fill the disk.
        #[cfg(unix)]
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::setrlimit(libc::RLIMIT_CORE, &none);
                Ok(())
            });
        }
        if let Some(replay) = run.replay {
            let (test, call) = (tree.id(replay.test), super::fuzz::directory(&replay.call));
            command.env("TONDO_FUZZ_REPLAY", format!("{test}\t{call}\t{}", replay.file.display()));
        }
        timeout = Duration::from_secs(10 * 365 * 24 * 3600);
    }
    let seed = run.options.schedule(context.iteration);
    if let Some(seed) = seed {
        command.env("TONDO_RT_SCHEDULE", format!("{seed:x}"));
    }
    if let Some(order) = run.order {
        command.envs(order.environment().map_err(|e| format!("cannot give it its order: {e}"))?);
    }
    if let Some((recording, test)) = &recorded {
        crate::debug::forget_run(recording)
            .map_err(|e| format!("cannot write the recording in {}: {e}", recording.display()))?;
        command.env("TONDO_RT_RECORD", recording.join("calls"));
        // How it ran, for `tondo debug --replay`: the environment the
        // worker had, with the runner's variables.
        let mut environment: serde_json::Map<String, serde_json::Value> =
            std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into())).collect();
        for (name, value) in command.get_envs() {
            let name = name.to_string_lossy().into_owned();
            match value {
                Some(value) => environment.insert(name, value.to_string_lossy().into()),
                None => environment.remove(&name),
            };
        }
        environment.remove("TONDO_RT_RECORD");
        let run = serde_json::json!({
            "source": dir,
            "arguments": [],
            "environment": environment,
            "directory": std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()),
            "seed": format!("{:x}", seed.unwrap_or(0)),
            "test": test,
            "tondo": crate::driver::VERSION,
        });
        let cannot = |e| format!("cannot write {}: {e}", recording.join("run.json").display());
        crate::debug::write_run(recording, &run).map_err(cannot)?;
        crate::debug::keep_sources(executable, recording);
    }
    // Its own process group, so that a timeout ends what it started too.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let authentication = crate::observe::authenticates(&mut command)
        .map_err(|e| format!("cannot authenticate {}: {e}", executable.display()))?;
    let child = interrupt::start(&mut command);
    drop(authentication);
    let Some(child) = child else { return Ok(()) };
    let mut child = child.map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
    let (events, received) = mpsc::channel();
    let state = Arc::new(AtomicU8::new(RUNS));
    for (stream, stdout) in
        [(child.stdout.take().map(OwnedFd::from), true), (child.stderr.take().map(OwnedFd::from), false)]
    {
        let (Some(stream), events, state) = (stream, events.clone(), state.clone()) else { continue };
        std::thread::spawn(move || reads(stream, stdout, &state, &events));
    }
    drop(events);
    let mut session = Session {
        tree,
        stores,
        nonce: format!("\x1e{nonce} ").into_bytes(),
        context,
        running: Vec::new(),
        owners: vec![None],
        stdout: Vec::new(),
        stderr: Vec::new(),
        pending: Vec::new(),
        stdout_frames: 0,
        done: Vec::new(),
        held: Vec::new(),
        cleaned: false,
        outside: Vec::new(),
    };
    let mut open = 2;
    let mut timed_out = None;
    // How many outputs may still have something that the process wrote; and
    // once it ended and none has, until when they are waited for.
    let (mut owed, mut until) = (2, None);
    let (mut ended, mut look) = (false, Instant::now() + LOOK);
    // When it was last inside a test, or a setup or a teardown.
    let (mut inside, limit) = (Instant::now(), outside(run.options.timeout));
    while open > 0 {
        let now = Instant::now();
        if until.is_some_and(|until| now >= until) {
            break;
        }
        // The command of an `--exec` may end before the tests that it runs.
        let over = run.options.exec.is_empty() || (session.running.is_empty() && session.told(given(remaining, alone)));
        if !ended && now >= look {
            look = now + LOOK;
            if (over || timed_out.is_some()) && matches!(child.try_wait(), Ok(Some(_))) {
                interrupt::ended(&child, false);
                state.store(ENDED, Ordering::Release);
                ended = true;
            }
        }
        let started = session.running.last().and_then(|(_, _, started)| *started);
        if started.is_some() {
            inside = now;
        }
        let deadline = started.map_or(inside + limit, |started| started + timeout);
        let next = match (until, ended || timed_out.is_some()) {
            (Some(until), _) => until,
            (None, true) => now + LOOK,
            (None, false) => deadline.min(look),
        };
        match received.recv_timeout(next.saturating_duration_since(now)) {
            Ok(Event::Stdout(bytes)) => session.stdout(&bytes),
            Ok(Event::Stderr(bytes)) => session.stderr(&bytes),
            Ok(Event::Read) => {
                owed -= 1;
                if owed == 0 {
                    until = Some(Instant::now() + HELD);
                }
            }
            Ok(Event::Closed) => open -= 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !ended && timed_out.is_none() && Instant::now() >= deadline {
                    timed_out = Some((crate::observe::where_tasks_are(child.id()), started.is_some()));
                    kill(&mut child);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let ready = session.stdout_frames;
        // The outcome of the last test, and what comes after it, wait for the
        // process's end, which may be what it does not reach.
        let last = session.last(given(remaining, alone));
        for (note, _) in session.done.extract_if(..last, |(_, frame)| *frame <= ready) {
            send(tree, remaining, note, sender);
        }
    }
    state.store(LEFT, Ordering::Release);
    let status = child.wait().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let killed = std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL);
    #[cfg(not(unix))]
    let killed = false;
    interrupt::ended(&child, killed);
    match &recorded {
        Some((recording, _)) => crate::debug::keep_children(recording),
        None => {
            let _ = std::fs::remove_file(&plan);
        }
    }
    session.flush_output();
    // Once for each, however many times it runs.
    if open > 0 && !interrupt::requested() {
        let held = session.held();
        if run.held.lock().unwrap_or_else(|e| e.into_inner()).insert(held.clone()) {
            eprintln!("note: {held}");
        }
    }
    let mut done: Vec<Note> = std::mem::take(&mut session.done).into_iter().map(|(note, _)| note).collect();
    // Outside every test it is the next one that had no time, or the last one
    // that left the process so.
    if let Some((at, false)) = &timed_out {
        let limited = |when: &str| Status::Limit {
            timeout: true,
            message: format!("the test process stood still for {} s {when}{at}", limit.as_secs_f64()),
        };
        if let Some(next) = given(remaining, alone).find(|test| done.iter().all(|note| note.ended() != Some(test))) {
            done.push(Note::Ended(Box::new(Attempt::new(next, limited("before it began this test"), context))));
        } else if let Some(last) = done.iter_mut().rev().find_map(|note| match note {
            Note::Ended(outcome) if !tree.nodes[outcome.node as usize].suite => Some(outcome),
            _ => None,
        }) && last.status == Status::Passed
        {
            last.status = limited("once this test had ended");
        }
    }
    for note in done {
        send(tree, remaining, note, sender);
    }
    // What the interruption cut has no outcome.
    if interrupt::requested() {
        return Ok(());
    }
    // The entry that was running when the worker ended.
    let stood = matches!(timed_out, Some((_, false)));
    if !stood && let Some((mut outcome, reached, started)) = session.running.pop() {
        if let Some(started) = started {
            outcome.duration += Instant::now() - started;
        }
        let skipped = session.unconfirmed(&mut outcome);
        session.fails_with_held(&mut outcome);
        if outcome.status == Status::Passed {
            let skipped = if skipped { "\nthe test had skipped, and its cleanups were not over" } else { "" };
            outcome.status = match timed_out {
                Some((at, _)) => Status::Timeout(at + skipped),
                None => Status::Crashed(crate::observe::ended(status, "the test process") + skipped),
            };
        }
        outcome.teardown = reached;
        send(tree, remaining, Note::Ended(Box::new(outcome)), sender);
    }
    // The suites around it ended with the worker, their setup done: one that fails here
    // blocks none of its tests (7.3).
    while let Some((mut outcome, reached, started)) = session.running.pop() {
        if let Some(started) = started {
            outcome.duration += Instant::now() - started;
        }
        session.unconfirmed(&mut outcome);
        session.fails_with_held(&mut outcome);
        outcome.teardown = reached && outcome.status.failed();
        send(tree, remaining, Note::Ended(Box::new(outcome)), sender);
    }
    Ok(())
}

/// The directory of a test's recording under `--record`: its id, and the
/// run of the selection and the round of retries it is of, when there are
/// more.
pub(super) fn recording(tree: &Tree, test: u32, iteration: u32, round: u32) -> String {
    let id: String = tree
        .id(test)
        .replace("::", ".")
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '.' { c } else { '_' })
        .collect();
    match (iteration, round) {
        (1, 0) => id,
        (iteration, 0) => format!("{id}-{iteration}"),
        (iteration, round) => format!("{id}-{iteration}-retry{round}"),
    }
}

/// Reports a start, or an outcome and takes its tests out of the plan: a
/// test that ran, or the tests a suite that failed or skipped in its setup
/// blocks.
fn send(tree: &Tree, remaining: &mut VecDeque<u32>, note: Note, sender: &mpsc::Sender<Note>) {
    let outcome = match note {
        Note::Ended(outcome) => *outcome,
        started => {
            let _ = sender.send(started);
            return;
        }
    };
    let node = outcome.node;
    let suite = tree.nodes[node as usize].suite;
    let blocked: Vec<u32> = if !suite {
        remaining.retain(|&t| t != node);
        Vec::new()
    } else if outcome.status == Status::Passed || outcome.teardown {
        Vec::new()
    } else {
        let blocked: Vec<u32> = remaining.iter().copied().filter(|&t| tree.within(t, node)).collect();
        remaining.retain(|t| !blocked.contains(t));
        blocked
    };
    let skipped = matches!(outcome.status, Status::Skipped(_));
    let context = Context { round: outcome.round, iteration: outcome.iteration, unit: outcome.unit, target: None };
    let _ = sender.send(Note::Ended(Box::new(outcome)));
    // The suites inside that held those tests are blocked too.
    let mut suites: Vec<u32> = Vec::new();
    for &test in &blocked {
        let mut inner = tree.nodes[test as usize].parent;
        while inner != node && inner != 0 {
            if !suites.contains(&inner) {
                suites.push(inner);
            }
            inner = tree.nodes[inner as usize].parent;
        }
    }
    for node_blocked in suites.into_iter().chain(blocked) {
        let _ = sender.send(Note::Ended(Box::new(Attempt::new(node_blocked, Status::Blocked(node, skipped), context))));
    }
}

fn kill(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]).status();
    }
    let _ = child.kill();
}

impl Session<'_> {
    /// Whether each of `tests` has its outcome, with all that it wrote.
    fn told(&self, mut tests: impl Iterator<Item = u32>) -> bool {
        tests.all(|test| {
            self.done.iter().any(|(note, frame)| *frame <= self.stdout_frames && note.ended() == Some(&test))
        })
    }

    /// Where the outcome of the last of `tests` is among those not told yet, or
    /// their end when it is not there.
    fn last(&self, tests: impl Iterator<Item = u32> + Clone) -> usize {
        let any = tests.clone().next().is_some();
        let mut left = tests.clone().count();
        let last = self.done.iter().position(|(note, _)| {
            left -= usize::from(note.ended().is_some_and(|&ended| tests.clone().any(|test| test == ended)));
            left == 0 && any
        });
        last.unwrap_or(self.done.len())
    }

    /// A skip that nothing confirmed is none, as something ended the process before its
    /// cleanups did. Whether it was one.
    fn unconfirmed(&self, outcome: &mut Attempt) -> bool {
        let skipped = !self.cleaned && matches!(outcome.status, Status::Skipped(_));
        if skipped {
            outcome.status = Status::Passed;
        }
        skipped
    }

    /// The entry of `outcome` is over: it failed with each panic that nobody had. One
    /// told as suppressed went with the panic that it came behind.
    fn fails_with_held(&mut self, outcome: &mut Attempt) {
        let node = outcome.node;
        for held in self.held.extract_if(.., |held| held.node == node).filter(|held| held.line.is_none()) {
            outcome.panicked(held.text, held.data);
        }
    }

    /// Somebody has the panic of this `number`, or the test failed with it.
    fn had(&mut self, number: &str) -> Option<Held> {
        let at = self.held.iter().position(|held| held.number == number)?;
        Some(self.held.remove(at))
    }

    fn owner(&self) -> Option<usize> {
        (!self.running.is_empty()).then(|| self.running.len() - 1)
    }

    /// What it says of a program that holds the output of the tests: which of
    /// them started it is not known when more than one may have.
    fn held(&self) -> String {
        let ids: Vec<&str> = self.outside.iter().take(3).map(|&node| self.tree.id(node)).collect();
        let who = match (&ids[..], self.outside.len()) {
            ([], _) => "a test".to_string(),
            ([one], _) => one.to_string(),
            (_, 4..) => format!("{} or {} more", ids.join(", "), self.outside.len() - ids.len()),
            (_, _) => ids.join(" or "),
        };
        format!(
            "a program that {who} started was still running {}s after the tests ended, and holds their output: \
             what it writes from then on is not read",
            HELD.as_secs()
        )
    }

    /// Output before the stdout marker of frame `n` belongs to the entry
    /// that ran after frame `n - 1`.
    fn stdout(&mut self, bytes: &[u8]) {
        self.stdout.extend_from_slice(bytes);
        loop {
            let Some(at) = find(&self.stdout, &self.nonce) else {
                // Keep what could be the start of a marker.
                let keep = self.stdout.len().saturating_sub(self.nonce.len() + 24);
                if keep > 0 {
                    let text: Vec<u8> = self.stdout.drain(..keep).collect();
                    self.pending.push((self.stdout_frames + 1, text));
                }
                break;
            };
            let Some(end) = self.stdout[at..].iter().position(|&b| b == b'\n') else { break };
            let text: Vec<u8> = self.stdout[..at].to_vec();
            self.pending.push((self.stdout_frames + 1, text));
            self.stdout_frames += 1;
            self.stdout.drain(..at + end + 1);
        }
        self.assign_output();
    }

    fn assign_output(&mut self) {
        let known = self.owners.len() as u64;
        let mut rest = Vec::new();
        for (frame, text) in std::mem::take(&mut self.pending) {
            if frame > known {
                rest.push((frame, text));
                continue;
            }
            let owner = self.owners[frame as usize - 1];
            self.give_stdout(owner, &text);
        }
        self.pending = rest;
    }

    fn give_stdout(&mut self, owner: Option<u32>, text: &[u8]) {
        if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| Some(o.node) == owner) {
            entry.0.stdout.extend_from_slice(text);
        } else if let Some(done) = self.done.iter_mut().rev().find_map(|(note, _)| match note {
            Note::Ended(outcome) if Some(outcome.node) == owner => Some(outcome),
            _ => None,
        }) {
            done.stdout.extend_from_slice(text);
        } else {
            return;
        }
        self.wrote(owner.expect("an owner"), true, text);
    }

    /// Tells what an entry wrote, before its end if that waits.
    fn wrote(&mut self, node: u32, stdout: bool, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        let note = Note::Wrote(node, self.context, stdout, text.to_vec());
        match self.done.iter().position(|(note, _)| matches!(note, Note::Ended(o) if o.node == node)) {
            Some(at) => {
                let sequence = self.done[at].1;
                self.done.insert(at, (note, sequence));
            }
            None => self.done.push((note, self.owners.len() as u64 - 1)),
        }
    }

    /// Output left when the worker ends belongs to what ran last.
    fn flush_output(&mut self) {
        // What stderr kept back in case a marker started there.
        let rest = std::mem::take(&mut self.stderr);
        self.give_stderr(&rest);
        let rest = std::mem::take(&mut self.stdout);
        self.pending.push((self.owners.len() as u64, rest));
        self.assign_output();
        let owner = self.owners.last().copied().flatten();
        for (_, text) in std::mem::take(&mut self.pending) {
            self.give_stdout(owner, &text);
        }
    }

    fn stderr(&mut self, bytes: &[u8]) {
        self.stderr.extend_from_slice(bytes);
        loop {
            let Some(at) = find(&self.stderr, &self.nonce) else {
                let keep = self.stderr.len().saturating_sub(self.nonce.len() + 64);
                let text: Vec<u8> = self.stderr.drain(..keep).collect();
                self.give_stderr(&text);
                return;
            };
            let text: Vec<u8> = self.stderr.drain(..at).collect();
            self.give_stderr(&text);
            let Some(end) = self.stderr.iter().position(|&b| b == b'\n') else { return };
            let header = String::from_utf8_lossy(&self.stderr[self.nonce.len()..end]).into_owned();
            let parts: Vec<&str> = header.split(' ').collect();
            let [_, kind, node, length] = parts[..] else {
                self.stderr.drain(..=end);
                continue;
            };
            let (Ok(node), Ok(length)) = (node.parse::<u32>(), length.parse::<usize>()) else {
                self.stderr.drain(..=end);
                continue;
            };
            if self.stderr.len() < end + 1 + length {
                return;
            }
            let payload = self.stderr[end + 1..end + 1 + length].to_vec();
            let kind = kind.to_string();
            self.stderr.drain(..end + 1 + length);
            self.frame(&kind, node, &payload);
        }
    }

    fn give_stderr(&mut self, text: &[u8]) {
        if let Some(index) = self.owner() {
            self.running[index].0.stderr.extend_from_slice(text);
            self.wrote(self.running[index].0.node, false, text);
        }
    }

    fn frame(&mut self, kind: &str, node: u32, payload: &[u8]) {
        let sequence = self.owners.len() as u64;
        let text = String::from_utf8_lossy(payload).into_owned();
        let now = Instant::now();
        match kind {
            "start" => {
                self.running.push((Attempt::new(node, Status::Passed, self.context), false, Some(now)));
                self.done.push((Note::Started(node, self.context), sequence));
            }
            "members" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    if let Some(started) = entry.2 {
                        entry.0.duration += now - started;
                    }
                    (entry.1, entry.2) = (true, None);
                }
            }
            "teardown" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    entry.2 = Some(now);
                }
            }
            "end" | "error" => {
                if let Some(position) = self.running.iter().rposition(|(o, _, _)| o.node == node) {
                    let (mut outcome, reached, started) = self.running.remove(position);
                    if let Some(started) = started {
                        outcome.duration += now - started;
                    }
                    // What a task of a suite around it holds is still that suite's.
                    let around = self.running[..position].last().map(|(o, _, _)| o.node);
                    if let Some(around) = around {
                        self.held.iter_mut().filter(|held| held.node == node).for_each(|held| held.node = around);
                    }
                    self.fails_with_held(&mut outcome);
                    if kind == "error" {
                        let mut parts = text.splitn(3, '\0');
                        let error_type = parts.next().unwrap_or_default().to_string();
                        let message = parts.next().unwrap_or_default().to_string();
                        let location = parts.next().filter(|l| !l.is_empty()).map(str::to_string);
                        outcome.status = match outcome.status {
                            // A task of it panicked before: the panic is why it
                            // fails (7.4), and what it ended with comes after.
                            Status::Panic(first, data) => {
                                let at = location.map_or(String::new(), |at| format!("\n --> {at}"));
                                Status::Panic(format!("{first}\nerror: {message}{at}"), data)
                            }
                            _ => Status::Error { message, error_type, location },
                        };
                    }
                    outcome.teardown = reached && kind == "error";
                    self.done.push((Note::Ended(Box::new(outcome)), sequence));
                }
            }
            "log" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    entry.0.logs.push(text);
                }
            }
            "race" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    entry.0.warnings.push(text);
                }
            }
            "tag" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                    && let Some((key, value)) = text.split_once('\0')
                {
                    entry.0.tags.push((key.to_string(), value.to_string()));
                }
            }
            "attach" => {
                let mut parts = payload.splitn(3, |&b| b == 0);
                let (name, media, bytes) = (parts.next(), parts.next(), parts.next());
                if let (Some(name), Some(media), Some(bytes)) = (name, media, bytes)
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    let sha256 = self.stores.artifacts.store(bytes);
                    entry.0.artifacts.push(Artifact {
                        name: String::from_utf8_lossy(name).into_owned(),
                        media_type: String::from_utf8_lossy(media).into_owned(),
                        size: bytes.len(),
                        sha256,
                    });
                }
            }
            "snapshot" => {
                let mut parts = text.splitn(3, '\0');
                let (status, name, actual) = (parts.next(), parts.next(), parts.next());
                if let (Some(status), Some(name), Some(actual)) = (status, name, actual) {
                    let expected = self.stores.snapshots.expected(self.tree.id(node), name);
                    if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                        entry.0.snapshots.push(Snapshot {
                            name: name.to_string(),
                            status: status.to_string(),
                            expected,
                            actual: actual.to_string(),
                        });
                    }
                }
            }
            "virtual" => {
                let numbers: Vec<u64> = text.split(' ').filter_map(|n| n.parse().ok()).collect();
                if let [elapsed_ns, automatic, explicit, settles] = numbers[..]
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    entry.0.virtual_time.push(VirtualClock { elapsed_ns, automatic, explicit, settles });
                }
            }
            "bench" => {
                let parts: Vec<&str> = text.split('\0').collect();
                if let [
                    name,
                    runs,
                    samples,
                    allocations,
                    bytes,
                    instructions,
                    cycles,
                    branches,
                    data,
                    code,
                    ref regions @ ..,
                ] = parts[..]
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    let region = |at: usize| regions.get(at).and_then(|value| value.parse().ok()).unwrap_or_default();
                    entry.0.benchmarks.push(Benchmark {
                        name: name.to_string(),
                        runs: runs.parse().unwrap_or(1),
                        samples: samples.split(' ').filter_map(|s| s.parse().ok()).collect(),
                        allocations: allocations.parse().unwrap_or_default(),
                        bytes: bytes.parse().unwrap_or_default(),
                        region_allocations: region(0),
                        region_bytes: region(1),
                        regions_set_up: region(2),
                        regions_used: region(3),
                        cuts: regions
                            .get(4)
                            .map_or(Vec::new(), |cuts| cuts.split(' ').filter_map(|cut| cut.parse().ok()).collect()),
                        instructions: instructions.parse().ok(),
                        cycles: cycles.parse().ok(),
                        branch_misses: branches.parse().ok(),
                        l1d_misses: data.parse().ok(),
                        l1i_misses: code.parse().ok(),
                        layouts: Vec::new(),
                    });
                    // The timeout is each benchmark's: its time starts again.
                    if let Some(started) = entry.2.as_mut() {
                        entry.0.duration += now - *started;
                        *started = now;
                    }
                }
            }
            "hooks" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    for line in text.lines() {
                        let mut fields = line.split('\t').map(str::to_string);
                        let (Some(hook), Some(why), at) = (fields.next(), fields.next(), fields.next()) else {
                            continue;
                        };
                        let hooked = Hooked { hook, why, at: at.unwrap_or_default() };
                        if !entry.0.hooks.contains(&hooked) {
                            entry.0.hooks.push(hooked);
                        }
                    }
                }
            }
            "outside" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                    entry.0.outside = true;
                    self.outside.push(node);
                }
            }
            "model" => {
                if let Ok(model) = serde_json::from_str(&text)
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    entry.0.models.push(model);
                }
            }
            "fuzz" => {
                let parts: Vec<&str> = text.split('\0').collect();
                if let [name, inputs, json, file, seed, failed, searched, tried] = parts[..]
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    let input = (failed == "1").then(|| FuzzInput {
                        json: json.to_string(),
                        file: (!file.is_empty()).then(|| file.to_string()),
                        seed: seed.parse().ok(),
                        tried: tried.parse().ok(),
                        reduced_from: None,
                        reduction_timed_out: false,
                    });
                    let (name, inputs, search) =
                        (name.to_string(), inputs.parse().unwrap_or(0), Searched::read(searched));
                    entry.0.fuzz.push(Fuzzed {
                        name,
                        inputs,
                        input,
                        search,
                        timeouts_not_repeated: 0,
                        searched_again: 0,
                    });
                }
            }
            // An input of the search ran past its limit: the worker ends.
            "limit" => {
                if let Some((kind, message)) = text.split_once('\0')
                    && let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                {
                    entry.0.status = Status::Limit { timeout: kind == "timeout", message: message.to_string() };
                }
            }
            "fuzzing" => {
                if let Some((name, progress)) = text.split_once('\0')
                    && let Some(searched) = Searched::read(progress)
                {
                    self.done.push((Note::Fuzzing(node, name.to_string(), searched), sequence));
                }
            }
            "skip" => {
                if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node)
                    // Of several the last told counts, and a panic wins over them.
                    && matches!(entry.0.status, Status::Passed | Status::Skipped(_))
                {
                    entry.0.status = Status::Skipped(text);
                }
            }
            "cleaned" => self.cleaned = true,
            "held" | "panic" => {
                let mut parts = text.splitn(3, '\0').map(str::to_string);
                let mut part = || parts.next().unwrap_or_default();
                let (number, data, text) = (part(), Some(part()).filter(|data| !data.is_empty()), part());
                if kind == "held" {
                    self.held.push(Held { number, node, data, text, line: None });
                } else {
                    let line = self.had(&number).and_then(|held| held.line);
                    if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                        // It is what the test failed with, and not suppressed.
                        if let Some(line) = line
                            && let Some(at) =
                                entry.0.stderr.windows(line.len()).rposition(|part| part == line.as_bytes())
                        {
                            entry.0.stderr.drain(at..at + line.len());
                        }
                        entry.0.panicked(text, data);
                    }
                }
            }
            "had" => _ = self.had(&text),
            "suppressed" => {
                if let Some((number, line)) = text.split_once('\0') {
                    if let Some(held) = self.held.iter_mut().find(|held| held.number == number) {
                        held.line = Some(line.to_string());
                    }
                    if let Some(entry) = self.running.iter_mut().rev().find(|(o, _, _)| o.node == node) {
                        entry.0.stderr.extend_from_slice(line.as_bytes());
                        self.wrote(node, false, line.as_bytes());
                    }
                }
            }
            _ => {}
        }
        self.owners.push(self.running.last().map(|(o, _, _)| o.node));
        self.assign_output();
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
