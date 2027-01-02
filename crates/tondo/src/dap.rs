//! `tondo dap` (toolchain 7.6): the Debug Adapter Protocol on standard
//! input and output, for an editor. Each request becomes a command of the
//! debugger of debug builds; what the program says when it stops or ends
//! goes to the editor as an event when it comes.

use crate::debug::{Running, reached};
use crate::observe::{self, Whose};
use crate::roots::Roots;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The path of the handle of a frame's contexts, before a context's name.
const CONTEXT: &str = "@context ";

/// The path of the scope of a function this one is written in, by its
/// name: a test's suite, a closure's maker.
const OUTER: &str = "@outer ";

/// The key of the function breakpoints among the breakpoints the adapter
/// keeps by file, and the start of a watch's, before its data id.
const FUNCTIONS: &str = "@functions";
/// The key of the breakpoints at events, which the exception filters set.
const EVENTS: &str = "@events";
const DATA: &str = "@data ";

/// The requests that search a replay over the run, which take long in a
/// long run: `cancel` ends them, and the editor shows them as they go.
const SEARCHES: &[&str] = &["diff", "effects", "origins", "seek", "timeline", "when", "why"];

/// The editor's side: messages framed with `Content-Length`, numbered.
#[derive(Clone)]
struct Editor {
    out: Arc<Mutex<(Box<dyn Write + Send>, u64)>>,
}

impl Editor {
    fn send(&self, mut message: Value) {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        out.1 += 1;
        message["seq"] = json!(out.1);
        let text = message.to_string();
        let written = write!(out.0, "Content-Length: {}\r\n\r\n{text}", text.len()).and_then(|()| out.0.flush());
        if let Err(error) = written {
            failed_write("the editor", &error);
        }
    }

    fn event(&self, event: &str, body: Value) {
        self.send(json!({ "type": "event", "event": event, "body": body }));
    }

    /// A request to the editor, whose response the adapter does not wait for.
    fn request(&self, command: &str, arguments: Value) {
        self.send(json!({ "type": "request", "command": command, "arguments": arguments }));
    }

    fn respond(&self, request: &Value, mut body: Result<Value, String>) {
        // The numbers of what it shows in hexadecimal, when the editor asks.
        if request["arguments"]["format"]["hex"] == true
            && let Ok(body) = &mut body
        {
            if let Some(result) = body["result"].as_str() {
                body["result"] = json!(hexadecimal(result));
            }
            for variable in body["variables"].as_array_mut().into_iter().flatten() {
                if let Some(value) = variable["value"].as_str() {
                    variable["value"] = json!(hexadecimal(value));
                }
            }
        }
        let mut response = json!({
            "type": "response", "request_seq": request["seq"], "command": request["command"], "success": body.is_ok(),
        });
        match body {
            Ok(body) => response["body"] = body,
            Err(message) => response["message"] = json!(message),
        }
        self.send(response);
    }
}

/// A value's text with its whole numbers in hexadecimal, but in its texts.
fn hexadecimal(text: &str) -> String {
    let (mut out, mut rest, mut quoted) = (String::new(), text, false);
    while let Some(first) = rest.chars().next() {
        let starts_word = !out.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
        if !quoted && first.is_ascii_digit() && starts_word {
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            let after = rest[digits..].chars().next();
            let number =
                rest[..digits].parse::<u64>().ok().filter(|_| !after.is_some_and(|c| c == '.' || c.is_alphanumeric()));
            match number {
                Some(number) => out.push_str(&format!("{number:#x}")),
                None => out.push_str(&rest[..digits]),
            }
            rest = &rest[digits..];
            continue;
        }
        quoted ^= first == '"' && !out.ends_with('\\');
        out.push(first);
        rest = &rest[first.len_utf8()..];
    }
    out
}

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// What a command to the program fails with once it ended: its end of the
/// connection closed, or its answers stopped.
const ENDED: &str = "the program ended";

/// Says on standard error, once for each side, a write the adapter could not
/// make: which end closed, as a session that ends tells no more.
fn failed_write(to: &'static str, error: &std::io::Error) {
    static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&to) {
        said.push(to);
        eprintln!("tondo dap: could not write to {to}: {error}");
    }
}

/// How long the adapter waits for the program to answer a command.
const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Replies on the program's socket are ordered but have no request id.
#[derive(Clone, Copy, PartialEq)]
enum Replies {
    Ready,
    /// A reply may still arrive, or it may never come.
    Uncertain,
    /// A read-only `sources` was sent after it. Wait for that reply.
    UntilSources,
}

/// What the program does until `configurationDone`, which lets it go on.
#[derive(Clone, Copy, PartialEq)]
enum Until {
    /// It waits for that: before `main`, or where a held recording starts.
    Waits,
    /// It runs, or stands at a stop the editor was told of, which is the
    /// editor's to go on from: `configurationDone` leaves it as it is.
    Told,
    /// It runs, and what answers for a build without probes tells of a stop
    /// only once it is asked to go on.
    Untold,
}

/// The program being debugged: the connection, the answers to commands,
/// and the program it started.
struct Debuggee {
    pid: u32,
    writer: UnixStream,
    answers: mpsc::Receiver<Value>,
    replies: Replies,
    /// One limit for the whole inspection, including any late replies.
    deadline: Option<Instant>,
    wait: std::time::Duration,
    child: Option<std::process::Child>,
    /// Where relative paths of the program's sources are.
    root: PathBuf,
    /// What each `variablesReference` names, until the program goes on: a
    /// task, a frame of its stack, and a path in it, empty for the frame's
    /// bindings.
    handles: Vec<(u64, u64, String)>,
    /// How many times the handles were forgotten: a table's next page is
    /// of the stop its first was.
    forgotten: u64,
    /// The calls of the line a task stopped at that `stepIn` can go into,
    /// by their `targetId`.
    targets: Vec<String>,
    /// Where what the program says goes, for a process that takes over.
    pumped: Pumped,
    /// A replay, which goes back by running its recording again; whether
    /// it kept a checkpoint where it stopped last; and the stop to tell
    /// the editor after the answer to the request that went back.
    replaying: Option<crate::debug::Replaying>,
    kept: bool,
    after: Option<Value>,
    until: Until,
    /// It started as the copy of a held recording.
    copy: bool,
    /// Where the program's files came from, and those given a reference.
    roots: Roots,
    sources: Vec<String>,
}

/// A frame's id: its task, and its place in the task's stack.
/// The frames after a task's stack, where it was spawned, from this index.
const SPAWNED: u64 = 9_000;

fn frame_id(task: u64, index: u64) -> u64 {
    task * 10_000 + index
}

fn frame_of(id: u64) -> (u64, u64) {
    (id / 10_000, id % 10_000)
}

impl Debuggee {
    /// The program went on, or elsewhere in its run, as the editor asked: from
    /// then on it no longer stands at its entry for `configurationDone`.
    fn went(&mut self) {
        self.until = Until::Told;
        self.forget();
    }

    /// Asks the program to go on, by `command`. Refused, it stands where it
    /// did, at its entry too.
    fn go(&mut self, command: &str) -> Result<(), String> {
        self.forget();
        self.ask(command)?;
        self.until = Until::Told;
        Ok(())
    }

    /// Forgets the references, as what they lead to is another.
    fn forget(&mut self) {
        self.handles.clear();
        self.forgotten += 1;
        self.kept = false;
    }

    /// Tells the editor that the program stands where it starts: before `main`,
    /// or, as the copy of a held recording, in the task that it was taken in.
    /// It is the editor's to go on from.
    fn stands_at_entry(&mut self) {
        self.until = Until::Told;
        let tasks = if self.copy { self.ask("tasks").unwrap_or_default() } else { Value::Null };
        let copied = tasks["tasks"].as_array().into_iter().flatten().find(|task| task["why"] == "checkpoint");
        let task = copied.and_then(|task| task["task"].as_u64()).unwrap_or(1);
        let stop = json!({ "reason": "entry", "threadId": task, "allThreadsStopped": true });
        self.pumped.events.event("stopped", stop);
    }

    /// A replay's process stopped where the debugger went back to takes
    /// over: the debugger talks to it, the old one ends, and the editor
    /// hears the stop after the answer.
    fn take_over(&mut self, mut running: Running, session: crate::debug::Session, stop: &Value) {
        // Its output, to the editor's console: the end of each stream counts
        // toward the program's.
        let tested = self.replaying.as_ref().and_then(|r| r.test);
        let streams = match &mut running {
            Running::Started(child) => (
                child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
                child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
            ),
            Running::Forked(_, output) => match output.take() {
                Some((out, error)) => {
                    (Some(Box::new(out) as Box<dyn Read + Send>), Some(Box::new(error) as Box<dyn Read + Send>))
                }
                None => (None, None),
            },
        };
        let opened = usize::from(streams.0.is_some()) + usize::from(streams.1.is_some());
        self.pumped.streams.fetch_add(opened, std::sync::atomic::Ordering::SeqCst);
        forward(streams, &self.pumped.events, &self.pumped.drained, tested);
        let (answer, answers) = mpsc::channel();
        let pumped = self.pumped.clone();
        let said = session.said;
        // The old process's end, which comes next, ends nothing.
        let id = self.pumped.current.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        std::thread::spawn(move || pumped.pump(id, said.into_iter().map(Ok), answer));
        self.writer = session.writer;
        self.answers = answers;
        self.replies = Replies::Ready;
        // It keeps checkpoints as it runs, to go back from.
        let _ = self.ask(crate::debug::CHECKPOINTING);
        self.pid = running.pid();
        // The first process is the adapter's; those after, the replay's.
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            crate::debug::disown(-(child.id() as i32));
        }
        if let Some(replaying) = self.replaying.as_mut() {
            replaying.take_over(running);
        }
        self.went();
        let stop = &stop["stopped"];
        self.after = Some(json!({ "reason": "step", "threadId": stop["task"], "allThreadsStopped": true,
            "description": stop["why"], "text": stop["why"] }));
    }

    /// On to probe `to` of the replay, or back to it from a checkpoint; the
    /// editor hears the stop, which says `why` when it goes back.
    fn seek(&mut self, to: u64, why: String) -> Result<(), String> {
        self.keep();
        let tick = self.ask("tick")?["tick"].as_u64().unwrap_or(0);
        if to > tick {
            return self.go(&format!("seek {to}"));
        }
        self.adopt();
        let replaying = self.replaying.as_mut().expect("a replay");
        let (running, session, stop) = replaying.reach(to, why, true)?;
        self.take_over(running, session, &stop);
        Ok(())
    }

    /// The checkpoints the replay kept as it ran, kept for going back.
    fn adopt(&mut self) {
        let kept = std::mem::take(&mut *self.pumped.checkpointed.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(replaying) = self.replaying.as_mut() {
            for (tick, pid) in kept {
                replaying.adopt(tick, pid);
            }
        }
    }

    /// A checkpoint where a replay stopped, once.
    fn keep(&mut self) {
        self.adopt();
        if self.kept || self.replaying.is_none() {
            return;
        }
        self.kept = true;
        let mut replaying = self.replaying.take();
        if let Some(replaying) = replaying.as_mut() {
            replaying.keep(&mut |command| self.ask(command));
        }
        self.replaying = replaying;
    }

    /// A reference to what a path names in a frame, for `variables`.
    fn handle(&mut self, task: u64, frame: u64, path: String) -> u64 {
        self.handles.push((task, frame, path));
        self.handles.len() as u64
    }

    fn ask(&mut self, command: &str) -> Result<Value, String> {
        let answer = self.answer(command)?;
        if let Some(error) = answer["error"].as_str() {
            return Err(error.to_string());
        }
        // How the program stops, which a replay run again takes too.
        let word = command.split(' ').next().unwrap_or_default();
        if let Some(replaying) = self.replaying.as_mut()
            && matches!(word, "break" | "delete" | "catch" | "steps")
        {
            replaying.set(command);
        }
        Ok(answer)
    }

    /// What a command to the program fails with once its connection ended.
    fn ended(&self) -> &'static str {
        if self.pumped.via.is_some() { observe::LOST } else { ENDED }
    }

    fn timeout(&self) -> String {
        format!(
            "the program has not answered for {} seconds; the session goes on, and ends when the program does",
            self.wait.as_secs()
        )
    }

    fn remaining(&self, deadline: Instant) -> Result<std::time::Duration, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(self.timeout()) } else { Ok(left) }
    }

    fn send(&mut self, command: &str, deadline: Instant) -> Result<(), String> {
        use std::io::ErrorKind;
        let left = self.remaining(deadline)?;
        self.writer.set_write_timeout(Some(left)).and_then(|()| writeln!(self.writer, "{command}")).map_err(|error| {
            if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
                self.replies = Replies::Uncertain;
                self.timeout()
            } else {
                failed_write("the program", &error);
                self.ended().to_string()
            }
        })
    }

    fn receive(&self, deadline: Instant) -> Result<Value, String> {
        let left = self.remaining(deadline)?;
        self.answers.recv_timeout(left.min(self.wait)).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => self.timeout(),
            mpsc::RecvTimeoutError::Disconnected => self.ended().to_string(),
        })
    }

    /// Only `sources` answers with a sources string. Once it arrives all
    /// earlier replies have passed, even if the missing one never came.
    /// A marker still on its way serves the next request too.
    fn synchronize(&mut self, deadline: Instant) -> Result<(), String> {
        if self.replies == Replies::Uncertain {
            self.send("sources", deadline)?;
            self.replies = Replies::UntilSources;
        }
        while self.replies == Replies::UntilSources {
            if self.receive(deadline)?["sources"].is_string() {
                self.replies = Replies::Ready;
            }
        }
        Ok(())
    }

    /// The answer as it is, with its `error`: a reload reads why the
    /// program refused it. Never repeat the command on a timeout.
    fn answer(&mut self, command: &str) -> Result<Value, String> {
        let deadline = self.deadline.unwrap_or_else(|| Instant::now() + ANSWER_WAIT);
        self.synchronize(deadline)?;
        self.send(command, deadline)?;
        self.replies = if command == "sources" { Replies::UntilSources } else { Replies::Uncertain };
        let answer = self.receive(deadline)?;
        self.replies = Replies::Ready;
        Ok(answer)
    }
}

/// What the debugger builds, for debugging: a program, live or not, and a
/// project's tests, with the identity of each node of their tree; none
/// when it does not compile.
pub struct Builds<'a> {
    pub program: BuildProgram<'a>,
    pub tests: BuildTests<'a>,
    pub fetch_sources: bool,
}

pub type BuildProgram<'a> = &'a dyn Fn(&Path, bool) -> Result<Option<PathBuf>, String>;
pub type BuildTests<'a> = &'a dyn Fn(&Path) -> Result<Option<(PathBuf, Vec<String>)>, String>;

/// What a frame of the runner inside a test build shows in the editor's
/// console (testing 7): `\x1e<nonce> <sequence>` alone marks the output so
/// far; a frame, its kind, node and the length of the payload that follows,
/// which says how the test debugged, `tested`, ended, or what it logged. That one
/// is alone in its run, so another entry that fails is a suite around it, or the
/// root, where no entry runs.
pub(crate) fn test_frame(header: &str, stream: &mut impl BufRead, tested: Option<u32>) -> Option<String> {
    let words: Vec<&str> = header.split_whitespace().collect();
    let [_, _, kind, node, length] = words[..] else { return None };
    let mut payload = vec![0; length.parse().ok()?];
    stream.read_exact(&mut payload).ok()?;
    let payload = String::from_utf8_lossy(&payload);
    let payload: Vec<&str> = match kind {
        // The number of a panic and its data are for `tondo test`.
        "panic" => payload.splitn(3, '\0').last().into_iter().collect(),
        "suppressed" => payload.splitn(2, '\0').skip(1).collect(),
        _ => payload.split('\0').filter(|part| !part.is_empty()).collect(),
    };
    let this = node.parse().ok() == tested;
    match kind {
        "suppressed" => Some(payload.concat()),
        "error" | "panic" if tested.is_some() => {
            let failed = match node {
                _ if this => "the test",
                "0" => "the program",
                _ => "a suite around the test",
            };
            Some(format!("{failed} failed: {}\n", payload.join(": ").trim_end()))
        }
        "end" if this => Some("the test passed\n".into()),
        "log" => Some(format!("{}\n", payload.join(" "))),
        _ => None,
    }
}

/// Serves an editor until it disconnects or its end of the input closes.
pub fn serve(builds: Builds) -> Result<(), String> {
    // A program that ended, or an editor that went away, fails a write,
    // which the session answers, instead of ending the adapter.
    crate::serving();
    // An editor that ends the adapter by a signal ends what it debugs too.
    crate::debug::end_owned_on_signals();
    let editor = Editor { out: Arc::new(Mutex::new((Box::new(std::io::stdout()), 0))) };
    // What the editor sends is read while a request runs, as a long search
    // of a replay: its `cancel` ends it.
    let (requests, incoming) = mpsc::channel();
    let running = Arc::new(AtomicU64::new(0));
    let (reader, watched) = (editor.clone(), running.clone());
    std::thread::spawn(move || {
        let mut input = BufReader::new(std::io::stdin());
        while let Some(request) = read_message(&mut input) {
            if matches!(request["command"].as_str(), Some("disconnect" | "terminate")) {
                observe::LEFT.store(true, Ordering::SeqCst);
            }
            if request["command"] != "cancel" || request["type"] != "request" {
                if requests.send(request).is_err() {
                    return;
                }
                continue;
            }
            let arguments = &request["arguments"];
            let searching = watched.load(Ordering::SeqCst);
            if searching != 0
                && (arguments["requestId"] == searching || arguments["progressId"] == searching.to_string().as_str())
            {
                crate::debug::cancel_search();
            }
            reader.respond(&request, Ok(json!({})));
        }
        observe::LEFT.store(true, Ordering::SeqCst);
    });
    let mut debuggee: Option<Debuggee> = None;
    let mut dumped: Option<Dumped> = None;
    let mut progress = false;
    let mut breakpoints: std::collections::HashMap<String, Vec<u64>> = std::collections::HashMap::new();
    while let Ok(request) = incoming.recv() {
        // The editor's answers to the adapter's own requests.
        if request["type"] == "response" {
            continue;
        }
        let arguments = &request["arguments"];
        let command = request["command"].as_str().unwrap_or_default();
        // A dump: tasks to look at, which do not run.
        if let Some(dumped) = &dumped
            && !matches!(command, "initialize" | "launch" | "disconnect" | "terminate")
        {
            let result = dumped.answer(command, arguments, builds.fetch_sources);
            editor.respond(&request, result);
            if command == "configurationDone" {
                let first = dumped.tasks.first().map_or(json!(1), |t| t["id"].clone());
                let text = dumped.summary.lines().next().unwrap_or_default();
                editor.event(
                    "stopped",
                    json!({ "reason": "entry", "description": text, "threadId": first, "allThreadsStopped": true }),
                );
            }
            continue;
        }
        let result: Result<Value, String> = match command {
            "initialize" => {
                progress = arguments["supportsProgressReporting"] == true;
                Ok(json!({
                "supportsConfigurationDoneRequest": true,
                "supportsCancelRequest": true,
                "supportsTerminateThreadsRequest": true,
                "supportsBreakpointLocationsRequest": true,
                "supportsLoadedSourcesRequest": true,
                "supportsClipboardContext": true,
                "supportsValueFormattingOptions": true,
                "supportsReadMemoryRequest": true,
                "supportsWriteMemoryRequest": true,
                "supportsDisassembleRequest": true,
                "supportsConditionalBreakpoints": true,
                "supportsHitConditionalBreakpoints": true,
                "supportsLogPoints": true,
                "supportsTerminateRequest": true,
                "supportsEvaluateForHovers": true,
                "supportsRestartFrame": true,
                "supportsExceptionInfoRequest": true,
                "supportsSetVariable": true,
                "supportsSetExpression": true,
                "supportsCompletionsRequest": true,
                "supportsStepInTargetsRequest": true,
                "supportsStepBack": true,
                "supportsGotoTargetsRequest": true,
                "completionTriggerCharacters": ["."],
                "supportsFunctionBreakpoints": true,
                "supportsDataBreakpoints": true,
                "exceptionBreakpointFilters": [
                    { "filter": "panic", "label": "Panics", "description": "Stop where a task panics and no recover stops it", "default": true,
                      "supportsCondition": true, "conditionDescription": "Codes or names of panics, as `P0001 checked-overflow`" },
                    { "filter": "error", "label": "Errors", "description": "Stop where an error starts: a fail, or a ? on what the standard library failed with", "default": false,
                      "supportsCondition": true, "conditionDescription": "Types of errors, as `ConfigError json.DecodeError`" },
                    { "filter": "spawn", "label": "Task Starts", "description": "Stop a task at its first line", "default": false },
                    { "filter": "send", "label": "Channel Sends", "description": "Stop a task as it sends on a channel", "default": false },
                    { "filter": "receive", "label": "Channel Receives", "description": "Stop a task as it receives from a channel", "default": false },
                    { "filter": "wait", "label": "Long Waits", "description": "Stop a task that waited long for something of the program's, as a lock, a channel or a task", "default": false,
                      "supportsCondition": true, "conditionDescription": "Milliseconds, 100 by default" }
                ],
                }))
            }
            // With a dump, or no program, there is nothing to end.
            "disconnect" | "terminate" if dumped.is_some() || debuggee.is_none() => Ok(json!({})),
            "launch" if arguments["dump"].is_string() => {
                let path = PathBuf::from(arguments["dump"].as_str().unwrap_or_default());
                let root = arguments["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
                match observe::opened(&root.join(&path)) {
                    Ok((summary, tasks, heap, roots, requests)) => {
                        editor.event("output", json!({ "category": "console", "output": summary.clone() }));
                        let (opened, sources) = Default::default();
                        dumped = Some(Dumped { summary, tasks, heap, root, roots, sources, opened, requests });
                        editor.respond(&request, Ok(json!({})));
                        editor.event("initialized", json!({}));
                        continue;
                    }
                    Err(message) => Err(message),
                }
            }
            "launch" | "attach" => match start(command, arguments, &builds, &editor) {
                Ok(started) => {
                    debuggee = Some(started);
                    editor.respond(&request, Ok(json!({})));
                    editor.event("initialized", json!({}));
                    continue;
                }
                Err(message) => Err(message),
            },
            _ => match debuggee.as_mut() {
                None => Err("launch or attach first".to_string()),
                Some(program) if program.replaying.is_some() && SEARCHES.contains(&command) => {
                    let seq = request["seq"].as_u64().unwrap_or(0);
                    let id = seq.to_string();
                    // Ready for a `cancel` before the editor can send one.
                    crate::debug::search_begins();
                    running.store(seq, Ordering::SeqCst);
                    if progress {
                        let title = "Searching the run";
                        let body = json!({ "progressId": id, "title": title, "requestId": seq, "cancellable": true });
                        editor.event("progressStart", body);
                    }
                    let result = handle(program, command, arguments, &mut breakpoints, builds.fetch_sources);
                    running.store(0, Ordering::SeqCst);
                    if progress {
                        editor.event("progressEnd", json!({ "progressId": id }));
                    }
                    // What it found before is not an answer.
                    match crate::debug::search_cancelled() {
                        true => Err(crate::debug::CANCELLED.to_string()),
                        false => result,
                    }
                }
                Some(program) => handle(program, command, arguments, &mut breakpoints, builds.fetch_sources),
            },
        };
        let ending = matches!(command, "disconnect" | "terminate");
        editor.respond(&request, result);
        // Where a replay went back to, after the answer.
        if let Some(stop) = debuggee.as_mut().and_then(|program| program.after.take()) {
            editor.event("stopped", stop);
        }
        if ending {
            end(debuggee.take());
            editor.event("terminated", json!({}));
            return Ok(());
        }
    }
    // Its input ended with no `disconnect`, as when an editor is killed.
    end(debuggee);
    Ok(())
}

/// Ends the session of `debuggee`, and the program if the adapter started it:
/// one it attached to goes on.
fn end(debuggee: Option<Debuggee>) {
    let Some(mut program) = debuggee else { return };
    // The editor ends the session itself.
    program.pumped.current.store(0, std::sync::atomic::Ordering::SeqCst);
    let _ = program.writer.shutdown(std::net::Shutdown::Both);
    if let Some(child) = program.child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
        crate::debug::disown(-(child.id() as i32));
    }
    program.adopt();
    if let Some(replaying) = program.replaying.as_mut() {
        replaying.end();
    }
}

/// The reference to the bytes of a part of a binding, when they are
/// known: not those of a part of a map, say.
fn memory_of(program: &mut Debuggee, path: &str) -> Result<Option<String>, String> {
    // A build without probes can refuse `memories`. A timeout, however,
    // ends the inspection, even on the first of a page of children.
    let found = program.answer(&format!("memories {path}"))?;
    Ok(found["memories"][path].as_u64().map(|memory| format!("{memory:#x}")))
}

/// The address a memory request names: its reference and offset.
fn memory_address(arguments: &Value) -> Result<u64, String> {
    let reference = arguments["memoryReference"].as_str().unwrap_or_default();
    let address = u64::from_str_radix(reference.trim_start_matches("0x"), 16);
    let address = address.map_err(|_| format!("`{reference}` is not an address"))?;
    Ok(address.wrapping_add_signed(arguments["offset"].as_i64().unwrap_or(0)))
}

/// The address of an instruction the editor is given.
fn hex_of(instruction: &Value) -> Option<u64> {
    u64::from_str_radix(instruction["address"].as_str()?.trim_start_matches("0x"), 16).ok()
}

fn from_hex(hex: &str) -> Vec<u8> {
    let digit = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    hex.as_bytes().chunks(2).filter_map(digit).collect()
}

fn from_base64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut word, mut bits) = (0u32, 0);
    for byte in text.bytes().filter(|&b| b != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("the data is not base64".to_string()),
        };
        word = word << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((word >> bits) as u8);
        }
    }
    Ok(out)
}

/// A dump the editor looks at (`launch` with `dump`): its tasks as
/// threads, their stacks, and what the memory held.
struct Dumped {
    summary: String,
    tasks: Vec<Value>,
    heap: Value,
    root: PathBuf,
    /// Where the program's files came from, and those given a reference.
    roots: Roots,
    sources: std::cell::RefCell<Vec<String>>,
    /// The bindings or parts each reference above `OPENED` opens to.
    opened: std::cell::RefCell<Vec<Value>>,
    /// What the requests did, as `observe::timelines` gives it.
    requests: Value,
}

/// References to what a dump's values open to start past those of tasks.
const OPENED: u64 = 1 << 40;

impl Dumped {
    /// A reference to what `value`, a list, opens to.
    fn open(&self, value: Value) -> u64 {
        let mut opened = self.opened.borrow_mut();
        opened.push(value);
        OPENED + opened.len() as u64 - 1
    }

    /// What the dump holds of the frame at `index` of a task's stack.
    fn frame(&self, thread: u64, index: u64) -> Option<&Value> {
        observe::frame_of_task(self.tasks.iter().find(|t| t["id"] == thread)?, index as usize)
    }

    fn answer(&self, command: &str, arguments: &Value, fetch_sources: bool) -> Result<Value, String> {
        let task = |id: &Value| self.tasks.iter().find(|t| t["id"] == *id);
        match command {
            "setBreakpoints" => Ok(json!({ "breakpoints": [] })),
            "requests" => Ok(pictured(self.requests.clone())),
            "source" => Ok(source_text(&self.roots, &self.sources.borrow(), arguments, fetch_sources)),
            "setExceptionBreakpoints" | "configurationDone" => Ok(json!({})),
            "threads" => {
                let threads: Vec<Value> = self
                    .tasks
                    .iter()
                    .map(|t| {
                        let serves = t["request"].as_str().map_or(String::new(), |it| format!(" {it}"));
                        let place = match t["ready"].is_object() {
                            true => format!(" {}", crate::observe::ready_place(&t["ready"])),
                            false => String::new(),
                        };
                        let name = format!(
                            "task {} ({}) {}{place}{serves}",
                            t["id"],
                            t["runs"].as_str().unwrap_or_default(),
                            t["state"].as_str().unwrap_or_default()
                        );
                        json!({ "id": t["id"], "name": name })
                    })
                    .collect();
                Ok(json!({ "threads": threads }))
            }
            "stackTrace" => {
                let id = &arguments["threadId"];
                let lines = task(id).and_then(|t| t["stack"].as_array()).cloned().unwrap_or_default();
                let thread = id.as_u64().unwrap_or(0);
                let frames: Vec<Value> = lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| {
                        let text = line.as_str().unwrap_or_default();
                        let mut frame =
                            json!({ "id": frame_id(thread, index as u64), "name": text, "line": 0, "column": 0 });
                        if let Some((place, function)) = text.split_once(" in ")
                            && let Some((file, line)) = place.rsplit_once(':')
                        {
                            frame["name"] = json!(function);
                            frame["line"] = json!(line.parse::<u64>().unwrap_or(0));
                            frame["column"] = json!(1);
                            frame["source"] =
                                source_of(&self.root, &self.roots, &mut self.sources.borrow_mut(), file, true);
                        }
                        frame
                    })
                    .collect();
                Ok(json!({ "stackFrames": frames, "totalFrames": frames.len() }))
            }
            "scopes" => {
                let (thread, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(0));
                let mut scopes = vec![
                    json!({ "name": "Task", "variablesReference": thread + 1, "expensive": false }),
                    json!({ "name": "Memory", "variablesReference": 1, "expensive": false }),
                ];
                if let Some(frame) = self.frame(thread, index) {
                    let reference = self.open(frame["bindings"].clone());
                    scopes
                        .insert(0, json!({ "name": "Bindings", "variablesReference": reference, "expensive": false }));
                }
                Ok(json!({ "scopes": scopes }))
            }
            // What the dump holds of a binding or part of the frame.
            "evaluate" => {
                let (thread, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(0));
                let path = arguments["expression"].as_str().unwrap_or_default().trim();
                let frame = self.frame(thread, index).ok_or("this frame has no bindings in the dump")?;
                let value = observe::dumped_value(frame, path)
                    .ok_or(format!("the dump has no `{path}` here: it holds the bindings and their parts"))?;
                let parts = &value["parts"];
                let opens = parts.as_array().is_some_and(|parts| !parts.is_empty());
                let reference = if opens { self.open(parts.clone()) } else { 0 };
                Ok(json!({ "result": value["value"], "type": value["type"], "variablesReference": reference }))
            }
            // The memory by where it was made, or a task's state.
            "variables" => {
                let reference = arguments["variablesReference"].as_u64().unwrap_or(0);
                if reference >= OPENED {
                    let list = self.opened.borrow().get((reference - OPENED) as usize).cloned().unwrap_or_default();
                    let mut variables = Vec::new();
                    for part in list.as_array().into_iter().flatten() {
                        let parts = &part["parts"];
                        let opens = parts.as_array().is_some_and(|parts| !parts.is_empty());
                        let reference = if opens { self.open(parts.clone()) } else { 0 };
                        let mut variable =
                            json!({ "name": part["name"], "value": part["value"], "variablesReference": reference });
                        if part["type"].is_string() {
                            variable["type"] = part["type"].clone();
                        }
                        variables.push(variable);
                    }
                    return Ok(json!({ "variables": variables }));
                }
                let variables: Vec<Value> = if reference == 1 {
                    let sites = self.heap["sites"].as_array().cloned().unwrap_or_default();
                    sites
                        .iter()
                        .take(100)
                        .map(|site| {
                            let value = format!("{} bytes in {} objects", site["bytes"], site["objects"]);
                            json!({ "name": format!("{} at {}", site["kind"].as_str().unwrap_or_default(), site["site"].as_str().unwrap_or_default()), "value": value, "variablesReference": 0 })
                        })
                        .collect()
                } else {
                    let Some(task) = task(&json!(reference - 1)) else { return Ok(json!({ "variables": [] })) };
                    let mut rows = vec![
                        ("state", task["state"].clone()),
                        ("runs", task["runs"].clone()),
                        ("cancelled", task["cancelled"].clone()),
                    ];
                    if let Some(spawned) = task["spawned"].as_array().and_then(|s| s.first()) {
                        rows.push(("spawned at", spawned.clone()));
                    }
                    for lock in task["locks"].as_array().into_iter().flatten() {
                        rows.push(("holds a lock taken at", lock.clone()));
                    }
                    rows.into_iter()
                        .map(|(name, value)| {
                            let value = value.as_str().map_or(value.to_string(), str::to_string);
                            json!({ "name": name, "value": value, "variablesReference": 0 })
                        })
                        .collect()
                };
                Ok(json!({ "variables": variables }))
            }
            _ => Err("a dump does not run: it shows the program as it was when it was dumped".into()),
        }
    }
}

/// Where what a program says goes: events to the editor, the stop at the
/// start only when it asked for it, and the end once the program's output
/// was read; answers to the command waiting for them.
#[derive(Clone)]
struct Pumped {
    events: Editor,
    entry: bool,
    drained: Arc<(Mutex<usize>, std::sync::Condvar)>,
    /// The program's output streams, as replays that take over add theirs.
    streams: Arc<std::sync::atomic::AtomicUsize>,
    /// The checkpoints a replay kept as it ran, by probe and process.
    checkpointed: Arc<Mutex<Vec<(u64, u32)>>>,
    /// Which pump's end ends the session: the one of the process the
    /// debugger talks to, which a replay that takes over replaces; none
    /// once the editor ended it.
    current: Arc<std::sync::atomic::AtomicU64>,
    /// Whether the program said that it waits before `main`.
    waits: Arc<std::sync::atomic::AtomicBool>,
    /// What reaches the program, where it is not here.
    via: Option<observe::Via>,
}

impl Pumped {
    /// What the program says, `Err` for a line that cannot be read, until
    /// its connection ends. A program that ends without saying so, as one
    /// killed, ends the session all the same, as does a line it cannot
    /// read, which the editor is shown.
    fn pump(self, id: u64, values: impl Iterator<Item = Result<Value, String>>, answer: mpsc::Sender<Value>) {
        let Pumped { events, entry, drained: read_out, streams, checkpointed, current, waits, via } = self;
        let drain = || {
            let (count, ended) = &*read_out;
            let count = count.lock().unwrap_or_else(|e| e.into_inner());
            let wait = std::time::Duration::from_secs(2);
            let opened = streams.load(std::sync::atomic::Ordering::SeqCst);
            drop(ended.wait_timeout_while(count, wait, |count| *count < opened));
        };
        let mut told = false;
        for value in values {
            let value = match value {
                Ok(value) => value,
                Err(line) => {
                    let line: String = line.chars().take(200).collect();
                    let output = format!("the debugger could not read what the program said, and stops: {line}\n");
                    events.event("output", json!({ "category": "console", "output": output }));
                    break;
                }
            };
            if let Some(stop) = value.get("stopped") {
                if stop["why"] == "start" {
                    waits.store(true, std::sync::atomic::Ordering::SeqCst);
                    if !entry {
                        continue;
                    }
                }
                let why = stop["why"].as_str().unwrap_or_default();
                let reason = match why {
                    "start" => "entry",
                    "step" | "history" => "step",
                    "goto" => "goto",
                    "pause" => "pause",
                    _ if why.starts_with("panic[") || why.starts_with("error: ") => "exception",
                    _ if why.starts_with("watch ") => "data breakpoint",
                    _ => "breakpoint",
                };
                let mut body =
                    json!({ "reason": reason, "threadId": stop["task"], "allThreadsStopped": stop["alone"] != true });
                if reason == "exception" || reason == "data breakpoint" {
                    body["text"] = json!(why);
                    body["description"] = json!(why);
                }
                events.event("stopped", body);
            } else if let Some(logged) = value["logged"].as_str() {
                events.event("output", json!({ "category": "console", "output": format!("{logged}\n") }));
            } else if let Some(captured) = value.get("captured") {
                // A capture, in the console: where, and each binding.
                let locals: Vec<String> = captured["locals"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| {
                        format!(
                            "{} = {}",
                            l["name"].as_str().unwrap_or_default(),
                            l["value"].as_str().unwrap_or_default()
                        )
                    })
                    .collect();
                let at = captured["at"].as_str().unwrap_or_default();
                let output = format!("captured at {at}: {}\n", locals.join(", "));
                events.event("output", json!({ "category": "console", "output": output, "data": captured }));
            } else if let (Some(tick), Some(pid)) =
                (value["checkpointed"]["tick"].as_u64(), value["checkpointed"]["pid"].as_u64())
            {
                checkpointed.lock().unwrap_or_else(|e| e.into_inner()).push((tick, pid as u32));
            } else if let Some(pid) = value["child"]["pid"].as_u64() {
                // A child it follows, which the editor debugs in a session
                // of its own; a debug build of Tondo waits for it.
                let program = value["child"]["program"].as_str().unwrap_or_default();
                let name = format!(
                    "{} ({pid})",
                    Path::new(program).file_name().map_or(program.into(), |n| n.to_string_lossy())
                );
                // In a replay, its own recording, replayed too.
                if let Some(recording) = value["child"]["recording"].as_str() {
                    let configuration = json!({
                        "type": "tondo", "request": "launch", "name": name, "replay": recording, "followChildren": true,
                    });
                    events.request("startDebugging", json!({ "request": "launch", "configuration": configuration }));
                    continue;
                }
                let configuration = json!({ "type": "tondo", "request": "attach", "name": name, "processId": pid });
                // Once it listens, which a program that is not Tondo's never
                // does, and one on a busy machine after a while: until it ends,
                // or the editor ends the session.
                let editor = events.clone();
                let current = current.clone();
                std::thread::spawn(move || {
                    for look in 0.. {
                        if observe::serves(pid as u32) {
                            break;
                        }
                        if !observe::alive(pid as u32) || current.load(std::sync::atomic::Ordering::SeqCst) != id {
                            return;
                        }
                        std::thread::sleep(until_the_next(look));
                    }
                    editor.request("startDebugging", json!({ "request": "attach", "configuration": configuration }));
                });
            } else if let Some(id) = value.get("unwatched") {
                let why = value["why"].as_str().unwrap_or_default();
                let breakpoint = json!({ "id": id, "verified": false, "message": format!("the watch ended: {why}") });
                events.event("breakpoint", json!({ "reason": "changed", "breakpoint": breakpoint }));
            } else if value.get("exited").is_some() {
                drain();
                events.event("terminated", json!({}));
                told = true;
            } else if answer.send(value).is_err() {
                break;
            }
        }
        // The connection ended, or could not be read, and the program did
        // not say it ended: the session ends, unless another process took
        // over or the editor ended it.
        if !told && current.load(std::sync::atomic::Ordering::SeqCst) == id {
            drain();
            if let Some(why) = via.as_ref().and_then(observe::why_lost) {
                let output = format!("{why}\n");
                events.event("output", json!({ "category": "console", "output": output }));
            }
            events.event("terminated", json!({}));
        }
    }
}

/// How long after its look number `look` the adapter looks again whether a child
/// listens: soon for the first five seconds, when one of Tondo's starts, and then
/// less and less, up to a second, as one that is not Tondo's never does.
fn until_the_next(look: u32) -> std::time::Duration {
    const SOON: std::time::Duration = std::time::Duration::from_millis(20);
    const SOON_FOR: u32 = 250;
    let longer = 1 << (look.saturating_sub(SOON_FOR) / 10).min(6);
    (SOON * longer).min(std::time::Duration::from_secs(1))
}

/// The program's output, to the editor's console as it comes; each stream
/// counts in `drained` once read to its end.
#[allow(clippy::type_complexity)]
fn forward(
    (stdout, stderr): (Option<Box<dyn Read + Send>>, Option<Box<dyn Read + Send>>),
    editor: &Editor,
    drained: &Arc<(Mutex<usize>, std::sync::Condvar)>,
    tested: Option<u32>,
) {
    for (stream, category) in [(stdout, "stdout"), (stderr, "stderr")] {
        let Some(stream) = stream else { continue };
        let editor = editor.clone();
        let drained = drained.clone();
        std::thread::spawn(move || {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            while matches!(stream.read_line(&mut line), Ok(n) if n > 0) {
                let shown = match line.strip_prefix('\x1e') {
                    // A test's frame, from the runner inside a test build.
                    Some(frame) => test_frame(frame, &mut stream, tested),
                    None => Some(std::mem::take(&mut line)),
                };
                if let Some(output) = shown {
                    editor.event("output", json!({ "category": category, "output": output }));
                }
                line.clear();
            }
            let (count, ended) = &*drained;
            *count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            ended.notify_all();
        });
    }
}

/// A file as a frame names it for the editor: where it is here, if it is as
/// the build had it; or a reference, which `source` answers from the commit
/// it was built from, when the editor opens it, as if it were here; or its
/// name alone, for a name that leads nowhere it may be read
/// (`debug::source_for_editor`). `dumped` says the frame is a dump's.
fn source_of(root: &Path, roots: &Roots, sources: &mut Vec<String>, file: &str, dumped: bool) -> Value {
    use crate::roots::Found;
    if !dumped {
        let here = crate::debug::source_for_editor(root, file);
        // Keep the recording's own copy, and a live program's own paths.
        if here.as_ref().is_some_and(|p| *p != root.join(file))
            || roots.find(root, file, !crate::debug::replaying()) != Found::Elsewhere
        {
            return editor_source(file, here);
        }
    } else {
        match roots.find(root, file, false) {
            Found::Lost => return editor_source(file, None),
            Found::Same(path) | Found::Changed(path) => return editor_source(file, Some(path)),
            Found::Elsewhere => {}
        }
    }
    let at = sources.iter().position(|known| known == file).unwrap_or_else(|| {
        sources.push(file.to_string());
        sources.len() - 1
    });
    let origin = if file.starts_with('<') { "of this tondo" } else { "at the commit it was built from" };
    json!({ "name": file, "path": file, "sourceReference": at + 1, "origin": origin })
}

/// A file for the editor: its name, and where it is when it may be read.
fn editor_source(file: &str, here: Option<PathBuf>) -> Value {
    match here {
        Some(here) => json!({ "name": file, "path": here.display().to_string() }),
        None => json!({ "name": file }),
    }
}

/// The text of a file `source_of` gave a reference to; what cannot come
/// says where the file is.
fn source_text(roots: &Roots, sources: &[String], arguments: &Value, fetch_sources: bool) -> Value {
    let reference = arguments["source"]["sourceReference"].as_u64().or(arguments["sourceReference"].as_u64());
    let Some(file) = reference.and_then(|at| sources.get((at as usize).checked_sub(1)?)) else {
        return json!({ "content": "" });
    };
    let text =
        roots.fetch(file, fetch_sources).and_then(|(_, bytes)| String::from_utf8(bytes).map_err(|e| e.to_string()));
    let content = text.unwrap_or_else(|message| {
        let link = roots.link(file, 1).map_or(String::new(), |link| format!("\n// It is at {link}"));
        format!("// {file} could not come from its repository: {message}{link}\n")
    });
    json!({ "content": content, "mimeType": "text/x-tondo" })
}

/// Starts the program the editor names, or attaches to a running one.
fn start(command: &str, arguments: &Value, builds: &Builds, editor: &Editor) -> Result<Debuggee, String> {
    let root =
        arguments["cwd"].as_str().map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let replay = arguments["replay"].as_str().filter(|_| command == "launch").map(|dir| root.join(dir));
    // A recording of the end of a run starts at a copy of the program.
    let held = replay.as_deref().map(crate::debug::held_copy).transpose()?.flatten();
    let mut copied = None;
    let (program, child, tested) = if let (Some(dir), Some(copy)) = (&replay, held) {
        let first = crate::debug::resumed(copy, 0, true, None)?;
        let (program, first) = reached(&dir.join("program"), first, Whose::Built)?;
        copied = Some(first);
        (program, None, None)
    } else if let Some(dir) = &replay {
        // A recorded run, again (`tondo debug --replay`).
        use std::os::unix::process::CommandExt;
        let (executable, mut command) = crate::debug::replayed(dir)?;
        let child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
        crate::debug::own(-(child.id() as i32));
        let (program, running) = reached(&executable, Running::Started(child), Whose::Built)?;
        (program, running.child(), crate::debug::replayed_test(dir))
    } else if command == "launch" {
        let program = arguments["program"]
            .as_str()
            .ok_or("`launch` takes a `program`: a .to file, a project or an executable")?;
        let path = root.join(program);
        // A test of the project: its tests' executable, which runs the plan
        // it is given, that test alone.
        let mut plan = None;
        let mut tested = None;
        let mut environment = Vec::new();
        let mut whose = Whose::Built;
        let executable = if let Some(test) = arguments["test"].as_str() {
            let (executable, ids) = (builds.tests)(&path)?
                .ok_or_else(|| format!("the tests of {program} do not compile: `tondo test {program}` shows why"))?;
            let Some(node) = ids.iter().position(|id| id == test) else {
                return Err(format!("{program} has no test `{test}`: `tondo test --list {program}` lists them"));
            };
            let file = crate::driver::temporary("debug-plan");
            std::fs::write(&file, node.to_string()).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
            plan = Some(file);
            tested = Some(node as u32);
            // The project's snapshots and the inputs of its fuzz store.
            environment = crate::runner::test_environment(&path)?;
            executable
        } else if path.is_file() && path.extension().is_none_or(|e| e != "to") {
            whose = Whose::Named;
            path
        } else {
            // A live build's code changes with the custom request `reload`.
            let live = arguments["live"].as_bool().unwrap_or(false);
            (builds.program)(&path, live)?
                .ok_or_else(|| format!("{program} does not compile: `tondo check {program}` shows why"))?
        };
        use std::os::unix::process::CommandExt;
        // The variables the editor gives the program.
        let variables: Vec<(String, String)> = arguments["env"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| (name.clone(), value.as_str().map_or(value.to_string(), str::to_string)))
            .collect();
        let schedule = match arguments["schedule"].as_str() {
            Some(order) if is_order(order) => Some(order.to_string()),
            Some(order) => {
                return Err(format!("`schedule` takes the order of a test's tasks a failure named, not `{order}`"));
            }
            None => None,
        };
        let arguments: Vec<String> =
            arguments["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)).collect();
        let mut command = std::process::Command::new(&executable);
        if let Some(plan) = &plan {
            command.env("TONDO_TEST_PLAN", plan);
            command.envs(environment);
            // The order of its tasks a failure of `--schedules` named.
            if let Some(order) = schedule {
                command.envs(crate::debug::order_of_tasks(&order));
            }
        }
        command.envs(variables);
        let child = command
            .args(&arguments)
            .current_dir(&root)
            .env("TONDO_DEBUG", "1")
            .env("TONDO_LIVE_HOLD", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
        crate::debug::own(-(child.id() as i32));
        let (program, running) = reached(&executable, Running::Started(child), whose)?;
        (program, running.child(), tested)
    } else {
        let name = match (&arguments["processId"], &arguments["program"]) {
            (Value::Number(pid), _) => pid.to_string(),
            (_, Value::String(name)) => name.clone(),
            _ => return Err("`attach` takes a `processId` or a program's name".into()),
        };
        // On another machine, or in a container, by the command that
        // reaches it, as `ssh host`.
        (crate::standing::connect(&name, arguments["via"].as_str())?, None, None)
    };
    let observe::Program { pid, writer, reader, via, .. } = program;
    let _ = reader.get_ref().set_read_timeout(None);
    let (answer, answers) = mpsc::channel();
    let (events, editor_events) = (editor.clone(), editor.clone());
    // The program waits before `main` until `configurationDone`, which the
    // editor shows only when it asked to stop there.
    let entry = arguments["stopOnEntry"] == true;
    // The streams of the program's output read to their end, which the
    // editor gets before it hears that the program ended.
    let drained = Arc::new((Mutex::new(0), std::sync::Condvar::new()));
    let copy = copied.is_some();
    let streams = if child.is_some() || copy { 2 } else { 0 };
    let read_out = drained.clone();
    // What the program says: events go to the editor as they come; answers
    // to the command waiting for them.
    let checkpointed = Arc::new(Mutex::new(Vec::new()));
    let streams = Arc::new(std::sync::atomic::AtomicUsize::new(streams));
    let current = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let waits = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pumped = Pumped { events, entry, drained: read_out, streams, checkpointed, current, waits, via };
    let values =
        reader.lines().map_while(Result::ok).map(|line| serde_json::from_str::<Value>(&line).map_err(|_| line));
    let pumping = pumped.clone();
    std::thread::spawn(move || pumping.pump(1, values, answer));
    let mut child = child;
    if let Some(child) = child.as_mut() {
        let streams = (
            child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
            child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        );
        forward(streams, &editor_events, &drained, tested);
    }
    if let Some(Running::Forked(_, output)) = copied.as_mut()
        && let Some((out, error)) = output.take()
    {
        let streams = (Some(Box::new(out) as Box<dyn Read + Send>), Some(Box::new(error) as Box<dyn Read + Send>));
        forward(streams, &editor_events, &drained, tested);
    }
    if let Some(dir) = &replay {
        crate::debug::read_sources_of(dir);
    }
    let mut replaying = replay.map(|dir| crate::debug::Replaying::for_editor(dir, root.clone()));
    if let (Some(replaying), Some(first)) = (replaying.as_mut(), copied) {
        replaying.take_over(first);
    }
    let (handles, targets, kept, after) = (Vec::new(), Vec::new(), false, None);
    let mut debuggee = Debuggee {
        pid,
        writer,
        answers,
        replies: Replies::Ready,
        deadline: None,
        wait: ANSWER_WAIT,
        child,
        root,
        handles,
        forgotten: 0,
        targets,
        pumped,
        replaying,
        kept,
        after,
        until: Until::Waits,
        copy,
        roots: Roots::default(),
        sources: Vec::new(),
    };
    match begin(&mut debuggee, arguments) {
        Ok(()) => Ok(debuggee),
        Err(message) => {
            // What it started does not outlive a session that did not begin.
            end(Some(debuggee));
            Err(message)
        }
    }
}

/// Attaches to the program `start` reached, and asks of it what the editor's
/// `arguments` say.
fn begin(debuggee: &mut Debuggee, arguments: &Value) -> Result<(), String> {
    // One that is gone by now gives no answer, which says why.
    let _ = writeln!(debuggee.writer, "debug");
    let attached = debuggee.answers.recv_timeout(ANSWER_WAIT).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => "the program does not answer the debugger".to_string(),
        mpsc::RecvTimeoutError::Disconnected => {
            let via = debuggee.pumped.via.as_ref();
            via.and_then(observe::why_lost).unwrap_or(ENDED).to_string()
        }
    })?;
    if let Some(error) = attached["error"].as_str() {
        return Err(format!("{error}: a program is debugged in a build with --debug"));
    }
    let entry = arguments["stopOnEntry"] == true;
    // A program that waits before `main` said so before this answer, and the
    // copy of a held recording stands where it starts. Any other runs: one
    // attached to, and one started that did not wait, as when the debugger came
    // past its five seconds. What answers for a build without probes has no
    // lines.
    debuggee.until = match debuggee.pumped.waits.load(std::sync::atomic::Ordering::SeqCst) {
        true if entry => Until::Told,
        waits if waits || debuggee.copy => Until::Waits,
        _ if attached["lines"] == 0 => Until::Untold,
        _ => Until::Told,
    };
    // The copy says nothing of where it stands.
    if debuggee.copy && entry {
        debuggee.stands_at_entry();
    }
    if let Ok(answer) = debuggee.ask("sources") {
        debuggee.roots = Roots::parse(answer["sources"].as_str().unwrap_or_default());
    }
    // A replay keeps checkpoints as it runs, to go back from.
    if debuggee.replaying.is_some() {
        debuggee.ask(crate::debug::CHECKPOINTING)?;
    }
    // Steps go into the standard library's code too.
    if arguments["justMyCode"] == false {
        debuggee.ask("steps all")?;
    }
    // The children the program starts, each debugged in a session of its
    // own.
    if arguments["followChildren"] == true {
        debuggee.ask("follow")?;
    }
    // A history of the lines run, which Step Back goes through.
    match &arguments["record"] {
        Value::Bool(true) => drop(debuggee.ask("record")?),
        Value::Number(lines) => drop(debuggee.ask(&format!("record {lines}"))?),
        _ => {}
    }
    Ok(())
}

/// The calls a line of source makes, as `step into` names them: each name
/// before a `(`, with its receiver or module, once, in the code and the
/// interpolations of texts, not in comments.
fn calls(line: &str) -> Vec<String> {
    const WORDS: [&str; 14] =
        ["if", "for", "while", "match", "fn", "return", "fail", "not", "and", "or", "in", "with", "within", "spawn"];
    // The line with the texts blanked out, their interpolations kept.
    let (mut code, mut quote, mut nested, mut escaped) = (Vec::new(), None, 0, false);
    for c in line.chars() {
        let kept = match (quote, c) {
            (None, '/') if code.last() == Some(&'/') => {
                code.pop();
                break;
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                ' '
            }
            (None, _) => c,
            (Some(_), _) if escaped => {
                escaped = false;
                ' '
            }
            (Some(_), '\\') if nested == 0 => {
                escaped = true;
                ' '
            }
            (Some(open), _) if nested == 0 && c == open => {
                quote = None;
                ' '
            }
            (Some('"'), '{') => {
                nested += 1;
                if nested == 1 { ' ' } else { c }
            }
            (Some(_), '}') if nested > 0 => {
                nested -= 1;
                if nested == 0 { ' ' } else { c }
            }
            (Some(_), _) if nested > 0 => c,
            (Some(_), _) => ' ',
        };
        code.push(kept);
    }
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let c = code[at];
        let word_char = |c: char| c.is_alphanumeric() || c == '_';
        // A name that goes on a chain, as `map` in `items.map`, starts with
        // it; one after `].` or `).` starts there.
        let chained = at > 0 && (word_char(code[at - 1]) || (code[at - 1] == '.' && at > 1 && word_char(code[at - 2])));
        if !(c.is_alphabetic() || c == '_') || chained {
            at += 1;
            continue;
        }
        let start = at;
        while at < code.len() && (word_char(code[at]) || code[at] == '.') {
            at += 1;
        }
        let word: String = code[start..at].iter().collect();
        // Type arguments between the name and its arguments.
        let mut next = at;
        if code.get(next) == Some(&'[') {
            let mut depth = 0;
            while next < code.len() {
                depth += match code[next] {
                    '[' => 1,
                    ']' => -1,
                    _ => 0,
                };
                next += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        if code.get(next) == Some(&'(') && !WORDS.contains(&word.as_str()) && !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

/// The value whose part the console writes after a dot that ends `text`:
/// the path or expression before it, as `user.address` or `items[i]`.
fn owner(text: &str) -> Option<&str> {
    let before = text.strip_suffix('.')?;
    let mut depth = 0;
    let mut start = before.len();
    for (at, c) in before.char_indices().rev() {
        match c {
            ']' | ')' => depth += 1,
            '[' | '(' if depth > 0 => depth -= 1,
            _ if depth > 0 || c.is_alphanumeric() || c == '_' || c == '.' => {}
            _ => break,
        }
        start = at;
    }
    Some(&before[start..]).filter(|owner| !owner.is_empty())
}

/// The path of a variable the editor names in the variables of `path`: a
/// binding in a frame's scope, or a part of the value `path` names.
fn part_path(path: &str, name: &str) -> String {
    match path.is_empty() || path.starts_with(OUTER) {
        true => name.to_string(),
        false if name.starts_with('[') => format!("{path}{name}"),
        false => format!("{path}.{name}"),
    }
}

/// A breakpoint's condition, count of hits and message, as `break` takes
/// them.
fn options(wanted: &Value) -> String {
    // A condition may start with the request it is for: `request /orders`,
    // or `request /orders if total > 3`.
    let condition = wanted["condition"].as_str().map_or(String::new(), |c| match c.strip_prefix("request ") {
        Some(rest) => format!(" request {rest}"),
        None => format!(" if {c}"),
    });
    let hits = wanted["hitCondition"].as_str().map_or(String::new(), |h| format!(" hits {h}"));
    let log = wanted["logMessage"].as_str().map_or(String::new(), |m| format!(" log {m}"));
    format!("{condition}{hits}{log}")
}

/// The requests with the picture of each timeline, for the editor to show.
fn pictured(mut found: Value) -> Value {
    for list in ["requests", "served"] {
        for request in found[list].as_array_mut().into_iter().flatten() {
            request["picture"] = json!(observe::timeline_picture(request));
        }
    }
    found
}

/// A breakpoint's answer once its condition is compiled, in a live build,
/// or why it could not be.
fn compiled(program: &mut Debuggee, mut answer: Value) -> Result<Value, String> {
    let pid = program.pid;
    crate::live::compile_condition(pid, &mut |request| program.answer(request), &mut answer);
    match answer["error"].as_str() {
        Some(error) => Err(error.to_string()),
        None => Ok(answer),
    }
}

/// Gives a variable with parts the reference that opens them, and an
/// array's or a set's the count of its items, which the editor asks for in
/// pages.
fn opened(program: &mut Debuggee, task: u64, index: u64, path: &str, answer: &Value, variable: &mut Value) {
    let parts = answer["children"].as_u64().unwrap_or(0);
    // A view opens to its value as it is, `raw()`, even without parts.
    if answer["viewed"] == true {
        variable["variablesReference"] = json!(program.handle(task, index, path.to_string()));
        return;
    }
    if parts == 0 {
        return;
    }
    variable["variablesReference"] = json!(program.handle(task, index, path.to_string()));
    if answer["indexed"] == true {
        variable["indexedVariables"] = json!(parts);
    }
}

fn handle(
    program: &mut Debuggee,
    command: &str,
    arguments: &Value,
    breakpoints: &mut std::collections::HashMap<String, Vec<u64>>,
    fetch_sources: bool,
) -> Result<Value, String> {
    if matches!(command, "disconnect" | "terminate") {
        return Ok(json!({}));
    }
    // Recover before changing the editor's state, in particular before
    // forgetting the stopped frame's handles on a step or a continue.
    program.deadline = (matches!(command, "scopes" | "variables") || program.replies != Replies::Ready)
        .then(|| Instant::now() + ANSWER_WAIT);
    if let Some(deadline) = program.deadline {
        program.synchronize(deadline)?;
    }
    match command {
        "setBreakpoints" => {
            let path = arguments["source"]["path"].as_str().unwrap_or_default().to_string();
            for id in breakpoints.remove(&path).unwrap_or_default() {
                program.ask(&format!("delete {id}"))?;
            }
            let mut set = Vec::new();
            let mut ids = Vec::new();
            // A file of another system has no code in this program
            // (language 6.8).
            let host = crate::project::Target::host();
            let elsewhere = crate::project::targets_of(Path::new(&path)).filter(|targets| !targets.contains(&host));
            // This machine's system alone, unless the file names an
            // architecture.
            let here = match crate::project::suffixes(Path::new(&path)).1 {
                Some(_) => host.shown(),
                None => host.system.shown().to_string(),
            };
            for wanted in arguments["breakpoints"].as_array().into_iter().flatten() {
                let line = wanted["line"].as_u64().unwrap_or(0);
                if let Some(targets) = &elsewhere {
                    let named = crate::project::shown_targets(targets, &crate::project::Target::ALL);
                    let message = format!("this file is for {named}; the program runs on {here}");
                    set.push(json!({ "verified": false, "line": line, "message": message }));
                    continue;
                }
                let answer = program.ask(&format!("break {path}:{line}{}", options(wanted)));
                match answer.and_then(|answer| compiled(program, answer)) {
                    Ok(answer) => {
                        ids.push(answer["breakpoint"]["id"].as_u64().unwrap_or(0));
                        set.push(json!({ "verified": true, "line": answer["breakpoint"]["line"] }));
                    }
                    Err(message) => set.push(json!({ "verified": false, "line": line, "message": message })),
                }
            }
            breakpoints.insert(path, ids);
            Ok(json!({ "breakpoints": set }))
        }
        "source" => Ok(source_text(&program.roots, &program.sources, arguments, fetch_sources)),
        // A task of the program, cancelled from the editor.
        "terminateThreads" => {
            for task in arguments["threadIds"].as_array().into_iter().flatten() {
                program.ask(&format!("cancel {task}"))?;
            }
            Ok(json!({}))
        }
        "breakpointLocations" => {
            let path = arguments["source"]["path"].as_str().unwrap_or_default();
            let from = arguments["line"].as_u64().unwrap_or(0);
            let to = arguments["endLine"].as_u64().unwrap_or(from);
            let answer = program.ask(&format!("lines {from} {to} {path}"))?;
            let lines = answer["lines"].as_array().into_iter().flatten();
            Ok(json!({ "breakpoints": lines.map(|line| json!({ "line": line })).collect::<Vec<_>>() }))
        }
        "loadedSources" => {
            let answer = program.ask("files")?;
            let files: Vec<&str> = answer["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let sources: Vec<Value> = files
                .iter()
                .map(|file| source_of(&program.root, &program.roots, &mut program.sources, file, false))
                .collect();
            Ok(json!({ "sources": sources }))
        }
        // Where each function of a name starts.
        "setFunctionBreakpoints" => {
            for id in breakpoints.remove(FUNCTIONS).unwrap_or_default() {
                program.ask(&format!("delete {id}"))?;
            }
            let (mut set, mut ids) = (Vec::new(), Vec::new());
            for wanted in arguments["breakpoints"].as_array().into_iter().flatten() {
                let name = wanted["name"].as_str().unwrap_or_default().trim();
                let answer = program.ask(&format!("break fn {name}{}", options(wanted)));
                match answer.and_then(|answer| compiled(program, answer)) {
                    Ok(answer) => {
                        let at = &answer["breakpoint"];
                        ids.push(at["id"].as_u64().unwrap_or(0));
                        let file = at["file"].as_str().unwrap_or_default();
                        let source = editor_source(file, crate::debug::source_for_editor(&program.root, file));
                        set.push(json!({ "verified": true, "line": at["line"], "source": source }));
                    }
                    Err(message) => set.push(json!({ "verified": false, "message": message })),
                }
            }
            breakpoints.insert(FUNCTIONS.to_string(), ids);
            Ok(json!({ "breakpoints": set }))
        }
        // A binding, or a part of one, that a watch can look at: what names
        // it in its frame.
        "dataBreakpointInfo" => {
            let name = arguments["name"].as_str().unwrap_or_default();
            let found = match arguments["variablesReference"].as_u64() {
                Some(reference) => (reference as usize)
                    .checked_sub(1)
                    .and_then(|r| program.handles.get(r).cloned())
                    .filter(|(.., path)| !path.starts_with(CONTEXT))
                    .map(|(task, index, path)| (task, index, part_path(&path, name))),
                None => {
                    arguments["frameId"].as_u64().map(frame_of).map(|(task, index)| (task, index, name.to_string()))
                }
            };
            Ok(match found {
                Some((task, index, path)) => json!({
                    "dataId": format!("{task} {index} {path}"), "description": path,
                    "accessTypes": ["write"], "canPersist": false,
                }),
                None => json!({ "dataId": null, "description": "a context's field is not watched" }),
            })
        }
        // Watches: a new one looks at its frame from now on, until it
        // returns; one no longer wanted goes.
        "setDataBreakpoints" => {
            let asked: Vec<&Value> = arguments["breakpoints"].as_array().into_iter().flatten().collect();
            let wanted: Vec<String> = asked.iter().filter_map(|b| b["dataId"].as_str().map(String::from)).collect();
            let known: Vec<String> = breakpoints.keys().filter(|k| k.starts_with(DATA)).cloned().collect();
            for key in known.into_iter().filter(|key| !wanted.iter().any(|w| key[DATA.len()..] == *w)) {
                for id in breakpoints.remove(&key).unwrap_or_default() {
                    program.ask(&format!("delete {id}"))?;
                }
            }
            let mut set = Vec::new();
            for (data, options) in wanted.into_iter().zip(asked.iter().map(|b| self::options(b))) {
                let key = format!("{DATA}{data}");
                if let Some(&id) = breakpoints.get(&key).and_then(|ids| ids.first()) {
                    set.push(json!({ "verified": true, "id": id }));
                    continue;
                }
                let mut parts = data.splitn(3, ' ');
                let (task, index, path) = (parts.next(), parts.next(), parts.next().unwrap_or_default());
                let selected = program.ask(&format!("select {} {}", task.unwrap_or("1"), index.unwrap_or("0")));
                match selected.and_then(|_| program.ask(&format!("watch {path}{options}"))) {
                    Ok(answer) => {
                        let id = answer["watch"]["id"].as_u64().unwrap_or(0);
                        breakpoints.insert(key, vec![id]);
                        set.push(json!({ "verified": true, "id": id }));
                    }
                    Err(message) => set.push(json!({ "verified": false, "message": message })),
                }
            }
            Ok(json!({ "breakpoints": set }))
        }
        "configurationDone" if program.until == Until::Told => Ok(json!({})),
        "configurationDone" | "continue" => program.go("continue").map(|()| json!({ "allThreadsContinued": true })),
        "next" | "stepIn" | "stepOut" => {
            let target = arguments["targetId"].as_u64().and_then(|id| program.targets.get(id as usize));
            let asked = match (command, target) {
                ("next", _) => "next".to_string(),
                ("stepIn", Some(target)) => format!("step into {target}"),
                ("stepIn", None) => "step".to_string(),
                _ => "finish".to_string(),
            };
            program.go(&asked).map(|()| json!({}))
        }
        // A live build's frame goes on at another line of its function:
        // each line is a target, which the move checks.
        "gotoTargets" => {
            let line = arguments["line"].as_u64().unwrap_or(0);
            Ok(json!({ "targets": [{ "id": line, "label": format!("line {line}"), "line": line }] }))
        }
        "goto" => {
            let line = arguments["targetId"].as_u64().unwrap_or(0);
            let task = arguments["threadId"].as_u64().unwrap_or(1);
            let stack = program.ask(&format!("stack {task}"))?;
            let place = stack["stack"][0].as_str().unwrap_or_default().to_string();
            let pid = program.pid;
            crate::live::goto(pid, &mut |request| program.answer(request), &place, line)?;
            program.went();
            Ok(json!({}))
        }
        // Back in the history `record` keeps: a line, or to the last line
        // at a breakpoint.
        // A replay goes back by running its recording again, to the whole
        // program as it was.
        "stepBack" | "reverseContinue" if program.replaying.is_some() => {
            program.keep();
            let word = if command == "stepBack" { "back" } else { "reverse" };
            let task = arguments["threadId"].as_u64().unwrap_or(1);
            let tick = program.ask("tick")?["tick"].as_u64().unwrap_or(0);
            program.adopt();
            let replaying = program.replaying.as_mut().expect("a replay");
            let (to, why, _) = replaying.find(word, "1", tick, task, "")?;
            let (running, session, stop) = replaying.reach(to, why, true)?;
            program.take_over(running, session, &stop);
            Ok(json!({}))
        }
        // Each value an expression took over the run, with the line that
        // gave it: in a replay, as a replay from the start finds it, with
        // the probe of each, to `seek`; in the history otherwise.
        "timeline" => {
            let expression = arguments["expression"].as_str().unwrap_or_default().trim().to_string();
            let (task, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(0));
            program.ask(&format!("select {task} {index}"))?;
            if program.replaying.is_some() {
                let tick = program.ask("tick")?["tick"].as_u64().unwrap_or(0);
                let anchor =
                    program.ask(&format!("anchor {expression}"))?["anchor"].as_str().unwrap_or_default().to_string();
                program.adopt();
                let replaying = program.replaying.as_mut().expect("a replay");
                let found = replaying.survey("timeline", &expression, tick, &anchor)?;
                return Ok(json!({ "changes": found["timeline"], "tick": tick, "checkpoints": replaying.kept_at() }));
            }
            let found = program.ask(&format!("timeline {expression}"))?;
            Ok(json!({ "changes": found["timeline"], "tick": 0, "checkpoints": [] }))
        }
        // On to a probe of a replay, or back to it from a checkpoint.
        "seek" if program.replaying.is_some() => {
            let to = arguments["tick"].as_u64().ok_or("seek takes a probe")?;
            program.seek(to, format!("probe {to}")).map(|()| json!({}))
        }
        // The line after which a condition held, the first or the last time
        // in the whole run of a replay.
        "when" if program.replaying.is_some() => {
            let condition = arguments["condition"].as_str().unwrap_or_default().trim().to_string();
            let which = if arguments["which"] == "last" { "last" } else { "first" };
            let (task, index) = match arguments["frameId"].as_u64() {
                Some(id) => frame_of(id),
                None => (program.ask("snapshot")?["snapshot"]["task"].as_u64().unwrap_or(1), 0),
            };
            program.ask(&format!("select {task} {index}"))?;
            program.keep();
            let mut replaying = program.replaying.take().expect("a replay");
            let found = replaying.when(&mut |c| program.ask(c), which, &condition);
            program.replaying = Some(replaying);
            let (to, why) = found?;
            program.seek(to, why.clone()).map(|()| json!({ "why": why, "tick": to }))
        }
        // What changed between two probes of a replay, or one and now.
        "diff" if program.replaying.is_some() => {
            let from = arguments["from"].as_u64().ok_or("diff takes the probe to compare with, `from`")?;
            let mut replaying = program.replaying.take().expect("a replay");
            let found = replaying.diff(&mut |c| program.ask(c), from, arguments["to"].as_u64());
            program.replaying = Some(replaying);
            program.adopt();
            found
        }
        // The tasks: where each is, and what each waits for and on whom.
        "tasks" => program.ask("tasks"),
        // Which process it is, for what the editor asks it apart.
        "pid" => Ok(json!({ "pid": program.pid })),
        // The editor's view of what each request did.
        "requests" => program.ask("requests").map(|found| pictured(observe::timelines(found))),
        // What each line of a file left, for the editor to show beside it.
        "values" => program.ask(&format!("values {}", arguments["file"].as_str().unwrap_or_default())),
        // What each line of the call the frame shows changed the last time
        // it ran, as the history has it, for the editor to show beside it.
        "effects" => {
            let (task, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(0));
            program.ask(&format!("select {task} {index}"))?;
            let answer = match program.ask("effects") {
                Ok(answer) if index == 0 => answer,
                _ => return Ok(json!({ "lines": [] })),
            };
            let lines: Vec<Value> = answer["effects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|effect| {
                    let changed: Vec<String> = effect["changed"]
                        .as_array()?
                        .iter()
                        .map(|c| {
                            format!(
                                "{} = {}",
                                c["name"].as_str().unwrap_or_default(),
                                c["value"].as_str().unwrap_or_default()
                            )
                        })
                        .collect();
                    let file = effect["file"].as_str()?;
                    let path = crate::debug::source_for_editor(&program.root, file)
                        .map_or(file.to_string(), |path| path.display().to_string());
                    (!changed.is_empty())
                        .then(|| json!({ "path": path, "line": effect["line"], "text": changed.join(", ") }))
                })
                .collect();
            Ok(json!({ "lines": lines }))
        }
        // Where a value came from in a replay, back over the run.
        "origins" => {
            let expression = arguments["expression"].as_str().unwrap_or_default().trim().to_string();
            let (task, index) = match arguments["frameId"].as_u64() {
                Some(id) => frame_of(id),
                None => (program.ask("snapshot")?["snapshot"]["task"].as_u64().unwrap_or(1), 0),
            };
            program.ask(&format!("select {task} {index}"))?;
            program.keep();
            let Some(mut replaying) = program.replaying.take() else {
                return Err("origins reads a replay: `tondo run --record` records a run".into());
            };
            let found = replaying.origins(&mut |c| program.ask(c), task, &expression);
            program.replaying = Some(replaying);
            program.adopt();
            found
        }
        // The line that gave an expression its value, and where what that
        // line reads got its own: the program as it was there in a replay,
        // the history otherwise.
        "why" => {
            let expression = arguments["expression"].as_str().unwrap_or_default().trim().to_string();
            let (task, index) = match arguments["frameId"].as_u64() {
                Some(id) => frame_of(id),
                None => (program.ask("snapshot")?["snapshot"]["task"].as_u64().unwrap_or(1), 0),
            };
            program.ask(&format!("select {task} {index}"))?;
            if program.replaying.is_some() {
                program.keep();
                let tick = program.ask("tick")?["tick"].as_u64().unwrap_or(0);
                let anchor =
                    program.ask(&format!("anchor {expression}"))?["anchor"].as_str().unwrap_or_default().to_string();
                program.adopt();
                let replaying = program.replaying.as_mut().expect("a replay");
                let (to, why, _) = replaying.find("why", &expression, tick, task, &anchor)?;
                let (running, mut session, stop) = replaying.reach(to, why, true)?;
                let at = stop["stopped"]["at"].as_str().unwrap_or_default().to_string();
                let causes = replaying.causes(&mut |c| crate::debug::ask(&mut session, c), &at, to);
                program.take_over(running, session, &stop);
                return Ok(json!({ "why": stop["stopped"]["why"], "at": at, "causes": causes }));
            }
            let value = program.ask(&format!("print {expression}"))?["value"].as_str().unwrap_or_default().to_string();
            program.go(&format!("why {expression}"))?;
            let stack = program.ask(&format!("stack {task}"))?;
            let at = stack["stack"][0].as_str().unwrap_or_default().to_string();
            let root = program.root.clone();
            let causes = crate::debug::causes_here(&mut |command| program.ask(command), &root, &at);
            Ok(json!({ "why": format!("`{expression}` became {value} on this line"), "at": at, "causes": causes }))
        }
        "stepBack" | "reverseContinue" => {
            program.go(if command == "stepBack" { "back" } else { "reverse" }).map(|()| json!({}))
        }
        // The calls of the line a frame is at, which `stepIn` goes into.
        "stepInTargets" => {
            let (task, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(10_000));
            let stack = program.ask(&format!("stack {task}"))?;
            let place = stack["stack"].get(index as usize).and_then(Value::as_str).unwrap_or_default().to_string();
            let line = place.split_once(" in ").and_then(|(at, _)| at.rsplit_once(':')).and_then(|(file, line)| {
                let text = std::fs::read_to_string(crate::debug::source_for_editor(&program.root, file)?).ok()?;
                text.lines().nth(line.parse::<usize>().ok()?.checked_sub(1)?).map(String::from)
            });
            program.targets = line.as_deref().map(calls).unwrap_or_default();
            let targets: Vec<Value> =
                program.targets.iter().enumerate().map(|(id, label)| json!({ "id": id, "label": label })).collect();
            Ok(json!({ "targets": targets }))
        }
        "readMemory" => {
            let address = memory_address(arguments)?;
            let count = arguments["count"].as_u64().unwrap_or(0);
            let answer = program.ask(&format!("peek {address} {count}"))?;
            let bytes = from_hex(answer["bytes"].as_str().unwrap_or_default());
            Ok(json!({
                "address": format!("{address:#x}"), "unreadableBytes": count - bytes.len() as u64, "data": crate::runner::base64(&bytes),
            }))
        }
        "writeMemory" => {
            let address = memory_address(arguments)?;
            let bytes = from_base64(arguments["data"].as_str().unwrap_or_default())?;
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let written = program.ask(&format!("poke {address} {hex}"))?["written"].as_u64().unwrap_or(0);
            if written < bytes.len() as u64 && arguments["allowPartial"] != true {
                return Err(format!("only {written} of the {} bytes can be written there", bytes.len()));
            }
            // What the editor shows may be what changed.
            program.forget();
            program.pumped.events.event("invalidated", json!({ "areas": ["variables"] }));
            Ok(json!({ "bytesWritten": written }))
        }
        "disassemble" => {
            let address = memory_address(arguments)?;
            let offset = arguments["instructionOffset"].as_i64().unwrap_or(0);
            let count = arguments["instructionCount"].as_u64().unwrap_or(0) as usize;
            let root = program.root.clone();
            let list = crate::disassembly::around(&mut |request| program.ask(request), address, offset, count)?;
            let instructions = list.iter().map(|instruction| {
                let mut shown = json!({
                    "address": format!("{:#x}", instruction.address), "instructionBytes": instruction.bytes,
                    "instruction": instruction.text,
                });
                if let Some(symbol) = &instruction.symbol {
                    shown["symbol"] = json!(symbol);
                }
                if let Some((file, line)) = &instruction.line {
                    shown["location"] = editor_source(file, crate::debug::source_for_editor(&root, file));
                    shown["line"] = json!(line);
                }
                shown
            });
            let mut instructions: Vec<Value> = instructions.collect();
            // The editor counts on as many as it asked for: past the code
            // of the program, nothing is known.
            let last = instructions.last().map_or(address, |shown| hex_of(shown).unwrap_or(address));
            let missing = (0..count.saturating_sub(instructions.len()) as u64).map(|gap| {
                json!({ "address": format!("{:#x}", last + 1 + gap), "instruction": "", "presentationHint": "invalid" })
            });
            let missing: Vec<Value> = missing.collect();
            match offset < 0 && instructions.first().is_some_and(|first| hex_of(first) > Some(address)) {
                true => instructions.splice(0..0, missing),
                false => instructions.splice(instructions.len().., missing),
            }
            .for_each(drop);
            Ok(json!({ "instructions": instructions }))
        }
        // It stands already, where it waits for `configurationDone`: a stop the
        // editor is told of, which that leaves as it is.
        "pause" if program.until == Until::Waits => {
            program.stands_at_entry();
            Ok(json!({}))
        }
        "pause" => {
            let paused = program.ask("pause").map(|_| json!({}));
            // The picture of a build without probes, told as a stop at once.
            if paused.is_ok() && program.until == Until::Untold {
                program.until = Until::Told;
            }
            paused
        }
        "setExceptionBreakpoints" => {
            // Each filter, with the codes or types its condition names.
            let plain = arguments["filters"].as_array().into_iter().flatten().map(|f| (f.as_str(), None));
            let options = arguments["filterOptions"].as_array().into_iter().flatten();
            let options = options.map(|o| (o["filterId"].as_str(), o["condition"].as_str()));
            let mut caught = Vec::new();
            // The events, breakpoints of their own, set again each time.
            for id in breakpoints.remove(EVENTS).unwrap_or_default() {
                program.ask(&format!("delete {id}"))?;
            }
            let mut events = Vec::new();
            for (filter, condition) in plain.chain(options) {
                let event = match (filter, condition) {
                    (Some(filter @ ("spawn" | "send" | "receive")), _) => filter.to_string(),
                    (Some("wait"), condition) => {
                        format!("wait {}", condition.filter(|c| !c.trim().is_empty()).unwrap_or("100").trim())
                    }
                    _ => String::new(),
                };
                if !event.is_empty() {
                    let set = program.ask(&format!("break on {event}"))?;
                    events.extend(set["breakpoint"]["id"].as_u64());
                    continue;
                }
                let Some(filter @ ("panic" | "error")) = filter else { continue };
                let names = condition.unwrap_or_default().replace(',', " ");
                caught.push(format!("{filter} {names}").trim_end().to_string());
            }
            breakpoints.insert(EVENTS.to_string(), events);
            let caught = if caught.is_empty() { "none".to_string() } else { caught.join(" ") };
            program.ask(&format!("catch {caught}")).map(|_| json!({}))
        }
        // Why the task stopped at a panic or an error: its message, with
        // where.
        "exceptionInfo" => {
            let task = arguments["threadId"].as_u64().unwrap_or(1);
            let tasks = program.ask("tasks")?;
            let held = tasks["tasks"].as_array().into_iter().flatten().find(|t| t["task"] == task);
            let why = held.and_then(|t| t["why"].as_str()).unwrap_or_default();
            let id = match why {
                _ if why.starts_with("panic[") => "panic",
                _ if why.starts_with("error: ") => "error",
                _ => return Err(format!("task {task} did not stop at a panic or an error")),
            };
            Ok(json!({ "exceptionId": id, "description": why, "breakMode": "always", "details": { "message": why } }))
        }
        // The frame where the task stopped, the only one that restarts.
        "restartFrame" => match arguments["frameId"].as_u64().map(frame_of) {
            Some((_, 0)) | None => {
                program.ask("restart")?;
                // Refused, it stays stopped, with what the editor shows.
                program.went();
                Ok(json!({}))
            }
            Some(_) => Err("only the frame where the task stopped restarts".into()),
        },
        "threads" => {
            // A program that ended has no task left; the editor hears of its
            // end from what reads the program.
            let tasks = match program.ask("tasks") {
                Err(error) if error == program.ended() => return Ok(json!({ "threads": [] })),
                asked => asked?,
            };
            let mut threads: Vec<Value> = tasks["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    let serves = t["request"].as_str().map_or(String::new(), |it| format!(" {it}"));
                    let place = match t["ready"].is_object() {
                        true => format!(" {}", crate::observe::ready_place(&t["ready"])),
                        false => String::new(),
                    };
                    match t["why"].as_str() {
                        Some(why @ ("waits" | "ready")) => {
                            json!({ "id": t["task"], "name": format!("task {} ({why}{place}){serves}", t["task"]) })
                        }
                        // Not at a stop: on its way to one, or not begun.
                        Some(why) if t["at"] == "" => {
                            json!({ "id": t["task"], "name": format!("task {} ({why}){serves}", t["task"]) })
                        }
                        _ => json!({ "id": t["task"], "name": format!("task {}{serves}", t["task"]) }),
                    }
                })
                .collect();
            if threads.is_empty() {
                threads.push(json!({ "id": 1, "name": "task 1" }));
            }
            Ok(json!({ "threads": threads }))
        }
        "stackTrace" => {
            // A replay keeps a checkpoint where it stopped, which the
            // editor asks the stack of.
            program.keep();
            let task = arguments["threadId"].as_u64().unwrap_or(1);
            let stack = program.ask(&format!("stack {task}"))?;
            let pcs = program.ask(&format!("pcs {task}")).unwrap_or_default();
            let frames: Vec<Value> = stack["stack"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(index, frame)| {
                    let (place, function) = frame.as_str()?.split_once(" in ")?;
                    let (file, line) = place.rsplit_once(':')?;
                    let source = source_of(&program.root, &program.roots, &mut program.sources, file, false);
                    let mut frame = json!({
                        "id": frame_id(task, index as u64), "name": function, "line": line.parse::<u64>().ok()?,
                        "column": 1, "source": source,
                    });
                    if let Some(pc) = pcs["pcs"][index].as_u64().filter(|&pc| pc != 0) {
                        frame["instructionPointerReference"] = json!(format!("{pc:#x}"));
                    }
                    Some(frame)
                })
                .collect();
            // Where the task was spawned, and its spawner, after a label:
            // places to look at, without bindings.
            let mut frames = frames;
            let spawned = stack["spawned"].as_array().cloned().unwrap_or_default();
            if !spawned.is_empty() {
                let label = json!({ "id": frame_id(task, SPAWNED), "name": "spawned at", "line": 0, "column": 0,
                    "presentationHint": "label" });
                frames.push(label);
            }
            for (index, place) in spawned.iter().enumerate() {
                let Some((at, function)) = place.as_str().and_then(|p| p.split_once(" in ")) else { continue };
                let Some((file, line)) = at.rsplit_once(':') else { continue };
                let source = source_of(&program.root, &program.roots, &mut program.sources, file, false);
                frames.push(json!({
                    "id": frame_id(task, SPAWNED + 1 + index as u64), "name": function,
                    "line": line.parse::<u64>().unwrap_or(0), "column": 1, "presentationHint": "subtle",
                    "source": source,
                }));
            }
            Ok(json!({ "stackFrames": frames, "totalFrames": frames.len() }))
        }
        "scopes" => {
            let (task, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(10_000));
            // A place where a task was spawned has no bindings to show.
            if index >= SPAWNED {
                return Ok(json!({ "scopes": [] }));
            }
            // The bindings of the functions this one is written in, as a
            // test's suites, a scope for each.
            program.ask(&format!("select {task} {index}"))?;
            // A refusal leaves the enclosing scopes unknown. The editor
            // gets the reason when it opens Locals and can still open Context.
            let bindings = program.answer("locals")?;
            let locals = program.handle(task, index, String::new());
            let mut scopes = vec![json!({ "name": "Locals", "variablesReference": locals, "expensive": false })];
            let mut outers: Vec<String> = Vec::new();
            for local in bindings["locals"].as_array().into_iter().flatten() {
                if let Some(from) = local["from"].as_str().filter(|from| !outers.iter().any(|o| o == from)) {
                    outers.push(from.to_string());
                }
            }
            for outer in outers {
                let reference = program.handle(task, index, format!("{OUTER}{outer}"));
                scopes.push(json!({ "name": outer, "variablesReference": reference, "expensive": false }));
            }
            // The task's contexts (language 11.16).
            let context = program.handle(task, index, CONTEXT.to_string());
            scopes.push(json!({ "name": "Context", "variablesReference": context, "expensive": false }));
            Ok(json!({ "scopes": scopes }))
        }
        // A frame's bindings, or the parts of one or of a part, each with a
        // reference to its own parts when it has some.
        "variables" => {
            let reference = arguments["variablesReference"].as_u64().unwrap_or(0) as usize;
            let Some((task, index, path)) = reference.checked_sub(1).and_then(|r| program.handles.get(r).cloned())
            else {
                return Ok(json!({ "variables": [] }));
            };
            program.ask(&format!("select {task} {index}"))?;
            let mut variables = Vec::new();
            if let Some(name) = path.strip_prefix(CONTEXT) {
                // The contexts, and the fields of one, with the `with` that
                // set each.
                let contexts = program.ask("context")?;
                for context in contexts["contexts"].as_array().into_iter().flatten() {
                    let named = context["name"].as_str().unwrap_or_default();
                    if name.is_empty() {
                        let reference = program.handle(task, index, format!("{CONTEXT}{named}"));
                        variables.push(json!({ "name": named, "value": "", "variablesReference": reference }));
                    } else if name == named {
                        for field in context["fields"].as_array().into_iter().flatten() {
                            let value = match field["set"].as_str() {
                                Some(at) => format!("{}  (with at {at})", field["value"].as_str().unwrap_or_default()),
                                None => field["value"].as_str().unwrap_or_default().to_string(),
                            };
                            variables.push(json!({ "name": field["name"], "value": value, "variablesReference": 0 }));
                        }
                    }
                }
            } else if path.is_empty() || path.starts_with(OUTER) {
                let outer = path.strip_prefix(OUTER);
                let locals = program.ask("locals")?;
                let memories = program.answer("memories")?;
                // What a function returned in the step that stopped here.
                if let (Some(returned), None) = (locals.get("returned"), outer) {
                    let name = format!("({} returned)", returned["function"].as_str().unwrap_or_default());
                    variables.push(json!({ "name": name, "value": returned["value"], "variablesReference": 0 }));
                }
                for local in locals["locals"].as_array().into_iter().flatten() {
                    if local["from"].as_str() != outer {
                        continue;
                    }
                    let name = local["name"].as_str().unwrap_or_default().to_string();
                    let mut variable = json!({
                        "name": name, "value": local["value"], "type": local["type"], "evaluateName": name,
                        "variablesReference": 0,
                    });
                    if let Some(memory) = memories["memories"][&name].as_u64() {
                        variable["memoryReference"] = json!(format!("{memory:#x}"));
                    }
                    opened(program, task, index, &name, local, &mut variable);
                    variables.push(variable);
                }
            } else if arguments["filter"] != "named" {
                // All the parts, or a page of an array's.
                let page = match (arguments["start"].as_u64(), arguments["count"].as_u64()) {
                    (Some(start), Some(count)) if count > 0 => format!(" {start} {count}"),
                    _ => String::new(),
                };
                let parts = program.ask(&format!("children {path}{page}"))?;
                for part in parts["children"].as_array().into_iter().flatten() {
                    let name = part["name"].as_str().unwrap_or_default();
                    let shown = name.strip_prefix('.').unwrap_or(name);
                    let path = part["path"].as_str().unwrap_or_default().to_string();
                    let mut variable =
                        json!({ "name": shown, "value": part["value"], "evaluateName": path, "variablesReference": 0 });
                    if let Some(memory) = memory_of(program, &path)? {
                        variable["memoryReference"] = json!(memory);
                    }
                    opened(program, task, index, &path, part, &mut variable);
                    variables.push(variable);
                }
            }
            Ok(json!({ "variables": variables }))
        }
        // The editor's table of a value's parts, as an array or a map of
        // records: a row for each part of a page, a column for each field.
        "table" => {
            if arguments["stop"].as_u64().is_some_and(|stop| stop != program.forgotten) {
                return Err("the program went on: show the table again where it stops".into());
            }
            let reference = arguments["variablesReference"].as_u64().unwrap_or(0) as usize;
            let Some((task, index, path)) = reference.checked_sub(1).and_then(|r| program.handles.get(r).cloned())
            else {
                return Err("only a value with parts, as an array or a map, shows as a table".into());
            };
            if path.is_empty() || path.starts_with(CONTEXT) || path.starts_with(OUTER) {
                return Err("only a value with parts, as an array or a map, shows as a table".into());
            }
            program.ask(&format!("select {task} {index}"))?;
            let start = arguments["start"].as_u64().unwrap_or(0);
            let count = arguments["count"].as_u64().unwrap_or(500);
            let parts = program.ask(&format!("children {path} {start} {count}"))?;
            let mut columns: Vec<String> = Vec::new();
            let mut rows = Vec::new();
            for part in parts["children"].as_array().into_iter().flatten() {
                let mut cells = serde_json::Map::new();
                // A part with fields gives a cell to each; an array, or a
                // value without parts, one.
                let fields = match part["children"].as_u64().unwrap_or(0) > 0 && part["indexed"] != true {
                    true => program.ask(&format!("children {}", part["path"].as_str().unwrap_or_default()))?,
                    false => json!({ "children": [{ "name": "value", "value": part["value"] }] }),
                };
                for field in fields["children"].as_array().into_iter().flatten() {
                    let name = field["name"].as_str().unwrap_or_default();
                    let name = name.strip_prefix('.').unwrap_or(name).to_string();
                    if !columns.contains(&name) {
                        columns.push(name.clone());
                    }
                    cells.insert(name, field["value"].clone());
                }
                rows.push(json!({ "name": part["name"], "cells": cells }));
            }
            let stop = program.forgotten;
            Ok(json!({ "columns": columns, "rows": rows, "start": start, "total": parts["total"], "stop": stop }))
        }
        // A binding of a frame where its task stopped, or a part of one,
        // changed to what an expression gives.
        "setVariable" => {
            let reference = arguments["variablesReference"].as_u64().unwrap_or(0) as usize;
            let Some((task, index, path)) = reference.checked_sub(1).and_then(|r| program.handles.get(r).cloned())
            else {
                return Err("no such variables".into());
            };
            if path.starts_with(CONTEXT) {
                return Err("a context's field changes with `with`".into());
            }
            program.ask(&format!("select {task} {index}"))?;
            let target = part_path(&path, arguments["name"].as_str().unwrap_or_default());
            let value = arguments["value"].as_str().unwrap_or_default();
            let set = program.ask(&format!("set {target} = {value}"))?;
            Ok(json!({ "value": set["value"], "type": set["type"], "variablesReference": 0 }))
        }
        "setExpression" => {
            let (task, index) = frame_of(arguments["frameId"].as_u64().unwrap_or(10_000));
            program.ask(&format!("select {task} {index}"))?;
            let target = arguments["expression"].as_str().unwrap_or_default();
            let value = arguments["value"].as_str().unwrap_or_default();
            let set = program.ask(&format!("set {target} = {value}"))?;
            Ok(json!({ "value": set["value"], "type": set["type"], "variablesReference": 0 }))
        }
        // What the console can write next: the bindings of the frame, the
        // fields of a value after its dot and the methods expressions call,
        // or the words of expressions.
        "completions" => {
            let text = arguments["text"].as_str().unwrap_or_default();
            let column = arguments["column"].as_u64().map_or(usize::MAX, |c| c.saturating_sub(1) as usize);
            let before: String = text.chars().take(column).collect();
            let start = crate::lsp::after_last(&before, |c: char| !(c.is_alphanumeric() || c == '_'));
            let word = &before[start..];
            let (task, index) = match arguments["frameId"].as_u64() {
                Some(id) => frame_of(id),
                None => (1, 0),
            };
            program.ask(&format!("select {task} {index}"))?;
            let mut found: Vec<(String, &str)> = Vec::new();
            match owner(&before[..start]) {
                Some(owner) => {
                    let value = program.ask(&format!("print {owner}")).unwrap_or_default();
                    if let Some(path) = value["path"].as_str() {
                        let parts = program.ask(&format!("children {path} 0 1000")).unwrap_or_default();
                        for part in parts["children"].as_array().into_iter().flatten() {
                            if let Some(field) = part["name"].as_str().and_then(|n| n.strip_prefix('.')) {
                                found.push((field.to_string(), "field"));
                            }
                        }
                    }
                    let methods = ["length", "isEmpty", "isSome", "isNone", "isOk", "isErr", "contains", "startsWith"];
                    found.extend(methods.iter().chain(&["endsWith"]).map(|m| (format!("{m}()"), "method")));
                }
                None => {
                    let locals = program.ask("locals").unwrap_or_default();
                    for local in locals["locals"].as_array().into_iter().flatten() {
                        found.push((local["name"].as_str().unwrap_or_default().to_string(), "variable"));
                    }
                    found.extend(["and", "or", "not", "true", "false", "none"].map(|k| (k.to_string(), "keyword")));
                }
            }
            let length = word.chars().count();
            let first = before[..start].chars().count() + 1;
            let targets: Vec<Value> = found
                .into_iter()
                .filter(|(label, _)| label.starts_with(word))
                .map(|(label, kind)| json!({ "label": label, "type": kind, "start": first, "length": length }))
                .collect();
            Ok(json!({ "targets": targets }))
        }
        // What an expression gives in the frame chosen; a binding or a part
        // of one opens by its path.
        "evaluate" => {
            let path = arguments["expression"].as_str().unwrap_or_default().trim().to_string();
            let (task, index) = match arguments["frameId"].as_u64() {
                Some(id) => frame_of(id),
                None => {
                    let tasks = program.ask("tasks")?;
                    let stopped = tasks["tasks"].as_array().into_iter().flatten().find(|t| t["why"] != "held");
                    (stopped.and_then(|t| t["task"].as_u64()).unwrap_or(1), 0)
                }
            };
            program.ask(&format!("select {task} {index}"))?;
            // What is copied is all of it, not what fits on a line.
            if arguments["context"] == "clipboard" {
                let answer = program.ask(&format!("whole {path}"))?;
                return Ok(json!({ "result": answer["whole"], "variablesReference": 0 }));
            }
            // In the console, the debugger's own commands that only look.
            let word = path.split_whitespace().next().unwrap_or_default();
            if arguments["context"] == "repl" && word == "blocked" {
                let graph = crate::observe::blocked(&program.ask("tasks")?);
                return Ok(json!({ "result": crate::observe::blocked_text(&graph), "variablesReference": 0 }));
            }
            let looking = ["memory", "retainers", "snapshot", "tasks", "freeze", "thaw", "record", "context"];
            if arguments["context"] == "repl" && looking.contains(&word) {
                let answer = program.ask(&path)?;
                let shown = serde_json::to_string_pretty(&answer).unwrap_or_default();
                return Ok(json!({ "result": shown, "variablesReference": 0 }));
            }
            let value = match program.ask(&format!("print {path}")) {
                Ok(value) => value,
                // In the console, an expression that calls the program's
                // code runs, in a live build.
                Err(read) if arguments["context"] == "repl" && path.contains('(') => {
                    let stack = program.ask(&format!("stack {task}"))?;
                    let place = stack["stack"][index as usize].as_str().unwrap_or_default().to_string();
                    let locals = program.ask("locals")?;
                    let bindings: Vec<(String, String)> = locals["locals"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|l| {
                            (
                                l["name"].as_str().unwrap_or_default().into(),
                                l["type"].as_str().unwrap_or_default().into(),
                            )
                        })
                        .collect();
                    let pid = program.pid;
                    let mut replaying = program.replaying.take();
                    let mut ask = |request: &str| program.answer(request);
                    let called = match replaying.as_mut() {
                        Some(replaying) => replaying.call(&mut ask, &place, &path, &bindings),
                        None => crate::live::call(pid, &mut ask, &place, &path, &bindings),
                    };
                    program.replaying = replaying;
                    let value = called.map_err(|call| format!("{read}; as a call: {call}"))?;
                    return Ok(json!({ "result": value, "variablesReference": 0 }));
                }
                Err(read) => return Err(read),
            };
            let mut result = json!({ "result": value["value"], "type": value["type"], "variablesReference": 0 });
            if let Some(memory) = memory_of(program, &path)? {
                result["memoryReference"] = json!(memory);
            }
            if let Some(path) = value["path"].as_str() {
                opened(program, task, index, path, &value, &mut result);
            }
            Ok(result)
        }
        // Tondo's own: a live build's code as its files are now.
        "reload" => {
            let pid = program.pid;
            match crate::live::reload(pid, &mut |request| program.answer(request)) {
                Ok(reloaded) => Ok(reloaded.json()),
                // Not done, which the editor shows apart from a failure.
                Err(refused) if refused.of_the_files() => Ok(refused.json()),
                Err(refused) => Err(refused.reason()),
            }
        }
        other => Err(format!("tondo dap does not do `{other}`")),
    }
}

/// Whether it names an order of a test's tasks: a seed in hex, or choices.
fn is_order(order: &str) -> bool {
    match order.strip_prefix("at:") {
        Some(choices) => choices.chars().all(|c| c.is_ascii_digit() || c == '.'),
        None => u64::from_str_radix(order, 16).is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::hexadecimal;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[test]
    fn source_references_name_only_files_of_the_build() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = "source-not-in-this-build.to";
        assert!(!root.join(file).exists());
        let repository = crate::roots::Root {
            prefix: String::new(),
            repository: "https://example.invalid/repository".into(),
            commit: "c".repeat(40),
            directory: String::new(),
        };
        let mut roots = crate::roots::Roots { roots: vec![repository], ..crate::roots::Roots::default() };
        let mut sources = Vec::new();

        assert!(root.join("Cargo.toml").is_file());
        assert_eq!(super::source_of(root, &roots, &mut sources, "Cargo.toml", true), json!({ "name": "Cargo.toml" }));
        let unrecorded = super::source_of(root, &roots, &mut sources, file, true);
        assert_eq!(unrecorded, json!({ "name": file }));
        assert!(sources.is_empty());

        roots.files.insert(file.into(), "recorded hash".into());
        let recorded = super::source_of(root, &roots, &mut sources, file, true);
        assert_eq!(recorded["sourceReference"], 1);
        assert_eq!(sources, vec![file.to_string()]);
    }

    /// A debugger shows the report of a panic of a test, whatever it holds, and not the
    /// number and the data that come with it for `tondo test`.
    #[test]
    fn a_frame_shows_the_report_of_a_panic_alone() {
        let shown_of = |node: u32, kind: &str, payload: &str| {
            let header = format!("nonce 1 {kind} {node} {}\n", payload.len());
            super::test_frame(&header, &mut payload.as_bytes(), Some(2))
        };
        let shown = |kind: &str, payload: &str| shown_of(2, kind, payload);
        let failed = Some("the test failed: panic: a\0b\n".to_string());
        assert_eq!(shown("panic", "7\0{\"n\":1}\0panic: a\0b"), failed);
        assert_eq!(shown("panic", "\0\0panic: a\0b"), failed);
        // As one recorded by a `tondo` that sent the report alone.
        assert_eq!(shown("panic", "panic: a"), Some("the test failed: panic: a\n".into()));
        assert_eq!(shown("suppressed", "7\0suppressed: a\0b\n"), Some("suppressed: a\0b\n".into()));
        assert_eq!([shown("held", "7\0\0panic: a"), shown("had", "7"), shown("cleaned", "")], [None, None, None]);
        // Of a suite around the test, and of what runs outside every entry.
        let suite = |kind: &str, payload: &str| shown_of(1, kind, payload);
        assert_eq!(suite("panic", "7\0\0panic: a"), Some("a suite around the test failed: panic: a\n".into()));
        assert_eq!(suite("error", "\0left 1 task\0"), Some("a suite around the test failed: left 1 task\n".into()));
        assert_eq!(suite("end", ""), None);
        assert_eq!(shown_of(0, "panic", "\0\0panic: a"), Some("the program failed: panic: a\n".into()));
    }

    /// What the editor is sent, kept.
    #[derive(Clone, Default)]
    struct Kept(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Kept {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A line of the program that cannot be read, as two said at once
    /// were before, ends the session and says so, rather than leave the
    /// editor waiting for an end it would never hear.
    #[test]
    fn a_line_it_cannot_read_ends_the_session_and_says_why() {
        let kept = Kept::default();
        let editor = super::Editor { out: Arc::new(Mutex::new((Box::new(kept.clone()), 0))) };
        let pumped = super::Pumped {
            events: editor,
            entry: false,
            drained: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
            streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            checkpointed: Arc::new(Mutex::new(Vec::new())),
            current: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            waits: Default::default(),
            via: None,
        };
        let glued = r#"{"exited":true}{"tasks":[]}"#.to_string();
        let said =
            vec![Ok(serde_json::json!({ "logged": "first" })), Err(glued), Ok(serde_json::json!({ "exited": true }))];
        let (answer, _answers) = std::sync::mpsc::channel();
        pumped.pump(1, said.into_iter(), answer);
        let sent = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        let said = r#"the debugger could not read what the program said, and stops: {\"exited\":true}{\"tasks\":[]}"#;
        assert!(sent.contains(said), "{sent}");
        assert_eq!(sent.matches(r#""event":"terminated""#).count(), 1, "{sent}");
    }

    /// A child that never listens is looked for less and less.
    #[test]
    fn a_child_that_never_listens_is_looked_for_seldom() {
        let first: std::time::Duration = (0..250).map(super::until_the_next).sum();
        assert_eq!(first, std::time::Duration::from_secs(5));
        // The first minute, and an hour more.
        let mut spent = std::time::Duration::ZERO;
        let looks = (0..)
            .take_while(|&look| {
                spent += super::until_the_next(look);
                spent.as_secs() < 60
            })
            .count();
        assert!(looks < 370, "{looks}");
        assert!((400..4000).chain([u32::MAX]).all(|look| super::until_the_next(look).as_secs() == 1));
    }

    /// A program whose connection ends without saying it ended, as one
    /// killed, ends the session; one another process took over from, or
    /// that the editor ended, does not end it again.
    #[test]
    fn the_end_of_the_connection_ends_the_session_once() {
        for (current, ends, via) in [(1, true, None), (2, false, None), (0, false, None), (1, true, Some("false"))] {
            let kept = Kept::default();
            let editor = super::Editor { out: Arc::new(Mutex::new((Box::new(kept.clone()), 0))) };
            let pumped = super::Pumped {
                events: editor,
                entry: false,
                drained: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
                streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                checkpointed: Arc::new(Mutex::new(Vec::new())),
                current: Arc::new(std::sync::atomic::AtomicU64::new(current)),
                waits: Default::default(),
                via: via.map(|command| crate::observe::Via { command: command.to_string(), pid: 7, here: true }),
            };
            let (answer, _answers) = std::sync::mpsc::channel();
            pumped.pump(1, std::iter::empty(), answer);
            let sent = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
            assert_eq!(sent.contains(r#""event":"terminated""#), ends, "{current}: {sent}");
            // Through a command it says so, as the program may run on.
            let lost = sent.contains("the program's connection ended, and it has not answered since");
            assert_eq!(lost, via.is_some(), "{sent}");
        }
    }

    /// A connection that closed before the adapter's first word says why it ended, and
    /// not what the system says of the write.
    #[test]
    fn a_connection_closed_before_the_first_word_says_why() {
        let lost = "the program's connection ended, and it has not answered since";
        for (via, why) in [(Some("false"), lost), (None, "the program ended")] {
            let (mut program, answer, _socket) = peer();
            drop(answer);
            crate::observe::close(&program.writer);
            program.pumped.via =
                via.map(|command| crate::observe::Via { command: command.to_string(), pid: 7, here: true });
            assert_eq!(super::begin(&mut program, &json!({})), Err(why.to_string()));
        }
    }

    /// No time elapses in the script. Replies are ready before the request,
    /// or absent, so a receive on the empty channel times out at once.
    fn peer() -> (super::Debuggee, std::sync::mpsc::Sender<Value>, std::os::unix::net::UnixStream) {
        let editor = super::Editor { out: Arc::new(Mutex::new((Box::new(Kept::default()), 0))) };
        let pumped = super::Pumped {
            events: editor,
            entry: false,
            drained: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
            streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            checkpointed: Arc::new(Mutex::new(Vec::new())),
            current: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            waits: Default::default(),
            via: None,
        };
        let (writer, program) = std::os::unix::net::UnixStream::pair().unwrap();
        let (answer, answers) = std::sync::mpsc::channel();
        let debuggee = super::Debuggee {
            pid: 0,
            writer,
            answers,
            replies: super::Replies::Ready,
            deadline: None,
            wait: std::time::Duration::ZERO,
            child: None,
            root: std::path::PathBuf::new(),
            handles: Vec::new(),
            forgotten: 0,
            targets: Vec::new(),
            pumped,
            replaying: None,
            kept: false,
            after: None,
            until: super::Until::Waits,
            copy: false,
            roots: super::Roots::default(),
            sources: Vec::new(),
        };
        (debuggee, answer, program)
    }

    fn request(program: &mut super::Debuggee, command: &str, arguments: Value) -> Result<Value, String> {
        super::handle(program, command, &arguments, &mut Default::default(), false)
    }

    /// The exact commands, including whether the adapter repeated one.
    fn sent(program: super::Debuggee, mut socket: std::os::unix::net::UnixStream) -> String {
        program.writer.shutdown(std::net::Shutdown::Write).unwrap();
        let mut commands = String::new();
        std::io::Read::read_to_string(&mut socket, &mut commands).unwrap();
        commands
    }

    #[test]
    fn an_answer_that_does_not_come_leaves_the_editor_an_error() {
        let (mut program, answer, socket) = peer();
        let slow = program.answer("tasks").unwrap_err();
        assert!(slow.contains("has not answered"), "{slow}");
        answer.send(json!({ "tasks": "late" })).unwrap();
        answer.send(json!({ "sources": "" })).unwrap();
        answer.send(json!({ "tasks": "now" })).unwrap();
        assert_eq!(program.answer("tasks").unwrap()["tasks"], "now");
        assert_eq!(sent(program, socket), "tasks\nsources\ntasks\n");
    }

    /// Each read in an inspection may be the last one the program
    /// answered slowly, or the one it never answered at all.
    #[test]
    fn a_late_or_missing_inspection_reply_does_not_take_the_next_answer() {
        let selected = json!({ "selected": 1 });
        let parts = json!({ "children": [{ "name": ".a", "path": "x.a" }, { "name": ".b", "path": "x.b" }] });
        for (path, prefix, last) in [
            (None, vec![], "select 1 0"),
            (None, vec![selected.clone()], "locals"),
            (Some(""), vec![selected.clone()], "locals"),
            (Some(""), vec![selected.clone(), json!({ "locals": [] })], "memories"),
            (Some(super::CONTEXT), vec![selected.clone()], "context"),
            (Some("x"), vec![selected.clone()], "children x"),
            (Some("x"), vec![selected.clone(), parts], "memories x.a"),
        ] {
            for late in [false, true] {
                let (mut program, answer, socket) = peer();
                for reply in &prefix {
                    answer.send(reply.clone()).unwrap();
                }
                let inspection = match path {
                    None => request(&mut program, "scopes", json!({ "frameId": 10000 })),
                    Some(path) => {
                        let reference = program.handle(1, 0, path.into());
                        request(&mut program, "variables", json!({ "variablesReference": reference }))
                    }
                };
                let error = inspection.unwrap_err();
                assert!(error.contains("has not answered"), "{last}: {error}");
                if late {
                    answer.send(json!({ "error": "late" })).unwrap();
                }
                answer.send(json!({ "sources": "project" })).unwrap();
                answer.send(selected.clone()).unwrap();
                answer.send(json!({ "locals": [{ "from": "suite fresh" }] })).unwrap();
                let scopes = request(&mut program, "scopes", json!({ "frameId": 10000 })).unwrap();
                assert_eq!(scopes["scopes"][1]["name"], "suite fresh", "{last}: {scopes}");
                answer.send(json!({ "running": true })).unwrap();
                request(&mut program, "continue", json!({})).unwrap();
                let commands = sent(program, socket);
                assert!(commands.ends_with(&format!("{last}\nsources\nselect 1 0\nlocals\ncontinue\n")), "{commands}");
            }
        }
    }

    #[test]
    fn a_refusal_is_an_answer_and_a_build_can_lack_memories() {
        let (mut program, answer, socket) = peer();
        answer.send(json!({})).unwrap();
        answer.send(json!({ "error": "no bindings" })).unwrap();
        let scopes = request(&mut program, "scopes", json!({})).unwrap();
        let scopes = scopes["scopes"].as_array().unwrap();
        assert_eq!(scopes.len(), 2);
        assert_eq!(scopes[0]["name"], "Locals");
        assert_eq!(scopes[1]["name"], "Context");
        let locals = &scopes[0]["variablesReference"];
        let context = &scopes[1]["variablesReference"];
        answer.send(json!({})).unwrap();
        answer.send(json!({ "error": "no bindings" })).unwrap();
        let error = request(&mut program, "variables", json!({ "variablesReference": locals })).unwrap_err();
        assert_eq!(error, "no bindings");
        answer.send(json!({})).unwrap();
        answer.send(json!({ "error": "no context" })).unwrap();
        let error = request(&mut program, "variables", json!({ "variablesReference": context })).unwrap_err();
        assert_eq!(error, "no context");
        answer.send(json!({})).unwrap();
        answer.send(json!({ "locals": [{ "name": "x", "value": "42" }] })).unwrap();
        answer.send(json!({ "error": "memories needs probes" })).unwrap();
        let values = request(&mut program, "variables", json!({ "variablesReference": locals })).unwrap();
        assert_eq!(values["variables"][0]["value"], "42", "{values}");
        answer.send(json!({ "running": true })).unwrap();
        request(&mut program, "next", json!({})).unwrap();
        assert_eq!(
            sent(program, socket),
            "select 1 0\nlocals\nselect 1 0\nlocals\nselect 1 0\ncontext\nselect 1 0\nlocals\nmemories\nnext\n"
        );
    }

    #[test]
    fn a_full_socket_does_not_mean_the_program_ended() {
        use std::io::{ErrorKind, Read, Write};
        let (mut program, answer, mut socket) = peer();
        // Fill the socket without waiting for a real write timeout.
        program.writer.set_nonblocking(true).unwrap();
        let mut filled = 0;
        loop {
            match program.writer.write_all(b" ") {
                Ok(()) => filled += 1,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        let error = request(&mut program, "threads", json!({})).unwrap_err();
        assert!(error.contains("has not answered"), "{error}");
        socket.read_exact(&mut vec![0; filled]).unwrap();
        answer.send(json!({ "sources": "" })).unwrap();
        answer.send(json!({ "tasks": [{ "task": 7 }] })).unwrap();
        let tasks = request(&mut program, "threads", json!({})).unwrap();
        assert_eq!(tasks["threads"][0]["id"], 7, "{tasks}");
        assert_eq!(sent(program, socket), "sources\ntasks\n");
    }

    #[test]
    fn a_silent_peer_does_not_prevent_disconnect_or_queue_steps() {
        for end in ["terminate", "disconnect"] {
            let (mut program, _answer, socket) = peer();
            let reference = program.handle(1, 0, super::CONTEXT.into());
            for command in ["variables", "next", "continue"] {
                let error = request(&mut program, command, json!({ "variablesReference": reference })).unwrap_err();
                assert!(error.contains("has not answered"), "{command}: {error}");
            }
            assert_eq!(program.handles.len(), 1);
            request(&mut program, end, json!({})).unwrap();
            assert_eq!(sent(program, socket), "select 1 0\nsources\n");
        }
    }

    #[test]
    fn an_expired_inspection_sends_no_more_reads_and_a_slow_marker_serves_once() {
        let (mut program, answer, socket) = peer();
        program.deadline = Some(std::time::Instant::now());
        assert!(program.ask("memories x").unwrap_err().contains("has not answered"));
        let error = request(&mut program, "scopes", json!({})).unwrap_err();
        assert!(error.contains("has not answered"));
        let error = request(&mut program, "next", json!({})).unwrap_err();
        assert!(error.contains("has not answered"));
        answer.send(json!({ "sources": "" })).unwrap();
        answer.send(json!({ "running": true })).unwrap();
        request(&mut program, "continue", json!({})).unwrap();
        assert_eq!(sent(program, socket), "select 1 0\nsources\ncontinue\n");
    }

    #[test]
    fn whole_numbers_show_in_hexadecimal_and_the_rest_as_it_is() {
        assert_eq!(hexadecimal("255"), "0xff");
        assert_eq!(
            hexadecimal("User { id: 16, name: \"7 \\\" 8\", ratio: 1.5, x2: 3 }"),
            "User { id: 0x10, name: \"7 \\\" 8\", ratio: 1.5, x2: 0x3 }"
        );
        assert_eq!(hexadecimal("[1, 2]"), "[0x1, 0x2]");
        assert_eq!(hexadecimal("-1"), "-0x1");
    }

    #[test]
    fn base64_goes_there_and_back() {
        for bytes in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0, 255, 16, 200, 7]] {
            assert_eq!(super::from_base64(&crate::runner::base64(bytes)).unwrap(), bytes);
        }
    }

    #[test]
    fn finds_the_calls_of_a_line() {
        let line = r#"    let total = plus(twice(1), twice[Int](2)) + [1, 2].map((x) { x * 3 }).length() // keep(1)"#;
        assert_eq!(super::calls(line), ["plus", "twice", "map", "length"]);
        let line = r#"    console.println("{sum(items)} \"f(x)\" {json.encode(p)?}")"#;
        assert_eq!(super::calls(line), ["console.println", "sum", "json.encode"]);
        assert_eq!(super::calls("    if ready(x) and not done() {"), ["ready", "done"]);
    }
}
