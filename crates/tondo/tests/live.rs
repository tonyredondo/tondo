//! Live builds (toolchain 7.10): a running program's code changes with
//! `tondo reload`, under the debugger with `reload`, and by itself with
//! `tondo run --watch`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

const SERVER: &str = r#"import std.console

type Reply = { text: String, size: Int }

fn reply(line: String): Reply {
    Reply { text: "v1 {line}", size: line.length() }
}

var seen = 0
for {
    match console.readLine() {
        some(line) => {
            seen += 1
            let r = reply(line)
            console.println("{r.text} {r.size} after {seen}")
        }
        none => break
    }
}
"#;

/// A directory for a test, whose name no other test takes: the tests run at
/// once, and each would write over the other's program.
fn dir(name: &str) -> PathBuf {
    static TAKEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!taken.iter().any(|other| other == name), "two tests write in `{name}`");
    taken.push(name.to_string());
    drop(taken);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A program and the lines it writes, as they come.
/// How long a wait that includes a build may take: the first line of a
/// program, the debugger's answers, and what follows a reload, which builds
/// the new code; on the slowest runner a build takes longer than a minute.
const BUILDING: Duration = Duration::from_secs(600);

struct Running {
    /// Ended with what it started when the test ends, whichever way.
    child: common::Group,
    input: ChildStdin,
    lines: mpsc::Receiver<String>,
    errors: mpsc::Receiver<String>,
    /// Whether it answered: the first answer waits for its build too, which
    /// on a slow machine, with the other tests building theirs, takes more
    /// than a running program needs to answer.
    answered: bool,
}

impl Running {
    fn start(dir: &Path, args: &[&str]) -> Running {
        Running::with(dir, args, &[])
    }

    /// With variables in its environment.
    fn with(dir: &Path, args: &[&str], variables: &[(&str, &str)]) -> Running {
        let start = if args[0] == "debug" { common::Group::debugger } else { common::Group::start };
        let mut group = start(
            common::command(env!("CARGO_BIN_EXE_tondo"))
                .args(args)
                .envs(variables.iter().copied())
                .current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        let child = &mut group.child;
        let lines = |stream: Box<dyn std::io::Read + Send>, shown: bool| {
            let (send, lines) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    // Of a test that fails, which may ask the program over its
                    // socket alone, and find it gone.
                    if shown {
                        eprintln!("{line}");
                    }
                    let _ = send.send(line);
                }
            });
            lines
        };
        let input = child.stdin.take().unwrap();
        let out = lines(Box::new(child.stdout.take().unwrap()), false);
        let errors = lines(Box::new(child.stderr.take().unwrap()), true);
        Running { child: group, input, lines: out, errors, answered: false }
    }

    /// The next line it writes for `sent`.
    fn answer(&mut self, sent: &str) -> String {
        writeln!(self.input, "{sent}").unwrap();
        self.input.flush().unwrap();
        let wait = if self.answered { Duration::from_secs(60) } else { BUILDING };
        match self.lines.recv_timeout(wait) {
            Ok(line) => {
                self.answered = true;
                line
            }
            Err(_) => {
                let errors: Vec<String> = self.errors.try_iter().collect();
                panic!("no answer to {sent}; the error stream said {errors:?}")
            }
        }
    }

    /// The program runs again from a new build, as `--watch` runs it after a
    /// change it cannot make in place: its next answer waits for that build,
    /// as its first does, which says it runs again before it starts.
    fn built_again(&mut self) {
        self.answered = false;
    }

    /// The process ID of the program: the child itself, which `tondo run`
    /// became.
    fn pid(&self) -> String {
        self.child.id().to_string()
    }

    /// What became of it: how it ended, once it does, and its error output.
    fn became(&mut self) -> String {
        let id = self.child.id();
        let (tell, ended) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            // Not reaped until its group is ended: its ID is the group's.
            libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOWAIT);
            tell.send(())
        });
        let status = if ended.recv_timeout(Duration::from_secs(10)).is_ok() {
            unsafe { libc::kill(-(id as i32), libc::SIGKILL) };
            self.child.wait().unwrap().to_string()
        } else {
            "it runs on".to_string()
        };
        let mut said = Vec::new();
        while let Ok(line) = self.errors.recv_timeout(Duration::from_secs(1)) {
            said.push(line);
        }
        format!("{status}, and it said:\n{}", said.join("\n"))
    }

    /// Ends it and what it started: dropping its `Group` does.
    fn stop(self) {}

    /// Ends its input, and what it writes until it ends, which it does well.
    fn ended(self) -> Vec<String> {
        let Running { mut child, input, lines, errors, .. } = self;
        drop(input);
        let rest = lines.iter().collect();
        let status = child.wait().unwrap();
        assert!(status.success(), "{status} {rest:?} {:?}", errors.try_iter().collect::<Vec<_>>());
        rest
    }
}

/// Whether a reload found a task that did not come to a statement in the 2 s it has,
/// which one of a busy machine does not always do, and says to reload again: that is no
/// answer of the reload under test.
fn busy(said: &str) -> bool {
    said.contains("did not stop at a statement for the reload: reload again")
}

/// Reloads the program, and what the reload said, once its tasks were not `busy`.
fn reload(dir: &Path, pid: &str) -> (bool, String) {
    common::until("the program's tasks at a statement", || {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        let output = command.args(["reload", pid]).current_dir(dir).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        let busy = busy(&text);
        // One that a signal ends says nothing.
        let text = if text.is_empty() { format!("`tondo reload` said nothing: {}", output.status) } else { text };
        (!busy).then_some((output.status.success(), text))
    })
}

/// Changes a file as an editor saves it: whole, at once.
fn edit(path: &Path, old: &str, new: &str) {
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains(old), "{old}");
    save(path, &text.replace(old, new));
}

fn save(path: &Path, text: &str) {
    let saved = path.with_extension("saving");
    std::fs::write(&saved, text).unwrap();
    std::fs::rename(&saved, path).unwrap();
}

#[test]
fn a_running_program_changes() {
    let dir = dir("live_reload");
    let file = dir.join("server.to");
    std::fs::write(&file, SERVER).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1 after 1");

    edit(&file, "\"v1 {line}\"", "\"v2 {line.toUpper()}\"");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("1 changed (reply)"), "{said}");
    assert_eq!(server.answer("b"), "v2 B 1 after 2");

    // Files that do not compile leave it as it was.
    edit(&file, "\"v2 {line.toUpper()}\"", "\"v3\" +");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("error[") && said.contains("the program goes on as it was"), "{said}");
    assert_eq!(server.answer("c"), "v2 C 1 after 3");

    // A type with other fields converts the values frames hold.
    edit(&file, "\"v3\" +", "\"v3 {line}\"");
    edit(&file, "type Reply = { text: String, size: Int }", "type Reply = { text: String, size: Int, more: Bool }");
    edit(&file, "size: line.length() }", "size: line.length(), more: true }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Reply.more` is new: values alive get false"), "{said}");

    // A new type and function come in.
    edit(&file, "type Reply = { text: String, size: Int, more: Bool }", "type Reply = { text: String, size: Int }");
    edit(&file, "size: line.length(), more: true }", "size: twice(line.length()) }");
    edit(&file, "var seen = 0", "fn twice(n: Int): Int {\n    n * 2\n}\n\nvar seen = 0");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("added (twice)"), "{said}");
    assert_eq!(server.answer("dd"), "v3 dd 4 after 4");
    server.stop();
}

const SHARED: &str = r#"import std.console

type State = { count: Int }

let shared = Ref(State { count: 0 })
var seen = 0
for {
    match console.readLine() {
        some(line) => {
            seen += 1
            console.println("v1 {line} {shared.value.count} {seen}")
        }
        none => break
    }
}
"#;

const LOOP: &str = r#"import std.console

fn label(n: Int): String {
    let text = "old {n}"
    text
}

for i in 0..3 {
    console.println(label(i))
}
"#;

#[test]
fn edit_and_continue() {
    let dir = dir("live_debug");
    let file = dir.join("loop.to");
    std::fs::write(&file, LOOP).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "loop.to"]);
    let said = |debugger: &mut Running, until: &str| -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = debugger.lines.recv_timeout(BUILDING).expect("the debugger's answer");
            let done = line.contains(until);
            lines.push(line);
            if done {
                return lines;
            }
        }
    };
    let send = |debugger: &mut Running, command: &str| {
        writeln!(debugger.input, "{command}").unwrap();
        debugger.input.flush().unwrap();
    };
    said(&mut debugger, "\"start\"");
    send(&mut debugger, "break loop.to:5");
    said(&mut debugger, "breakpoint");
    send(&mut debugger, "continue");
    said(&mut debugger, "\"stopped\"");
    // Stopped in `label`: its frame goes on in the new code with the text
    // the old one made, and the next call runs the new code all through,
    // where the breakpoint is too.
    edit(&file, "\"old {n}\"", "\"new {n * 10}\"");
    send(&mut debugger, "reload");
    let reloaded = said(&mut debugger, "reloaded");
    assert!(reloaded.last().unwrap().contains("\"changed\":[\"label\"]"), "{reloaded:?}");
    send(&mut debugger, "continue");
    let next = said(&mut debugger, "\"stopped\"");
    assert!(next.iter().any(|l| l == "old 0"), "{next:?}");
    send(&mut debugger, "delete 1");
    said(&mut debugger, "deleted");
    send(&mut debugger, "continue");
    let rest = said(&mut debugger, "exited");
    assert!(rest.iter().any(|l| l == "new 10") && rest.iter().any(|l| l == "new 20"), "{rest:?}");
    debugger.stop();
}

const MODES: &str = r#"import std.console

enum Mode {
    Quiet
    Loud
}

let _mode = Ref(Mode.Quiet)
var seen = 0
for {
    match console.readLine() {
        some(line) => {
            seen += 1
            console.println("v1 {line} {seen}")
        }
        none => break
    }
}
"#;

#[test]
fn watching_reloads_what_is_saved() {
    let dir = dir("live_watch");
    let file = dir.join("server.to");
    std::fs::write(&file, MODES).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--watch"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    // A reload builds the new code first, as long as a build takes.
    let reloaded = server.errors.recv_timeout(BUILDING).expect("a reload");
    assert!(reloaded.contains("reloaded: 1 changed (main)"), "{reloaded}");
    assert_eq!(server.answer("b"), "v2 b 2");
    // A change it cannot make in place runs the program again: a `Ref`
    // keeps a value of a variant the new code does not have.
    let text = std::fs::read_to_string(&file).unwrap();
    save(&file, &text.replace("    Quiet\n", "").replace("Ref(Mode.Quiet)", "Ref(Mode.Loud)"));
    let restarted = server.errors.recv_timeout(BUILDING).expect("a restart");
    assert!(restarted.contains("running it again"), "{restarted}");
    server.built_again();
    assert_eq!(server.answer("c"), "v2 c 1");
    server.stop();
}

const SERVES: &str = r#"import std.console
import std.http
import std.sync
import std.tasks

fn word(count: Int): String {
    tasks.checkpoint()
    "v1 {count}"
}

fn main() {
    var app = http.App()
    let count = sync.Atomic(0)
    app.get("/", _ => http.Reply.text(word(count.add(1))))
    let server = app.start()?
    for {
        match console.readLine() {
            some(_) => console.println(http.get(server.url())?.text()?)
            none => break
        }
    }
}
"#;

/// A program that started a server reloads, and goes on with its server and
/// its state, and so does a function that asks whether it was cancelled: the
/// library asks it too, after each task that it starts detached.
#[test]
fn a_program_that_serves_reloads() {
    let dir = dir("live_serves");
    let file = dir.join("server.to");
    std::fs::write(&file, SERVES).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--watch"]);
    assert_eq!(server.answer("a"), "v1 1");
    edit(&file, "\"v1 {count}", "\"v2 {count}");
    let reloaded = server.errors.recv_timeout(BUILDING).expect("a reload");
    assert!(reloaded.contains("reloaded: 1 changed (word)"), "{reloaded}");
    assert_eq!(server.answer("b"), "v2 2");
    server.stop();
}

/// A watcher ended by SIGTERM, as a script, an editor's task or an agent
/// ends it by its pid, ends the program it runs too, which would otherwise
/// run on alone and keep what it holds, as a port.
#[test]
fn a_watcher_ended_ends_its_program() {
    // Its program is read from /proc.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = dir("live_watch_ended");
    std::fs::write(dir.join("server.to"), MODES).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--watch"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    let tondo = server.child.id();
    // A child is listed under the thread that started it, which is to be the
    // one that a signal comes to: on another, it could cross with the start.
    let of = |thread: &str, file: &str| std::fs::read_to_string(format!("/proc/{tondo}/task/{thread}/{file}"));
    let (thread, program) = std::fs::read_dir(format!("/proc/{tondo}/task"))
        .unwrap()
        .map(|thread| thread.unwrap().file_name().into_string().unwrap())
        .find_map(|thread| {
            let children = of(&thread, "children").ok()?;
            let program = children.split_whitespace().next()?.parse::<i32>().unwrap();
            Some((thread, program))
        })
        .expect("the program");
    let takes = |thread: &str| {
        let status = of(thread, "status").unwrap();
        let blocked = status.lines().find_map(|line| line.strip_prefix("SigBlk:")).unwrap().trim();
        u64::from_str_radix(blocked, 16).unwrap() & 1 << (libc::SIGTERM - 1) == 0
    };
    assert!(takes(&thread), "the thread that started the program takes no SIGTERM");
    let first = tondo.to_string();
    assert!(first == thread || !takes(&first), "the first thread takes a SIGTERM, and did not start the program");
    unsafe { libc::kill(tondo as i32, libc::SIGTERM) };
    let status = server.child.wait().unwrap();
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status}");
    assert_ne!(unsafe { libc::kill(program, 0) }, 0, "the program {program} runs on");
}

const HANDLER: &str = r#"import std.console

type Reply = { text: String }

fn handle(line: String): String {
    let reply = Reply { text: "v1 {line}" }
    reply.text
}

fn serve(handler: fn(String): String) {
    for {
        match console.readLine() {
            some(line) => console.println(handler(line))
            none => break
        }
    }
}

serve((line) { "{handle(line)}!" })
"#;

/// A closure made before a reload runs its new body, and a type no
/// running frame holds changes in place.
#[test]
fn closures_and_types_change() {
    let dir = dir("live_closures");
    let file = dir.join("handler.to");
    std::fs::write(&file, HANDLER).unwrap();
    let mut server = Running::start(&dir, &["run", "handler.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a!");
    edit(&file, "{handle(line)}!", "{handle(line)}?");
    edit(&file, "type Reply = { text: String }", "type Reply = { text: String, size: Int }");
    edit(
        &file,
        "Reply { text: \"v1 {line}\" }\n    reply.text",
        "Reply { text: \"v2 {line}\", size: 2 }\n    \"{reply.text} {reply.size}\"",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "v2 b 2?");
    server.stop();
}

/// A change of a type that a frame may keep in a task needs the whole
/// program to stand while it goes in: a thread that runs on meanwhile, held
/// in the runtime here, refuses it, and the reload says so. Asked for again
/// once it stops, it goes in.
#[test]
fn a_program_that_does_not_stop_for_a_patch_says_why() {
    let dir = dir("live_held");
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let file = dir.join("held.to");
    std::fs::write(&file, HELD).unwrap();
    // The hold comes with the scheduler's checker.
    let held = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", "place 1"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
    ];
    let mut server = Running::with(&dir, &["run", "held.to", "--live"], &held);
    assert_eq!(server.answer("a"), "v1 a");
    let hold = notes.join("place");
    common::until("the hold", || hold.exists().then_some(()));
    edit(&file, "type Reply = { text: String }", "type Reply = { text: String, size: Int }");
    edit(&file, "text: \"v1 {line}\"", "text: \"v2 {line}\", size: 2");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("the program did not stop for the patch"), "{said}");
    assert!(said.contains("a thread ran on without a safe point") && said.contains("reload again"), "{said}");
    std::fs::remove_file(&hold).unwrap();
    // A machine that takes over two seconds to stop refuses it again.
    common::until("a reload that goes in", || reload(&dir, &server.pid()).0.then_some(()));
    // The loop's frame ends the call it is in with the old code.
    common::until("the new code", || (server.answer("b") == "v2 b").then_some(()));
    server.stop();
}

const HELD: &str = r#"import std.console
import std.tasks

type Reply = { text: String }

fn made(line: String): Reply {
    Reply { text: "v1 {line}" }
}

fn reply(line: String): String {
    let task = spawn made(line)
    task.wait().text
}

fn noop() {}

fn limited() {
    within tasks.limit(1) {
        let one = spawn noop()
        one.wait()
    }
}

spawn detached limited()
for {
    match console.readLine() {
        some(line) => console.println(reply(line))
        none => break
    }
}
"#;

const HOLDER: &str = r#"import std.console

type State = { count: Int }

var state = State { count: 0 }
for {
    match console.readLine() {
        some(line) => {
            state = State { count: state.count + 1 }
            console.println("{line} {state.count}")
        }
        none => break
    }
}
"#;

/// A type of another shape converts the values a running frame holds, by
/// field name, as the frame moves to the new code; new fields start with
/// their defaults or empty.
#[test]
fn values_a_running_frame_holds_convert() {
    let dir = dir("live_holder");
    let file = dir.join("holder.to");
    std::fs::write(&file, HOLDER).unwrap();
    let mut server = Running::start(&dir, &["run", "holder.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1");
    edit(&file, "type State = { count: Int }", "type State = { count: Int, label: String }");
    edit(&file, "State { count: 0 }", "State { count: 0, label: \"\" }");
    edit(&file, "State { count: state.count + 1 }", "State { count: state.count + 1, label: \"{state.label}+\" }");
    edit(&file, "\"{line} {state.count}\"", "\"{line} {state.count} {state.label}\"");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.label` is new: values alive get \"\""), "{said}");
    assert_eq!(server.answer("b"), "b 2 +");
    // A new field without an empty value leaves the frame on the old code.
    edit(&file, "type State = {", "enum Mode {\n    Fast\n    Slow\n}\n\ntype State = { mode: Mode,");
    edit(&file, "State { count: 0,", "State { mode: Mode.Fast, count: 0,");
    edit(&file, "State { count: state.count + 1,", "State { mode: Mode.Slow, count: state.count + 1,");
    let (done, said) = reload(&dir, &server.pid());
    assert!(
        done && said.contains(
            "`State.mode` is new and `Mode` has no empty value to start with: give it a default, `mode: Mode = ...`, or make it `Mode?`"
        ),
        "{said}"
    );
    assert_eq!(server.answer("c"), "c 3 ++");
    // With a default, the values alive start with it.
    edit(&file, "type State = { mode: Mode,", "type State = { mode: Mode = Mode.Slow,");
    edit(
        &file,
        "\"{line} {state.count} {state.label}\"",
        "\"{line} {state.count} {state.label} {state.mode == Mode.Slow}\"",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("d"), "d 4 +++ true");
    // The label, a short text in its word in the state that moved, grows
    // past seven bytes into a block.
    for (count, line) in ["e", "f", "g", "h", "i"].into_iter().enumerate() {
        let label = "+".repeat(count + 4);
        assert_eq!(server.answer(line), format!("{line} {} {label} true", count + 5));
    }
    server.stop();
}

const NESTED: &str = r#"import std.console

type Entry = { name: String, hits: Int }
type State = { entries: Array[Entry], index: Map[String, Entry], total: Int, note: String }

enum Mode {
    Idle
    Busy(Int)
}

var state = State { entries: [], index: [:], total: 0, note: "x" }
var mode = Mode.Idle
for {
    match console.readLine() {
        some(line) => {
            if line == "busy" {
                mode = Mode.Busy(5)
            }
            let entry = Entry { name: line, hits: 1 }
            state.entries.push(entry)
            state.index[line] = entry
            state.total += 1
            let shown = match mode {
                Mode.Idle => "idle"
                Mode.Busy(_) => "busy"
            }
            console.println("{line} {state.total} {state.index.length()} {shown}")
        }
        none => break
    }
}
"#;

/// Values inside collections and other values convert too; a value of a
/// variant the new code has not leaves its frame on the old code, which
/// the program's error stream says.
#[test]
fn collections_and_variants_convert() {
    let dir = dir("live_nested");
    let file = dir.join("nested.to");
    std::fs::write(&file, NESTED).unwrap();
    let mut server = Running::start(&dir, &["run", "nested.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1 1 idle");
    edit(&file, "hits: Int }", "hits: Int, tags: Array[String] }");
    edit(&file, "total: Int, note: String }", "total: Int, seen: Set[String] }");
    edit(&file, "total: 0, note: \"x\" }", "total: 0, seen: Set[] }");
    edit(&file, "hits: 1 }", "hits: 1, tags: [\"t\"] }");
    edit(
        &file,
        "            state.total += 1\n",
        "            state.total += 1\n            state.seen.insert(line)\n",
    );
    edit(
        &file,
        "{state.index.length()}",
        "{state.index.length()} {state.entries[0].tags.length()} {state.seen.length()}",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(
        done && said.contains("`Entry.tags` is new: values alive get []")
            && said.contains("`State.note` is gone")
            && said.contains("`State.seen` is new: values alive get Set[]"),
        "{said}"
    );
    assert_eq!(server.answer("b"), "b 2 2 0 1 idle");
    assert_eq!(server.answer("busy"), "busy 3 3 0 2 busy");
    edit(&file, "    Busy(Int)\n", "    Paused\n");
    edit(&file, "mode = Mode.Busy(5)", "mode = Mode.Paused");
    edit(&file, "Mode.Busy(_) => \"busy\"", "Mode.Paused => \"paused\"");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Mode.Busy` is gone: a frame holding one stays on the old code"), "{said}");
    assert_eq!(server.answer("c"), "c 4 4 0 3 busy");
    let told = server.errors.recv_timeout(BUILDING).expect("why the frame stays");
    assert!(
        told.contains("one of its `Mode` values does not convert: it is of a variant the new code does not have"),
        "{told}"
    );
    server.stop();
}

#[test]
fn values_kept_in_a_ref_convert_in_place() {
    let dir = dir("live_shared");
    let file = dir.join("shared.to");
    std::fs::write(&file, SHARED).unwrap();
    let mut server = Running::start(&dir, &["run", "shared.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 0 1");
    edit(&file, "type State = { count: Int }", "type State = { count: Int, more: Bool }");
    edit(&file, "State { count: 0 }", "State { count: 0, more: true }");
    edit(&file, "\"v1 {line} {shared.value.count}", "\"v2 {line} {shared.value.count} {shared.value.more}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.more` is new: values alive get false"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 0 false 2");
    // A new field with a default starts with it, one that nests
    // operations too.
    edit(&file, "more: Bool }", "more: Bool, limit: Int = 2 * (3 + 4) }");
    edit(
        &file,
        "\"v2 {line} {shared.value.count} {shared.value.more}",
        "\"v3 {line} {shared.value.count} {shared.value.more} {shared.value.limit}",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.limit` is new: values alive get its default"), "{said}");
    assert_eq!(server.answer("c"), "v3 c 0 false 14 3");
    // One that holds a function cannot be given, with an empty value or not:
    // the new code would find the `Ref` with its old value.
    edit(&file, "type State = {", "fn half(n: Int): Int {\n    n / 2\n}\n\ntype State = {");
    edit(&file, "limit: Int = 2 * (3 + 4) }", "limit: Int = 2 * (3 + 4), run: fn(Int): Int = half }");
    let (done, said) = reload(&dir, &server.pid());
    let refused = "`State.run` is new and its default holds a function, which the values alive cannot be given: start the program again";
    assert!(!done && said.trim_end().ends_with(refused), "{said}");
    assert_eq!(server.answer("d"), "v3 d 0 false 14 4");
    edit(&file, "run: fn(Int): Int = half }", "run: Array[fn(Int): Int] = [half, Int.abs] }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains(&format!("{refused}, or leave out its default, and they get []")), "{said}");
    assert_eq!(server.answer("e"), "v3 e 0 false 14 5");
    server.stop();
}

const INSIDE: &str = r#"import std.console
import std.sync

type In = { q: Int }

type State = { n: Int, ins: In }

context Work = {
    ins: In = In { q: 50 }
}

fn made(n: Int): State {
    State { n, ins: In { q: n * 10 } }
}

fn shown(state: State): String {
    "{state.n}:{state.ins.q}"
}

let one = Ref(made(1))
let many = [Ref(made(2))]
let locked = sync.Mutex(made(3))
let captured = Ref(made(4))
let read = () => shown(captured.value)
for {
    match console.readLine() {
        some(line) => {
            let held = "{shown(one.value)} {shown(many[0].value)} {shown(locked.get())} {read()}"
            console.println("{line} {held} {Work.ins.q}")
        }
        none => break
    }
}
"#;

/// What a `Ref`, a `Mutex`, a closure's capture or a context holds converts
/// when only a type inside it changed, wherever the program declares the two:
/// the old code's names for them do not depend on the order.
#[test]
fn values_in_place_convert_when_a_type_inside_them_changes() {
    let inner = "type In = { q: Int }\n\n";
    let state = "type State = { n: Int, ins: In }\n\n";
    let other = INSIDE.replace(inner, "").replace(state, &format!("{state}{inner}"));
    for (name, program) in [("live_inside", INSIDE), ("live_outside", other.as_str())] {
        let dir = dir(name);
        let file = dir.join("inside.to");
        std::fs::write(&file, program).unwrap();
        let mut server = Running::start(&dir, &["run", "inside.to", "--live"]);
        assert_eq!(server.answer("a"), "a 1:10 2:20 3:30 4:40 50");
        edit(&file, "type In = { q: Int }", "type In = { tags: Array[Int] = [], limit: Int = 5, q: Int }");
        edit(&file, "{state.ins.q}", "{state.ins.q}:{state.ins.limit}:{state.ins.tags.length()}");
        let (done, said) = reload(&dir, &server.pid());
        assert!(done && said.contains("`In.limit` is new: values alive get its default"), "{said}");
        assert_eq!(server.answer("b"), "b 1:10:5:0 2:20:5:0 3:30:5:0 4:40:5:0 50");
        server.stop();
    }
}

/// The program with what its `Mutex` holds in the frame of `main` alone.
fn in_a_frame(program: &str) -> String {
    let at = |text: &str, what: &str| text.find(what).unwrap_or_else(|| panic!("no `{what}`"));
    let mut text = program.replace("import std.sync\n", "").replace("shared.get()", "shared");
    let fill = at(&text, "            if line == ");
    let end = fill + at(&text[fill..], "\n            }\n") + "\n            }\n".len();
    text.replace_range(fill..end, "");
    let made = at(&text, "sync.Mutex(");
    let end = made + at(&text[made..], ")\n");
    text.replace_range(end..end + 1, "");
    text.replace_range(made..made + "sync.Mutex(".len(), "");
    let work = at(&text, " | {");
    let end = work + at(&text[work..], "\"");
    text.replace_range(work..end, "");
    text
}

/// Options and collections of a type that is given a field nothing can fill.
const EMPTY: &str = r#"import std.console
import std.sync

type In = { q: Int }

type State = {
    n: Int
    last: In?
    all: Array[In]
    by: Map[String, In]
}

context Work = {
    n: Int = 1
    last: In? = none
}

fn made(): In {
    In { q: 42 }
}

fn shown(state: State): String {
    "{state.n} {state.last.isSome()} {state.all.length()} {state.by.length()}"
}

let shared = sync.Mutex(State { n: 7, last: none, all: [], by: [:] })
for {
    match console.readLine() {
        some(line) => {
            if line == "fill" {
                shared.update((s) {
                    s.last = made()
                })
            }
            let seen = "{shown(shared.get())} | {Work.n} {Work.last.isSome()}"
            console.println("v1 {line} {seen}")
        }
        none => break
    }
}
"#;

/// `none`, or an empty collection, of a type that does not convert has no
/// value to lose, in a `Mutex`, a context or a frame; and one that has a value
/// keeps it.
#[test]
fn what_holds_no_value_of_a_type_that_does_not_convert_does() {
    let dir = dir("live_empty");
    let file = dir.join("empty.to");
    std::fs::write(&file, EMPTY).unwrap();
    let mut server = Running::start(&dir, &["run", "empty.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 false 0 0 | 1 false");
    edit(&file, "type In = { q: Int }", "enum Kind {\n    Plain\n    Rich\n}\n\ntype In = { q: Int, kind: Kind }");
    edit(&file, "In { q: 42 }", "In { q: 42, kind: Kind.Rich }");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    let why = "`In.kind` is new and `Kind` has no empty value to start with";
    assert!(done && said.contains(why) && said.contains("a frame holding a `In` stays on the old code"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 7 false 0 0 | 1 false");
    // With a value there, the same change is refused.
    assert_eq!(server.answer("fill"), "v2 fill 7 true 0 0 | 1 false");
    edit(&file, "kind: Kind }", "kind: Kind, size: Kind }");
    edit(&file, "kind: Kind.Rich }", "kind: Kind.Rich, size: Kind.Plain }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("holds does not convert: `In.size` is new"), "{said}");
    assert_eq!(server.answer("c"), "v2 c 7 true 0 0 | 1 false");
    server.stop();
    save(&file, &in_a_frame(EMPTY));
    let mut server = Running::start(&dir, &["run", "empty.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 false 0 0");
    edit(&file, "type In = { q: Int }", "enum Kind {\n    Plain\n    Rich\n}\n\ntype In = { q: Int, kind: Kind }");
    edit(&file, "In { q: 42 }", "In { q: 42, kind: Kind.Rich }");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains(why), "{said}");
    assert_eq!(server.answer("b"), "v2 b 7 false 0 0");
    server.stop();
}

/// A field that holds a value with identity of another type after an edit.
const HANDLES: &str = r#"import std.console

type A = { q: Int }

type B = { tags: Array[Int], q: Int }

type State = {
    n: Int
    one: Ref[A]?
    count: Ref[Int]?
}

fn seen(state: State): String {
    let one = state.one.map((r) => r.value.q) ?? 0
    let count = state.count.map((r) => r.value) ?? 0
    "{state.n} {one} {count}"
}

let other = B { tags: [1, 2], q: 5 }
let state = Ref(State { n: 7, one: Ref(A { q: 42 }), count: Ref(9) })
for {
    match console.readLine() {
        some(line) => console.println("v1 {line} {seen(state.value)} {other.q}")
        none => break
    }
}
"#;

/// A `Ref` converts to the `Ref` of what its type is now and to no other: a
/// field that is a `Ref` of another type starts empty, and the report names
/// it and says that the old value is let go.
#[test]
fn a_ref_of_another_type_is_not_taken_for_it() {
    let dir = dir("live_handles");
    let file = dir.join("handles.to");
    std::fs::write(&file, HANDLES).unwrap();
    let mut server = Running::start(&dir, &["run", "handles.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 42 9 5");
    edit(&file, "one: Ref[A]?", "one: Ref[B]?");
    edit(&file, "Ref(A { q: 42 })", "Ref(B { tags: [], q: 43 })");
    edit(&file, "count: Ref[Int]?", "count: Ref[Float]?");
    edit(&file, "Ref(9)", "Ref(9.5)");
    edit(&file, "r.value) ?? 0", "r.value) ?? 0.5");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    for (field, old) in [("one", "Ref[A]"), ("count", "Ref[Int]")] {
        let note = format!("`State.{field}` has another type: values alive get none and let go of their `{old}`");
        assert!(done && said.contains(&note), "{said}");
    }
    assert_eq!(server.answer("b"), "v2 b 7 0 0.5 5");
    server.stop();
}

/// A type with something in it that a reload does not rebuild.
const POINTED: &str = r#"import std.console

type In = { q: Int }

type Kept = { n: Int, at: Pointer[In]? }

let inside = In { q: 1 }
let kept = Ref(Kept { n: 7, at: none })
for {
    match console.readLine() {
        some(line) => console.println("v1 {line} {kept.value.n} {kept.value.at.isSome()} {inside.q}")
        none => break
    }
}
"#;

/// A reload is refused when a `Ref` may hold a value of a type it cannot
/// rebuild as it was, rather than leave the value with its old layout.
#[test]
fn a_reload_is_refused_when_what_a_ref_holds_is_not_rebuilt() {
    let dir = dir("live_pointed");
    let file = dir.join("pointed.to");
    std::fs::write(&file, POINTED).unwrap();
    let mut server = Running::start(&dir, &["run", "pointed.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 false 1");
    edit(&file, "type In = { q: Int }", "type In = { z: Int = 3, q: Int }");
    edit(&file, "type Kept = { n: Int", "type Kept = { k: Int = 5, n: Int");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("may hold a `Kept`, which a reload does not convert"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 7 false 1");
    server.stop();
}

/// Unions and function values of a type that changes.
const MEMBERS: &str = r#"import std.console
import std.sync

type In = { q: Int }

type State = {
    n: Int
    value: In | String
    maybe: (Int | In)?
    each: Array[fn(In): Int]
}

context Work = {
    value: In | String = In { q: 41 }
}

fn twice(value: In): Int {
    value.q * 2
}

fn shown(value: In | String): String {
    match value {
        In(inside) => "In {inside.q}"
        String(text) => text
    }
}

fn seen(state: State): String {
    let maybe = match state.maybe {
        some(Int(n)) => "{n}"
        some(In(inside)) => "In {inside.q}"
        none => "none"
    }
    "{state.n} {shown(state.value)} {maybe} {state.each.length()}"
}

fn total(all: Array[State]): Int {
    all.length()
}

let shared = sync.Mutex(State { n: 7, value: In { q: 42 }, maybe: In { q: 43 }, each: [] })
_ = total([shared.get()])
for {
    match console.readLine() {
        some(line) => {
            if line == "add" {
                shared.update((s) {
                    s.each.push(twice)
                })
            }
            let all = "{seen(shared.get())} | {shown(Work.value)}"
            console.println("v1 {line} {all}")
        }
        none => break
    }
}
"#;

/// A union's value converts by its member, wherever it is; and a function
/// made before the reload that takes a type that changed is the old one's,
/// so that a reload whose `Mutex` holds one is refused.
#[test]
fn a_union_converts_by_its_member_and_a_function_of_an_old_type_does_not() {
    let dir = dir("live_members");
    let file = dir.join("members.to");
    std::fs::write(&file, MEMBERS).unwrap();
    let mut server = Running::start(&dir, &["run", "members.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 In 42 In 43 0 | In 41");
    edit(&file, "type In = { q: Int }", "type In = { tags: Array[Int] = [5], q: Int }");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`In.tags` is new: values alive get its default"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 7 In 42 In 43 0 | In 41");
    // A member that goes is lost only by a value of it: here, none is.
    edit(&file, "maybe: (Int | In)?", "maybe: (In | Bool)?");
    edit(&file, "some(Int(n)) => \"{n}\"", "some(Bool(b)) => \"{b}\"");
    edit(&file, "\"v2 {line}", "\"v3 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.maybe` is `(Bool | In)?` now"), "{said}");
    assert_eq!(server.answer("c"), "v3 c 7 In 42 In 43 0 | In 41");
    // And here one is.
    edit(&file, "value: In | String\n    maybe", "value: Int | String\n    maybe");
    edit(&file, "{shown(state.value)}", "{state.n}");
    edit(&file, "State { n: 7, value: In { q: 42 }", "State { n: 7, value: 42");
    edit(&file, "\"v3 {line}", "\"v4 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("`In` is no member of `Int | String` now"), "{said}");
    assert_eq!(server.answer("d"), "v3 d 7 In 42 In 43 0 | In 41");
    edit(&file, "value: Int | String\n    maybe", "value: In | String\n    maybe");
    edit(&file, "State { n: 7, value: 42", "State { n: 7, value: In { q: 42 }");
    // The function in the array is of the old `In`.
    assert_eq!(server.answer("add"), "v3 add 7 In 42 In 43 1 | In 41");
    edit(&file, "type In = { tags", "type In = { z: Int = 3, tags");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("`In` changed, and a `fn(In): Int` made before"), "{said}");
    assert_eq!(server.answer("e"), "v3 e 7 In 42 In 43 1 | In 41");
    server.stop();
}

/// In a frame a union's value converts by its member too, and the frame
/// stays, with its value, when it is of one that is gone.
#[test]
fn a_union_in_a_frame_converts_by_its_member() {
    let dir = dir("live_members_frame");
    let file = dir.join("members.to");
    std::fs::write(&file, in_a_frame(MEMBERS)).unwrap();
    let mut server = Running::start(&dir, &["run", "members.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 In 42 In 43 0");
    edit(&file, "type In = { q: Int }", "type In = { tags: Array[Int] = [5], q: Int }");
    edit(&file, "maybe: (Int | In)?", "maybe: (In | Bool)?");
    edit(&file, "some(Int(n)) => \"{n}\"", "some(Bool(b)) => \"{b}\"");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.maybe` is `(Bool | In)?` now"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 7 In 42 In 43 0");
    edit(&file, "value: In | String\n    maybe", "value: Int | String\n    maybe");
    edit(&file, "{shown(state.value)}", "{state.n}");
    edit(&file, "State { n: 7, value: In { q: 42 }", "State { n: 7, value: 42");
    edit(&file, "\"v2 {line}", "\"v3 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("a frame holding one of a member that is gone stays on the old code"), "{said}");
    assert_eq!(server.answer("c"), "v2 c 7 In 42 In 43 0");
    server.stop();
}

/// The manifest an earlier `tondo` wrote does not say what a union or a
/// function type is made of: what holds one is not rebuilt, and a reload
/// that would convert it is refused.
#[test]
fn a_union_an_earlier_tondo_did_not_describe_is_not_converted() {
    let dir = dir("live_undescribed");
    let file = dir.join("undescribed.to");
    std::fs::write(&file, MEMBERS).unwrap();
    let mut server = Running::start(&dir, &["run", "undescribed.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7 In 42 In 43 0 | In 41");
    // A reload leaves the process a manifest of its own.
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    let manifest = manifest(&dir, &server.pid());
    let mut written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let mut before = 0;
    for (key, structure) in written["structures"].as_object_mut().unwrap() {
        if structure.get("union").is_some() || structure.get("fn").is_some() {
            *structure = serde_json::json!({ "other": key.split(" @").next().unwrap() });
            before += 1;
        }
    }
    assert!(before > 2, "{before}");
    std::fs::write(&manifest, written.to_string()).unwrap();
    edit(&file, "type In = { q: Int }", "type In = { tags: Array[Int] = [5], q: Int }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("which a reload does not convert"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 7 In 42 In 43 0 | In 41");
    server.stop();
}

/// An enum whose variant is renamed by the edit that gives a field of what
/// it carries another type.
const CARRIED: &str = r#"import std.console

type In = { q: Int, n: Int }

enum Step {
    Doing(In)
    Done
}

fn seen(step: Step): String {
    match step {
        Doing(inside) => "doing {inside.n} <{inside.q}>"
        Done => "done"
    }
}

let step = Step.Doing(In { q: 42, n: 7 })
for {
    match console.readLine() {
        some(line) => console.println("v1 {line} {seen(step)}")
        none => break
    }
}
"#;

/// Finding which variant is which leaves nothing unsaid of what converting
/// does to the values they carry.
#[test]
fn what_a_renamed_variant_carries_says_what_it_loses() {
    let dir = dir("live_carried");
    let file = dir.join("carried.to");
    std::fs::write(&file, CARRIED).unwrap();
    let mut server = Running::start(&dir, &["run", "carried.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a doing 7 <42>");
    edit(&file, "type In = { q: Int", "type In = { q: String");
    edit(&file, "In { q: 42", "In { q: \"x\"");
    edit(&file, "    Doing(In)", "    Going(In)");
    edit(&file, "        Doing(inside)", "        Going(inside)");
    edit(&file, "Step.Doing", "Step.Going");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Step.Doing` is `Going` now"), "{said}");
    assert!(said.contains("`In.q` has another type: values alive get \"\""), "{said}");
    // The frame waits for the line in the old code, and then moves.
    assert_eq!(server.answer("b"), "v1 b doing 7 <>");
    assert_eq!(server.answer("c"), "v2 c doing 7 <>");
    server.stop();
}

/// A record whose field a reload takes for gone: two are new.
const GONE: &str = r#"import std.console

type In = { q: Int }

type State = { n: Int, a: In }

let state = State { n: 7, a: In { q: 42 } }
for {
    match console.readLine() {
        some(line) => console.println("{line} {state.n} {state.a.q}")
        none => break
    }
}
"#;

/// A field that is gone is let go of with its value, though its type does
/// not convert: one of two new ones is not taken for it, and the report says
/// that it is gone and what the new ones have.
#[test]
fn a_field_that_is_gone_goes_with_a_value_that_does_not_convert() {
    let dir = dir("live_gone");
    let file = dir.join("gone.to");
    std::fs::write(&file, GONE).unwrap();
    let mut server = Running::start(&dir, &["run", "gone.to", "--live"]);
    assert_eq!(server.answer("a"), "a 7 42");
    let text = GONE.replace(
        "type In = { q: Int }",
        "type In = { q: Int, k: (fn(Int): Int)? = half }\n\nfn half(n: Int): Int {\n    n / 2\n}",
    );
    let text = text.replace("n: Int, a: In }", "n: Int, b: In, c: In }");
    let text = text.replace("a: In { q: 42 } }", "b: In { q: 42 }, c: In { q: 1 } }");
    save(&file, &text.replace("{state.a.q}", "{state.b.q} {state.c.q}"));
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.a` is gone"), "{said}");
    for field in ["b", "c"] {
        assert!(said.contains(&format!("`State.{field}` is new: values alive get an empty `In`")), "{said}");
    }
    assert_eq!(server.answer("b"), "b 7 42");
    assert_eq!(server.answer("c"), "c 7 0 0");
    server.stop();
}

/// Closures that capture something else after an edit.
const CAPTURES: &str = r#"import std.console

fn make(): fn(): String {
    let b = "keep"
    let a = b.length()
    () => "v1 {a}"
}

fn count(): fn(): Int {
    let second = 2
    let first = second - 1
    () => first * 10
}

let made = make()
let counts = count()
for {
    match console.readLine() {
        some(line) => console.println("{line} {made()} {counts()}")
        none => break
    }
}
"#;

/// A closure that captures now what it did not when it was made has no value
/// for it: it goes on with the old code, rather than read an empty one, or
/// another binding's.
#[test]
fn a_closure_that_captures_something_new_goes_on_with_the_old_code() {
    let dir = dir("live_captures");
    let file = dir.join("captures.to");
    std::fs::write(&file, CAPTURES).unwrap();
    let mut server = Running::start(&dir, &["run", "captures.to", "--live"]);
    assert_eq!(server.answer("a"), "a v1 4 10");
    edit(&file, "() => \"v1 {a}\"", "() => \"v2 {a} {b}\"");
    edit(&file, "() => first * 10", "() => second * 10");
    let (done, said) = reload(&dir, &server.pid());
    for captured in ["b", "second"] {
        let why = format!("it captures `{captured}` now, which it did not capture when it was made");
        assert!(done && said.contains(&why), "{said}");
    }
    assert_eq!(server.answer("b"), "b v1 4 10");
    // One that captures the same goes on with the new code.
    edit(&file, "() => \"v2 {a} {b}\"", "() => \"v3 {a}\"");
    edit(&file, "() => second * 10", "() => first * 100");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("c"), "c v3 4 100");
    server.stop();
}

/// Closures that share a line.
const BESIDE: &str = r#"import std.console

type State = { n: Int }

fn main() {
    let state = Ref(State { n: 7 })
    var all: Array[fn(): Int] = [() => state.value.n, () => state.value.n * 2, () => 3]
    for {
        match console.readLine() {
            some(line) => {
                let shown = "{(all[0])()} {(all[1])()} {(all[2])()}"
                console.println("{line} {shown}")
            }
            none => break
        }
    }
}
"#;

/// Closures of one line, which their lines do not tell apart, are told by
/// their own text: each goes on with its new code, wherever it is now.
#[test]
fn closures_of_a_line_are_told_apart_by_their_text() {
    let dir = dir("live_beside");
    let file = dir.join("beside.to");
    std::fs::write(&file, BESIDE).unwrap();
    let mut server = Running::start(&dir, &["run", "beside.to", "--live"]);
    assert_eq!(server.answer("a"), "a 7 14 3");
    edit(&file, "type State = { n: Int }", "type State = { k: Int = 5, n: Int }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("none of them now is it"), "{said}");
    assert_eq!(server.answer("b"), "b 7 14 3");
    edit(&file, "k: Int = 5, n: Int }", "k: Int = 5, j: Int = 6, n: Int }");
    edit(&file, "[() => state.value.n, () => state.value.n * 2,", "[() => state.value.n * 2, () => state.value.n,");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("none of them now is it"), "{said}");
    assert_eq!(server.answer("c"), "c 7 14 3");
    server.stop();
}

/// What a reload says of `source` with `edits` after a first line, and what
/// the program answers to a second: whether it was applied, first.
fn reloaded(name: &str, source: &str, first: &str, edits: &[(&str, &str)]) -> (bool, String, String) {
    let dir = dir(name);
    let file = dir.join("old.to");
    std::fs::write(&file, source).unwrap();
    // Eight tasks of one of them always run, and `main` needs a worker beside
    // theirs, on a machine of one core too (language 16.14).
    let mut server = Running::with(&dir, &["run", "old.to", "--live"], &[("TONDO_WORKERS", "10")]);
    assert_eq!(server.answer("a"), first, "{name}");
    edits.iter().for_each(|(old, new)| edit(&file, old, new));
    let (done, said) = reload(&dir, &server.pid());
    let answer = server.answer("b");
    server.stop();
    (done, said, answer)
}

/// Edits of a program that runs, each applied by a reload, and what it
/// answers to a line after each.
fn each_reloaded(name: &str, source: &str, first: &str, rounds: &[(Edits, &str)]) {
    let dir = dir(name);
    let file = dir.join("old.to");
    std::fs::write(&file, source).unwrap();
    let mut server = Running::start(&dir, &["run", "old.to", "--live"]);
    assert_eq!(server.answer("a"), first, "{name}");
    for (edits, then) in rounds {
        edits.iter().for_each(|(old, new)| edit(&file, old, new));
        let (done, said) = reload(&dir, &server.pid());
        assert!(done, "{name}: {said}");
        assert_eq!(server.answer("b"), *then, "{name}: {said}");
    }
    server.stop();
}

/// Records read from a pipe that `main` fills with the lines it reads.
const RECORDS: &str = r#"import std.console
import std.csv
import std.io

type State = { n: Int }

fn serve(state: Ref[State], from: csv.Rows) {
    var rows = from
    for {
        // A statement of its own, as the reload changes what `state` holds.
        let next = rows.next()
        match next {
            some(ok(fields)) => console.println("{fields.join("|").replace("\n", "/")} {state.value.n}")
            some(err(error)) => console.println("{error}")
            none => return
        }
    }
}

fn main() {
    let (out, input) = io.pipe()
    let job = spawn serve(Ref(State { n: 7 }), csv.rows(input))
    for {
        match console.readLine() {
            some(line) => {
                out.write("{line}\n") ?? ()
                out.flush() ?? ()
                if line.endsWith("first") {
                    console.println("inside")
                }
            }
            none => break
        }
    }
    out.close() ?? ()
    job.wait()
}
"#;

/// A task waits for the second line of a record as a reload ends its wait: the read
/// starts again, and the record goes on. A reload comes once every task stands, so once
/// the first line was taken.
#[test]
fn a_reload_inside_of_a_record_leaves_it_whole() {
    let dir = dir("live_inside_of_a_record");
    let file = dir.join("records.to");
    std::fs::write(&file, RECORDS).unwrap();
    let mut server = Running::start(&dir, &["run", "records.to", "--live"]);
    assert_eq!(server.answer("0,whole"), "0|whole 7");
    assert_eq!(server.answer("1,\"first"), "inside");
    edit(&file, WIDER.0, WIDER.1);
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("last\""), "1|first/last 7", "{said}");
    server.stop();
}

/// A loop in a function, whose `State` the edits below give a field before
/// the one it reads.
const READER: &str = r#"import std.console

type State = { n: Int }

fn next(): String? {
    console.readLine()
}

fn kept(state: Ref[State]): Int {
    state.value.n
}

fn serve(state: Ref[State]) {
    defer noted()
    let all = [state.value.n]
    for {
        match next() {
            some(line) => {
                let n = state.value.n
                console.println("{line} {n} {all[0]}")
            }
            none => break
        }
    }
}

fn noted() {}

fn main() {
    let state = Ref(State { n: 7 })
    serve(state)
    console.println("end {kept(state)}")
}
"#;

type Edits<'a> = &'a [(&'a str, &'a str)];

const WIDER: (&str, &str) = ("type State = { n: Int }", "type State = { k: Int = 5, n: Int }");

/// A statement that waits, which a frame past it cannot run again.
const WAITS: &str = "    let (_, more) = channel[Int](1)\n    let first = more.receive() ?? 0\n";

/// A frame that goes on with the old code would read a `Ref`'s value, which
/// the reload converts, with its old layout: the reload is refused, whatever
/// keeps the frame there, and the program goes on as it was.
#[test]
fn a_reload_is_refused_when_a_frame_that_stays_would_read_what_it_converts() {
    let first = format!("{WAITS}    for {{");
    let end = "    console.println(\"end {kept(state)}\")\n";
    let last = format!("{WAITS}{end}    console.println(\"{{first}}\")\n");
    let whys: [(&str, Edits, &str, &str); 5] = [
        ("wait", &[("    for {", &first), ("{line} {n}", "{line} {n} {first}")], "serve", "may wait"),
        ("defer", &[("    defer noted()\n", "")], "serve", "the `defer`s registered there changed"),
        (
            "signature",
            &[
                ("fn serve(state: Ref[State])", "fn serve(state: Ref[State], by: Int)"),
                ("serve(state)\n", "serve(state, 1)\n"),
            ],
            "serve",
            "its parameters or result changed",
        ),
        ("gone", &[("fn serve(", "fn answer("), ("    serve(state)", "    answer(state)")], "serve", ""),
        ("caller", &[(end, &last)], "main", "may wait"),
    ];
    std::thread::scope(|scope| {
        for (name, edits, function, why) in whys {
            scope.spawn(move || {
                let edits: Vec<_> = [WIDER].iter().chain(edits).copied().collect();
                let (done, said, answer) = reloaded(&format!("live_old_{name}"), READER, "a 7 7", &edits);
                let what = format!("a frame of `{function}`");
                assert!(!done && said.contains(&what) && said.contains(why), "{name}: {said}");
                assert!(said.contains("may go on with the old code"), "{name}: {said}");
                assert_eq!(answer, "b 7 7", "{name}");
            });
        }
    });
}

/// A task in a loop that never returns, cancelled once `main` read a second
/// line.
const FOR_EVER: &str = r#"import std.console
import std.time

type State = { n: Int }

fn serve(state: Ref[State]): Never {
    defer console.println("it leaves")
    for {
        time.sleep(time.milliseconds(1))
        _ = state.value.n
    }
}

fn next(): String {
    console.readLine() ?? "none"
}

fn main() {
    let state = Ref(State { n: 7 })
    let job = spawn serve(state)
    console.println("{next()} {state.value.n}")
    let last = next()
    job.cancel()
    console.println("{last} {state.value.n}")
}
"#;

/// A frame of type `Never` that a reload replaced comes back when its task is
/// cancelled, as the frame of the new code does, and the task leaves from it.
#[test]
fn a_frame_that_never_returns_is_replaced_and_cancelled() {
    let dir = dir("live_never");
    let file = dir.join("old.to");
    std::fs::write(&file, FOR_EVER).unwrap();
    let mut server = Running::start(&dir, &["run", "old.to", "--live"]);
    assert_eq!(server.answer("a"), "a 7");
    edit(&file, WIDER.0, WIDER.1);
    edit(&file, "_ = state.value.n", "_ = state.value.n + state.value.k");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "it leaves");
    assert_eq!(server.ended(), ["b 7"]);
}

/// A frame inside a lock, whose value it was lent.
const IN_A_LOCK: &str = r#"import std.console
import std.sync

type State = { n: Int }

fn main() {
    let state = Ref(State { n: 7 })
    let count = sync.Mutex(0)
    count.update((seen) {
        for {
            match console.readLine() {
                some(line) => {
                    seen += 1
                    let n = state.value.n
                    console.println("{line} {n} {seen}")
                }
                none => break
            }
        }
    })
}
"#;

/// A frame that was lent a value stays while it has it, and so does the
/// reload, when it would read what that converts.
#[test]
fn a_reload_is_refused_when_a_frame_inside_a_lock_would_read_what_it_converts() {
    let (done, said, answer) = reloaded("live_old_lent", IN_A_LOCK, "a 7 1", &[WIDER]);
    assert!(!done && said.contains("may go on with the old code"), "{said}");
    assert!(said.contains("it is inside a `lock` or borrows a value there"), "{said}");
    assert_eq!(answer, "b 7 2");
}

/// A `defer` that keeps a `Ref`.
const DEFERRED: &str = r#"import std.console

type State = { n: Int }

fn serve(state: Ref[State]) {
    defer {
        console.println("bye {state.value.n}")
    }
    for {
        match console.readLine() {
            some(line) => {
                let n = state.value.n
                console.println("{line} {n}")
            }
            none => break
        }
    }
}

fn main() {
    let state = Ref(State { n: 7 })
    serve(state)
}
"#;

/// A block that `defer` left to run keeps the frame it is of where it is,
/// when what it captured changed shape: a wait of the frame that starts its
/// statement again is no way past it.
#[test]
fn a_reload_is_refused_when_a_deferred_block_would_read_what_it_converts() {
    let (done, said, answer) = reloaded("live_old_deferred", DEFERRED, "a 7", &[WIDER]);
    assert!(!done && said.contains("a frame of `serve`"), "{said}");
    assert!(said.contains("may go on with the old code"), "{said}");
    assert_eq!(answer, "b 7");
}

/// A task that a frame starts, which reads a context.
const STARTED: &str = r#"import std.console

context Work = {
    n: Int = 3
}

fn work(): Int {
    Work.n
}

fn noted() {}

fn serve() {
    defer noted()
    for {
        match console.readLine() {
            some(line) => {
                let job = spawn work()
                console.println("{line} {job.wait()}")
            }
            none => break
        }
    }
}

fn main() {
    serve()
}
"#;

/// Old code that stays starts its tasks with old code: a body that is gone
/// would read what the reload converted.
#[test]
fn a_reload_is_refused_when_a_task_started_later_would_read_what_it_converts() {
    let edits = [
        ("    n: Int = 3", "    k: Int = 5\n    n: Int = 3"),
        ("    defer noted()\n", ""),
        ("fn work(", "fn toil("),
        ("spawn work(", "spawn toil("),
    ];
    let (done, said, answer) = reloaded("live_old_started", STARTED, "a 3", &edits);
    assert!(!done && said.contains("a frame of `serve`"), "{said}");
    assert!(said.contains("may go on with the old code"), "{said}");
    assert_eq!(answer, "b 3");
}

/// Tasks that always run, in a statement of several lines.
const LINES: &str = r#"import std.console
import std.sync

type State = { n: Int }

fn reads(state: Ref[State], stopped: sync.Atomic[Bool]): Int {
    var wrong = 0
    for not stopped.load() {
        let sum = state.value.n
            + state.value.n
            + state.value.n
            + state.value.n
        if sum != 28 {
            wrong += 1
        }
    }
    wrong
}

fn main() {
    let state = Ref(State { n: 7 })
    let stopped = sync.Atomic(false)
    let tasks = for _ in 0..8 { spawn reads(state, stopped) }
    for {
        let line = console.readLine() ?? "b"
        if line == "b" {
            break
        }
        console.println("{line} 0")
    }
    stopped.store(true)
    let wrong = tasks.wait().sum()
    console.println("b {wrong}")
}
"#;

/// A task that runs stops for a reload where a statement starts, not where
/// a line does: the rest of one under way would read with the old code what
/// the reload converted.
#[test]
fn a_reload_stops_a_task_where_a_statement_starts() {
    let (done, said, answer) = reloaded("live_old_lines", LINES, "a 0", &[WIDER]);
    assert!(done, "{said}");
    assert_eq!(answer, "b 0");
}

/// `main` needs a worker beside a task that always runs, on a machine of one
/// core too (language 16.14).
const WORKERS: [(&str, &str); 1] = [("TONDO_WORKERS", "3")];

/// A task that is cancelled, or past the deadline of its `within`, stops for a
/// reload as any other while it computes: what would end its waits does not
/// end that stop.
#[test]
fn a_reload_stops_a_task_that_is_cancelled_or_late() {
    let work =
        "fn work(state: Ref[State], stopped: sync.Atomic[Bool], wrong: sync.Atomic[Int], done: sync.Atomic[Bool])";
    let cancelled = "    wrong.store(reads(state, stopped))\n    done.store(true)";
    let late = "    let _ = within time.milliseconds(1) {\n        wrong.store(reads(state, stopped))\n        \
                done.store(true)\n    }";
    for (name, body) in [("cancelled", cancelled), ("late", late)] {
        let source = LINES
            .replace("import std.sync\n", "import std.sync\nimport std.time\n")
            .replace("fn main() {", &format!("{work} {{\n{body}\n}}\n\nfn main() {{"))
            .replace(
                "    let tasks = for _ in 0..8 { spawn reads(state, stopped) }\n",
                "    let wrong = sync.Atomic(0)\n    let done = sync.Atomic(false)\n    \
                 let job = spawn work(state, stopped, wrong, done)\n",
            )
            .replace(
                "    let wrong = tasks.wait().sum()\n    console.println(\"b {wrong}\")",
                "    for not done.load() {\n        time.sleep(time.milliseconds(1))\n    }\n    \
                 console.println(\"b {wrong.load()}\")\n    job.cancel()",
            );
        let dir = dir(&format!("live_old_{name}"));
        let file = dir.join("old.to");
        std::fs::write(&file, source).unwrap();
        let mut server = Running::with(&dir, &["run", "old.to", "--live"], &WORKERS);
        assert_eq!(server.answer("a"), "a 0", "{name}");
        if name == "cancelled" {
            Tool::of(&server).cancel();
        }
        edit(&file, WIDER.0, WIDER.1);
        let (done, said) = reload(&dir, &server.pid());
        assert!(done, "{name}: {said}");
        assert_eq!(server.answer("b"), "b 0", "{name}");
        server.stop();
    }
}

/// A tool that asks a running program over its socket, as `tondo reload` does,
/// a step at a time.
struct Tool(BufReader<std::os::unix::net::UnixStream>);

impl Tool {
    fn of(server: &Running) -> Tool {
        let sockets = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }));
        let mut stream = std::os::unix::net::UnixStream::connect(sockets.join(server.pid())).unwrap();
        common::authenticate_diagnostics(&mut stream);
        Tool(BufReader::new(stream))
    }

    fn ask(&mut self, line: &str) -> serde_json::Value {
        self.asked(line).unwrap_or_else(|why| panic!("{why}"))
    }

    /// The answer, or why there is none.
    fn asked(&mut self, line: &str) -> Result<serde_json::Value, String> {
        writeln!(self.0.get_mut(), "{line}").map_err(|e| format!("{line}: {e}"))?;
        let mut answer = String::new();
        self.0.read_line(&mut answer).map_err(|e| format!("{line}: {e}"))?;
        serde_json::from_str(&answer).map_err(|e| format!("{line}: {e}: {answer}"))
    }

    /// The tasks that the barrier holds at a statement, but for `main`, which
    /// may not wait for its next line yet.
    fn held(&mut self) -> Vec<serde_json::Value> {
        let report = self.ask("barrier");
        let tasks = report["tasks"].as_array().unwrap_or_else(|| panic!("{report}"));
        tasks.iter().filter(|task| task["state"] == "statement" && task["id"] != 1).cloned().collect()
    }

    /// Cancels the one task that computes, and does not wait for its end, as
    /// `job.cancel()` does.
    fn cancel(&mut self) {
        let held = self.held();
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(self.ask("release")["released"], true);
        assert_eq!(self.ask("debug")["debugging"], true);
        assert_eq!(self.ask(&format!("cancel {}", held[0]["id"]))["cancelled"], held[0]["id"]);
    }
}

/// A program whose task runs `body` while `main` answers each line, and whether
/// the task cleans up; `goes` is set once the lines end.
fn beside(body: &str) -> String {
    format!(
        r#"import std.console
import std.sync
import std.tasks
import std.time

fn work(cleans: sync.Atomic[Bool], goes: sync.Atomic[Bool]) {{
{body}
}}

fn main() {{
    let cleans = sync.Atomic(false)
    let goes = sync.Atomic(false)
    let job = spawn work(cleans, goes)
    for {{
        let line = console.readLine() ?? break
        console.println("{{line}} {{cleans.load()}}")
    }}
    goes.store(true)
    job.cancel()
}}
"#
    )
}

/// Between the report of the barrier, by which a reload is judged, and its
/// patch, no task goes on: one cancelled meanwhile, or whose `within` passes
/// its deadline, would run the old code over what the reload converts. It sees
/// them once the reload lets it go.
#[test]
fn a_cancel_or_a_deadline_does_not_end_a_reload_s_stop() {
    let cancelled = "    for {\n        tasks.checkpoint()\n    }";
    let late = "    let _ = within time.milliseconds(300) {\n        for {\n            tasks.checkpoint()\n        }\n    \
                }\n    for {\n        tasks.checkpoint()\n    }";
    for (name, body) in [("cancelled", cancelled), ("late", late)] {
        let dir = dir(&format!("live_held_{name}"));
        std::fs::write(dir.join("held.to"), beside(body)).unwrap();
        let mut server = Running::with(&dir, &["run", "held.to", "--live"], &WORKERS);
        assert_eq!(server.answer("a"), "a false");
        let mut tool = Tool::of(&server);
        assert_eq!(tool.ask("debug")["debugging"], true);
        let before = tool.held();
        assert_eq!(before.len(), 1, "{name}: {before:?}");
        let id = before[0]["id"].clone();
        if name == "cancelled" {
            assert_eq!(tool.ask(&format!("cancel {id}"))["cancelled"], id);
        } else {
            // Time is what is under test: the deadline passes meanwhile.
            std::thread::sleep(Duration::from_millis(600));
        }
        assert_eq!(tool.held(), before, "{name}");
        assert_eq!(tool.ask("release")["released"], true);
        if name == "cancelled" {
            common::until("the end of the task cancelled", || {
                let dump = tool.ask("dump");
                let tasks = dump["tasks"].as_array().unwrap_or_else(|| panic!("{dump}"));
                (!tasks.iter().any(|task| task["id"] == id)).then_some(())
            });
        }
        drop(tool);
        assert!(server.ended().is_empty(), "{name}");
    }
}

/// A reload that stops a cancelled task in a `defer`, where it waits for
/// nothing, cuts nothing of it short.
#[test]
fn a_reload_s_stop_cuts_no_cleanup() {
    let dir = dir("live_held_defer");
    let body = r#"    defer {
        cleans.store(true)
        for {
            if goes.load() {
                break
            }
        }
        console.println("first")
        console.println("second")
    }
    for {
        tasks.checkpoint()
    }"#;
    std::fs::write(dir.join("held.to"), beside(body)).unwrap();
    let mut server = Running::with(&dir, &["run", "held.to", "--live"], &WORKERS);
    assert_eq!(server.answer("a"), "a false");
    let mut tool = Tool::of(&server);
    tool.cancel();
    common::until("the cleanup of the task", || (server.answer("b") == "b true").then_some(()));
    let held = tool.held();
    assert_eq!(tool.ask("release")["released"], true);
    drop(tool);
    assert_eq!(server.ended(), ["first", "second"]);
    assert_eq!(held.len(), 1, "{held:?}");
}

/// The tasks that a tool stops for its reload go on once its patch ended, in or
/// refused, or once the tool is gone, and by no other tool: one that asks
/// meanwhile is refused, and what it asks lets nobody go. The program serves
/// its tools one at a time, so the order says who let go, and no time does: a
/// stop still there would have the next tool's refused.
#[test]
fn a_reload_s_stop_is_its_tool_s() {
    let dir = dir("live_held_tools");
    let another = "another tool is reloading the program: reload again";
    let file = dir.join("held.to");
    std::fs::write(&file, beside("    for {\n        tasks.checkpoint()\n    }")).unwrap();
    let mut server = Running::with(&dir, &["run", "held.to", "--live"], &WORKERS);
    assert_eq!(server.answer("a"), "a false");
    let (mut tool, mut other) = (Tool::of(&server), Tool::of(&server));
    let held = tool.held();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(other.ask("patch none")["error"], another);
    assert_eq!(other.ask("barrier")["error"], another);
    assert_eq!(other.ask("patch none")["error"], "the tasks went on before the patch came: reload again");
    assert_eq!(other.ask("release")["released"], true);
    // Nor does a reload of code alone go in, and nobody is told to start the
    // program again for it.
    edit(&file, "{line} {cleans.load()}", "{line}: {cleans.load()}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains(another) && !said.contains("not reloaded"), "{said}");
    assert_eq!(tool.held(), held);
    // Refused, as there is no such file, and `tool` says nothing after it.
    let refused = tool.ask("patch none");
    assert!(refused["error"].as_str().unwrap().contains("cannot read the patch"), "{refused}");
    assert_eq!(other.held().len(), 1);
    // `last` has its answer before `other` closes, or its connection could take
    // the number of that one and pass for it. The program then sees that
    // `other` closed before it reads what `last` asks.
    let mut last = Tool::of(&server);
    assert!(last.ask("info")["pid"].is_number());
    let copy = other.0.get_ref().try_clone().unwrap();
    drop(other);
    // Until no copy is left: a child that another test starts has one until it
    // runs its own program. Meanwhile the stop is still that connection's.
    assert_eq!(last.ask("barrier")["error"], another);
    drop(copy);
    let stopped = || (last.ask("barrier")["error"] != another).then_some(());
    common::until("the end of the stop of a tool that is gone", stopped);
    assert_eq!(last.held().len(), 1);
    assert_eq!(last.ask("release")["released"], true);
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "b: false");
    drop((tool, last));
    assert!(server.ended().is_empty());
}

/// A patch names each function whose frames may hold a value of a type that
/// changed shape: the program reads the names of a large one.
#[test]
fn a_patch_may_name_thousands_of_functions() {
    let dir = dir("live_long_patch");
    std::fs::write(dir.join("held.to"), beside("    let _ = cleans")).unwrap();
    let mut server = Running::with(&dir, &["run", "held.to", "--live"], &WORKERS);
    assert_eq!(server.answer("a"), "a false");
    let names: Vec<String> = (0..4000).map(|n| format!("shop.orders.priced{n}")).collect();
    let refused = Tool::of(&server).ask(&format!("patch none\t{}", names.join("\t")));
    assert!(refused["error"].as_str().unwrap().contains("cannot read the patch"), "{refused}");
    assert!(server.ended().is_empty());
}

/// A program that ends while a reload stops its tasks lets them go, as the tool
/// may be gone too, and their cleanups have their time. No reload goes on
/// from there: neither the patch of the one that stopped them, nor another.
#[test]
fn a_program_that_ends_lets_go_of_a_reload_s_stop() {
    let dir = dir("live_held_end");
    let body = r#"    defer {
        let _ = within time.seconds(300) {
            console.println("cleans")
            for not fs.exists("goes") {
                let _ = cleans.load()
            }
        }
        console.println("cleaned")
    }
    for {
        tasks.checkpoint()
    }"#;
    let program = beside(body).replace("import std.console\n", "import std.console\nimport std.fs\n");
    std::fs::write(dir.join("held.to"), program).unwrap();
    let mut server = Running::with(&dir, &["run", "held.to", "--live"], &WORKERS);
    assert_eq!(server.answer("a"), "a false");
    let mut tool = Tool::of(&server);
    let held = tool.held();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(unsafe { libc::kill(server.child.id() as i32, libc::SIGINT) }, 0);
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "cleans");
    assert_eq!(tool.ask("patch none")["error"], "the tasks went on before the patch came: reload again");
    assert_eq!(tool.ask("barrier")["error"], "the program is ending");
    assert_eq!(tool.ask("patch none")["error"], "the tasks went on before the patch came: reload again");
    std::fs::write(dir.join("goes"), "").unwrap();
    let Running { mut child, input, lines, .. } = server;
    assert_eq!(lines.iter().collect::<Vec<_>>(), ["cleaned"]);
    assert_eq!(child.wait().unwrap().code(), Some(130));
    drop((tool, input));
}

/// A type that a reload takes out is still what old code reads: a reload that
/// brings it back in another shape, or a context that takes the name of one
/// that is gone, would convert it under that code.
#[test]
fn a_reload_is_refused_when_old_code_would_read_a_type_that_comes_back() {
    let source = |types: &str, takes: &str, given: &str| {
        format!(
            "import std.console\n\n{types}fn serve({takes}) {{\n    for {{\n        let line = console.readLine() ?? break\n        console.println(\"{{line}} {{READ}}\")\n    }}\n}}\n\nfn main() {{\n    serve({given})\n}}\n"
        )
    };
    let conf = "type Conf = { port: Int }\n\n";
    let held = source(conf, "conf: Ref[Conf]", "Ref(Conf { port: 80 })").replace("READ", "conf.value.port");
    let typed: [Edits; 2] = [
        &[
            (conf, ""),
            ("serve(conf: Ref[Conf])", "work()"),
            (" {conf.value.port}", ""),
            ("serve(Ref(Conf { port: 80 }))", "work()"),
        ],
        &[
            ("fn work()", "type Conf = { name: String = \"x\", port: Int }\n\nfn work(conf: Ref[Conf])"),
            ("{line}", "{line} {conf.value.port}"),
            ("    work()", "    work(Ref(Conf { port: 80 }))"),
        ],
    ];
    let alpha = "context Alpha = {\n    port: Int = 80\n}\n\n";
    let beta = "context Beta = {\n    word: String = \"beta\"\n}\n\n";
    let read = source(&format!("{alpha}{beta}"), "", "").replace("READ", "Alpha.port");
    let named: [Edits; 2] = [
        &[(alpha, ""), ("fn serve(", "fn work("), ("    serve(", "    work("), (" {Alpha.port}", "")],
        &[("Beta", "Alpha")],
    ];
    let programs = [("live_type_back", held, "80", typed), ("live_context_name_back", read, "80", named)];
    std::thread::scope(|scope| {
        for (name, source, read, [out, back]) in &programs {
            scope.spawn(move || {
                let dir = dir(name);
                let file = dir.join("back.to");
                std::fs::write(&file, source).unwrap();
                let mut server = Running::start(&dir, &["run", "back.to", "--live"]);
                assert_eq!(server.answer("a"), format!("a {read}"), "{name}");
                out.iter().for_each(|(old, new)| edit(&file, old, new));
                let (done, said) = reload(&dir, &server.pid());
                assert!(done, "{name}: {said}");
                assert_eq!(server.answer("b"), format!("b {read}"), "{name}: {said}");
                back.iter().for_each(|(old, new)| edit(&file, old, new));
                let (done, said) = reload(&dir, &server.pid());
                assert!(!done && said.contains("with the old code"), "{name}: {said}");
                assert_eq!(server.answer("c"), format!("c {read}"), "{name}");
                server.stop();
            });
        }
    });
}

/// Where every frame moves, or what stays reads nothing that changed, the
/// reload is applied: a function that is gone and was only called by its
/// name is no code that stays, though it takes a `Ref` of what changed.
#[test]
fn a_reload_is_applied_when_no_old_code_would_read_what_it_converts() {
    let edits: [(&str, Edits); 2] = [
        ("moves", &[]),
        (
            "helper",
            &[("fn kept(state: Ref[State]): Int {\n    state.value.n\n}\n", ""), ("{kept(state)}", "{state.value.n}")],
        ),
    ];
    std::thread::scope(|scope| {
        for (name, edits) in edits {
            scope.spawn(move || {
                let edits: Vec<_> = [WIDER, ("{line} {n}", "{line} new {n}")].iter().chain(edits).copied().collect();
                let (done, said, answer) = reloaded(&format!("live_all_{name}"), READER, "a 7 7", &edits);
                assert!(done, "{name}: {said}");
                assert_eq!(answer, "b new 7 7", "{name}");
            });
        }
    });
}

/// A loop that locks before it reads what the reload converts.
const LOCKS_FIRST: &str = r#"import std.console
import std.sync

type State = { n: Int }

fn next(): String? {
    console.readLine()
}

fn serve(state: Ref[State], gate: sync.Mutex[Int]) {
    for {
        let line = next() ?? break
        gate.update((g) { g += 1 })
        let n = state.value.n
        console.println("{line} {n}")
    }
}

fn main() {
    let state = Ref(State { n: 7 })
    let gate = sync.Mutex(0)
    serve(state, gate)
}
"#;

/// A frame runs one version of its function: another, which an earlier reload
/// replaced and no frame runs, says nothing of it.
#[test]
fn a_version_that_no_frame_runs_refuses_no_reload() {
    let rounds: [(Edits, &str); 2] =
        [(&[("    for {\n        let", "    // A line.\n    for {\n        let")], "b 7"), (&[WIDER], "b 7")];
    each_reloaded("live_old_version", LOCKS_FIRST, "a 7", &rounds);
}

/// An interpolation that shows a value inside others, by a `Display` that
/// reads what the reload converts.
const SHOWN_INSIDE: &str = r#"import std.console

context Work = {
    n: Int = 3
}

type Tag = { id: Int }

impl Display for Tag {
    fn display(self): String {
        "tag {Work.n}"
    }
}

fn noted() {}

fn serve(tag: Tag) {
    defer noted()
    let tags = [tag]
    let held: Tag? = tag
    let kept: Result[Tag, Int] = ok(tag)
    for {
        let line = console.readLine() ?? break
        console.println("{line} {tags}")
    }
}

fn main() {
    serve(Tag { id: 1 })
}
"#;

/// What shows a collection, an option or a result calls the `Display` of what
/// it holds: a frame that stays calls it too, with the old code.
#[test]
fn a_reload_is_refused_when_a_display_inside_a_value_would_read_what_it_converts() {
    let shown = [("array", "tags", "[tag 3]"), ("option", "held", "some(tag 3)"), ("result", "kept", "ok(tag 3)")];
    let display = SHOWN_INSIDE.split("impl").nth(1).unwrap().split("fn noted").next().unwrap();
    let display = format!("impl{display}");
    std::thread::scope(|scope| {
        for (name, held, shown) in shown {
            let display = &display;
            scope.spawn(move || {
                let source = SHOWN_INSIDE.replace("{tags}", &format!("{{{held}}}"));
                let line = format!("{{line}} {{{held}}}");
                let edits = [
                    ("    n: Int = 3\n", "    name: String = \"w\"\n    k: Int = 5\n    n: Int = 3\n"),
                    ("    defer noted()\n", ""),
                    (display.as_str(), ""),
                    (line.as_str(), "{line} {tag.id}"),
                ];
                let (done, said, answer) =
                    reloaded(&format!("live_shown_{name}"), &source, &format!("a {shown}"), &edits);
                assert!(!done && said.contains("may go on with the old code"), "{name}: {said}");
                assert_eq!(answer, format!("b {shown}"), "{name}");
            });
        }
    });
}

/// Records each with arrays of itself, of the first and of the two after it,
/// and an enum: the ways from one to another double with every two.
fn many_types(count: usize) -> String {
    let record = |i: usize| {
        let after: String = (i + 1..count.min(i + 3)).map(|j| format!(", t{j}: Array[T{j}]")).collect();
        format!("type T{i} = {{ kind: Kind, own: Array[T{i}], first: Array[T0]{after} }}\n")
    };
    let types: String = (0..count).map(record).collect();
    format!(
        r#"import std.console

enum Kind {{
    One
    Two
    Three
}}

{types}
fn main() {{
    let first = Ref(T0 {{ kind: Kind.One, own: [], first: [], t1: [], t2: [] }})
    for {{
        let line = console.readLine() ?? break
        console.println("{{line}} {{first.value.kind}}")
    }}
}}
"#
    )
}

/// The check of what converts looks at each type a few times, however many
/// hold one another: by the ways among them, this would never end.
#[test]
fn many_types_that_hold_themselves_convert() {
    each_reloaded("live_many_types", &many_types(40), "a One", &[(&[("    Three\n", "")], "b One")]);
}

/// A context read only once a line says so, and one held by a `with`.
const CONTEXTS: &str = r#"import std.console

type Conf = { port: Int }

fn load(): Conf {
    Conf { port: 80 }
}

context Work = {
    name: String = "work"
    n: Int = 3
}

context Setup = {
    conf: Conf = load()
}

fn shown(): String {
    "{Work.name} {Work.n} {Setup.conf.port}"
}

fn main() {
    var seen = 0
    for {
        let line = console.readLine() ?? break
        seen += 1
        let text = if seen == 1 { "not read" } else { shown() }
        console.println("{line} {text}")
    }
}
"#;

/// A context's initial values are made when they are first read: after a
/// reload, by the new code.
#[test]
fn a_context_first_read_after_a_reload_has_its_new_shape() {
    let edits: Edits = &[
        (
            "    name: String = \"work\"\n    n: Int = 3\n",
            "    k: Int = 5\n    n: Int = 4\n    name: String = \"new\"\n",
        ),
        ("type Conf = { port: Int }", "type Conf = { host: String = \"h\", port: Int }"),
        ("Conf { port: 80 }", "Conf { host: \"here\", port: 81 }"),
        ("{Setup.conf.port}", "{Setup.conf.host} {Setup.conf.port} {Work.k}"),
    ];
    each_reloaded("live_context_unread", CONTEXTS, "a not read", &[(edits, "b new 4 here 81 5")]);
}

/// A reload that adds a context to a program with none, and one before
/// another that a frame holds with the value a `with` gave it.
#[test]
fn a_reload_adds_contexts() {
    let none = r#"import std.console

fn main() {
    for {
        let line = console.readLine() ?? break
        console.println("{line}")
    }
}
"#;
    let work = "context Work = {\n    name: String = \"work\"\n}\n\n";
    let held = none
        .replace("fn main", &format!("{work}fn main"))
        .replace("    for {\n", "    with Work { name: \"held\" }\n    for {\n")
        .replace("{line}\"", "{line} {Work.name}\"");
    let added = "context Added = {\n    n: Int = 9\n    text: String = \"added\"\n}\n\n";
    let more = format!("{added}context Work");
    let first = format!("{added}fn main");
    each_reloaded(
        "live_context_first",
        none,
        "a",
        &[(&[("fn main", &first), ("{line}\"", "{line} {Added.n} {Added.text}\"")], "b 9 added")],
    );
    let rounds: [(Edits, &str); 3] = [
        (&[("context Work", &more), ("{Work.name}", "{Work.name} {Added.n} {Added.text}")], "b held 9 added"),
        (&[("    n: Int = 9\n    text: String = \"added\"\n", "    n: Int = 9\n"), (" {Added.text}", "")], "b held 9"),
        (&[("{line} {Work.name}", "{line} {Work.name}!")], "b held! 9"),
    ];
    each_reloaded("live_context_before", &held, "a held", &rounds);
}

/// The fields a `with` set, and those computed, are the same ones when an
/// edit puts them in another order or gives one another name.
#[test]
fn the_fields_of_a_context_are_themselves_in_another_order() {
    let source = r#"import std.console

fn compute(): String {
    "computed"
}

context Work = {
    one: String = compute()
    two: String = compute()
    three: Int = 3
}

fn main() {
    with Work { one: "set" }
    for {
        let line = console.readLine() ?? break
        console.println("{line} {Work.one} {Work.two} {Work.three}")
    }
}
"#;
    let (one, two) = ("    one: String = compute()\n", "    two: String = compute()\n");
    let three = "    three: Int = 3\n";
    let (before, after) = (format!("{one}{two}{three}"), format!("{two}{one}{three}"));
    let rounds: [(Edits, &str); 2] = [
        (&[(&before, &after)], "b set computed 3"),
        (
            &[
                ("    one: String", "    uno: String"),
                ("with Work { one:", "with Work { uno:"),
                ("{Work.one}", "{Work.uno}"),
            ],
            "b set computed 3",
        ),
    ];
    each_reloaded("live_context_order", source, "a set computed 3", &rounds);
}

/// A field whose first value was computed is given a constant: one that a
/// task read keeps its value, and one that nobody has read yet gets the
/// constant, in this reload or in one after.
#[test]
fn a_constant_takes_the_place_of_a_computed_first_value() {
    let source = r#"import std.console

context Work = {
    read: String = "ada".toUpper()
    n: Int = 3
    next: String = "bob".toUpper()
    last: Array[String] = ["eve".toUpper()]
}

fn main() {
    for {
        let line = console.readLine() ?? break
        console.println("{line} {Work.read} {Work.n}")
    }
}
"#;
    let rounds: [(Edits, &str); 3] = [
        (&[(".toUpper()", ""), ("{Work.n}", "{Work.n} {Work.next}")], "b ADA 3 bob"),
        (&[("\"eve\"", "\"zoe\""), ("{Work.next}", "{Work.next} {Work.last}")], "b ADA 3 bob [zoe]"),
        (&[("\"zoe\"", "\"zoe\".toUpper()"), ("{line} ", "{line}! ")], "b! ADA 3 bob [zoe]"),
    ];
    each_reloaded("live_context_constant", source, "a ADA 3", &rounds);
    // One that a `with` set, and the record that the task made from it.
    let held = source.replace("    for {", "    with Work { read: \"set\", n: 4 }\n    for {");
    let edits: Edits = &[(".toUpper()", ""), ("{Work.n}", "{Work.n} {Work.next}")];
    each_reloaded("live_context_constant_held", &held, "a set 4", &[(edits, "b set 4 bob")]);
}

/// A field given another name is the same one wherever its value converts:
/// after an edit that put the fields in another order, with its type given
/// another name too, and with a number of another type.
#[test]
fn a_field_of_a_context_given_another_name_keeps_its_value() {
    let source = |contexts: &str, with: &str, shown: &str| {
        format!(
            r#"import std.console

{contexts}

fn main() {{
{with}    for {{
        let line = console.readLine() ?? break
        console.println("{{line}} {shown}")
    }}
}}
"#
        )
    };
    let (one, two) = ("    a: String = \"one\".toUpper()\n", "    b: String = \"two\".toUpper()\n");
    let (before, after) = (format!("{one}{two}"), format!("{two}{one}"));
    let crossed = source(&format!("context Work = {{\n{before}}}"), "", "{Work.a} {Work.b}");
    let rounds: [(Edits, &str); 2] = [
        (&[(&before, &after)], "b ONE TWO"),
        (&[("    b:", "    p:"), ("    a:", "    q:"), ("{Work.a} {Work.b}", "{Work.q} {Work.p}")], "b ONE TWO"),
    ];
    each_reloaded("live_context_crossed", &crossed, "a ONE TWO", &rounds);
    let conf = "type Conf = { port: Int }\n\nfn load(): Conf {\n    Conf { port: 80 }\n}\n\ncontext Work = {\n    conf: Conf = load()\n}";
    let held = source(conf, "    with Work { conf: Conf { port: 9 } }\n", "{Work.conf.port}");
    let edits: Edits = &[("Conf", "Setup"), ("conf", "setup")];
    each_reloaded("live_context_type_too", &held, "a 9", &[(edits, "b 9")]);
    let made = "fn made(): Int {\n    7\n}\n\ncontext Work = {\n    n: Int = made()\n}";
    let number = source(made, "    with Work { n: 9 }\n", "{Work.n == 9}");
    let edits: Edits = &[
        ("(): Int {\n    7", "(): Float {\n    7.0"),
        ("    n: Int", "    m: Float"),
        ("n: 9", "m: 9.0"),
        ("{Work.n == 9}", "{Work.m == 9.0}"),
    ];
    each_reloaded("live_context_number", &number, "a true", &[(edits, "b true")]);
}

/// A field that an edit adds to a context has its initial value, a constant
/// or one computed, in the records made before: the initial one, and the one
/// that a `with` gave another field.
#[test]
fn a_field_added_to_a_context_has_its_initial_value() {
    let source = r#"import std.console

context Work = {
    n: Int = 3
    s: String = "ada".toUpper()
}

fn main() {
    WITH
    for {
        let line = console.readLine() ?? break
        console.println("{line} {Work.n} {Work.s}")
    }
}
"#;
    let more = "    n: Int = 3\n    k: Int = 7\n    t: String = \"new\"\n    u: String = \"bob\".toUpper()\n";
    let rounds: [(Edits, &str); 2] = [
        (&[("    n: Int = 3\n", more), ("{Work.s}", "{Work.s} {Work.k} {Work.t} {Work.u}")], "N ADA 7 new BOB"),
        // Nor does it lose it, nor get another, in the reload after.
        (&[("k: Int = 7", "k: Int = 8"), ("{line} ", "{line}! ")], "N ADA 7 new BOB"),
    ];
    for (name, with, n) in [("initial", "", "3"), ("held", "with Work { n: 4 }", "4")] {
        let source = source.replace("WITH", with);
        let said = [format!("b {}", rounds[0].1.replace('N', n)), format!("b! {}", rounds[1].1.replace('N', n))];
        let rounds = [(rounds[0].0, said[0].as_str()), (rounds[1].0, said[1].as_str())];
        each_reloaded(&format!("live_context_added_{name}"), &source, &format!("a {n} ADA"), &rounds);
    }
}

/// The record of a context has zeros for a field whose first value is
/// computed, and one that a `with` gives another field has them too: they
/// stay zeros where what they stand for changes, though a collection has a
/// null address in them, and an enum a part in a box. The value computed
/// converts where it is.
#[test]
fn a_computed_field_of_a_changed_type_converts() {
    let tree = "enum Tree {\n    Node(Tree, Item)\n    Leaf\n}\n\nfn depth(tree: Tree): Int {\n    match tree {\n        Tree.Node(inner, item) => item.n + depth(inner)\n        Tree.Leaf => 0\n    }\n}\n\n";
    let kinds = [
        ("array", "", "Array[Item]", "[Item { n: 1 }]", "Work.items[0].n"),
        ("map", "", "Map[String, Item]", "[\"a\": Item { n: 1 }]", "Work.items.length()"),
        ("set", "", "Set[Item]", "Set[Item { n: 1 }]", "Work.items.length()"),
        (
            "deque",
            "",
            "Deque[Item]",
            "var made = Deque[Item]()\n    made.push(Item { n: 1 })\n    made",
            "Work.items.length()",
        ),
        ("boxed", tree, "Tree", "Tree.Node(Tree.Leaf, Item { n: 1 })", "depth(Work.items)"),
    ];
    let edits: Edits = &[("type Item = { n: Int }", "type Item = { m: Int = 2, n: Int }"), ("{line} ", "{line} new ")];
    std::thread::scope(|scope| {
        for (kind, types, ty, made, read) in kinds {
            let source = format!(
                "import std.console\n\ntype Item = {{ n: Int }}\n\n{types}fn load(): {ty} {{\n    {made}\n}}\n\ncontext Work = {{\n    items: {ty} = load()\n    size: Int = \"four\".length()\n}}\n\nfn main() {{\n    with Work {{ size: 9 }}\n    for {{\n        let line = console.readLine() ?? break\n        console.println(\"{{line}} {{{read}}} {{Work.size}}\")\n    }}\n}}\n"
            );
            scope.spawn(move || {
                each_reloaded(&format!("live_context_zeros_{kind}"), &source, "a 1 9", &[(edits, "b new 1 9")]);
            });
        }
    });
}

/// The zeros that a context's record has for a computed field are those of
/// an enum's first variant: an edit that takes it out is applied, as no value
/// is of it. So it is where the field is a constant and the record is that of
/// the value of another, and where an edit made the field a computed one. A
/// value that a `with` gave is one, and refuses the reload.
#[test]
fn an_enum_of_a_computed_field_loses_its_first_variant() {
    let source = r#"import std.console

enum Mode {
    Idle
    Busy(Int)
    Done
}

fn load(): Mode {
    Mode.Busy(1)
}

context Work = {
    mode: Mode = load()
    last: Mode = Mode.Done
    size: Int = "four".length()
}

fn shown(mode: Mode): String {
    match mode {
        Mode.Idle => "idle"
        Mode.Busy(n) => "busy {n}"
        Mode.Done => "done"
    }
}

fn answer(line: String) {
    console.println("{line} {shown(Work.mode)} {shown(Work.last)} {Work.size}")
}

fn main() {
    WITH
    for {
        let line = console.readLine() ?? break
        answer(line)
    }
}
"#;
    let gone: Edits = &[("    Idle\n", ""), ("        Mode.Idle => \"idle\"\n", ""), ("{line} ", "{line} new ")];
    let back: Edits = &[("    Busy(Int)\n", ""), ("        Mode.Busy(n) => \"busy {n}\"\n", ""), ("Busy(1)", "Done")];
    let computed: Edits = &[("last: Mode = Mode.Idle", "last: Mode = load()")];
    std::thread::scope(|scope| {
        for (name, with, size) in [("initial", "", 4), ("kept", "with Work { size: 9 }", 9)] {
            scope.spawn(move || {
                let first = format!("a busy 1 done {size}");
                let then = format!("b new busy 1 done {size}");
                each_reloaded(
                    &format!("live_context_first_{name}"),
                    &source.replace("WITH", with),
                    &first,
                    &[(gone, &then)],
                );
            });
        }
        scope.spawn(|| {
            let source = source.replace("WITH", "with Work { mode: Mode.Done }");
            let rounds: [(Edits, &str); 2] = [(gone, "b new done done 4"), (back, "b new done done 4")];
            each_reloaded("live_context_first_twice", &source, "a done done 4", &rounds);
        });
        scope.spawn(|| {
            let source = source.replace("WITH", "").replace("last: Mode = Mode.Done", "last: Mode = Mode.Idle");
            let rounds: [(Edits, &str); 2] = [(computed, "b busy 1 busy 1 4"), (gone, "b new busy 1 busy 1 4")];
            each_reloaded("live_context_first_computed", &source, "a busy 1 idle 4", &rounds);
        });
        scope.spawn(|| {
            let source =
                source.replace("WITH", "with Work { mode: early() }") + "\nfn early(): Mode {\n    Mode.Idle\n}\n";
            let gone = [gone, &[("    Mode.Idle\n", "    Mode.Done\n")]].concat();
            let (done, said, answer) = reloaded("live_context_first_set", &source, "a idle done 4", &gone);
            assert!(!done && said.contains("`Mode.Idle` is gone"), "{said}");
            assert_eq!(answer, "b idle done 4");
        });
    });
}

/// A context that an edit takes away is gone: another given its name is
/// itself, with what a `with` set and in its own shape, and one that comes
/// back is new.
#[test]
fn a_context_that_is_gone_leaves_its_name() {
    let source = r#"import std.console

context Alpha = {
    n: Int = 3
}

context Beta = {
    word: String = "beta"
}

fn main() {
    with Beta { word: "set" }
    for {
        let line = console.readLine() ?? break
        console.println("{line} {Alpha.n} {Beta.word}")
    }
}
"#;
    let gone: Edits = &[("context Alpha = {\n    n: Int = 3\n}\n\n", ""), ("{Alpha.n} ", "")];
    let back = "context Beta = {\n    word: String = \"new\"\n}\n\nfn main";
    let rounds: [(Edits, &str); 3] = [
        (gone, "b set"),
        (&[("Beta", "Alpha")], "b set"),
        (&[("fn main", back), ("{Alpha.word}", "{Alpha.word} {Beta.word}")], "b set new"),
    ];
    each_reloaded("live_context_gone", source, "a 3 set", &rounds);
}

/// The fields marked `@log` of a context that is gone are in no report, though
/// the task still has the value that a `with` gave it, and though the program
/// has no context left.
#[test]
fn a_context_that_is_gone_is_in_no_report() {
    let source = r#"import std.console

context Work = {
    @log
    user: String = "none"
}

fn main() {
    let all = [1]
    with Work { user: "ada" }
    for {
        let line = console.readLine() ?? break
        console.println("{line} {all[line.length() - 1]}")
    }
}
"#;
    let dir = dir("live_context_report");
    let file = dir.join("server.to");
    std::fs::write(&file, source).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1");
    edit(&file, "context Work = {\n    @log\n    user: String = \"none\"\n}\n\n", "");
    edit(&file, "    with Work { user: \"ada\" }\n", "");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "b 1", "{said}");
    writeln!(server.input, "past the end").unwrap();
    let report: Vec<String> = std::iter::from_fn(|| server.errors.recv_timeout(BUILDING).ok()).collect();
    assert!(report.iter().any(|line| line.contains("P0001")), "{report:#?}");
    assert!(!report.iter().any(|line| line.contains("user=ada")), "{report:#?}");
}

/// The label that a `with` gave a task goes as its block ends, though a
/// reload took out the last field marked `@label` meanwhile.
#[test]
fn a_label_ends_with_its_block_after_the_last_one_is_gone() {
    let source = r#"import std.console
import std.gzip
import std.profile

context Work = {
    @label
    user: String = "none"
}

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

// Whether the samples of the task's processor time have the label.
fn labelled(): Bool {
    let cpu = profile.startCpu()
    var taken = cpu.period()
    for not taken.folded().contains("fib") {
        _ = fib(24)
        taken = cpu.period()
    }
    _ = cpu.stop()
    let label = "ada-of-the-label".bytes()
    match gzip.decompress(taken.pprof()) {
        ok(bytes) => bytes.windows(label.length()).contains(label)
        err(_) => false
    }
}

fn inside() {
    with Work { user: "ada-of-the-label" }
    for {
        let line = console.readLine() ?? break
        if line == "out" {
            break
        }
        console.println("{line} {labelled()}")
    }
}

fn main() {
    inside()
    console.println("out {labelled()}")
}
"#;
    let dir = dir("live_label_gone");
    let file = dir.join("server.to");
    std::fs::write(&file, source).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--live"]);
    assert_eq!(server.answer("a"), "a true");
    edit(&file, "    @label\n", "");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("out"), "out false", "{said}");
    server.stop();
}

/// A closure that an edit numbers otherwise, and its undo numbers as before.
const NUMBERED: &str = r#"import std.console

context Work = {
    name: String = "work"
}

fn main() {
    let say: fn(): String = () => "v1 {Work.name}"
    for {
        let line = console.readLine() ?? break
        console.println("{line} {say()}")
    }
}
"#;

/// An edit and its undo give a closure the number it had: its values run the
/// code of the program as it is now.
#[test]
fn a_closure_that_gets_its_number_back_runs_the_code_of_now() {
    let another = "    let other: fn(): Int = () => 1\n    _ = other()\n    let say:";
    let name = "    name: String = \"work\"\n";
    let more = format!("    k: Int = 5\n{name}");
    let there: Edits = &[("    let say:", another), ("v1", "v2"), (name, &more)];
    let back: Edits = &[(another, "    let say:"), ("v2", "v1"), (&more, name)];
    let rounds = [(there, "b v2 work"), (back, "b v1 work"), (there, "b v2 work"), (back, "b v1 work")];
    each_reloaded("live_number_back", NUMBERED, "a v1 work", &rounds);
}

/// Code taken as a value: closures and a function by its name.
const TAKEN: &str = r#"import std.console

type State = { n: Int }

context Work = {
    n: Int = 3
}

fn read(state: Ref[State]): Int {
    state.value.n
}

fn main() {
    let state = Ref(State { n: 7 })
    let by: Array[fn(Ref[State]): Int] = [read]
    let all: Array[fn(): Int] = [() => state.value.n, () => Work.n]
    for {
        match console.readLine() {
            some(line) => {
                let shown = "{(by[0])(state)} {(all[0])()} {(all[1])()}"
                console.println("{line} {shown}")
            }
            none => break
        }
    }
}
"#;

/// A closure or a function taken as a value may be anywhere: with no code of
/// its own in the new program, it would go on with the old one.
#[test]
fn a_reload_is_refused_when_a_function_s_value_would_read_what_it_converts() {
    let whys: [(&str, Edits, &str); 3] = [
        (
            "function",
            &[WIDER, ("fn read(", "fn peek("), ("= [read]", "= [peek]")],
            "`read`, which the program took as a value,",
        ),
        (
            "closure",
            &[WIDER, ("[() => state.value.n, () => Work.n]", "[() => Work.n]"), (" {(all[1])()}", "")],
            "a closure of `main` made before the reload",
        ),
        (
            "context",
            &[
                ("    n: Int = 3", "    k: Int = 5\n    n: Int = 3"),
                ("[() => state.value.n, () => Work.n]", "[() => state.value.n]"),
                (" {(all[1])()}", ""),
            ],
            "a closure of `main` made before the reload",
        ),
    ];
    std::thread::scope(|scope| {
        for (name, edits, what) in whys {
            scope.spawn(move || {
                let (done, said, answer) = reloaded(&format!("live_taken_{name}"), TAKEN, "a 7 7 3", edits);
                assert!(!done && said.contains(what) && said.contains("may go on with the old code"), "{name}: {said}");
                assert_eq!(answer, "b 7 7 3", "{name}");
            });
        }
    });
}

/// Values with identity inside others', and an edit that takes them out.
const REFS_INSIDE: &str = r#"import std.console
import std.sync

type In = { q: Int }

type State = {
    n: Int
    one: Ref[In]
}

fn made(n: Int): State {
    State { n, one: Ref(In { q: n }) }
}

let shared = Ref(made(7))
let locked = sync.Mutex(made(8))
let (sending, waiting) = channel[State](4)
sending.send(made(9))
for {
    match console.readLine() {
        some(line) => {
            let next = waiting.receive().map((s) => s.n) ?? 0
            sending.send(made(next + 1))
            console.println("{line} {shared.value.n} {locked.get().n} {next}")
        }
        none => break
    }
}
"#;

/// What a reload converts in place may hold the last count of another value
/// it converts: that one goes too, and the reload ends.
#[test]
fn a_reload_lets_go_of_a_ref_inside_what_it_converts() {
    let dir = dir("live_refs_inside");
    let file = dir.join("nested.to");
    std::fs::write(&file, REFS_INSIDE).unwrap();
    let mut server = Running::start(&dir, &["run", "nested.to", "--live"]);
    assert_eq!(server.answer("a"), "a 7 8 9");
    edit(&file, "type In = { q: Int }", "type In = { k: Int = 5, q: Int }");
    edit(&file, "    one: Ref[In]\n", "");
    edit(&file, "State { n, one: Ref(In { q: n }) }", "State { n }");
    edit(&file, "    n: Int\n", "    n: Int\n    inside: In?\n");
    edit(&file, "State { n }", "State { n, inside: none }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.one` is gone"), "{said}");
    assert_eq!(server.answer("b"), "b 7 8 10");
    assert_eq!(server.answer("c"), "c 7 8 11");
    server.stop();
}

/// Jobs that run, a group of them and a file, each held only by a closure
/// that a value with identity holds.
const HOLDS_JOBS: &str = r#"import std.console
import std.fs
import std.sync
import std.time

type State = {
    n: Int
    asks: fn(): Int
}

fn works(gate: Receiver[Int], done: sync.Atomic[Int]) {
    _ = gate.receive()
    _ = done.add(1)
}

let done = sync.Atomic(0)
let (opens, gate) = channel[Int]()

fn job(gate: Receiver[Int], done: sync.Atomic[Int]): fn(): Int {
    let jobs = [spawn works(gate, done)]
    () => jobs.length()
}

fn group(gate: Receiver[Int], done: sync.Atomic[Int]): fn(): Int {
    var all = Group[Unit]()
    all.add(spawn works(gate, done))
    let held = [all]
    () => held.length()
}

fn file(): (fn(): Int) ! fs.FsError {
    var out = fs.open("held.txt", fs.OpenMode.Write)?
    out.write("held")?
    let held = [out]
    () => held.length()
}

let shared = Ref(State { n: 1, asks: job(gate, done) })
let locked = sync.Mutex(State { n: 2, asks: group(gate, done) })
let kept = Ref(State { n: 3, asks: file()? })
let (sending, waiting) = channel[State](4)
sending.send(State { n: 4, asks: job(gate, done) })
for {
    match console.readLine() {
        some(line) => {
            var sent = 0
            if line == "go" {
                for _ in 0..3 {
                    opens.send(1)
                }
                for done.load() < 3 {
                    time.sleep(time.milliseconds(1))
                }
                sent = waiting.receive().map((s) => s.n) ?? 0
            }
            console.println("{line} {shared.value.n} {locked.get().n} {kept.value.n} {sent} {done.load()}")
        }
        none => break
    }
}
fs.writeText("ended.txt", "")?
"#;

/// A value that a reload converts may hold the last use of what a release
/// waits for, as a job that runs or a file with text to write, out of sight in
/// a closure: the reload waits for none of it. The jobs go on to their end, and
/// what was written is in the file.
#[test]
fn a_reload_lets_go_of_jobs_and_files_without_waiting() {
    let dir = dir("live_lets_go_of_jobs");
    let file = dir.join("holds.to");
    std::fs::write(&file, HOLDS_JOBS).unwrap();
    let mut server = Running::start(&dir, &["run", "holds.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1 2 3 0 0");
    let mut text = HOLDS_JOBS.replace("    asks: fn(): Int\n", "");
    for made in ["job(gate, done)", "group(gate, done)", "file()?"] {
        text = text.replace(&format!(", asks: {made}"), "");
    }
    save(&file, &text);
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.asks` is gone"), "{said}");
    assert_eq!(server.answer("go"), "go 1 2 3 4 3");
    // Another thread closes it.
    let written = || std::fs::read_to_string(dir.join("held.txt")).is_ok_and(|text| text == "held");
    common::until("the text of the file let go of", || written().then_some(()));
    server.stop();
}

/// Files with text to write, writers of gzip over others, and the jobs whose
/// results hold others yet, all in fields of one value; `goes` says whether `main` goes on.
const HOLDS_FILES: &str = r#"import std.console
import std.fs
import std.gzip
import std.io
import std.time

type State = {
    n: Int
    log: Array[fs.File]
    packed: Array[io.Writer]
    made: Array[Join[fs.File ! fs.FsError]]
}

fn goes(): Bool {
    true
}

fn held(name: String): fs.File ! fs.FsError {
    var out = fs.open(name, fs.OpenMode.Write)?
    out.write("held")?
    out
}

fn packs(name: String): io.Writer ! (fs.FsError | io.IoError) {
    let out = gzip.writer(fs.open(name, fs.OpenMode.Write)?.writer())
    out.write("held")?
    out
}

fn main(): !(fs.FsError | io.IoError) {
    var files: Array[fs.File] = []
    var writers: Array[io.Writer] = []
    var jobs: Array[Join[fs.File ! fs.FsError]] = []
    for i in 0..100 {
        files.push(held("f{i}.txt")?)
        writers.push(packs("g{i}.gz")?)
        jobs.push(spawn held("j{i}.txt"))
    }
    let state = Ref(State { n: 4, log: files, packed: writers, made: jobs })
    files = []
    writers = []
    jobs = []
    console.println("{console.readLine() ?? ""} {state.value.n}")
    for goes() {
        time.sleep(time.milliseconds(1))
    }
}
"#;

/// What a program wrote to a file is in it as `main` ends (8.10), also in one
/// that a reload let go of a moment before, which closes on another thread:
/// the end waits for it. Many files, and several runs, as one is most often
/// closed in time by itself.
#[test]
fn a_file_that_a_reload_lets_go_of_is_whole_as_the_program_ends() {
    for round in 0..4 {
        let dir = dir(&format!("live_files_whole_{round}"));
        let file = dir.join("files.to");
        std::fs::write(&file, HOLDS_FILES).unwrap();
        let mut program = Running::start(&dir, &["run", "files.to", "--live"]);
        assert_eq!(program.answer("a"), "a 4");
        let text = HOLDS_FILES
            .replace(
                "    log: Array[fs.File]\n    packed: Array[io.Writer]\n    made: Array[Join[fs.File ! fs.FsError]]\n",
                "",
            )
            .replace(", log: files, packed: writers, made: jobs", "")
            .replace("    true\n", "    false\n");
        save(&file, &text);
        let (done, said) = reload(&dir, &program.pid());
        assert!(done && said.contains("`State.log` is gone"), "{said}");
        let status = common::until("the end of the program", || program.child.child.try_wait().unwrap());
        assert!(status.success(), "{status}: {:?}", program.errors.try_iter().collect::<Vec<_>>());
        // The end of a gzip member is the length of what it holds.
        let whole = |name: &String| {
            let bytes = std::fs::read(dir.join(name)).unwrap_or_default();
            if name.ends_with(".gz") { bytes.ends_with(&[4, 0, 0, 0]) } else { bytes == b"held" }
        };
        let names = (0..100).flat_map(|i| [format!("f{i}.txt"), format!("g{i}.gz"), format!("j{i}.txt")]);
        let short: Vec<String> = names.filter(|name| !whole(name)).collect();
        assert!(short.is_empty(), "round {round}: {} files without their text: {short:?}", short.len());
    }
}

/// It ends once the file `leave` is there, or its loop's condition is another.
const LEAVES: &str = r#"import std.console
import std.fs
import std.time

fn goes(): Bool {
    not fs.exists("leave")
}

fn leave(): String {
    match fs.writeText("leave", "") {
        ok(_) => "left"
        err(e) => "{e}"
    }
}

fn main() {
    console.println("runs")
    for goes() {
        time.sleep(time.milliseconds(5))
    }
    console.println("leaving")
}
"#;

/// The answer to what a tool asked comes also when the program ends meanwhile,
/// as with a reload whose edit is what ends `main`: the end waits for it. Held
/// here between what was done and its answer (`stalls::Point::Answer`), until
/// the program waits for it or, as it did, has ended.
#[test]
fn the_end_of_a_program_waits_for_the_answer_to_a_tool() {
    // The answer held: an expression's comes after that of its patch.
    let asked = [("dump", 1), ("reload", 1), ("eval", 2)];
    std::thread::scope(|all| {
        for (what, answer) in asked {
            all.spawn(move || ends_as_it_answers(what, answer));
        }
    });
}

fn ends_as_it_answers(what: &str, answer: u32) {
    let dir = dir(&format!("live_answers_at_the_end_{what}"));
    let file = dir.join("leaves.to");
    std::fs::write(&file, LEAVES).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", &format!("answer {answer}")),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
    ];
    let mut program = Running::with(&dir, &["run", "leaves.to", "--live"], &environment);
    let next = |program: &Running| program.lines.recv_timeout(BUILDING).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(next(&program), "runs", "{what}");
    let held = notes.join("answer");
    let pid = program.pid();
    let mut tool = Tool::of(&program);
    let said = std::thread::scope(|both| {
        let asks = both.spawn(|| match what {
            "reload" => {
                edit(&file, "    not fs.exists(\"leave\")\n", "    false\n");
                let (done, said) = reload(&dir, &pid);
                format!("{done} {said}")
            }
            "eval" => {
                let args = ["eval", &pid, "leave()"];
                let told = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
                String::from_utf8_lossy(&told.stdout).into_owned() + &String::from_utf8_lossy(&told.stderr)
            }
            _ => {
                writeln!(tool.0.get_mut(), "{what}").unwrap();
                let mut said = String::new();
                let _ = tool.0.read_line(&mut said);
                said
            }
        });
        common::until("the hold, or the tool's end", || (held.exists() || asks.is_finished()).then_some(()));
        if !held.exists() {
            panic!("{what}: the tool ended with no hold: {}", asks.join().unwrap());
        }
        if what == "dump" {
            std::fs::write(dir.join("leave"), "").unwrap();
        }
        assert_eq!(next(&program), "leaving", "{what}");
        common::until("the end's wait, or the end", || {
            (notes.join("end-waits").exists() || program.child.child.try_wait().unwrap().is_some()).then_some(())
        });
        std::fs::remove_file(&held).unwrap();
        asks.join().unwrap()
    });
    let status = common::until("the end of the program", || program.child.child.try_wait().unwrap());
    assert!(status.success(), "{what}: {status}: {:?}", program.errors.try_iter().collect::<Vec<_>>());
    match what {
        "reload" => assert!(said.starts_with("true ") && said.contains("1 changed (goes)"), "{said}"),
        "eval" => assert_eq!(said, "left\n"),
        _ => assert!(serde_json::from_str::<serde_json::Value>(&said).is_ok(), "{what}: `{said}`"),
    }
}

/// A payload's field renamed by the edit that gives its type a field nothing
/// can fill: the value is neither converted nor taken for a new one's.
const PAYLOAD: &str = r#"import std.console

type In = { q: Int }

enum Held {
    Some { at: In }
    Nothing
}

fn half(n: Int): Int {
    n / 2
}

fn shown(held: Held): String {
    match held {
        Some { at } => "{at.q}"
        Nothing => "nothing"
    }
}

let held = Held.Some { at: In { q: 42 } }
for {
    match console.readLine() {
        some(line) => {
            let seen = shown(held)
            console.println("v1 {line} {seen}")
        }
        none => break
    }
}
"#;

#[test]
fn a_renamed_payload_field_that_does_not_convert_is_not_lost() {
    let dir = dir("live_payload");
    let file = dir.join("payload.to");
    std::fs::write(&file, PAYLOAD).unwrap();
    let mut server = Running::start(&dir, &["run", "payload.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 42");
    edit(&file, "type In = { q: Int }", "type In = { q: Int, k: (fn(Int): Int)? = half }");
    edit(&file, "Some { at: In }", "Some { from: In }");
    edit(&file, "Some { at } => \"{at.q}\"", "Some { from } => \"{from.q}\"");
    edit(&file, "Held.Some { at:", "Held.Some { from:");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("a frame holding a `Held.Some` stays on the old code"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 42");
    server.stop();
}

const REFUSED: &str = r#"import std.console

type In = { q: Int }

type Code = Int

type Tree = { at: In, next: Array[Tree] }

type State = {
    n: Int
    ins: In
    all: Array[In]
    by: Map[String, In]
    tree: Tree?
    code: Code
}

context Work = {
    n: Int = 1
}

fn half(n: Int): Int {
    n / 2
}

fn shown(state: State): String {
    "{state.n} {state.ins.q} {state.all.length()}{state.by.length()} {state.tree.isSome()} {state.code.value}"
}

fn made(): State {
    let one = In { q: 42 }
    State { n: 1, ins: one, all: [one], by: ["a": one], tree: Tree { at: one, next: [] }, code: Code(9) }
}

let state = made()
for {
    match console.readLine() {
        some(line) => {
            let seen = shown(state)
            console.println("v1 {line} {seen} {Work.n}")
        }
        none => break
    }
}
"#;

/// A type that does not convert is never an empty value of what holds it:
/// the frame keeps its values and its code, and the report says why.
#[test]
fn a_type_that_does_not_convert_is_not_lost_inside_another() {
    let dir = dir("live_refused");
    let file = dir.join("refused.to");
    std::fs::write(&file, REFUSED).unwrap();
    let mut server = Running::start(&dir, &["run", "refused.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1 42 11 true 9 1");
    // A default that holds a function, though the field has an empty value.
    edit(&file, "type In = { q: Int }", "type In = { q: Int, k: (fn(Int): Int)? = half }");
    edit(&file, "\"v1 {line}", "\"v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    let why = "`In.k` is new and its default holds a function, which the values alive cannot be given: start the program again, or leave out its default, and they get none";
    assert!(done && said.contains("a frame of `main` stays on the old code") && said.contains(why), "{said}");
    assert!(!said.contains("`State."), "{said}");
    assert_eq!(server.answer("b"), "v1 b 1 42 11 true 9 1");
    // No empty value, and a function is of no use as a default.
    edit(&file, "k: (fn(Int): Int)? = half }", "k: fn(Int): Int }");
    // A number of its own, so that 42 is the value alive's.
    edit(&file, "q: 42 }", "q: 0, k: half }");
    let (done, said) = reload(&dir, &server.pid());
    let why = "`In.k` is new and `fn(Int): Int` has no empty value to start with: make it `(fn(Int): Int)?`, or start the program again";
    assert!(done && said.contains(why) && !said.contains("`State."), "{said}");
    assert_eq!(server.answer("c"), "v1 c 1 42 11 true 9 1");
    // As it says; what converts from an older version goes without saying.
    edit(&file, "k: fn(Int): Int }", "k: (fn(Int): Int)? }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{said}");
    assert_eq!(server.answer("d"), "v2 d 1 42 11 true 9 1");
    // A field of another type keeps what the two have in common, and says so.
    edit(
        &file,
        "type State = {\n    n: Int\n    ins: In\n",
        "type Out = { q: Int, r: Int }\n\ntype State = {\n    n: Int\n    ins: Out\n",
    );
    edit(&file, "ins: one,", "ins: Out { q: 0, r: 1 },");
    let (done, said) = reload(&dir, &server.pid());
    let kept = "`State.ins` is `Out` now: values alive keep what the two types have by the same name";
    assert!(done && said.contains(kept), "{said}");
    assert_eq!(server.answer("e"), "v2 e 1 42 11 true 9 1");
    // A newtype of another type, which its holder's own text does not show.
    edit(&file, "type Code = Int", "type Code = String");
    edit(&file, "Code(9)", "Code(\"nine\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Code` wraps another type now"), "{said}");
    assert_eq!(server.answer("f"), "v2 f 1 42 11 true 9 1");
    // A context's value is in place, where the new code would read it: the
    // frame moves again.
    edit(&file, "type Code = String", "type Code = Int");
    edit(&file, "Code(\"nine\")", "Code(9)");
    edit(&file, "    n: Int = 1\n", "    n: Int = 1\n    k: fn(Int): Int = half\n");
    edit(&file, "{Work.n}", "{Work.k(8)}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("not reloaded: `Work.k` is new"), "{said}");
    assert_eq!(server.answer("g"), "v2 g 1 42 11 true 9 1");
    server.stop();
}

const CHANNEL: &str = r#"import std.console
import std.sync

type State = { count: Int }

fn worker(inbox: Receiver[State], total: sync.Mutex[State]) {
    for state in inbox {
        total.set(State { count: total.get().count + state.count })
        console.println("v1 got {state.count} total {total.get().count}")
    }
}

let total: sync.Mutex[State] = sync.Mutex(State { count: 0 })
let (sender, receiver) = channel[State](8)
spawn worker(receiver, total)
for {
    match console.readLine() {
        some(line) => sender.send(State { count: line.length() })
        none => break
    }
}
sender.close()
"#;

#[test]
fn channels_and_std_sync_values_convert_in_place() {
    let dir = dir("live_channel");
    let file = dir.join("channel.to");
    std::fs::write(&file, CHANNEL).unwrap();
    let mut server = Running::start(&dir, &["run", "channel.to", "--live"]);
    assert_eq!(server.answer("ab"), "v1 got 2 total 2");
    edit(&file, "type State = { count: Int }", "type State = { count: Int, tag: String }");
    edit(&file, "state.count })", "state.count, tag: state.tag })");
    edit(&file, "\"v1 got {state.count}", "\"v2 got {state.count} [{state.tag}]");
    edit(&file, "State { count: 0 }", "State { count: 0, tag: \"\" }");
    edit(&file, "line.length() }", "line.length(), tag: line }");
    // `main` waits for a line in a statement that sends a `State`: the
    // statement starts again in the new code.
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("xyz"), "v2 got 3 [xyz] total 5");
    server.stop();
}

const HELD_AT_THE_END: &str = r#"import std.console
import std.process

type State = { count: Int }

const Child: String = "touch up; while [ ! -e done ]; do sleep 0.02; done; touch ended"

fn child(): process.Process {
    process.command("sh", "-c", Child).start() ?? panic("no `sh`")
}

fn runs() {
    _ = process.command("sh", "-c", Child).status()
}

fn state(line: String): State { State { count: line.length() } }

HOLDER

let (sender, receiver) = channel[State](1)
SPAWN
for {
    match console.readLine() {
        some(line) => {
            sender.send(state(line))
            console.println("sent")
        }
        none => break
    }
}
"#;

/// What waits as a block or a function ends, at the line of `// here`.
const ENDS: [(&str, &str, &str); 6] = [
    (
        "process",
        "fn holder(inbox: Receiver[State]) {\n    {\n        let _held = child() // here\n    }\n    GOT\n}",
        "spawn holder(receiver)",
    ),
    (
        "task",
        "fn holder(inbox: Receiver[State]) {\n    {\n        let _held = spawn runs() // here\n    }\n    GOT\n}",
        "spawn holder(receiver)",
    ),
    (
        "map",
        "fn holder(inbox: Receiver[State]) {\n    {\n        let _held = [\"a\": Ref((child(), state(\"a\"))), \"b\": Ref((child(), state(\"b\")))] // here\n    }\n    GOT\n}",
        "spawn holder(receiver)",
    ),
    (
        "parameter",
        "fn holder(inbox: Receiver[State], _held: process.Process) {\n    GOT // here\n}",
        "spawn holder(receiver, child())",
    ),
    (
        "unnamed",
        "fn holder(inbox: Receiver[State], _: process.Process) { // here\n    GOT\n}",
        "spawn holder(receiver, child())",
    ),
    (
        "tail",
        "fn holder(inbox: Receiver[State]): Bool {\n    GOT\n    child().id() > 0 // here\n}",
        "spawn holder(receiver)",
    ),
];

/// A block or a function that ends waits for a process or a task it holds in
/// its own function, after its last statement, or after a parameter `_`, and a
/// dump says so. A reload finds the task there, in a statement that reaches
/// nothing that changes, and is done; and it ends no such wait, so the process
/// goes on, as in any wait for one (toolchain 7.10). The child says that it
/// ended by itself, once the test lets it.
#[test]
fn a_reload_leaves_what_waits_as_a_block_or_a_function_ends() {
    for (name, holder, spawn) in ENDS {
        let dir = dir(&format!("live_held_at_the_end_{name}"));
        let file = dir.join("held.to");
        let holder = holder.replace("GOT", "console.println(\"got {inbox.receive().isSome()}\")");
        let program = HELD_AT_THE_END.replace("HOLDER", &holder).replace("SPAWN", spawn);
        std::fs::write(&file, &program).unwrap();
        let mut server = Running::start(&dir, &["run", "held.to", "--live"]);
        // What comes before the wait is said before the reload.
        let before = matches!(name, "parameter" | "tail");
        let got = |server: &Running| server.lines.recv_timeout(BUILDING).expect("the holder's line");
        let mut said = vec![server.answer("ab")];
        if before {
            said.push(got(&server));
        }
        said.sort();
        assert_eq!(said, if before { vec!["got true", "sent"] } else { vec!["sent"] }, "{name}");
        common::until("the child", || dir.join("up").exists().then_some(()));
        let line = program.lines().position(|line| line.contains("// here")).unwrap() + 1;
        let mut tool = Tool::of(&server);
        common::until("the wait at the end", || {
            let dump = tool.ask("dump");
            let mut frames = dump["frames"].as_object().unwrap().values();
            frames.any(|f| f["function"] == "holder" && f["line"] == line).then_some(())
        });
        drop(tool);
        edit(&file, "type State = { count: Int }", "type State = { count: Int, tag: String }");
        edit(&file, "line.length() }", "line.length(), tag: line }");
        let (reloaded, said) = reload(&dir, &server.pid());
        assert!(reloaded, "{name}: {said}");
        assert!(!dir.join("ended").exists(), "{name}: the reload ended the process: {said}");
        std::fs::write(dir.join("done"), "").unwrap();
        if !before {
            assert_eq!(got(&server), "got true", "{name}: {said}");
        }
        common::until("the child's own end", || dir.join("ended").exists().then_some(()));
        server.stop();
    }
}

/// `holder` waits, as it ends, for a process that `go-<n>` ends, then lets go
/// of what `KEPT` makes, and last of a file, whose text is there from then on.
const ENDS_BESIDE: &str = r#"import std.console
import std.fs
import std.process
import std.sync

type State = {
    count: Int
}

context Kept = {
    states: Array[Ref[State]] = []
}

fn child(n: String): process.Process {
    process.command("sh", "-c", "while [ ! -e go-{n} ]; do sleep 0.02; done").start() ?? panic("no `sh`")
}

fn waits(n: String) {
    let _held = child(n) // here
}

fn keeps(n: String) {
    KEPT
    waits(n)
}

fn holder(n: String) {
    var gone = fs.open("gone-{n}", fs.OpenMode.Write) ?? panic("no file")
    gone.write("gone") ?? panic("no text")
    keeps(n)
}

fn main() {
    for {
        match console.readLine() {
            some(n) => {
                spawn detached holder(n)
                console.println("holds {n}")
            }
            none => break
        }
    }
}
"#;

/// What a reload converts, held by a frame, a context, a `var` that a closure
/// changes or beside a `WeakRef`. A `Join` is not among them: a reload that would
/// convert what one holds is refused.
const KEEPS: [(&str, &str); 6] = [
    ("ref", "let _kept = [Ref(State { count: 1 }), Ref(State { count: 2 })]"),
    ("context", "with Kept { states: [Ref(State { count: 1 })] }"),
    ("weak", "let strong = Ref(State { count: 1 })\n    let _kept = WeakRef(strong)"),
    ("mutex", "let _kept = sync.Mutex(State { count: 1 })"),
    ("channel", "let (sends, _takes) = channel[State](2)\n    sends.send(State { count: 1 })"),
    ("var", "var states = [Ref(State { count: 1 })]\n    let _more = () { states.push(Ref(State { count: 2 })) }"),
];

/// A task whose wait ends while a reload converts what values with identity
/// hold lets go of some: held between finding them and converting the first
/// (`stalls::Point::Convert`), the reload converted what was freed. The next two
/// reloads find the values where the ones before left them, and the old code
/// lets go of what they converted.
#[test]
fn a_reload_converts_what_a_task_lets_go_of_meanwhile() {
    std::thread::scope(|all| {
        for (name, keeps) in KEEPS {
            all.spawn(move || lets_go_beside(name, keeps));
        }
    });
}

fn lets_go_beside(name: &str, keeps: &str) {
    let dir = dir(&format!("live_lets_go_beside_{name}"));
    let file = dir.join("ends.to");
    let program = ENDS_BESIDE.replace("KEPT", keeps);
    std::fs::write(&file, &program).unwrap();
    let line = program.lines().position(|line| line.contains("// here")).unwrap() + 1;
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_HEAP_CHECK", "1"),
        ("TONDO_RT_STALLS_HOLD", "convert 1"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
        ("TONDO_WORKERS", "2"),
    ];
    let mut server = Running::with(&dir, &["run", "ends.to", "--live"], &environment);
    let held = notes.join("convert");
    let gone = |n: u32| {
        std::fs::write(dir.join(format!("go-{n}")), "").unwrap();
        common::until("what the task lets go of", || {
            (std::fs::read(dir.join(format!("gone-{n}"))).ok()? == b"gone").then_some(())
        });
    };
    for n in 1..=3 {
        assert_eq!(server.answer(&n.to_string()), format!("holds {n}"), "{name}");
        let mut tool = Tool::of(&server);
        common::until("the wait at the end", || {
            let dump = tool.asked("dump");
            let dump = dump.unwrap_or_else(|why| panic!("{name}, {n}: {why}: {}", server.became()));
            let mut frames = dump["frames"].as_object().unwrap().values();
            frames.any(|f| f["function"] == "waits" && f["line"] == line).then_some(())
        });
        drop(tool);
        edit(&file, "    count: Int\n", &format!("    count: Int\n    f{n}: Int = {n}\n"));
        let pid = server.pid();
        let (done, said) = std::thread::scope(|both| {
            let reloads = both.spawn(|| reload(&dir, &pid));
            if n == 1 {
                common::until("the hold, or the reload's end", || {
                    (held.exists() || reloads.is_finished()).then_some(())
                });
                if !held.exists() {
                    panic!("{name}: the reload ended with no hold: {}", reloads.join().unwrap().1);
                }
                gone(n);
                std::fs::remove_file(&held).unwrap();
            }
            reloads.join().unwrap()
        });
        assert!(done, "{name}, reload {n}: {said}");
        if n > 1 {
            gone(n);
        }
    }
    assert_eq!(server.answer("last"), "holds last", "{name}");
    server.stop();
}

const PASSES: &str = r#"import std.console
import std.fs
import std.sync
import std.time

type Kept = { count: Int }

fn rare(n: Int): Bool {
    _ = fs.writeText("asked", "")
    n < 0
}

fn work(n: Int): Int {
    let more = n + 1
    more
}

fn works(passed: sync.Atomic[Int]) {
    for {
        _ = passed.add(work(1) - 1)
        time.sleep(time.microseconds(50))
    }
}

fn main() {
    let passed = sync.Atomic(0)
    let kept = Ref(Kept { count: 300 })
    let task = spawn works(passed)
    for {
        match console.readLine() {
            some(_) => console.println("{passed.load()}")
            none => break
        }
    }
    task.cancel()
    console.println("{kept.value.count}")
}
"#;

/// The program runs on as a patch goes in, and is led to nothing that is not there
/// yet: held before the patch's first function (`stalls::Point::Slot`), its tasks do
/// not ask the condition that it brings, which calls a new one, and before each of
/// the others, the function that it changed does not call the one that it added. A
/// condition whose patch is refused, as a value does not convert, is asked nowhere.
#[test]
fn a_patch_leads_to_no_function_before_it_is_there() {
    std::thread::scope(|all| {
        for what in ["condition", "reload-2", "reload-3", "refused"] {
            all.spawn(move || passes_as_a_patch_goes_in(what));
        }
    });
}

fn passes_as_a_patch_goes_in(what: &str) {
    let dir = dir(&format!("live_passes_{what}"));
    let file = dir.join("passes.to");
    std::fs::write(&file, PASSES).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let hold = match what {
        "condition" => "slot 1",
        "reload-2" => "slot 2",
        "reload-3" => "slot 3",
        _ => "",
    };
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", hold),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
        ("TONDO_WORKERS", "2"),
    ];
    let mut program = Running::with(&dir, &["run", "passes.to", "--live"], &environment);
    let pid = program.pid();
    let mut goes_on = || {
        let mut passed = || program.answer("").parse::<u32>().unwrap();
        let before = passed();
        common::until(&format!("the passes of the task, {what}"), || (passed() > before + 100).then_some(()));
    };
    goes_on();
    let held = notes.join("slot");
    let mut release = || {
        common::until("the hold", || held.exists().then_some(()));
        goes_on();
        assert!(!dir.join("asked").exists(), "{what}");
        std::fs::remove_file(&held).unwrap();
    };
    if what.starts_with("reload") {
        edit(&file, "    let more = n + 1\n", "    let more = next(n)\n");
        edit(&file, "fn works(", "fn next(n: Int): Int {\n    n + 1\n}\n\nfn works(");
        let (done, said) = std::thread::scope(|both| {
            let reloads = both.spawn(|| reload(&dir, &pid));
            release();
            reloads.join().unwrap()
        });
        assert!(done && said.contains("2 changed (work, works), 1 added (next)"), "{said}");
    } else {
        if what == "refused" {
            edit(&file, "{ count: Int }", "{ count: UInt8 }");
            edit(&file, "{ count: 300 }", "{ count: 3 }");
        }
        let line = PASSES.lines().position(|line| line == "    more").unwrap() + 1;
        let mut debugger = Running::start(&dir, &["debug", "--json", &pid]);
        let mut asks = || {
            writeln!(debugger.input, "break passes.to:{line} if rare(n)").unwrap();
            debugger.input.flush().unwrap();
        };
        asks();
        if what == "condition" {
            release();
        }
        let answer = common::until("the answer to `break`", || {
            let line = debugger.lines.recv_timeout(BUILDING).unwrap();
            if busy(&line) {
                asks();
                return None;
            }
            (line.contains("\"compiled\"") || line.contains("the condition: ")).then_some(line)
        });
        assert_eq!(answer.contains("may not fit"), what == "refused", "{answer}");
        if what == "condition" {
            common::until("the condition's start", || dir.join("asked").exists().then_some(()));
        }
        debugger.stop();
    }
    goes_on();
    assert_eq!(dir.join("asked").exists(), what == "condition", "{what}");
    program.stop();
}

const ENTERS: &str = r#"import std.console

type Kept = { count: Int }

fn one(n: Int): Int {
    let more = n + 1
    more
}

fn eats(sender: Sender[Int]): Int {
    sender.close()
    0
}

fn main() {
    let kept = Ref(Kept { count: 300 })
    for {
        let (sender, _receiver) = channel[Int](1)
        let got = one(eats(sender) + (Int.parse(console.readLine() ?? "0") ?? 0))
        console.println("got {got}")
        if got == 1 {
            break
        }
    }
    console.println("{kept.value.count}")
}
"#;

/// A task whose wait ends as a patch converts what values hold may enter a function
/// that the patch changed. The patch refused then, as one does not convert, the task
/// goes on there, and calls the functions that the patch added, which stay: held
/// before the first conversion (`stalls::Point::Convert`), it called address 0. Nor
/// does it call what a later patch adds in their place.
#[test]
fn a_task_in_the_code_of_a_refused_patch_goes_on() {
    std::thread::scope(|all| {
        for later in [false, true] {
            all.spawn(move || enters_what_is_refused(later));
        }
    });
}

fn enters_what_is_refused(later: bool) {
    let dir = dir(&format!("live_enters_refused_{later}"));
    let file = dir.join("enters.to");
    std::fs::write(&file, ENTERS).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", "convert 1"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
        ("TONDO_WORKERS", "2"),
    ];
    let mut program = Running::with(&dir, &["run", "enters.to", "--live"], &environment);
    assert_eq!(program.answer("1"), "got 2");
    let pid = program.pid();
    let text = ENTERS.replace("let more = n + 1", "let more = next(n, read())");
    let text = text.replace("{ count: Int }", "{ count: UInt8 }").replace("{ count: 300 }", "{ count: 3 }");
    let added = "fn read(): Int {\n    Int.parse(console.readLine() ?? \"0\") ?? 0\n}\n\nfn next(n: Int, by: Int): Int {\n    n + by * 10\n}\n\n";
    save(&file, &text.replace("fn main()", &format!("{added}fn main()")));
    let held = notes.join("convert");
    let (done, said) = std::thread::scope(|both| {
        let reloads = both.spawn(|| reload(&dir, &pid));
        common::until("the hold, or the reload's end", || (held.exists() || reloads.is_finished()).then_some(()));
        assert!(held.exists(), "the reload ended with no hold: {}", reloads.join().unwrap().1);
        writeln!(program.input, "5").unwrap();
        program.input.flush().unwrap();
        // It stands in the new `one`, at the first statement, until the patch is over.
        common::until("the task in the new code", || notes.join("parked").exists().then_some(()));
        std::fs::remove_file(&held).unwrap();
        reloads.join().unwrap()
    });
    assert!(!done && said.contains("may not fit in a `UInt8`"), "{said}");
    if later {
        let other = |n| {
            format!(
                "fn other{n}(left: String, right: String): Int {{\n    if left == right {{ 1 }} else {{ 0 }}\n}}\n\n"
            )
        };
        let others: String = (1..=8).map(other).collect();
        let calls: Vec<String> = (1..=8).map(|n| format!("other{n}(\"a\", \"b\")")).collect();
        let text = ENTERS.replace("sender.close()\n    0", &format!("sender.close()\n    {}", calls.join(" + ")));
        save(&file, &text.replace("fn main()", &format!("{others}fn main()")));
        let (done, said) = reload(&dir, &pid);
        assert!(done && said.contains("8 added"), "{said}");
    }
    assert_eq!(program.answer("2"), "got 25", "{later}");
    assert_eq!(program.answer("7"), "got 8", "{later}");
    program.stop();
}

const GROWS: &str = r#"import std.console

type State = { count: Int }

fn shown(state: Ref[State]): String {
    "v1 {state.value.count}"
}

fn main() {
    let state = Ref(State { count: 1 })
    for {
        match console.readLine() {
            some(line) => console.println("{line} {shown(state)}")
            none => break
        }
    }
}
"#;

/// `GROWS` run by `tondo run` with `mode`, a field then added to its type. The
/// patch that brings it is held as it goes in: found what it converts, and not
/// converted the first (`stalls::Point::Convert`). And the hold, a file.
fn grows(dir: &Path, mode: &str) -> (Running, PathBuf) {
    let file = dir.join("grows.to");
    std::fs::write(&file, GROWS).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", "convert 1"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
    ];
    let mut server = Running::with(dir, &["run", "grows.to", mode], &environment);
    assert_eq!(server.answer("a"), "a v1 1");
    let grown = GROWS.replace("count: Int }", "count: Int, more: Int = 7 }");
    save(&file, &grown.replace("v1 {state.value.count}", "v2 {state.value.count} {state.value.more}"));
    (server, notes.join("convert"))
}

/// `tondo reload` of the program, as it runs.
fn reloading(dir: &Path, server: &Running) -> common::Group {
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["reload", &server.pid()]).current_dir(dir).stdout(Stdio::null()).stderr(Stdio::piped());
    common::Group::start(&mut command)
}

/// The same, once its patch is held.
fn held_as_it_goes_in(dir: &Path) -> (Running, common::Group, PathBuf) {
    let (server, held) = grows(dir, "--live");
    let mut reloads = reloading(dir, &server);
    common::until("the patch held", || {
        assert!(reloads.child.try_wait().unwrap().is_none(), "the reload ended with no hold");
        held.exists().then_some(())
    });
    (server, reloads, held)
}

/// Changes the type again, which converts what the reload before converted.
fn grows_again(file: &Path) {
    edit(file, "more: Int = 7 }", "more: Int = 7, last: Int = 9, text: String = \"kept\" }");
    edit(file, "v2 {state.value.count} {state.value.more}", "v3 {state.value.last} {state.value.text}");
}

/// What a patch converts has no bound, and a slow machine takes over the five
/// seconds a program has for its other answers: `reload` said that the program
/// was busy or stuck, and the change went in with nothing that told of it.
#[test]
fn a_reload_waits_for_a_patch_that_takes_long() {
    let dir = dir("live_slow_patch");
    let (mut server, mut reloads, held) = held_as_it_goes_in(&dir);
    let mut said = String::new();
    BufReader::new(reloads.child.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.contains("still waiting for the program"), "{said}");
    // The program answers nothing as it takes a patch in, and another tool says
    // why.
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("another tool is reloading the program: reload again"), "{said}");
    // Time is what is under test: past the five seconds of other answers.
    std::thread::sleep(Duration::from_secs(5));
    assert!(reloads.child.try_wait().unwrap().is_none(), "the reload waited no more");
    std::fs::remove_file(&held).unwrap();
    assert!(reloads.wait().unwrap().success());
    assert_eq!(server.answer("b"), "b v2 1 7");
    grows_again(&dir.join("grows.to"));
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("c"), "c v3 9 kept");
    server.stop();
}

/// One killed as its patch goes in leaves a program that runs what no manifest
/// tells of. The next reload was made for the code before: it converted nothing
/// of the type that changed twice, and the program read past its values. Now it
/// is refused, also by another tool that is still about to write its own.
#[test]
fn a_reload_after_one_that_was_killed_is_refused() {
    let dir = dir("live_killed_reload");
    let (mut server, mut reloads, held) = held_as_it_goes_in(&dir);
    reloads.child.kill().unwrap();
    reloads.wait().unwrap();
    std::fs::remove_file(&held).unwrap();
    common::until("the change", || (server.answer("b") == "b v2 1 7").then_some(()));
    grows_again(&dir.join("grows.to"));
    let refused = |server: &Running| {
        let (done, said) = reload(&dir, &server.pid());
        assert!(!done && said.contains("took a reload whose answer never came"), "{said}");
    };
    refused(&server);
    let ours = format!("-{}-", server.pid());
    let mut files = std::fs::read_dir(common::cache().join("tondo/live")).unwrap().map(|file| file.unwrap().path());
    let lock =
        files.find(|file| file.extension().is_some_and(|e| e == "lock") && file.to_string_lossy().contains(&ours));
    let lock = std::fs::File::open(lock.expect("the lock of the program's manifest")).unwrap();
    lock.lock().unwrap();
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("another tool is reloading the program"), "{said}");
    drop(lock);
    refused(&server);
    assert_eq!(server.answer("c"), "c v2 1 7");
    server.stop();
}

/// `tondo run --watch` waits for its patch the same, and takes in after it what
/// was saved meanwhile. A signal that asks it to end ends it as it waits.
#[test]
fn a_watched_program_takes_what_is_saved_as_a_patch_goes_in() {
    for ends in [false, true] {
        let dir = dir(&format!("live_watched_patch_{ends}"));
        let (mut server, held) = grows(&dir, "--watch");
        common::until("the patch held", || held.exists().then_some(()));
        if ends {
            unsafe { libc::kill(server.child.id() as i32, libc::SIGTERM) };
            assert_eq!(server.child.wait().unwrap().code(), Some(128 + libc::SIGTERM));
            continue;
        }
        grows_again(&dir.join("grows.to"));
        std::fs::remove_file(&held).unwrap();
        common::until("what was saved last", || (server.answer("b") == "b v3 9 kept").then_some(()));
        server.stop();
    }
}

/// What is saved while the patch of another tool goes in is not lost: nobody
/// else brings it, and the next save may never come. The test is that other tool,
/// by its lock.
#[test]
fn a_watched_program_takes_what_is_saved_beside_another_tool() {
    let dir = dir("live_watched_beside");
    let file = dir.join("grows.to");
    std::fs::write(&file, GROWS).unwrap();
    let mut server = Running::start(&dir, &["run", "grows.to", "--watch"]);
    assert_eq!(server.answer("a"), "a v1 1");
    let program = common::command("pgrep").args(["-P", &server.pid()]).output().unwrap();
    let program = String::from_utf8_lossy(&program.stdout).trim().to_string();
    let said = |server: &Running, what: &str| loop {
        let line = server.errors.recv_timeout(BUILDING).unwrap();
        if line.contains("reload") {
            assert!(line.contains(what), "{line}");
            return;
        }
    };
    // The first one makes the file that a tool locks.
    edit(&file, "v1 {state.value.count}", "v2 {state.value.count}");
    said(&server, "reloaded: 1 changed (shown)");
    let locks = std::fs::read_dir(live_cache()).unwrap().map(|entry| entry.unwrap().path());
    let of_program = |path: &PathBuf| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.contains(&format!("-{program}-")) && name.ends_with(".lock")
    };
    let lock = std::fs::File::open(locks.into_iter().find(of_program).unwrap()).unwrap();
    lock.lock().unwrap();
    edit(&file, "v2 {state.value.count}", "v3 {state.value.count}");
    said(&server, "not reloaded yet: another tool is reloading the program");
    drop(lock);
    // Said once, however many times it tried, and then that it is in.
    said(&server, "reloaded: 1 changed (shown)");
    assert_eq!(server.answer("b"), "b v3 1");
    // Nor what is saved while the program answers nobody, as one that a debugger
    // has stopped.
    let signal = |signal| assert_eq!(unsafe { libc::kill(program.parse().unwrap(), signal) }, 0);
    signal(libc::SIGSTOP);
    edit(&file, "v3 {state.value.count}", "v4 {state.value.count}");
    said(&server, "not reloaded yet: the program");
    signal(libc::SIGCONT);
    said(&server, "reloaded: 1 changed (shown)");
    assert_eq!(server.answer("c"), "c v4 1");
    // Nor when the program ends as it is asked: it runs again with the change.
    signal(libc::SIGSTOP);
    edit(&file, "v4 {state.value.count}", "v5 {state.value.count}");
    // Linux lists what connected to the program's socket: here, each time it is
    // asked. Elsewhere it may end between two.
    let asked = || {
        let sockets = std::fs::read_to_string("/proc/net/unix").unwrap_or_default();
        sockets.lines().filter(|line| line.ends_with(&format!("/{program}"))).count()
    };
    said(&server, "not reloaded yet: the program");
    let before = asked();
    common::until("the next time it is asked", || (asked() > before || !cfg!(target_os = "linux")).then_some(()));
    signal(libc::SIGKILL);
    // On macOS a program that was stopped in its read is in it still, and as it is
    // killed takes what is written before all of it is gone, which is said here.
    let told = server.errors.recv_timeout(BUILDING).expect("the end of the program");
    assert!(told.contains("running it again with what changed"), "{told}");
    server.built_again();
    assert_eq!(server.answer("d"), "d v5 1");
    let told = server.errors.try_iter().collect::<Vec<_>>().join("\n");
    assert!(!told.contains("not reloaded"), "{told}");
    server.stop();
}

/// A reload is made for the code that the program ran as it began: with one of
/// another tool in meanwhile, it does not go in. Its files are held as it reads
/// them, a FIFO, which it does after what it asks of the program. The other one
/// changes the program, or nothing.
#[test]
fn a_reload_made_before_another_does_not_go_in() {
    for changes in [true, false] {
        let dir = dir(&format!("live_two_reloads_{changes}"));
        let file = dir.join("grows.to");
        std::fs::write(&file, GROWS).unwrap();
        let mut server = Running::start(&dir, &["run", "grows.to", "--live"]);
        assert_eq!(server.answer("a"), "a v1 1");
        if changes {
            edit(&file, "count: Int }", "count: Int, more: Int = 7 }");
            edit(&file, "v1 {state.value.count}", "v2 {state.value.count} {state.value.more}");
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let fifo = dir.join("held");
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        std::fs::rename(&fifo, &file).unwrap();
        std::fs::hard_link(&file, &fifo).unwrap();
        let mut first = reloading(&dir, &server);
        // It opens for writing once somebody opens it to read.
        let mut writes = common::until("the first at its files", || {
            assert!(first.child.try_wait().unwrap().is_none(), "the first ended");
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo).ok()
        });
        save(&file, &text);
        let (done, said) = reload(&dir, &server.pid());
        assert!(done, "{said}");
        writes.write_all(text.as_bytes()).unwrap();
        drop(writes);
        let mut said = String::new();
        std::io::Read::read_to_string(&mut first.child.stderr.take().unwrap(), &mut said).unwrap();
        assert!(!first.wait().unwrap().success() && said.contains("another tool is reloading the program"), "{said}");
        if !changes {
            edit(&file, "count: Int }", "count: Int, more: Int = 7 }");
            edit(&file, "v1 {state.value.count}", "v2 {state.value.count} {state.value.more}");
        }
        grows_again(&file);
        let (done, said) = reload(&dir, &server.pid());
        assert!(done, "{said}");
        assert_eq!(server.answer("b"), "b v3 9 kept");
        server.stop();
    }
}

const BORROWED: &str = r#"import std.console

type State = { count: Int }

fn watch(state: State) {
    for {
        match console.readLine() {
            some(line) => console.println("v1 {line} {state.count}")
            none => break
        }
    }
}

let shared = Ref(State { count: 7 })
watch(shared.value)
"#;

#[test]
fn a_value_a_ref_lends_does_not_convert() {
    let dir = dir("live_borrowed");
    let file = dir.join("lent.to");
    std::fs::write(&file, BORROWED).unwrap();
    let mut server = Running::start(&dir, &["run", "lent.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 7");
    edit(&file, "type State = { count: Int }", "type State = { count: Int, more: Bool }");
    edit(&file, "State { count: 7 }", "State { count: 7, more: true }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("a task is in a call at `main` (lent.to:15) whose statement may use"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 7");
    server.stop();
}

const KEPT: &str = r#"import std.time

type State = { count: Int }

fn made(): State {
    State { count: 7 }
}

fn sleeper(other: Join[State]) {
    for {
        time.sleep(time.milliseconds(1))
        if time.unixTime().seconds() < 0 {
            _ = other.wait().count
            return
        }
    }
}

fn launch(): Join[Unit] {
    spawn sleeper(spawn made())
}

fn main() {
    _ = launch()
    var turns = 0
    for {
        turns = (turns + 1) % 1000
    }
}
"#;

/// A reload that changes the shape of what a task's frame keeps, and cannot
/// convert it there, is refused though a worker has just taken the task to
/// run it: held there (`stalls::Point::Take`), it stands where it slept.
#[test]
fn a_task_taken_and_not_run_keeps_a_type_as_it_is() {
    let dir = dir("live_taken");
    let file = dir.join("kept.to");
    std::fs::write(&file, KEPT).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", "take 20"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
        ("TONDO_WORKERS", "2"),
    ];
    let server = Running::with(&dir, &["run", "kept.to", "--live"], &environment);
    let held = notes.join("take");
    common::until("the hold", || held.exists().then_some(()));
    edit(&file, "type State = { count: Int }", "type State = { more: Bool, count: Int }");
    edit(&file, "State { count: 7 }", "State { more: true, count: 7 }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(
        !done && said.contains("`sleeper` (kept.to:11)") && said.contains("may keep values of the old shape"),
        "{said}"
    );
    assert!(held.exists(), "the hold ended before the reload did");
    server.stop();
}

/// `sleeper` keeps a `State` in its frame as in `KEPT`, inside a function
/// that `qsort` calls back, `nest` functions of C deep, where it sleeps on its
/// thread.
const KEPT_IN_C: &str = r#"import std.console
import std.ffi
import std.time

type State = { count: Int }

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

fn made(): State {
    State { count: 7 }
}

fn sleeper(other: Join[State]) {
    console.println("sleeps")
    for {
        time.sleep(time.milliseconds(1))
        if time.unixTime().seconds() < 0 {
            _ = other.wait().count
            return
        }
    }
}

unsafe fn compare(left: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    let deep = left.cast[Int]().read()
    if deep > 1 {
        nest(deep - 1)
    } else {
        sleeper(spawn made())
    }
    0
}

fn nest(deep: Int) {
    unsafe {
        let values = ffi.allocate[Int](2)
        values.write(deep)
        values.offset(1).write(deep)
        qsort(values.cast[ffi.Void](), 2u64, 8u64, compare)
        ffi.free(values)
    }
}

fn main() {
    nest(DEEP)
}
"#;

/// Reloads `KEPT_IN_C`, `deep` calls of C deep, with another shape of its
/// `State`: what the reload says as it refuses.
fn refused_in_c(name: &str, deep: &str) -> String {
    let dir = dir(name);
    let file = dir.join("kept.to");
    std::fs::write(&file, KEPT_IN_C.replace("DEEP", deep)).unwrap();
    let server = Running::start(&dir, &["run", "kept.to", "--live"]);
    assert_eq!(server.lines.recv_timeout(BUILDING).expect("the program's line"), "sleeps");
    edit(&file, "type State = { count: Int }", "type State = { more: Bool, count: Int }");
    edit(&file, "State { count: 7 }", "State { more: true, count: 7 }");
    let (done, said) = reload(&dir, &server.pid());
    server.stop();
    assert!(!done, "{said}");
    said
}

/// A task that waits inside a function C called back stands there, and not
/// where it called C: a reload finds what its frames keep.
#[test]
fn a_wait_under_a_call_of_c_keeps_a_type_as_it_is() {
    let said = refused_in_c("live_in_c", "1");
    assert!(said.contains("`sleeper` (kept.to:") && said.contains("may keep values of the old shape"), "{said}");
}

/// Of more nested calls of C than a thread keeps, where the last ones were
/// made is not known: a reload refuses, and says so.
#[test]
fn more_calls_of_c_than_are_kept_refuse_a_new_shape() {
    let said = refused_in_c("live_in_c_deep", "9");
    assert!(said.contains("inside more than 8 calls of C") && said.contains("reload again once they return"), "{said}");
}

/// Under more nested calls of C than are kept, a frame that stays on the old
/// code may be one that the barrier's report does not have: a reload that
/// converts what the frame reads is refused for that too.
#[test]
fn more_calls_of_c_than_are_kept_refuse_what_converts_in_place() {
    let dir = dir("live_in_c_place");
    let file = dir.join("kept.to");
    let start = KEPT_IN_C.find("fn made(").unwrap();
    let end = KEPT_IN_C.find("unsafe fn compare(").unwrap();
    let reads = r#"context Work = {
    n: Int = 7
}

fn noted() {}

fn sleeper() {
    defer noted()
    for {
        match console.readLine() {
            some(line) => {
                let n = Work.n
                console.println("{line} {n}")
            }
            none => break
        }
    }
}

"#;
    let program = format!("{}{reads}{}", &KEPT_IN_C[..start], &KEPT_IN_C[end..]);
    let program = program.replace("import std.time\n", "").replace("type State = { count: Int }\n\n", "");
    let program = program.replace("sleeper(spawn made())", "sleeper()").replace("DEEP", "9");
    std::fs::write(&file, program).unwrap();
    let mut server = Running::start(&dir, &["run", "kept.to", "--live"]);
    assert_eq!(server.answer("a"), "a 7");
    edit(&file, "    n: Int = 7", "    k: Int = 5\n    n: Int = 7");
    edit(&file, "    defer noted()\n", "");
    let (done, said) = reload(&dir, &server.pid());
    assert!(!done && said.contains("inside more than 8 calls of C"), "{said}");
    assert_eq!(server.answer("b"), "b 7");
    server.stop();
}

/// With one worker the task collects by itself. `holds` keeps a `State` in
/// a collection that does not convert, and makes garbage that takes long to
/// let go of, without ever switching out.
const LETS_GO: &str = r#"import std.console
import std.sync
import std.time

type State = { count: Int }

type Node = { next: sync.Mutex[Array[Ref[Node]]], texts: Array[String] }

fn cycle() {
    var texts: Array[String] = []
    for i in 0..300 {
        texts.push("a text that is long enough to be on the heap {i}")
    }
    let node = Ref(Node { next: sync.Mutex([]), texts: texts })
    node.value.next.update((list) { list.push(node) })
}

fn holds() {
    let kept = sync.Map[Int, State]()
    kept.insert(1, State { count: 7 })
    console.println("holds")
    for time.unixTime().seconds() > 0 {
        cycle()
    }
    console.println("{kept.get(1)?.count ?? 0}")
}

fn main() {
    time.sleep(time.nanoseconds(1))
    holds()
}
"#;

/// While one worker lets go of what it collected, a reload waits for it and
/// finds the task where it is, and not where it last switched out.
#[test]
fn a_task_that_lets_garbage_go_keeps_a_type_as_it_is() {
    let dir = dir("live_lets_go");
    let file = dir.join("kept.to");
    std::fs::write(&file, LETS_GO).unwrap();
    let server = Running::with(&dir, &["run", "kept.to", "--live"], &[("TONDO_RT_SCHEDULE", "0")]);
    assert_eq!(server.lines.recv_timeout(BUILDING).expect("the program's line"), "holds");
    edit(&file, "type State = { count: Int }", "type State = { more: Bool, count: Int }");
    edit(&file, "State { count: 7 }", "State { more: true, count: 7 }");
    // Each comes at another moment of the collections.
    for _ in 0..20 {
        let (done, said) = reload(&dir, &server.pid());
        assert!(
            !done && said.contains("`holds` (kept.to:") && said.contains("may keep values of the old shape"),
            "{said}"
        );
    }
    server.stop();
}

/// Cycles that hold a type a reload converts, let go of on the collector's
/// thread, which takes long over each: no barrier waits for that thread.
const GARBAGE: &str = r#"import std.console
import std.sync
import std.time

type State = {
    count: Int
}

type Node = {
    next: sync.Mutex[Array[Ref[Node]]]
    states: Array[Ref[State]]
}

fn cycle() {
    var states: Array[Ref[State]] = []
    for i in 0..300 {
        states.push(Ref(State { count: i }))
    }
    let node = Ref(Node { next: sync.Mutex([]), states: states })
    node.value.next.update(list => list.push(node))
}

fn garbage() {
    for time.unixTime().seconds() > 0 {
        cycle()
        time.sleep(time.nanoseconds(1))
    }
}

fn main() {
    let making = spawn garbage()
    for {
        match console.readLine() {
            some(line) => console.println("goes on {line}")
            none => break
        }
    }
    making.cancel()
}
"#;

/// Tasks that end as the last to hold their contexts, which take long to let
/// go of.
const LAST_HELD: &str = r#"import std.console
import std.time

type State = {
    count: Int
}

context Kept = {
    states: Array[Ref[State]] = []
}

fn last() {
    time.sleep(time.milliseconds(1))
}

fn start() {
    var states: Array[Ref[State]] = []
    for i in 0..300000 {
        states.push(Ref(State { count: i }))
    }
    with Kept { states: states }
    spawn detached last()
}

fn making() {
    for time.unixTime().seconds() > 0 {
        start()
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    let maker = spawn making()
    for {
        match console.readLine() {
            some(line) => console.println("goes on {line}")
            none => break
        }
    }
    maker.cancel()
}
"#;

/// A reload waits for the collection that runs before it converts what
/// values with identity hold: it converted a `Ref` that the collector was
/// freeing, and the program ended with the heap broken.
#[test]
fn a_reload_converts_nothing_that_the_collector_frees() {
    converts_beside("live_garbage", GARBAGE);
}

/// A task lets go of its contexts before it ends, where a reload waits for
/// it: its worker freed them after, while the reload converted what they held.
#[test]
fn a_reload_converts_nothing_that_the_end_of_a_task_frees() {
    converts_beside("live_last_held", LAST_HELD);
}

/// Adds a field to `State` twelve times while `program` frees some.
fn converts_beside(name: &str, program: &str) {
    let dir = dir(name);
    let file = dir.join("kept.to");
    std::fs::write(&file, program).unwrap();
    let mut server = Running::with(&dir, &["run", "kept.to", "--live"], &[("TONDO_WORKERS", "2")]);
    assert_eq!(server.answer("0"), "goes on 0");
    let mut converted = 0;
    for n in 1..=12 {
        edit(&file, "    count: Int\n", &format!("    count: Int\n    f{n}: Int = {n}\n"));
        let (done, said) = reload(&dir, &server.pid());
        // On a machine with no time for the collector's thread, or with `cycle`
        // inside the `update` that lends it the node's cell.
        let passes = ["a collection of garbage was not over", "it is inside a `lock` or borrows a value there"];
        assert!(done || passes.iter().any(|why| said.contains(why)), "{said}");
        converted += u32::from(done);
        assert_eq!(server.answer(&n.to_string()), format!("goes on {n}"));
    }
    assert!(converted > 0, "every reload was refused");
    server.stop();
}

#[test]
fn a_stopped_frame_restarts() {
    let dir = dir("live_restart");
    let file = dir.join("loop.to");
    std::fs::write(&file, LOOP).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "loop.to"]);
    let said = |debugger: &mut Running, until: &str| -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = debugger.lines.recv_timeout(BUILDING).expect("the debugger's answer");
            let done = line.contains(until);
            lines.push(line);
            if done {
                return lines;
            }
        }
    };
    let send = |debugger: &mut Running, command: &str| {
        writeln!(debugger.input, "{command}").unwrap();
        debugger.input.flush().unwrap();
    };
    said(&mut debugger, "\"start\"");
    send(&mut debugger, "break loop.to:5");
    said(&mut debugger, "breakpoint");
    send(&mut debugger, "continue");
    said(&mut debugger, "\"stopped\"");
    edit(&file, "\"old {n}\"", "\"new {n * 10}\"");
    send(&mut debugger, "reload");
    said(&mut debugger, "reloaded");
    // The frame returns and its function runs again, from its first line,
    // with its new code.
    send(&mut debugger, "restart");
    let restarted = said(&mut debugger, "\"stopped\"");
    assert!(
        restarted.last().unwrap().contains("\"why\":\"restart\"") && restarted.last().unwrap().contains("loop.to:4"),
        "{restarted:?}"
    );
    send(&mut debugger, "delete 1");
    said(&mut debugger, "deleted");
    send(&mut debugger, "continue");
    let rest = said(&mut debugger, "exited");
    assert!(rest.iter().any(|l| l == "new 0") && !rest.iter().any(|l| l == "old 0"), "{rest:?}");
    debugger.stop();
}

/// What `debug --live` answers in turn to each of `commands`, up to the line
/// that holds the text beside it, on `program` as `work.to`. `edit <text>`
/// changes that text of the program to the one beside it.
fn answers(name: &str, program: &str, commands: &[(&str, &str)]) -> Vec<String> {
    let dir = dir(name);
    std::fs::write(dir.join("work.to"), program).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "work.to"]);
    let mut lines = Vec::new();
    for (command, until) in [("", "\"start\"")].iter().chain(commands) {
        if let Some(old) = command.strip_prefix("edit ") {
            edit(&dir.join("work.to"), old, until);
            continue;
        }
        if !command.is_empty() {
            writeln!(debugger.input, "{command}").unwrap();
            debugger.input.flush().unwrap();
        }
        loop {
            let line = debugger.lines.recv_timeout(BUILDING);
            lines.push(line.unwrap_or_else(|_| panic!("no {until:?} after {command:?}: {lines:#?}")));
            if lines.last().unwrap().contains(until) {
                break;
            }
        }
    }
    debugger.stop();
    lines
}

/// A condition that only its compiled code can ask, as it calls the program's, says once
/// that a binding it reads has no value yet at the line, and holds where all have one.
#[test]
fn a_condition_that_calls_says_which_binding_has_no_value() {
    let program = "import std.console\n\nfn two(n: Int): Bool {\n    n == 2\n}\n\nfn doubles(i: Int) {\n    \
        console.println(\"before {i}\")\n    let twice = i * 2\n    console.println(\"{twice}\")\n}\n\n\
        fn main() {\n    doubles(0)\n    doubles(1)\n    doubles(2)\n}\n";
    let commands = [
        ("break work.to:8 if two(twice)", "compiled"),
        ("break work.to:10 if two(twice)", "compiled"),
        ("continue", "stopped"),
        ("print twice", "value"),
        ("continue", "exited"),
    ];
    let said = answers("live_condition_unready", program, &commands);
    let logged: Vec<&String> = said.iter().filter(|line| line.contains("\"logged\"")).collect();
    assert_eq!(logged.len(), 1, "{said:?}");
    let why = "the condition of breakpoint 1 failed: no binding `twice` holds a value here; these do: i";
    assert!(logged[0].contains(why), "{logged:?}");
    let stops: Vec<&String> = said.iter().filter(|line| line.contains("breakpoint 2")).collect();
    assert!(stops.len() == 1 && said.iter().any(|line| line.contains("\"value\":\"2\"")), "{said:?}");
}

const TOGETHER: &str = r#"import std.console

fn fails(n: Int) {
    let mine = n * 10
    panic("of {mine}")
}

fn works(n: Int) {
    _ = recover { fails(n) }
}

fn main() {
    let first = spawn works(1)
    let second = spawn works(2)
    first.wait()
    second.wait()
    console.println("ends")
}
"#;

/// Two tasks that have something to stop for at the same moment, one of them held
/// before its stop (`stalls::Point::Stops`) until the other's is told: the first stays
/// the one that the debugger's commands act on, and the second is told once the program
/// goes on. So it is with an event, in a live build or not, with a panic that waits for
/// its fix, and with a line, where a logpoint of the second is written too, also once a
/// reload changed the function that both are in.
#[test]
fn a_task_that_stops_as_another_does_is_told_once_the_program_goes_on() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    std::thread::scope(|all| {
        for (name, live, asks) in [
            ("event", false, &["break on recover"][..]),
            ("live_event", true, &["break on recover"]),
            ("live_panic", true, &[]),
            ("line", false, &["break work.to:5 log at {mine}", "break work.to:5", "catch none"]),
            ("live_line", true, &["break work.to:5 log at {mine}", "break work.to:5", "catch none"]),
            ("reloaded_line", true, &["break work.to:5 log at {mine}", "break work.to:5", "catch none"]),
        ] {
            all.spawn(move || stops_together(name, live, asks));
        }
    });
}

fn stops_together(name: &str, live: bool, asks: &[&str]) {
    let dir = dir(&format!("live_together_{name}"));
    let program = match name {
        "live_panic" => TOGETHER.replace("_ = recover { fails(n) }", "fails(n)"),
        _ => TOGETHER.to_string(),
    };
    std::fs::write(dir.join("work.to"), program).unwrap();
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let environment = [
        ("TONDO_CHECK_SCHEDULER", "1"),
        ("TONDO_RT_STALLS_HOLD", "stops 1"),
        ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
    ];
    let arguments = if live { &["debug", "--json", "--live", "work.to"][..] } else { &["debug", "--json", "work.to"] };
    let mut debugger = Running::with(&dir, arguments, &environment);
    // What it says of the program, and not of what each command gives.
    let mut said: Vec<serde_json::Value> = Vec::new();
    // Its answer to a command: the line that has one of `until`.
    let mut told = |command: &str, until: &[&str]| {
        if !command.is_empty() {
            writeln!(debugger.input, "{command}").unwrap();
            debugger.input.flush().unwrap();
        }
        loop {
            let Ok(line) = debugger.lines.recv_timeout(BUILDING) else {
                panic!("{name}: none of {until:?} after {command:?}: {said:?}")
            };
            let Ok(line) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            if ["stopped", "logged", "exited"].iter().any(|event| !line[event].is_null()) {
                said.push(line.clone());
            }
            if until.iter().any(|field| !line[field].is_null()) {
                return (line, said.clone());
            }
        }
    };
    let stops = |said: &[serde_json::Value]| said.iter().filter(|line| !line["stopped"].is_null()).count();
    told("", &["stopped"]);
    for ask in asks {
        told(ask, &["breakpoint", "catch", "error"]);
    }
    let first = told("continue", &["stopped"]).0["stopped"].clone();
    let held = notes.join("stops");
    common::until("the hold of the other task", || held.exists().then_some(()));
    std::fs::remove_file(&held).unwrap();
    // The other shows where it is once it stands there: with this stop, not as its own.
    let other = common::until("the other task's end of its hold", || {
        let tasks = told("tasks", &["tasks"]).0;
        let there = |task: &&serde_json::Value| task["task"] != first["task"] && task["at"] == first["at"];
        tasks["tasks"].as_array().unwrap().iter().find(there).cloned()
    });
    assert_eq!(other["why"], "held", "{name}: {first}, {other}");
    // Each task has its own `mine`, that of the one that was told.
    let mine = |stop: &serde_json::Value, shown: &serde_json::Value| {
        let locals = shown["locals"].as_array().unwrap();
        let value = locals.iter().find(|local| local["name"] == "mine").unwrap()["value"].as_str().unwrap().to_string();
        assert!(!name.ends_with("event") || stop["why"].as_str().unwrap().contains(&format!("of {value}")), "{stop}");
        value
    };
    let shown = mine(&first, &told("locals", &["locals"]).0);
    if name == "reloaded_line" {
        let source = std::fs::read_to_string(dir.join("work.to")).unwrap();
        std::fs::write(dir.join("work.to"), source.replace("of {mine}", "is {mine}")).unwrap();
        let reloaded = told("reload", &["reloaded", "error"]).0;
        assert_eq!(reloaded["reloaded"]["changed"][0], "fails", "{reloaded}");
    }
    let (second, said) = told("continue", &["stopped", "exited"]);
    let second = &second["stopped"];
    assert!(!second.is_null() && second["task"] != first["task"], "{name}: {said:?}");
    let also = mine(second, &told("locals", &["locals"]).0);
    assert_eq!([&shown, &also].iter().filter(|value| ["10", "20"].contains(&value.as_str())).count(), 2);
    assert_ne!(shown, also, "{name}");
    if name != "live_panic" {
        let (_, said) = told("continue", &["exited"]);
        let logged = said.iter().filter(|line| !line["logged"].is_null()).count();
        assert_eq!((stops(&said), logged), (3, if name.ends_with("line") { 2 } else { 0 }), "{name}: {said:?}");
    }
    debugger.stop();
}

const MIDDLE: &str = r#"import std.console

fn next(n: Int): Int {
    console.println("next {n}")
    n
}

fn work(n: Int): Int {
    let label = "work"
    let total = [
        next(1),
        next(n),
        next(3),
    ]
    console.println("{label} {total.length()}")
    total[0] / (n - 2)
}

fn main() {
    console.println("done {work(2)}")
}
"#;

/// Where a frame cannot restart, `restart` says so and where it can, and the
/// program stays stopped: on a line in the middle of a statement, and where a
/// statement panicked, which the program is past the probe of. Once a reload
/// brings a fix for the panic, the function starts again.
#[test]
fn a_frame_restarts_only_where_a_statement_starts() {
    let refused = "it restarts where one starts, at lines 9–10, 15–16";
    let commands = [
        ("break work.to:12", "breakpoint"),
        ("continue", "work.to:12"),
        ("restart", "\"error\""),
        ("next", "work.to:13"),
        ("delete 1", "deleted"),
        ("until 15", "work.to:15"),
        ("restart", "\"stopped\""),
        ("continue", "\"why\":\"panic["),
        ("restart", "\"error\""),
        ("edit total[0] / (n - 2)", "total[0] * 10"),
        ("reload", "reloaded"),
        ("restart", "\"stopped\""),
        ("continue", "exited"),
    ];
    let lines = answers("live_restart_middle", MIDDLE, &commands);
    assert_eq!(lines.iter().filter(|l| l.contains(refused)).count(), 1, "{lines:#?}");
    assert_eq!(lines.iter().filter(|l| l.contains("waits for a fix: edit it and `reload`")).count(), 1, "{lines:#?}");
    let restarted: Vec<&String> = lines.iter().filter(|l| l.contains("\"why\":\"restart\"")).collect();
    assert_eq!(restarted.len(), 2, "{lines:#?}");
    assert!(restarted.iter().all(|stop| stop.contains("work.to:9 in work")), "{lines:#?}");
    // Once at first and once for each restart, and not by those refused.
    for printed in ["next 1", "next 2", "next 3"] {
        assert_eq!(lines.iter().filter(|l| *l == printed).count(), 3, "{lines:#?}");
    }
    assert!(lines.iter().any(|l| l == "done 10"), "{lines:#?}");
}

/// Nor inside a call the task waits in, which it says rather than that the
/// program has not started.
#[test]
fn a_task_that_waits_in_a_call_does_not_restart() {
    let waits = "fn main() {\n    let (kept, never) = channel[Int](1)\n    _ = never.receive()\n    kept.send(1)\n}\n";
    let commands = [("continue", "P0013"), ("restart", "\"error\""), ("continue", "exited")];
    let lines = answers("live_restart_waits", waits, &commands);
    assert!(lines.iter().any(|l| l.contains("the task is inside a call")), "{lines:#?}");
}

const DEFERS: &str = r#"import std.console

fn work(n: Int): Int {
    console.println("start")
    defer {
        console.println("defer")
    }
    let total = 10
    console.println("total {total}")
    total / (n - 2)
}

fn main() {
    let zero = work(2) - 20
    console.println("zero {zero}")
    console.println("done {1 / zero}")
}
"#;

/// A frame that restarts runs its `defer`s, and stops at the first line of
/// the new call, not at a line of theirs: from a statement, and after a
/// reload mends a panic, of a function its caller calls again and of `main`.
#[test]
fn a_restarted_frame_stops_at_its_first_line_past_its_defers() {
    let commands = [
        ("break work.to:9", "breakpoint"),
        ("continue", "work.to:9"),
        ("delete 1", "deleted"),
        ("restart", "\"stopped\""),
        ("continue", "\"why\":\"panic["),
        ("edit total / (n - 2)", "total * 2"),
        ("reload", "reloaded"),
        ("restart", "\"stopped\""),
        ("continue", "\"why\":\"panic["),
        ("edit 1 / zero", "1 + zero"),
        ("reload", "reloaded"),
        ("restart", "\"stopped\""),
        ("continue", "exited"),
    ];
    let lines = answers("live_restart_defers", DEFERS, &commands);
    // What is printed comes by another way than the stops, so each is
    // looked at by itself.
    let of = |text: &str| lines.iter().filter(|l| l.contains(text)).collect::<Vec<_>>();
    let stops = of("\"why\":\"restart\"");
    assert_eq!(stops.len(), 3, "{lines:#?}");
    for (stop, at) in stops.iter().zip(["work.to:4 in work", "work.to:4 in work", "work.to:14 in main"]) {
        assert!(stop.contains(at), "{at}: {lines:#?}");
    }
    // Its first call, one for each restart, and that of the `main` restarted.
    let printed = |text: &str| lines.iter().filter(|l| *l == text).count();
    assert_eq!((printed("start"), printed("defer")), (4, 4), "{lines:#?}");
    assert!(lines.iter().any(|l| l == "done 1"), "{lines:#?}");
}

const TAILS: &str = r#"import std.console

fn text(n: Int): String {
    "a text of {n} that is long enough for the heap"
}

fn at(kept: Array[String], index: Int): String {
    console.println("at {index}")
    kept[index]
}

fn main() {
    let kept = [text(1), text(2)]
    console.println("got {at(kept, kept.length() + 1)}")
}
"#;

/// An index out of bounds that is a function's last expression is a panic of
/// that function: the debugger stops in it, and it is the one that starts
/// again when its fix is there, with nothing leaked.
#[test]
fn an_index_that_a_function_ends_with_panics_in_it() {
    let commands = [
        ("continue", "\"why\":\"panic["),
        ("stack", "\"stack\""),
        ("edit     kept[index]", "    kept[index - 2]"),
        ("reload", "reloaded"),
        ("continue", "exited"),
    ];
    let lines = answers("live_tail_index", TAILS, &commands);
    let of = |text: &str| lines.iter().filter(|line| line.contains(text)).count();
    assert_eq!(of("\"stopped\":{\"at\":\"work.to:9 in at\""), 1, "{lines:#?}");
    assert_eq!(of("{\"stack\":[\"work.to:9 in at\",\"work.to:14 in main\"]}"), 1, "{lines:#?}");
    assert_eq!((of("at 3"), of("got a text of 2")), (2, 1), "{lines:#?}");

    let dir = dir("live_tail_index_watched");
    let file = dir.join("work.to");
    std::fs::write(&file, TAILS).unwrap();
    let checks = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
    let server = Running::with(&dir, &["run", "work.to", "--watch"], &checks);
    let mut told = Vec::new();
    for until in ["waits here", "the program ended"] {
        loop {
            let line = server.errors.recv_timeout(BUILDING);
            told.push(line.unwrap_or_else(|_| panic!("it never said {until}: {told:?}")));
            if told.last().unwrap().contains(until) {
                break;
            }
        }
        if until == "waits here" {
            edit(&file, "    kept[index]", "    kept[index - 2]");
        }
    }
    for line in ["at 3", "at 3", "got a text of 2 that is long enough for the heap"] {
        assert_eq!(server.lines.recv_timeout(BUILDING).expect("a line"), line, "{told:?}");
    }
    assert!(!told.iter().any(|line| line.contains("leaked")), "{told:?}");
}

const LOOPS: &str = r#"import std.console

fn main() {
    let first = "one"
    for n in 0..3 {
        console.println("{first} {n}")
    }
}
"#;

/// Where a panic stops in code that a reload brought, the debugger shows
/// that code's place and its bindings, not those of the function as the
/// program started with it: of a `let` that a reload ran again, and of the
/// function that starts anew after a second one.
#[test]
fn a_panic_in_code_a_reload_brought_shows_its_own_bindings() {
    let above = "    let first = \"one\"\n    let all = [7]\n    let bad = all[all.length() + 3]\n";
    let commands = [
        ("break work.to:6", "breakpoint"),
        ("continue", "work.to:6"),
        ("delete 1", "deleted"),
        ("edit     let first = \"one\"\n", above),
        ("edit {first} {n}", "{first} {n} {bad}"),
        ("reload", "reloaded"),
        ("continue", "\"why\":\"panic["),
        ("frame 0", "}"),
        ("locals", "\"locals\""),
        ("edit all.length() + 3", "all.length() + 4"),
        ("reload", "reloaded"),
        ("restart", "\"why\":\"restart\""),
        ("continue", "\"why\":\"panic["),
        ("locals", "\"locals\""),
    ];
    let lines = answers("live_patched_bindings", LOOPS, &commands);
    let of = |text: &str| lines.iter().filter(|line| line.contains(text)).collect::<Vec<_>>();
    let stops = of("\"why\":\"panic[");
    assert_eq!(stops.len(), 2, "{lines:#?}");
    assert!(stops.iter().all(|stop| stop.contains("work.to:6 in main")), "{lines:#?}");
    let locals = of("\"locals\"");
    assert_eq!(locals.len(), 2, "{lines:#?}");
    for shown in &locals {
        let held = ["\"name\":\"first\"", "\"value\":\"[7]\""];
        assert!(held.iter().all(|text| shown.contains(text)), "{lines:#?}");
    }
    // The first came from the loop, whose variable it has as it was.
    assert!(locals[0].contains("\"name\":\"n\",\"type\":\"Int\",\"value\":\"0\""), "{lines:#?}");
    assert!(!locals[1].contains("\"name\":\"n\""), "{lines:#?}");
}

const RAISES: &str = r#"import std.console

enum Broken {
    Odd
}

fn half(n: Int): Int ! Broken {
    if n % 2 == 1 {
        fail Broken.Odd
    }
    n / 2
}

fn main() {
    match half(3) {
        ok(value) => console.println("ok {value}")
        err(_) => console.println("failed")
    }
}
"#;

const CALLS: &str = r#"import std.console

fn next(n: Int): Int {
    n + 1
}

fn work(n: Int): Int {
    let first = n
    console.println("first {first}")
    let sum = next(first) + next(first)
    console.println("sum {sum} of {first}")
    sum
}

fn main() {
    console.println("done {work(1)}")
}
"#;

/// `commands` on `program` are `refused` once, and tell of `went` stops of a
/// `goto`.
fn refuses_once(name: &str, program: &str, commands: &[(&str, &str)], refused: &str, went: usize) {
    let lines = answers(name, program, commands);
    let of = |text: &str| lines.iter().filter(|l| l.contains(text)).count();
    assert_eq!((of(refused), of("\"why\":\"goto\"")), (1, went), "{name}: {lines:#?}");
}

/// Nor does a frame go to another line but from where a statement starts:
/// `goto` says so, and tells of no stop there, where the statement panicked,
/// failed or waits, and in the rest of a line after its call; from the next
/// line it goes.
#[test]
fn a_frame_goes_to_another_line_only_from_where_a_statement_starts() {
    let waits = "import std.console\n\nfn main() {\n    let (kept, never) = channel[Int](1)\n    console.println(\"on\")\n    \
                 _ = never.receive()\n    kept.send(1)\n}\n";
    let refused = "does not move: it moves where one starts, at line";
    let panics = [("continue", "\"why\":\"panic["), ("goto 15", "}")];
    let fails = [("catch error", "catch"), ("continue", "\"why\":\"error"), ("goto 8", "}"), ("continue", "exited")];
    let calls = [
        ("break work.to:4", "breakpoint"),
        ("continue", "\"stopped\""),
        ("delete 1", "deleted"),
        ("finish", "work.to:10"),
        ("goto 9", "}"),
        ("until 11", "work.to:11"),
        ("goto 9", "\"stopped\""),
        ("continue", "exited"),
    ];
    let held = [("continue", "\"why\":\"panic[P0013]"), ("goto 5", "}"), ("continue", "exited")];
    let inside = "the task is inside a call, where its frame does not move";
    std::thread::scope(|scope| {
        scope.spawn(|| refuses_once("live_goto_panic", MIDDLE, &panics, refused, 0));
        scope.spawn(|| refuses_once("live_goto_error", RAISES, &fails, refused, 0));
        scope.spawn(|| refuses_once("live_goto_call", CALLS, &calls, refused, 1));
        scope.spawn(|| refuses_once("live_goto_waits", waits, &held, inside, 0));
    });
}

/// A panic held for a fix ends the program once its debugger is gone, killed,
/// as no fix will come: it waited for one for good, with nobody to end it.
#[test]
fn a_held_panic_ends_the_program_once_its_debugger_is_killed() {
    let dir = dir("live_debugger_killed");
    std::fs::write(dir.join("work.to"), MIDDLE).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "work.to"]);
    let said = |debugger: &Running, what: &str| loop {
        if debugger.lines.recv_timeout(BUILDING).expect(what).contains(what) {
            break;
        }
    };
    said(&debugger, "\"why\":\"start\"");
    writeln!(debugger.input, "continue").unwrap();
    said(&debugger, "\"why\":\"panic[");
    // Past the stop, the panic waits for a fix.
    writeln!(debugger.input, "continue").unwrap();
    let held = |line: String| line.contains("save a fix").then_some(());
    common::until("the panic held", || debugger.errors.try_recv().ok().and_then(held));
    debugger.child.child.kill().unwrap();
    // Its error stream, which is the program's too, ends with the program.
    let mut last = String::new();
    loop {
        match debugger.errors.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => last += &(line + "\n"),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => panic!("the program goes on: {last}"),
        }
    }
    assert!(last.contains("the tool that held the panic is gone"), "{last}");
}

/// What happens to a program that a debugger attached to shows as it happens,
/// with no command under way: it stops at a breakpoint, and it ends, with which
/// the debugger ends too. They showed only at the next command.
#[test]
fn a_debugger_shows_what_happens_while_no_command_comes() {
    let dir = dir("live_shows_meanwhile");
    let echoes = "import std.console\n\nfn main() {\n    for {\n        let line = console.readLine() ?? break\n        \
                  console.println(\"got {line}\")\n    }\n}\n";
    std::fs::write(dir.join("echoes.to"), echoes).unwrap();
    let next = |debugger: &Running, what: &str| -> serde_json::Value {
        let line = debugger.lines.recv_timeout(BUILDING).unwrap_or_else(|e| panic!("{what}: {e}"));
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{what}: {e}: {line}"))
    };
    let attached = || {
        let mut program = Running::with(&dir, &["run", "--debug", "echoes.to"], &[("TONDO_DIAGNOSTICS", "1")]);
        assert_eq!(program.answer("a"), "got a");
        let debugger = Running::start(&dir, &["debug", "--json", &program.pid()]);
        assert_eq!(next(&debugger, "the debugger")["debugging"], true);
        (program, debugger)
    };
    let (program, mut debugger) = attached();
    assert!(program.ended().is_empty());
    assert_eq!(next(&debugger, "the end")["exited"], true);
    let status = common::until("the debugger's end", || debugger.child.child.try_wait().unwrap());
    assert!(status.success(), "{status}");

    let (mut program, mut debugger) = attached();
    writeln!(debugger.input, "break echoes.to:6").unwrap();
    assert!(next(&debugger, "the breakpoint")["breakpoint"].is_object());
    writeln!(program.input, "b").unwrap();
    assert_eq!(next(&debugger, "the stop")["stopped"]["why"], "breakpoint 1");
    writeln!(debugger.input, "continue").unwrap();
    assert_eq!(next(&debugger, "the answer")["running"], true);
    assert_eq!(program.lines.recv_timeout(BUILDING).unwrap(), "got b");
    assert!(program.ended().is_empty());
    assert_eq!(next(&debugger, "the end")["exited"], true);
}

const RESTARTED: &str = r#"import std.console

fn work(n: Int): Int {
    let label = "work {n} of the list"
    defer console.println("defer of {label}")
    console.println("start {n}")
    n * 2
}

fn main() {
    let result = recover { work(1) }
    console.println("done {result.isErr()}")
}
"#;

/// `work.to`, stopped at its line 6 under `debug --live`, changed from `old`
/// to `new` and reloaded, then restarted or let go on, as `restart` says:
/// what the program and the debugger wrote, and its error stream.
fn changed_while_stopped(name: &str, old: &str, new: &str, restart: bool) -> (Vec<String>, Vec<String>) {
    changed_at(name, RESTARTED, 6, (old, new), restart.then_some("\"stopped\""))
}

/// The same of `program` stopped at `line`, its change `edited`, from the
/// first text to the second; `restart` is what the debugger's answer to it
/// holds.
fn changed_at(
    name: &str,
    program: &str,
    line: u32,
    edited: (&str, &str),
    restart: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let dir = dir(name);
    let file = dir.join("work.to");
    std::fs::write(&file, program).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "work.to"]);
    let said = |debugger: &mut Running, until: &str| -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = debugger.lines.recv_timeout(BUILDING).expect("the debugger's answer");
            let done = line.contains(until);
            lines.push(line);
            if done {
                return lines;
            }
        }
    };
    let send = |debugger: &mut Running, command: &str| {
        writeln!(debugger.input, "{command}").unwrap();
        debugger.input.flush().unwrap();
    };
    said(&mut debugger, "\"start\"");
    send(&mut debugger, &format!("break work.to:{line}"));
    said(&mut debugger, "breakpoint");
    send(&mut debugger, "continue");
    let mut lines = said(&mut debugger, "\"stopped\"");
    edit(&file, edited.0, edited.1);
    send(&mut debugger, "reload");
    lines.extend(said(&mut debugger, "reloaded"));
    if let Some(answer) = restart {
        send(&mut debugger, "restart");
        lines.extend(said(&mut debugger, answer));
    }
    send(&mut debugger, "delete 1");
    lines.extend(said(&mut debugger, "deleted"));
    send(&mut debugger, "continue");
    lines.extend(said(&mut debugger, "exited"));
    let errors: Vec<String> = debugger.errors.try_iter().collect();
    debugger.stop();
    (lines, errors)
}

/// A frame that ran its cleanups and gave itself to the call of its new code
/// is done with: a panic of that call goes on to its caller, past the frame,
/// whose `defer` and releases do not run again. Restarted, the old frame runs
/// its `defer` before the new one runs its own.
#[test]
fn a_restarted_frame_that_panics_cleans_up_once() {
    let panics = "    panic(\"the new code panics\")\n";
    let (lines, errors) = changed_while_stopped("live_restart_panics", "    n * 2\n", panics, true);
    let defers = lines.iter().filter(|l| *l == "defer of work 1 of the list").count();
    assert_eq!(defers, 2, "{lines:#?}{errors:#?}");
    // The caller's `recover` stops the new code's panic.
    assert!(lines.iter().any(|l| l == "done true"), "{lines:#?}{errors:#?}");
    assert!(!errors.iter().any(|l| l.contains("fatal")), "{errors:#?}");
}

/// A `defer` of the old frame that panics as it restarts leaves the others to
/// run, and its panic goes on from there: the caller's `recover` gives it,
/// though the new code has no such `defer`.
#[test]
fn a_panic_of_a_defer_of_a_restarted_frame_goes_on() {
    const FAILS: &str = r#"import std.console

fn work(n: Int): Int {
    defer console.println("the other defer")
    defer fails()
    console.println("start {n}")
    n * 2
}

fn fails() {
    panic("of a defer")
}

fn main() {
    let result = recover { work(1) }
    let said = match result {
        ok(_) => "nothing"
        err(stopped) => stopped.message
    }
    console.println("done, {said}")
}
"#;
    let (name, old, new) = ("live_restart_defer_panics", "defer fails()", "defer console.println(\"mended\")");
    let (lines, errors) = changed_at(name, FAILS, 6, (old, new), Some("\"stopped\""));
    assert!(lines.iter().any(|l| l == "the other defer"), "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done, of a defer"), "{lines:#?}{errors:#?}");
}

/// A frame moved to its new code gives the new frame what it owns: a panic
/// there runs the `defer` once, in the new frame, and releases once.
#[test]
fn a_moved_frame_that_panics_cleans_up_once() {
    let panics = "    panic(\"the new code panics\")\n";
    let (lines, errors) = changed_while_stopped("live_move_panics", "    n * 2\n", panics, false);
    let defers = lines.iter().filter(|l| *l == "defer of work 1 of the list").count();
    assert_eq!(defers, 1, "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done true"), "{lines:#?}{errors:#?}");
    assert!(!errors.iter().any(|l| l.contains("fatal")), "{errors:#?}");
}

/// A `recover` in the restarted function is its own call's: it stops the
/// panic of the new code, and the function returns.
#[test]
fn a_recover_in_a_restarted_function_is_its_own() {
    let caught =
        "    let inner = recover { panic(\"inside\") }\n    console.println(\"inner {inner.isErr()}\")\n    n * 2\n";
    let (lines, errors) = changed_while_stopped("live_restart_recovers", "    n * 2\n", caught, true);
    assert!(lines.iter().any(|l| l == "inner true"), "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done false"), "{lines:#?}{errors:#?}");
    let defers = lines.iter().filter(|l| *l == "defer of work 1 of the list").count();
    assert_eq!(defers, 2, "{lines:#?}{errors:#?}");
}

const OWNER: &str = r#"import std.console

fn work(out: Sender[Int], inbox: Receiver[Int]): Bool {
    console.println("start {inbox.isClosed()}")
    _ = out
    console.println("closed {inbox.isClosed()}")
    inbox.isClosed()
}

fn main() {
    let (out, inbox) = channel[Int]()
    let inside = work(out, inbox)
    console.println("done {inside} {inbox.isClosed()}")
}
"#;

/// A frame that restarts gives the parameters it owns to its new call, which
/// lets go of them once.
#[test]
fn a_restarted_frame_gives_its_parameters_on() {
    let (lines, errors) = changed_at("live_restart_owner", OWNER, 5, ("\"closed {", "\"now {"), Some("\"stopped\""));
    let starts = lines.iter().filter(|l| *l == "start false").count();
    assert_eq!(starts, 2, "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "now true"), "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done true true"), "{lines:#?}{errors:#?}");
}

/// One that gave a parameter away has none to run again with: the debugger
/// says so, and the program goes on.
#[test]
fn a_frame_that_gave_its_parameter_away_does_not_restart() {
    let (lines, errors) = changed_at("live_restart_given", OWNER, 6, ("\"done {", "\"end {"), Some("cannot restart"));
    let refused = lines.iter().find(|l| l.contains("cannot restart")).unwrap();
    assert!(refused.contains("gave its parameter `out` away"), "{refused}");
    assert_eq!(lines.iter().filter(|l| *l == "start false").count(), 1, "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "closed true"), "{lines:#?}{errors:#?}");
}

/// One that moves to new code whose parameter is written `_` still holds it,
/// and lets go of it as it ends.
#[test]
fn a_frame_lets_go_of_a_parameter_that_the_new_code_discards() {
    let program = "\
import std.console

fn work(_out: Sender[Int], inbox: Receiver[Int]): Bool {
    console.println(\"start {inbox.isClosed()}\")
    let first = inbox.isClosed()
    console.println(\"then {inbox.isClosed()}\")
    first
}

fn main() {
    let (out, inbox) = channel[Int]()
    let inside = work(out, inbox)
    console.println(\"done {inside} {inbox.isClosed()}\")
}
";
    let edited = ("work(_out: Sender[Int]", "work(_: Sender[Int]");
    let (lines, errors) = changed_at("live_move_discarded", program, 6, edited, None);
    assert!(lines.iter().any(|l| l == "then false"), "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done false true"), "{lines:#?}{errors:#?}");
}

const OFFERS: &str = r#"import std.console

type Own = {
    name: String
    out: Sender[Int]
}

fn feed(lines: Sender[String]) {
    for {
        match console.readLine() {
            some(line) => lines.send(line)
            none => return
        }
    }
}

fn offer(own: Own, full: Sender[Own], lines: Receiver[String]) {
    for {
        select {
            full.send(own) => return
            let read = lines.receive() => match read {
                some(line) => console.println("v1 {line} {own.name}")
                none => break
            }
        }
    }
    console.println("kept {own.name}")
}

fn main() {
    let (full, _nobody) = channel[Own](capacity: 0)
    let (lines, read) = channel[String]()
    spawn detached feed(lines)
    let (out, inbox) = channel[Int]()
    offer(Own { name: "own", out }, full, read)
    console.println("closed {inbox.isClosed()}")
}
"#;

/// A `select` that offers a value which is not `Copy` ends its wait for a
/// reload as any other: nothing was sent, so its statement starts again,
/// with the value in the shape it has now.
#[test]
fn a_select_that_has_not_sent_a_value_starts_again() {
    let dir = dir("live_select_offers");
    let file = dir.join("offers.to");
    std::fs::write(&file, OFFERS).unwrap();
    let mut server = Running::start(&dir, &["run", "offers.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a own");
    edit(&file, "    out: Sender[Int]\n}", "    out: Sender[Int]\n    tag: Int = 7\n}");
    edit(&file, "v1 {line} {own.name}", "v2 {line} {own.name} {own.tag}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "v2 b own 7");
    assert_eq!(server.answer("c"), "v2 c own 7");
    assert_eq!(server.ended(), ["kept own", "closed true"]);
}

/// A frame that gave a `Sender` away moves though what the channel carries has
/// another shape: the `Sender` is itself, and what a reload converts is what
/// the channel holds.
#[test]
fn a_frame_that_gave_a_sender_away_moves_when_what_it_sends_changes() {
    let dir = dir("live_sender_given");
    let file = dir.join("offers.to");
    std::fs::write(&file, OFFERS).unwrap();
    let mut server = Running::start(&dir, &["run", "offers.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a own");
    edit(&file, "    out: Sender[Int]\n}", "    out: Sender[Int]\n    tag: Int = 7\n}");
    edit(&file, "\"closed {", "\"now closed {");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert!(!said.contains("given away"), "{said}");
    assert_eq!(server.ended(), ["kept own", "now closed true"]);
}

/// Nor does one that sent it in a `select`. A closure called once, whose
/// frame never restarts, goes on past a reload with what it has left.
#[test]
fn a_frame_that_sent_its_parameter_in_a_select_does_not_restart() {
    let sends = OWNER.replace(
        "    _ = out\n",
        "    let (carrier, _taken) = channel[Sender[Int]](1)\n    select {\n        carrier.send(out) => {}\n    }\n",
    );
    let edited = ("\"done {", "\"end {");
    let (lines, errors) = changed_at("live_restart_sent", &sends, 9, edited, Some("cannot restart"));
    let refused = lines.iter().find(|l| l.contains("cannot restart")).unwrap();
    assert!(refused.contains("gave its parameter `out` away"), "{refused}{errors:#?}");
    let (lines, errors) = changed_at("live_captured_given", ONCE, 8, ("\"closed {", "\"now {"), None);
    let closed = lines.iter().filter(|l| *l == "closed true" || *l == "now true").count();
    assert_eq!(closed, 1, "{lines:#?}{errors:#?}");
    assert!(lines.iter().any(|l| l == "done true true"), "{lines:#?}{errors:#?}");
}

const ONCE: &str = r#"import std.console

fn main() {
    let (out, inbox) = channel[Int]()
    let once = () {
        console.println("start {inbox.isClosed()}")
        _ = out
        console.println("closed {inbox.isClosed()}")
        inbox.isClosed()
    }
    let inside = once()
    console.println("done {inside} {inbox.isClosed()}")
}
"#;

/// Nor does it move to new code that reads the parameter: it ends in the old
/// one.
#[test]
fn a_frame_stays_where_the_new_code_reads_what_it_gave_away() {
    let program = OWNER.replace(
        "    _ = out\n    console.println(\"closed {inbox.isClosed()}\")\n    inbox.isClosed()\n",
        "    _ = out\n    console.println(\"closed {inbox.isClosed()}\")\n    let last = inbox.isClosed()\n    last\n",
    );
    let edited = (
        "    _ = out\n    console.println(\"closed {inbox.isClosed()}\")\n",
        "    console.println(\"kept\")\n    console.println(\"closed {out.isAbandoned()}\")\n",
    );
    let (lines, errors) = changed_at("live_move_given", &program, 6, edited, None);
    assert!(
        lines.iter().any(|l| l.contains("its parameter `out` may have been given away by then")),
        "{lines:#?}{errors:#?}"
    );
    assert!(lines.iter().any(|l| l == "done true true"), "{lines:#?}{errors:#?}");
}

/// A running frame moves to the new code at its next line, with the values
/// it has; one that needs a value the old code does not have there stays
/// until it reaches a line where it has all it needs.
#[test]
fn running_frames_move_to_the_new_code() {
    let dir = dir("live_moves");
    let file = dir.join("server.to");
    std::fs::write(&file, SERVER).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1 after 1");
    edit(&file, "after {seen}\")", "after {seen}!\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("1 changed (main); frames move to the new code at their next statement"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 1 after 2!");
    edit(&file, "            seen += 1\n", "            seen += 1\n            let tenfold = seen * 10\n");
    edit(&file, "after {seen}!\")", "after {seen} {tenfold}\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(
        done && said
            .contains("a frame of `main` stays on the old code at lines 15–16 of server.to: `tenfold` is new there"),
        "{said}"
    );
    assert_eq!(server.answer("c"), "v1 c 1 after 3 30");
    server.stop();
}

const PASSED: &str = r#"import std.console

type Mode = { fast: Bool }

fn main() {
    let word = "six"
    var speed = 1
    var mode = Mode { fast: true }
    let held = ["kept"]
    let add = (n: Int) { n + 1 }
    for {
        match console.readLine() {
            some(line) => {
                console.println("{line} {word} {speed} {mode.fast} {held.length()} {add(1)}")
            }
            none => break
        }
    }
}
"#;

/// What a frame in a loop that never ends already passed takes effect too,
/// whatever the loop waits for: a binding that is new or written anew runs
/// again, and the loop goes on with it.
#[test]
fn a_loop_takes_the_bindings_it_passed() {
    let dir = dir("live_passed");
    let file = dir.join("loop.to");
    std::fs::write(&file, PASSED).unwrap();
    let mut server = Running::start(&dir, &["run", "loop.to", "--live"]);
    assert_eq!(server.answer("a"), "a six 1 true 1 2");
    // A line above the loop, written anew.
    edit(&file, "let word = \"six\"", "let word = \"seven\"");
    edit(&file, "var speed = 1", "var speed = 100");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`word` at line 6 runs again"), "{said}");
    assert!(said.contains("`speed` at line 7 keeps its value: it is a `var`"), "{said}");
    assert_eq!(server.answer("b"), "b seven 1 true 1 2");
    // A binding that is new, and one that reads what the frame has.
    edit(&file, "    var mode =", "    let limit = 7\n    let more = limit + speed\n    var mode =");
    edit(&file, "{add(1)}\")", "{add(1)} {more}\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("c"), "c seven 1 true 1 2 8");
    // What reads what runs again is made of it: it runs again too.
    edit(&file, "let limit = 7", "let limit = 8");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`more` at line 9 runs again"), "{said}");
    assert_eq!(server.answer("c2"), "c2 seven 1 true 1 2 9");
    // A pattern that is new.
    edit(&file, "    let limit = 8\n", "    let (limit, twice) = (7, 14)\n");
    edit(&file, "{more}\")", "{more} {twice}\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("c3"), "c3 seven 1 true 1 2 8 14");
    // A closure with another capture, and a binding of another type.
    edit(&file, "let add = (n: Int) { n + 1 }", "let add = (n: Int) { n + limit }");
    edit(&file, "var mode = Mode { fast: true }", "var mode = \"quick\"");
    edit(&file, "{mode.fast}", "{mode}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("d"), "d seven 1 quick 1 8 8 14");
    // A binding that goes, and a `defer` the frame never registered.
    edit(&file, "    let held = [\"kept\"]\n", "    defer console.println(\"bye\")\n");
    edit(&file, " {held.length()}", "");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on"), "{said}");
    assert_eq!(server.answer("e"), "e seven 1 quick 8 8 14");
    drop(server.input);
    assert_eq!(server.lines.recv_timeout(Duration::from_secs(60)).unwrap(), "bye");
    let _ = server.child.wait();
}

const UNWINDS: &str = r#"import std.console
import std.ffi
import std.time

extern fn strlen(text: ffi.CString): ffi.CSize

enum Refused { No }

fn less(n: Int): Int {
    if n < 5 { panic("less") }
    n
}

fn named(n: Int): String {
    if n < 5 { panic("less") }
    "a name with the number {n} in it"
}

fn given(n: Int): Int ! Refused {
    if n < 5 { fail Refused.No }
    n
}

fn maybe(n: Int): Int? {
    if n < 5 { none } else { some(n) }
}

fn work(held: String): Int ! Refused {
    let label = "held {held}, longer than what a text holds in place"
    defer console.println("leaves {label.byteLength()}")
    // before
    LOOP
    _ = given(5)?
    label.byteLength()
}

fn main() {
    // A reload links no function of C that the program does not.
    _ = unsafe { strlen("good") }
    MAIN
    console.println("goes on")
}
"#;

/// The loop of `work`, in itself, in a `recover` and in a `within`.
const PLAIN: &str = "for {
        match console.readLine() {
            some(line) => console.println(\"{line} v1\")
            none => break
        }
    }";
const RECOVERS: &str = "let got = recover {
        // inside
        for {
            match console.readLine() {
                some(line) => console.println(\"{line} v1\")
                none => break
            }
        }
        1
    }
    console.println(\"after {got.isErr()}\")";
const WITHIN: &str = "let got = within time.seconds(600) {
        // inside
        for {
            match console.readLine() {
                some(line) => console.println(\"{line} v1\")
                none => break
            }
        }
        1
    }
    console.println(\"after {got.isErr()}\")";
/// `main`, which stops the panic of `work` or does not.
const STOPS: &str = "match recover { work(\"one\") } {
        ok(got) => console.println(\"gives {got.isErr()}\")
        err(why) => console.println(\"stopped: {why.message}\")
    }";
const LETS_BY: &str = "console.println(\"gives {work(\"one\").isErr()}\")";

/// What the program prints once a reload adds `line` at `place`, above the
/// loop where its frame is, and how it ends, with nothing leaked.
fn unwinds_from(name: &str, around: &str, main: &str, place: &str, line: &str) -> (Vec<String>, Option<i32>, String) {
    let dir = dir(&format!("live_entry_{name}"));
    let file = dir.join("work.to");
    let program = UNWINDS.replace("LOOP", around).replace("MAIN", main);
    std::fs::write(&file, program).unwrap();
    let mut server = Running::with(&dir, &["run", "work.to", "--live"], &[("TONDO_RT_CHECK_LEAKS", "1")]);
    assert_eq!(server.answer("a"), "a v1", "{name}");
    edit(&file, place, line);
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{name}: {said}");
    // The frame moves as its line is over. The end of the input is for a program
    // that goes on.
    writeln!(server.input, "b").unwrap();
    drop(server.input);
    assert_eq!(server.lines.recv_timeout(Duration::from_secs(60)).unwrap(), "b v1", "{name}");
    let printed: Vec<String> = server.lines.iter().collect();
    let status = server.child.child.wait().unwrap();
    (printed, status.code(), server.errors.iter().collect::<Vec<_>>().join("\n"))
}

/// A binding that a reload runs again unwinds as it does where it is written:
/// a panic in it lets go of what the frame holds, runs its `defer`s and goes
/// to the `recover` around it. The code went on after it with no value.
#[test]
fn a_binding_that_runs_again_unwinds_from_its_panic() {
    let panics = [
        ("call", "let size = less(3)", "less"),
        ("index", "let third = [1, 2][held.byteLength()]", "index"),
        ("zero", "let size = unsafe { strlen(\"a\\u{0}b\") }", "zero"),
        ("channel", "let (out, inbox) = channel[Int](-1)\n    let closed = inbox.isClosed()", "capacity"),
    ];
    for (name, line, says) in panics {
        let (printed, code, errors) = unwinds_from(name, PLAIN, STOPS, "// before", line);
        assert_eq!((printed.len(), code), (3, Some(0)), "{name}: {printed:?} {errors}");
        assert_eq!(printed[0], "leaves 48", "{name}");
        assert!(printed[1].starts_with("stopped: ") && printed[1].contains(says), "{name}: {printed:?}");
        assert_eq!(printed[2], "goes on", "{name}");
    }
    // The `recover` is the frame's own: it stops what is in it, not what is
    // before it.
    let less = "let size = less(3)";
    let (printed, code, errors) = unwinds_from("inside", RECOVERS, STOPS, "// inside", less);
    assert_eq!(printed, ["after true", "leaves 48", "gives false", "goes on"], "{errors}");
    assert_eq!(code, Some(0), "{errors}");
    let (printed, code, errors) = unwinds_from("outside", RECOVERS, STOPS, "// before", less);
    assert_eq!(printed, ["leaves 48", "stopped: less", "goes on"], "{errors}");
    assert_eq!(code, Some(0), "{errors}");
}

/// With no `recover` the program ends with that panic, once the frame let go
/// of what it holds; and through a `within`, which stops none.
#[test]
fn a_binding_that_runs_again_ends_the_program_with_its_panic() {
    // What reads it does not run: it has no value.
    let named = "let size = named(3).byteLength()";
    for (name, around, place) in
        [("plain", PLAIN, "// before"), ("within", WITHIN, "// inside"), ("before_within", WITHIN, "// before")]
    {
        let (printed, code, errors) = unwinds_from(name, around, LETS_BY, place, named);
        assert_eq!((printed, code), (vec!["leaves 48".to_string()], Some(101)), "{name}: {errors}");
        assert!(errors.contains("panic[P0008]") && errors.contains("less"), "{name}: {errors}");
    }
    let (printed, code, errors) = unwinds_from("within_recover", WITHIN, STOPS, "// inside", named);
    assert_eq!(printed, ["leaves 48", "stopped: less", "goes on"], "{errors}");
    assert_eq!(code, Some(0), "{errors}");
}

/// Under `tondo run --watch` its panic waits there for a fix, and then the
/// frame goes on to its loop with the binding as the fix has it, in `main` as
/// in a function it calls, and with what the reload added beside it.
#[test]
fn a_binding_that_runs_again_holds_its_panic_for_a_fix() {
    let main = format!("defer console.println(\"leaves main\")\n    // here\n    {PLAIN}");
    let size = "let size = named(3).byteLength()";
    let above = format!("{size}\n    defer console.println(\"added {{size}}\")");
    let below = format!("let own = named(8)\n    defer console.println(\"added {{own}}\")\n    {size}");
    // The statement starts again whole, from inside a block of its value.
    let block = "let size = if maybe(9).isSome() {
        let first = named(8)
        first.byteLength() + named(3).byteLength()
    } else { 0 }";
    let turns = "let all = if maybe(9).isSome() {
        var got = [named(8)]
        for _ in 0..2 { got.push(named(3)) }
        got
    } else { [] }";
    let added = ["added a name with the number 8 in it", "leaves 48", "gives false", "goes on"];
    let cases: [(&str, &str, &str, &str, &[&str]); 6] = [
        ("called", LETS_BY, "// before", size, &["leaves 48", "gives false", "goes on"]),
        ("main", &main, "// here", size, &["goes on", "leaves main"]),
        ("above", LETS_BY, "// before", &above, &["added 30", "leaves 48", "gives false", "goes on"]),
        ("below", LETS_BY, "// before", &below, &added),
        ("block", &main, "// here", block, &["goes on", "leaves main"]),
        ("turns", LETS_BY, "// before", turns, &["leaves 48", "gives false", "goes on"]),
    ];
    for (name, main, place, line, ends) in cases {
        let dir = dir(&format!("live_entry_held_{name}"));
        let file = dir.join("work.to");
        std::fs::write(&file, UNWINDS.replace("LOOP", PLAIN).replace("MAIN", main)).unwrap();
        let mut server = Running::start(&dir, &["run", "--watch", "work.to"]);
        assert_eq!(server.answer("a"), "a v1", "{name}");
        let mut told = Vec::new();
        let mut said = |errors: &mpsc::Receiver<String>, what: &str| loop {
            let line = errors.recv_timeout(BUILDING).unwrap_or_else(|e| panic!("{name}: `{what}`: {e}"));
            told.push(line);
            let line = told.last().unwrap();
            if line.contains(what) {
                break;
            }
            assert!(!line.contains("the program ended"), "{name}: {line}");
        };
        edit(&file, place, line);
        said(&server.errors, "tondo: reloaded: ");
        assert_eq!(server.answer("b"), "b v1", "{name}");
        said(&server.errors, "save a fix, and this function starts again");
        edit(&file, "named(3)", "named(7)");
        said(&server.errors, "tondo: reloaded: ");
        assert_eq!(server.answer("c"), "c v1", "{name}");
        drop(server.input);
        let printed: Vec<String> = ends.iter().map(|_| server.lines.recv_timeout(BUILDING).unwrap()).collect();
        assert_eq!(printed, ends, "{name}");
        // What had run before the panic is not said to run again as the fix
        // comes, nor a `var` of a block that was over to keep its value.
        said(&server.errors, "the program ended");
        let of = |text: &str| told.iter().filter(|line| line.contains(text)).count();
        assert_eq!(of("`own` at line"), usize::from(name == "below"), "{name}: {told:?}");
        assert_eq!(of("keeps its value"), 0, "{name}: {told:?}");
    }
}

/// A binding of a block that was over before the loop made nothing that is
/// still there, and does not run again: neither where it ran, as its panic
/// would go to a `recover` that ended, nor where it never did.
#[test]
fn a_binding_of_a_block_that_was_over_does_not_run_again() {
    let over = |block: &str| format!("{block}\n    defer console.println(\"between\")\n    {PLAIN}");
    let stopped = "if held.byteLength() > 0 {
        if held.byteLength() > 1 {
            _ = recover {
                let size = named(9)
                size.byteLength()
            }
        }
    }";
    let never = "if held.byteLength() > 100 {
        let size = named(9)
        _ = [size]
    }";
    for (name, block) in [("stopped", stopped), ("never", never)] {
        for number in [8, 3] {
            let (name, line) = (format!("{name}_{number}"), format!("named({number})"));
            let (printed, code, errors) = unwinds_from(&name, &over(block), STOPS, "named(9)", &line);
            assert_eq!(printed, ["between", "leaves 48", "gives false", "goes on"], "{name}: {errors}");
            assert_eq!(code, Some(0), "{name}: {errors}");
        }
    }
}

/// A `continue` and a `break` in it are those of the loop around its line,
/// not of the one it is above.
#[test]
fn a_binding_that_runs_again_leaves_its_own_loop() {
    let turns = format!(
        "var turns = 0
    for _ in 0..2 {{
        turns += 1
        // inside
        {PLAIN}
    }}
    console.println(\"turns {{turns}}\")"
    );
    for (way, count) in [("continue", 2), ("break", 1)] {
        let line = format!("let size = maybe(turns) ?? {way}");
        let (printed, code, errors) = unwinds_from(way, &turns, STOPS, "// inside", &line);
        let turns = format!("turns {count}");
        assert_eq!(printed, [&turns, "leaves 48", "gives false", "goes on"], "{way}: {errors}");
        assert_eq!(code, Some(0), "{way}: {errors}");
    }
}

/// A `?` in it leaves the function as one written there does.
#[test]
fn a_binding_that_runs_again_leaves_by_its_question_mark() {
    for (name, around) in [("fails", PLAIN), ("fails_within", WITHIN), ("fails_recover", RECOVERS)] {
        let (printed, code, errors) = unwinds_from(name, around, STOPS, "// before", "let size = given(3)?");
        assert_eq!(printed, ["leaves 48", "gives true", "goes on"], "{name}: {errors}");
        assert_eq!(code, Some(0), "{name}: {errors}");
    }
}

const LIMITED: &str = r#"import std.console
import std.tasks

fn noop() {}

fn main() {
    let limit = tasks.limit(1)
    within limit {
        for {
            match console.readLine() {
                some(line) => console.println("{line} v1")
                none => break
            }
        }
    }
}
"#;

/// A binding a frame passed that starts a task within a limit does not run
/// again: the task's wait for a place may end with no task, and the entry
/// that would run it asks nothing after it (11.17). The frame stays on the
/// old code, and says why.
#[test]
fn a_frame_starts_no_task_again_within_a_limit() {
    let dir = dir("live_limited");
    let file = dir.join("loop.to");
    std::fs::write(&file, LIMITED).unwrap();
    let mut server = Running::start(&dir, &["run", "loop.to", "--live"]);
    assert_eq!(server.answer("a"), "a v1");
    edit(&file, "        for {\n", "        let job = spawn noop()\n        for {\n");
    edit(&file, "{line} v1", "{line} v2");
    let (done, said) = reload(&dir, &server.pid());
    let stays = "running `job` at line 9 again may wait, and nothing there sees a wait cut short";
    assert!(done && said.contains(stays), "{said}");
    assert_eq!(server.answer("b"), "b v1");
    drop(server.input);
    let _ = server.child.wait();
}

const LIMITED_CALLS: &str = r#"import std.console
import std.tasks

fn noop() {}

fn launch(): Join[Unit] {
    spawn noop()
}

fn main() {
    let limit = tasks.limit(1)
    let start = launch
    within limit {
        for {
            match console.readLine() {
                some(line) => console.println("{line} v1")
                none => break
            }
        }
    }
    start().wait()
}
"#;

/// The same through a call: a binding that calls a function that starts
/// the task, or a function value, which may, does not run again either.
#[test]
fn a_frame_starts_no_task_again_through_a_call() {
    let dir = dir("live_limited_calls");
    let file = dir.join("loop.to");
    std::fs::write(&file, LIMITED_CALLS).unwrap();
    let mut server = Running::start(&dir, &["run", "loop.to", "--live"]);
    assert_eq!(server.answer("a"), "a v1");
    edit(&file, "        for {\n", "        let job = launch()\n        let other = start()\n        for {\n");
    edit(&file, "{line} v1", "{line} v2");
    let (done, said) = reload(&dir, &server.pid());
    for stays in [
        "running `job` at line 14 again may wait, and nothing there sees a wait cut short",
        "running `other` at line 15 again may wait, and nothing there sees a wait cut short",
    ] {
        assert!(done && said.contains(stays), "{stays}\n{said}");
    }
    assert_eq!(server.answer("b"), "b v1");
    drop(server.input);
    let status = server.child.wait().unwrap();
    assert!(status.success(), "{status}");
}

const LIMIT_REMOVED: &str = r#"import std.console
import std.tasks

fn work(i: Int) {
    console.println("work {i}")
}

fn launch(i: Int) {
    (spawn work(i)).wait()
}

fn hold(gate: Receiver[Unit]) {
    _ = gate.receive()
}

fn readGate(entered: Sender[Unit], input: Receiver[Int]): Int {
    entered.send(())
    input.receive() ?? 0
}

fn parent(limit: tasks.Limit, gate: Receiver[Unit], entered: Sender[Unit], input: Receiver[Int], done: Sender[Unit]) {
    defer {
        done.send(())
    }
    within limit {
        let h = spawn hold(gate)
        launch(readGate(entered, input))
        h.wait()
    }
    console.println("parent went on")
}

fn main() {
    let limit = tasks.limit(1)
    let (release, gate) = channel[Unit](1)
    let (entered, inside) = channel[Unit](1)
    let (send, input) = channel[Int](1)
    let (done, ended) = channel[Unit](1)
    let p = spawn parent(limit, gate, entered, input, done)
    _ = inside.receive()
    console.println("entered")
    _ = console.readLine()
    send.send(0)
    console.println("sent")
    _ = console.readLine()
    p.cancel()
    release.close()
    _ = ended.receive()
    console.println("stopped")
}
"#;

/// A patch that takes out the program's only `within limit` leaves an old
/// frame inside it. The new code that frame calls starts a task, which
/// waits for a place of that limit, and the frame is cancelled there: the
/// spawn gives no task, and the new code, which a live build lowers as if
/// any caller could have entered a limit, stops without touching a join.
#[test]
fn a_patch_that_takes_out_a_limit_keeps_its_old_frames_safe() {
    let dir = dir("live_limit_removed");
    let file = dir.join("loop.to");
    std::fs::write(&file, LIMIT_REMOVED).unwrap();
    let mut server = Running::start(&dir, &["run", "loop.to", "--live"]);
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "entered");
    edit(
        &file,
        "    within limit {\n        let h = spawn hold(gate)\n        launch(readGate(entered, input))\n        h.wait()\n    }\n",
        "    let h = spawn hold(gate)\n    launch(readGate(entered, input))\n    h.wait()\n",
    );
    edit(&file, "(spawn work(i)).wait()", "(spawn work(i + 1)).wait()");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("go"), "sent");
    // The old frame calls the new `launch`, whose task waits for the place
    // that `hold` keeps.
    common::until("a task waiting for a place of the limit", || {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["blocked", &server.pid()])
            .current_dir(&dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains("a place of a tasks.limit(1), all taken").then_some(())
    });
    assert_eq!(server.answer("cancel"), "stopped");
    drop(server.input);
    let status = server.child.wait().unwrap();
    let errors: Vec<String> = server.errors.try_iter().collect();
    assert!(status.success(), "{status}: {errors:?}");
}

const PANICS: &str = r#"import std.console

fn share(total: Int, by: Int): Int {
    total / by
}

fn main() {
    var seen = 0
    for {
        match console.readLine() {
            some(line) => {
                seen += 1
                let by = Int.parse(line) ?? 1
                console.println("{seen} {share(100, by)}")
            }
            none => break
        }
    }
}
"#;

/// Under `--watch` a panic waits for a fix, and the function starts again with
/// all its caller has: the program does not lose its state.
#[test]
fn a_panic_waits_for_a_fix() {
    let dir = dir("live_panic");
    let file = dir.join("panics.to");
    std::fs::write(&file, PANICS).unwrap();
    let mut server = Running::start(&dir, &["run", "panics.to", "--watch"]);
    assert_eq!(server.answer("5"), "1 20");
    assert_eq!(server.answer("4"), "2 25");
    writeln!(server.input, "0").unwrap();
    server.input.flush().unwrap();
    let waits = (0..200)
        .find_map(|_| server.errors.recv_timeout(Duration::from_secs(1)).ok().filter(|l| l.contains("waits here")));
    assert!(waits.is_some(), "the task did not wait");
    // What it was doing can be asked before fixing it. `tondo run --watch`
    // runs the program as a child.
    let program = common::command("pgrep").args(["-P", &server.pid()]).output().unwrap();
    let program = String::from_utf8_lossy(&program.stdout).trim().to_string();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let asked = |args: &[&str]| common::command(tondo).args(args).current_dir(&dir).output().unwrap();
    let told = asked(&["eval", &program, "total + by"]);
    assert_eq!(String::from_utf8_lossy(&told.stdout), "100\n", "{told:?}");
    let told = asked(&["values", &program, "panics.to", "--for", "0", "--json"]);
    let found: serde_json::Value = serde_json::from_slice(&told.stdout).unwrap();
    assert_eq!(found["held"][0]["at"], "panics.to:4 in share", "{found}");
    assert!(found["held"][0]["message"].as_str().unwrap().contains("P0003"), "{found}");
    // One that does not compile leaves the fix as it was: what starts again.
    let told = asked(&["eval", &program, "total +"]);
    assert!(!told.status.success(), "{told:?}");
    // The fix is above the line that panicked.
    edit(&file, "    total / by\n", "    if by == 0 {\n        return 0\n    }\n    total / by\n");
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "3 0");
    assert_eq!(server.answer("2"), "4 50");
    server.stop();
}

/// The fix of a panic that waits may come with another tool's patch, which
/// starts nothing again, as an `eval`'s: the reload after it, which changes
/// nothing, starts the statement again in the fixed code. The fix is in the
/// caller, whose frame moves to it: what it calls is the newest in any case.
#[test]
fn a_panic_waits_for_a_fix_that_an_eval_brought() {
    let dir = dir("live_panic_eval");
    let file = dir.join("panics.to");
    std::fs::write(&file, PANICS).unwrap();
    let mut server = Running::with(&dir, &["run", "panics.to", "--live"], &[("TONDO_LIVE_HOLD", "1")]);
    writeln!(server.input, "0").unwrap();
    server.input.flush().unwrap();
    let held = std::iter::from_fn(|| server.errors.recv_timeout(BUILDING).ok()).any(|line| line.contains("waits here"));
    assert!(held, "the task did not wait");
    edit(&file, "share(100, by)", "share(100, by + 4)");
    let told = common::command(env!("CARGO_BIN_EXE_tondo")).args(["eval", &server.pid(), "1 + 1"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&told.stdout), "2\n", "{told:?}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("no function changed") && said.contains("starts its statement again"), "{said}");
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "1 25");
    server.stop();
}

const BELOW_C: &str = r#"import std.console
import std.ffi

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

fn order(a: Int, b: Int): ffi.CInt {
    if a == 1 or b == 1 {
        panic("no order below")
    }
    if a < b { -1 } else { 1 }
}

unsafe fn compares(left: Pointer[ffi.Void], right: Pointer[ffi.Void]): ffi.CInt {
    let (a, b) = (left.cast[Int]().read(), right.cast[Int]().read())
    console.println("asked")
    assert(a != 2 and b != 2)
    order(a, b)
}

fn main() {
    let values = unsafe { ffi.allocate[Int](2) }
    unsafe {
        values.write(2)
        values.offset(1).write(1)
        qsort(values, 2u64, 8u64, compares)
        console.println("sorted {values.read()} {values.offset(1).read()}")
    }
}
"#;

/// A panic in a function that C called waits for a fix too, and what starts
/// again is on this side of C: the function's own statement, or the one that
/// called the function that panicked. C asks once, and has a true answer.
#[test]
fn a_panic_below_c_waits_for_a_fix() {
    let dir = dir("live_below_c");
    let file = dir.join("below.to");
    std::fs::write(&file, BELOW_C).unwrap();
    let server = Running::start(&dir, &["run", "below.to", "--watch"]);
    let waits = |server: &Running| {
        (0..600)
            .find_map(|_| server.errors.recv_timeout(Duration::from_secs(1)).ok().filter(|l| l.contains("waits here")))
    };
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "asked");
    assert!(waits(&server).is_some(), "the function that C called did not wait");
    edit(&file, "a != 2 and b != 2", "a != b");
    assert!(waits(&server).is_some(), "the function it called did not wait");
    edit(&file, "a == 1 or b == 1", "a == b");
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "sorted 1 2");
    server.stop();
}

const LETS_GO_BELOW_C: &str = r#"import std.console
import std.ffi
import std.sync

extern fn bsearch(
    key: Pointer[ffi.Void],
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
): Pointer[ffi.Void]?

type Asked = {
    began: sync.Barrier
    panicked: sync.Barrier
    gate: sync.Barrier
}

fn fails(began: sync.Barrier) {
    _ = began.wait()
    panic("the other task")
}

fn watches(other: Join[Unit], panicked: sync.Barrier) {
    _ = recover { other.wait() }
    _ = panicked.wait()
}

fn meets(barrier: sync.Barrier) {
    _ = barrier.wait()
}

fn letsGo(barrier: sync.Barrier) {
    let _job = spawn meets(barrier)
}

unsafe fn called(key: Pointer[ffi.Void], _element: Pointer[ffi.Void]): ffi.CInt {
    let asked = ffi.fromContext[Asked](key)
    _ = asked.began.wait()
    letsGo(asked.panicked)
    letsGo(asked.gate)
    console.println("the function ends")
    0
}

fn trial(gate: sync.Barrier): String {
    let asked = Asked { began: sync.Barrier(2), panicked: sync.Barrier(2), gate }
    let result =
        recover {
            let other = spawn fails(asked.began)
            spawn detached watches(other, asked.panicked)
            unsafe {
                let key = ffi.context(asked)
                defer ffi.freeContext[Asked](key)
                let element = ffi.allocate[Int](1)
                defer ffi.free(element)
                _ = bsearch(key, element, 1u64, 8u64, called)
            }
        }
    match result {
        ok(_) => "nobody panicked"
        err(p) => "recovered {p.message}"
    }
}

fn main() {
    let gate = sync.Barrier(2)
    let job = spawn trial(gate)
    for {
        let line = console.readLine() ?? break
        console.println(line)
    }
    _ = gate.wait()
    console.println(job.wait())
}
"#;

/// A reload that ends the wait of a function that C called, for a task that it
/// lets go of, leaves nothing for what comes after to take for the panic that
/// waits until C has returned: the wait is made again, and the function ends.
#[test]
fn a_reload_ends_no_letting_go_below_c() {
    let dir = dir("live_lets_go_below_c");
    std::fs::write(dir.join("below.to"), LETS_GO_BELOW_C).unwrap();
    let mut server = Running::with(&dir, &["run", "below.to", "--live"], &WORKERS);
    assert_eq!(server.answer("a"), "a");
    let mut tool = Tool::of(&server);
    // Where it waits, by its line: the first letting go ends once the panic is
    // there.
    let waits = |tool: &mut Tool| {
        common::until("the wait for the second task let go of", || {
            let report = tool.ask("barrier");
            assert_eq!(tool.ask("release")["released"], true);
            let tasks = report["tasks"].as_array().unwrap_or_else(|| panic!("{report}"));
            let line = LETS_GO_BELOW_C.lines().position(|line| line == "    letsGo(asked.gate)").unwrap() + 1;
            let here = |task: &&serde_json::Value| {
                let frames = task["frames"].as_array().map_or(&[][..], Vec::as_slice);
                task["state"] == "waits" && frames.iter().any(|frame| frame["line"] == line)
            };
            tasks.iter().find(here).map(|task| task["id"].clone())
        })
    };
    let id = waits(&mut tool);
    assert!(tool.ask(&format!("again {id}"))["tasks"].is_array());
    assert_eq!(waits(&mut tool), id);
    drop(tool);
    assert_eq!(server.ended(), ["the function ends", "recovered the other task"]);
}

const WAYS_OUT: &str = r#"import std.console

fn sum(values: Array[Int], more: Int): Int { values.length() + more }

fn fails(n: Int): Int ! String {
    if n > 2 {
        fail "over {n}"
    }
    n
}

fn held(way: String, n: Int): String {
    let text = "{way} holds {n}"
    console.println(text)
    text
}

fn small(text: String): Int? {
    if text.length() < 3 { 1 } else { none }
}

fn question(n: Int): Int ! String {
    sum([n, n + 1], {
        defer { panic("in question") }
        let text = held("question", n)
        fails(n + text.length())?
    })
}

fn returns(n: Int): Int {
    sum([n, n + 1], {
        defer { panic("in returns") }
        let text = held("returns", n)
        small(text) ?? return text.length()
    })
}

fn breaks(n: Int): Int {
    var turns = 0
    for i in 0..n {
        defer { panic("in breaks") }
        let text = held("breaks", i)
        turns += small(text) ?? break
    }
    turns
}

fn continues(n: Int): Int {
    var turns = 0
    for i in 0..n {
        defer { panic("in continues") }
        let text = held("continues", i)
        turns += small(text) ?? continue
    }
    turns
}

fn ends(n: Int): Int {
    sum([n, n + 1], {
        defer { panic("in ends") }
        let text = held("ends", n)
        text.length()
    })
}

fn second(n: Int): Int ! String {
    sum([n, n + 1], {
        defer { panic("in second") }
        let text = held("second", n)
        defer { console.println("the first to run, with {text}") }
        fails(n + text.length())?
    })
}

fn within(n: Int): Int ! String {
    let before = held("before", n)
    let got = {
        let around = held("around", n)
        let inner = {
            defer { panic("in within") }
            let text = held("within", n)
            fails(text.length())?
        }
        inner + around.length()
    }
    got + before.length()
}

fn stops() {
    panic("in called")
}

fn called(n: Int): Int ! String {
    sum([n, n + 1], {
        defer stops()
        let text = held("called", n)
        fails(n + text.length())?
    })
}

fn main() {
    console.println("question {question(1)}")
    console.println("returns {returns(1)}")
    console.println("breaks {breaks(2)}")
    console.println("continues {continues(2)}")
    console.println("ends {ends(1)}")
    console.println("second {second(1)}")
    console.println("within {within(1)}")
    console.println("called {called(1)}")
}
"#;

/// A `defer` that panics on the way out of a block waits for its fix, and then
/// the innermost statement that has all it started with starts again: not the
/// one that left the block, as what the block bound before it is gone. Each
/// way out lets go once of what the block held.
#[test]
fn a_defer_that_panics_on_the_way_out_starts_again_what_is_whole() {
    let dir = dir("live_ways_out");
    let file = dir.join("ways.to");
    std::fs::write(&file, WAYS_OUT).unwrap();
    let checks = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
    let server = Running::with(&dir, &["run", "ways.to", "--watch"], &checks);
    let said = |until: &str| {
        let lines = std::iter::from_fn(|| server.errors.recv_timeout(BUILDING).ok());
        let mut lines = lines.inspect(|line| assert!(!line.contains("fatal"), "{line}"));
        lines.find(|line| line.contains(until)).unwrap_or_else(|| panic!("it never said {until}"))
    };
    let ways: [(&str, &[&str]); 8] = [
        ("question", &["question holds 1", "question holds 1", "mended question", "question err(over 17)"]),
        ("returns", &["returns holds 1", "returns holds 1", "mended returns", "returns 15"]),
        ("breaks", &["breaks holds 0", "breaks holds 0", "mended breaks", "breaks 0"]),
        (
            "continues",
            &[
                "continues holds 0",
                "continues holds 0",
                "mended continues",
                "continues holds 1",
                "mended continues",
                "continues 0",
            ],
        ),
        ("ends", &["ends holds 1", "ends holds 1", "mended ends", "ends 14"]),
        (
            "second",
            &[
                "second holds 1",
                "the first to run, with second holds 1",
                "second holds 1",
                "the first to run, with second holds 1",
                "mended second",
                "second err(over 15)",
            ],
        ),
        // The statement around the block starts again, and none before it.
        (
            "within",
            &[
                "before holds 1",
                "around holds 1",
                "within holds 1",
                "within holds 1",
                "mended within",
                "within err(over 14)",
            ],
        ),
        // The panic of a function that the `defer` calls is the `defer`'s to
        // start again, where all is whole.
        ("called", &["called holds 1", "mended called", "called err(over 15)"]),
    ];
    for (way, expected) in ways {
        said("waits here");
        edit(&file, &format!("panic(\"in {way}\")"), &format!("console.println(\"mended {way}\")"));
        for line in expected {
            assert_eq!(server.lines.recv_timeout(BUILDING).expect("a line"), *line, "of `{way}`");
        }
    }
    assert!(said("the program ended").contains("exit status: 0"));
    server.stop();
}

const TWO_DEFERS: &str = r#"import std.console

fn text(n: Int): String {
    "a text of {n} that is long enough for the heap"
}

fn work(n: Int) {
    console.println("work {n}")
    if n > 0 {
        defer { panic("in one") }
        let first = text(n)
        defer { panic("in two") }
        let second = "{first} and more"
        console.println("holds {second.byteLength()}")
    }
    console.println("after")
}

fn main() {
    work(3)
}
"#;

/// Two `defer`s of a block that panic wait each for a fix of its own: the
/// other's panic, as the statement is about to start again, too. The
/// statement then starts with nothing unwinding, and nothing is leaked.
#[test]
fn two_defers_that_panic_wait_each_for_its_fix() {
    let dir = dir("live_two_defers");
    let file = dir.join("two.to");
    std::fs::write(&file, TWO_DEFERS).unwrap();
    let checks = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
    let server = Running::with(&dir, &["run", "two.to", "--watch"], &checks);
    let mut told = Vec::new();
    let mut said = |until: &str| loop {
        let line = server.errors.recv_timeout(BUILDING);
        told.push(line.unwrap_or_else(|_| panic!("it never said {until}: {told:?}")));
        if told.last().unwrap().contains(until) {
            break;
        }
        assert!(!told.last().unwrap().contains("the program ended"), "{until}: {told:?}");
    };
    for defer in ["two", "one"] {
        said(&format!("in {defer}"));
        said("waits here");
        edit(&file, &format!("panic(\"in {defer}\")"), &format!("console.println(\"mended {defer}\")"));
    }
    said("the program ended");
    for line in ["work 3", "holds 53", "holds 53", "mended two", "mended one", "after"] {
        assert_eq!(server.lines.recv_timeout(BUILDING).expect("a line"), line, "{told:?}");
    }
    assert!(told.last().unwrap().contains("exit status: 0"), "{told:?}");
    assert!(!told.iter().any(|line| line.contains("leaked")), "{told:?}");
}

/// The deadline of a `within` that passes is no panic to fix: the task goes on
/// to its `within`, and does not wait at the statement whose wait it ended.
#[test]
fn a_deadline_waits_for_no_fix() {
    let dir = dir("live_late");
    let late = r#"import std.console
import std.time

fn main() {
    let (out, inbox) = channel[Int]()
    let late = within time.milliseconds(1) {
        select {
            inbox.receive() => "received"
        }
    }
    console.println("{late}")
    out.close()
}
"#;
    std::fs::write(dir.join("late.to"), late).unwrap();
    let server = Running::with(&dir, &["run", "late.to", "--live"], &[("TONDO_LIVE_HOLD", "1")]);
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "err(timed out after 1ms)");
    let said: Vec<String> = server.errors.iter().collect();
    assert!(said.is_empty(), "{said:#?}");
}

/// A fix that panics again waits for a fix again: the call that starts the
/// function anew holds its own panic, as the first did, and a good fix then
/// goes on with the state the program had.
#[test]
fn a_fix_that_panics_again_waits_again() {
    let dir = dir("live_panic_again");
    let file = dir.join("panics.to");
    std::fs::write(&file, PANICS).unwrap();
    let mut server = Running::start(&dir, &["run", "panics.to", "--watch"]);
    assert_eq!(server.answer("5"), "1 20");
    writeln!(server.input, "0").unwrap();
    server.input.flush().unwrap();
    let waits = |server: &Running| {
        (0..600)
            .find_map(|_| server.errors.recv_timeout(Duration::from_secs(1)).ok().filter(|l| l.contains("waits here")))
    };
    assert!(waits(&server).is_some(), "the task did not wait");
    // A fix that still panics, for another reason.
    edit(&file, "    total / by\n", "    if by == 0 {\n        panic(\"still zero\")\n    }\n    total / by\n");
    assert!(waits(&server).is_some(), "the task did not wait again");
    edit(&file, "        panic(\"still zero\")\n", "        return 0\n");
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "2 0");
    assert_eq!(server.answer("4"), "3 25");
    server.stop();
}

const HELD_ASSERT: &str = r##"import std.console

fn label(n: Int): String {
    "the line of number {n}"
}

fn shown(n: Int): String {
    if n == 3 {
        panic("cannot show {n}")
    }
    "#{n}"
}

fn valid(n: Int): Bool {
    n != 3
}

fn main() {
    var seen = 0
    for {
        match console.readLine() {
            some(line) => {
                let n = Int.parse(line) ?? 0
                assert(valid(n), "{label(n)}: {shown(n)}")
                seen += 1
                console.println("{seen} ok {n}")
            }
            none => break
        }
    }
}
"##;

/// A panic held while an `assert`'s message is made lets go of what the
/// statement made, and zeroes it: the statement started again by the fix
/// passes, and its way that passes releases the message's values, which
/// must hold nothing by then.
#[test]
fn a_panic_held_in_an_assert_s_message_releases_it_once() {
    let dir = dir("live_held_assert");
    let file = dir.join("asserts.to");
    std::fs::write(&file, HELD_ASSERT).unwrap();
    let mut server = Running::start(&dir, &["run", "asserts.to", "--watch"]);
    assert_eq!(server.answer("1"), "1 ok 1");
    writeln!(server.input, "3").unwrap();
    server.input.flush().unwrap();
    let waits = (0..600)
        .find_map(|_| server.errors.recv_timeout(Duration::from_secs(1)).ok().filter(|l| l.contains("waits here")));
    assert!(waits.is_some(), "the task did not wait");
    let fixed = HELD_ASSERT
        .replace("    if n == 3 {\n        panic(\"cannot show {n}\")\n    }\n", "")
        .replace("    n != 3\n", "    true\n");
    save(&file, &fixed);
    assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), "2 ok 3");
    assert_eq!(server.answer("4"), "3 ok 4");
    let errors: Vec<String> = server.errors.try_iter().collect();
    assert!(!errors.iter().any(|l| l.contains("fatal")), "{errors:#?}");
    server.stop();
}

/// An expression in a running program: on the code as it is, with nothing
/// stopped; a panic there is the expression's.
#[test]
fn an_expression_runs_in_a_running_program() {
    let dir = dir("live_eval");
    let file = dir.join("panics.to");
    std::fs::write(&file, PANICS).unwrap();
    let mut server = Running::start(&dir, &["run", "panics.to", "--live"]);
    assert_eq!(server.answer("5"), "1 20");
    let eval = |expression: &str| {
        let args = ["eval", &server.pid(), expression];
        common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap()
    };
    let told = eval("share(100, 4) + 1");
    assert_eq!(String::from_utf8_lossy(&told.stdout), "26\n", "{}", String::from_utf8_lossy(&told.stderr));
    let told = eval("share(1, 0)");
    assert!(!told.status.success() && String::from_utf8_lossy(&told.stderr).contains("P0003"), "{told:?}");
    let told = eval("nothing(1)");
    assert!(String::from_utf8_lossy(&told.stderr).contains("unknown name `nothing`"), "{told:?}");
    // A change, tried at once.
    edit(&file, "    total / by\n", "    total / by + 1000\n");
    let told = eval("share(100, 4)");
    assert_eq!(String::from_utf8_lossy(&told.stdout), "1025\n", "{told:?}");
    assert_eq!(server.answer("4"), "2 1025");
    server.stop();
}

/// Where the manifests of live builds are.
fn live_cache() -> PathBuf {
    common::cache().join("tondo").join("live")
}

/// The manifest a patch left a process of a program of this directory.
fn manifest(dir: &Path, pid: &str) -> PathBuf {
    let mark = format!("-{pid}");
    let ours = |path: &PathBuf| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|m| m["dir"].as_str() == dir.to_str())
    };
    let left = std::fs::read_dir(live_cache()).unwrap().filter_map(|entry| entry.ok()).map(|entry| entry.path());
    let mut left: Vec<PathBuf> = left.filter(|path| path.to_string_lossy().contains(&mark) && ours(path)).collect();
    left.sort_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
    left.pop().unwrap_or_else(|| panic!("no manifest of {mark} in {}", live_cache().display()))
}

/// A process of a live build reads the manifest of its own patches, never
/// one that an earlier process of the build left under the same pid, as the
/// first processes of every container have: the manifest an eval in one
/// process left is put under the pid of the next, with a directory that is
/// not there to read the program from, and an eval in the next still runs.
#[test]
fn a_manifest_left_under_its_pid_by_another_process_is_not_read() {
    let dir = dir("live_stale_manifest");
    std::fs::write(dir.join("panics.to"), PANICS).unwrap();
    let eval = |pid: &str, expression: &str| {
        let args = ["eval", pid, expression];
        common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap()
    };
    let mut first = Running::start(&dir, &["run", "panics.to", "--live"]);
    assert_eq!(first.answer("5"), "1 20");
    let told = eval(&first.pid(), "share(100, 4) + 1");
    assert_eq!(String::from_utf8_lossy(&told.stdout), "26\n", "{told:?}");
    // The manifest of the first process's patches: `<build>-<pid>`, and
    // what else names it, of this program's directory.
    let live = live_cache();
    let mark = format!("-{}", first.pid());
    let left = manifest(&dir, &first.pid());
    let stem = left.file_stem().unwrap().to_string_lossy().into_owned();
    let (build, after) = stem.split_once(&mark).unwrap();
    first.stop();
    let mut second = Running::start(&dir, &["run", "panics.to", "--live"]);
    assert_eq!(second.answer("5"), "1 20");
    let mut manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&left).unwrap()).unwrap();
    manifest["dir"] = serde_json::json!(dir.join("gone"));
    let planted = [format!("{build}-{}{after}.json", second.pid()), format!("{build}-{}.json", second.pid())];
    for name in &planted {
        std::fs::write(live.join(name), manifest.to_string()).unwrap();
    }
    let told = eval(&second.pid(), "share(100, 4) + 2");
    for name in &planted {
        let _ = std::fs::remove_file(live.join(name));
    }
    assert_eq!(String::from_utf8_lossy(&told.stdout), "27\n", "{told:?}");
    second.stop();
}

/// What each line left, while the program runs and nothing stops.
#[test]
fn the_lines_of_a_running_program_say_what_they_left() {
    let dir = dir("live_values");
    let program = "import std.console\nimport std.time\n\nfn main() {\n    var round = 0\n    for round < 100000 {\n        \
        round += 1\n        let doubled = round * 2\n        console.println(\"{doubled}\")\n        \
        time.sleep(time.milliseconds(5))\n    }\n}\n";
    std::fs::write(dir.join("counts.to"), program).unwrap();
    let server = Running::start(&dir, &["run", "counts.to", "--live"]);
    assert!(server.lines.recv_timeout(BUILDING).is_ok());
    let args = ["values", &server.pid(), "counts.to", "--json"];
    let told = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
    let found: serde_json::Value = serde_json::from_slice(&told.stdout).unwrap();
    let line = &found["values"]["8"];
    let value = |name: &str| {
        let bindings = line.as_array().unwrap_or_else(|| panic!("{found}"));
        let binding = bindings.iter().find(|b| b["name"] == name).unwrap_or_else(|| panic!("{found}"));
        binding["value"].as_str().unwrap().parse::<i64>().unwrap()
    };
    assert_eq!(value("doubled"), value("round") * 2, "{found}");
    // The last line of a function has no next: what it started with.
    assert!(found["values"]["10"].is_array(), "{found}");
    // An expression that goes on says so each time, compiled once.
    let mut each = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["eval", &server.pid(), "1 + 1", "--every", "0.05"])
        .current_dir(&dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(each.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "2");
    assert_eq!(lines.next().unwrap().unwrap(), "2");
    let _ = each.kill();
    let _ = each.wait();
    // So many times, and it ends.
    let counted = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["eval", &server.pid(), "1 + 1", "--every", "0.01", "--count", "3"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&counted.stdout), "2\n2\n2\n");
    server.stop();
}

const CLOSURE: &str = r#"import std.console

let serve = () {
    var count = 0
    for {
        match console.readLine() {
            some(line) => {
                count += 1
                console.println("v1 {line} {count}")
            }
            none => break
        }
    }
}
serve()
"#;

#[test]
fn a_closure_s_frame_moves() {
    let dir = dir("live_closure_moves");
    let file = dir.join("closure.to");
    std::fs::write(&file, CLOSURE).unwrap();
    let mut server = Running::start(&dir, &["run", "closure.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "\"v1 {line} {count}\"", "\"v2 {line} {count * 100}\"");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("1 changed (closure in main)"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 200");
    server.stop();
}

const COUNTING: &str = r#"import std.console

var total = 0
for i in 0..4 {
    total += i
    console.println("{i} total {total}")
}
"#;

/// Stopped under the debugger, a frame goes on in the new code, and the
/// stack shows it once.
#[test]
fn a_stopped_frame_goes_on_in_the_new_code() {
    let dir = dir("live_stopped_moves");
    let file = dir.join("count.to");
    std::fs::write(&file, COUNTING).unwrap();
    let mut debugger = Running::start(&dir, &["debug", "--live", "--json", "count.to"]);
    let said = |debugger: &mut Running, until: &str| -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = debugger.lines.recv_timeout(BUILDING).expect("the debugger's answer");
            let done = line.contains(until);
            lines.push(line);
            if done {
                return lines;
            }
        }
    };
    let send = |debugger: &mut Running, command: &str| {
        writeln!(debugger.input, "{command}").unwrap();
        debugger.input.flush().unwrap();
    };
    said(&mut debugger, "\"start\"");
    send(&mut debugger, "break count.to:6");
    said(&mut debugger, "breakpoint");
    send(&mut debugger, "continue");
    said(&mut debugger, "\"stopped\"");
    send(&mut debugger, "continue");
    let first = said(&mut debugger, "\"stopped\"");
    assert!(first.iter().any(|l| l == "0 total 0"), "{first:?}");
    edit(&file, "\"{i} total {total}\"", "\"{i} sum {total * 100}\"");
    send(&mut debugger, "reload");
    let reloaded = said(&mut debugger, "reloaded");
    assert!(reloaded.last().unwrap().contains("\"changed\":[\"main\"]"), "{reloaded:?}");
    send(&mut debugger, "continue");
    let next = said(&mut debugger, "\"stopped\"");
    assert!(next.iter().any(|l| l == "1 sum 100"), "{next:?}");
    send(&mut debugger, "stack");
    let stack = said(&mut debugger, "\"stack\"");
    assert_eq!(stack.last().unwrap(), "{\"stack\":[\"count.to:6 in main\"]}");
    send(&mut debugger, "delete 1");
    said(&mut debugger, "deleted");
    send(&mut debugger, "continue");
    let rest = said(&mut debugger, "exited");
    assert!(rest.iter().any(|l| l == "2 sum 300") && rest.iter().any(|l| l == "3 sum 600"), "{rest:?}");
    debugger.stop();
}

const SERVE: &str = r#"import std.console

type Config = { prefix: String }

fn serve(config: Config) {
    var seen = 0
    for {
        match console.readLine() {
            some(line) => {
                seen += 1
                console.println("{config.prefix} {line} {seen}")
            }
            none => break
        }
    }
}

serve(Config { prefix: "v1" })
"#;

/// A frame of a function whose parameters' type changes shape moves to the
/// function it is now, with its parameters converted, even several reloads
/// later.
#[test]
fn a_frame_moves_with_its_parameters_converted() {
    let dir = dir("live_serve");
    let file = dir.join("serve.to");
    std::fs::write(&file, SERVE).unwrap();
    let mut server = Running::start(&dir, &["run", "serve.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "type Config = { prefix: String }", "type Config = { prefix: String, suffix: String }");
    edit(&file, "{seen}\")", "{seen}[{config.suffix}]\")");
    edit(&file, "Config { prefix: \"v1\" }", "Config { prefix: \"v1\", suffix: \"s\" }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("2 changed (main, serve)") && said.contains("`Config.suffix` is new"), "{said}");
    edit(&file, "[{config.suffix}]", "<{config.suffix}>");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("finish on the old code"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 2<>");
    server.stop();
}

/// A number converts as `T(x)` does: always when the new type holds every
/// value of the old, and otherwise when the value fits.
#[test]
fn numbers_convert() {
    let dir = dir("live_numbers");
    let file = dir.join("holder.to");
    std::fs::write(&file, HOLDER).unwrap();
    let mut server = Running::start(&dir, &["run", "holder.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1");
    edit(&file, "count: Int }", "count: Float }");
    edit(&file, "count: 0 }", "count: 0.0 }");
    edit(&file, "state.count + 1 }", "state.count + 0.5 }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.count` is `Float` now: values alive convert"), "{said}");
    assert_eq!(server.answer("b"), "b 1.5");
    assert_eq!(server.answer("c"), "c 2.0");
    edit(&file, "count: Float }", "count: Int8 }");
    edit(&file, "count: 0.0 }", "count: 0 }");
    edit(&file, "state.count + 0.5 }", "state.count + 1 }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.count` is `Int8` now: values alive convert when they fit"), "{said}");
    assert_eq!(server.answer("d"), "d 3");
    server.stop();
}

const CLOSURE_STATE: &str = r#"import std.console

type Config = { prefix: String }

let config = Config { prefix: "v1" }
let serve = () {
    var seen = 0
    for {
        match console.readLine() {
            some(line) => {
                seen += 1
                console.println("{config.prefix} {line} {seen}")
            }
            none => break
        }
    }
}
serve()
"#;

/// A closure's frame moves when its function's closures are numbered
/// otherwise, and when what it captures changes shape.
#[test]
fn a_closure_s_frame_moves_when_its_identity_changes() {
    let dir = dir("live_closure_identity");
    let file = dir.join("serve.to");
    std::fs::write(&file, CLOSURE_STATE).unwrap();
    let mut server = Running::start(&dir, &["run", "serve.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "let serve = () {", "let bye = () { console.println(\"bye\") }\nlet serve = () {");
    edit(&file, "{seen}\")", "{seen}!\")");
    edit(&file, "serve()\n", "serve()\nbye()\n");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("finish on the old code"), "{said}");
    assert_eq!(server.answer("b"), "v1 b 2!");
    edit(&file, "type Config = { prefix: String }", "type Config = { prefix: String, suffix: String }");
    edit(&file, "Config { prefix: \"v1\" }", "Config { prefix: \"v1\", suffix: \"s\" }");
    edit(&file, "{seen}!\")", "{seen}[{config.suffix}]\")");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Config.suffix` is new"), "{said}");
    assert_eq!(server.answer("c"), "v1 c 3[]");
    server.stop();
}

const LAMBDA: &str = r#"import std.console

fn serve(handler: fn(String): String) {
    for {
        match console.readLine() {
            some(line) => console.println(handler(line))
            none => break
        }
    }
}

serve((line) { "v1 {line}" })
"#;

/// A closure made before a reload runs its new body even when another
/// closure comes before it in its function now.
#[test]
fn a_closure_numbered_otherwise_runs_its_new_body() {
    let dir = dir("live_lambda");
    let file = dir.join("lambda.to");
    std::fs::write(&file, LAMBDA).unwrap();
    let mut server = Running::start(&dir, &["run", "lambda.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a");
    edit(
        &file,
        "serve((line) { \"v1 {line}\" })",
        "let bye = () { console.println(\"bye\") }\nserve((line) { \"v2 {line}\" })\nbye()",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "v2 b");
    server.stop();
}

/// A closure that a reload numbered otherwise is led to the code of the one it is
/// then. When the next has none like it, its calls still enter that code, and go on
/// from there to what replaced it: that version stays known, though no frame runs
/// it, however many reloads come after.
#[test]
fn a_closure_led_to_other_code_goes_on_to_the_newest() {
    let dir = dir("live_lambda_led");
    let file = dir.join("lambda.to");
    std::fs::write(&file, LAMBDA).unwrap();
    let mut server = Running::start(&dir, &["run", "lambda.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a");
    let pid = server.pid();
    let mut serves = |body: &str, answer: &str| {
        let calls = format!("let bye = () {{ console.println(\"bye\") }}\nserve((line) {body})\nbye()");
        save(&file, &LAMBDA.replace("serve((line) { \"v1 {line}\" })", &calls));
        let (done, said) = reload(&dir, &pid);
        assert!(done, "{said}");
        assert_eq!(server.answer("b"), answer, "{said}");
        said
    };
    serves("{ \"v2 {line}\" }", "v2 b");
    for times in 2..=5 {
        let body = format!("{{\n    let twice = line.repeat({times})\n    twice.toUpper()\n}}");
        let said = serves(&body, &"B".repeat(times));
        assert!(said.contains("its function's closures changed, and none of them now is it"), "{said}");
    }
    server.stop();
}

const RENAMED: &str = r#"import std.console

enum Mode {
    Idle
    Busy(Int)
}

type State = { total: Int, mode: Mode }

fn show(state: State): String {
    let mode = match state.mode {
        Mode.Idle => "idle"
        Mode.Busy(n) => "busy {n}"
    }
    "{state.total} {mode}"
}

var state = State { total: 0, mode: Mode.Busy(5) }
for {
    match console.readLine() {
        some(line) => {
            state = State { total: state.total + 1, mode: state.mode }
            console.println("{line} {show(state)}")
        }
        none => break
    }
}
"#;

/// A field, a variant or a type renamed keeps the values of the old name.
#[test]
fn renames_keep_values() {
    let dir = dir("live_renamed");
    let file = dir.join("renamed.to");
    std::fs::write(&file, RENAMED).unwrap();
    let mut server = Running::start(&dir, &["run", "renamed.to", "--live"]);
    assert_eq!(server.answer("a"), "a 1 busy 5");
    let rename = |old: &str, new: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        let mut out = String::new();
        let mut word = String::new();
        for c in text.chars().chain(['\n']) {
            if c.is_alphanumeric() {
                word.push(c);
                continue;
            }
            out.push_str(if word == old { new } else { &word });
            word.clear();
            out.push(c);
        }
        out.pop();
        std::fs::write(&file, out).unwrap();
    };
    rename("total", "count");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State.total` is `count` now"), "{said}");
    assert_eq!(server.answer("b"), "b 2 busy 5");
    rename("Busy", "Working");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`Mode.Busy` is `Working` now"), "{said}");
    assert_eq!(server.answer("c"), "c 3 busy 5");
    rename("State", "AppState");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`State` is `AppState` now") && said.contains("2 changed (main, show)"), "{said}");
    assert_eq!(server.answer("d"), "d 4 busy 5");
    server.stop();
}

const LENT: &str = r#"import std.console

type State = { count: Int }

fn serve(state: mut State) {
    for {
        match console.readLine() {
            some(line) => {
                if line == "end" {
                    return
                }
                state = State { count: state.count + 1 }
                console.println("{line} {state.count}")
            }
            none => return
        }
    }
}

fn collect(): State {
    var state = State { count: 100 }
    serve(mut state)
    state
}

let result = collect()
console.println("done {result.count}")
"#;

/// A frame with a value lent to it, or whose result, of a type of another
/// shape, moves: the value goes back to its caller converted, and so does
/// the result, as nothing is lost.
#[test]
fn values_go_back_converted() {
    let dir = dir("live_lent");
    let file = dir.join("lent.to");
    std::fs::write(&file, LENT).unwrap();
    let mut server = Running::start(&dir, &["run", "lent.to", "--live"]);
    assert_eq!(server.answer("a"), "a 101");
    edit(&file, "type State = { count: Int }", "type State = { count: Int, label: String }");
    edit(&file, "State { count: state.count + 1 }", "State { count: state.count + 1, label: \"{state.label}+\" }");
    edit(&file, "\"{line} {state.count}\"", "\"{line} {state.count} [{state.label}]\"");
    edit(&file, "State { count: 100 }", "State { count: 100, label: \"\" }");
    let (done, said) = reload(&dir, &server.pid());
    assert!(
        done && said.contains("3 changed (collect, main, serve)") && !said.contains("finish on the old code"),
        "{said}"
    );
    assert_eq!(server.answer("b"), "b 102 [+]");
    assert_eq!(server.answer("end"), "done 102");
    server.stop();
}

/// A task waiting for a line holds no thread, and its wait ends at once
/// when it is cancelled, as a reload ends it to start its statement again.
#[test]
fn a_wait_for_input_ends_when_cancelled() {
    let dir = dir("live_input");
    let file = dir.join("input.to");
    let program = "import std.console\nimport std.time\n\nlet job = spawn console.readLine()\ntime.sleep(time.milliseconds(50))\njob.cancel()\nconsole.println(\"cancelled\")\n";
    std::fs::write(&file, program).unwrap();
    let server = Running::start(&dir, &["run", "input.to"]);
    let line = server.lines.recv_timeout(BUILDING).expect("the program goes on");
    assert_eq!(line, "cancelled");
    server.stop();
}

/// A frame still on the code two reloads ago moves to the newest.
#[test]
fn a_frame_moves_past_several_reloads() {
    let dir = dir("live_several");
    let file = dir.join("server.to");
    std::fs::write(&file, SERVER).unwrap();
    let mut server = Running::start(&dir, &["run", "server.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1 after 1");
    for (old, new) in [("after {seen}", "then {seen}"), ("then {seen}", "now {seen}")] {
        edit(&file, old, new);
        let (done, said) = reload(&dir, &server.pid());
        assert!(done && said.contains("1 changed (main)"), "{said}");
    }
    assert_eq!(server.answer("b"), "v1 b 1 now 2");
    server.stop();
}

/// The versions of functions that patches replaced and the manifest still has.
fn replaced(dir: &Path, pid: &str) -> Vec<String> {
    let text = std::fs::read_to_string(manifest(dir, pid)).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
    let versions = manifest["older"].as_array().unwrap().iter().flat_map(|version| version.as_object().unwrap().keys());
    // Without a closure's place among its function's.
    let name = |identity: &String| {
        let name = identity.split('(').next().unwrap();
        name.rsplit_once(' ').filter(|(_, place)| place.contains('/')).map_or(name, |(of, _)| of).to_string()
    };
    versions.map(name).collect()
}

/// A reload lets go of the versions that no frame runs, so that the next costs
/// no more for the ones before it: of ten edits, only what still waits stays, and
/// it goes to the newest code. One that moved only passes on what that returns.
#[test]
fn a_reload_lets_go_of_the_versions_that_nothing_runs() {
    let dir = dir("live_versions");
    let file = dir.join("versions.to");
    std::fs::write(&file, GROWS.replace("{shown(state)}\"", "{shown(state)} loop 0\"")).unwrap();
    let mut server = Running::start(&dir, &["run", "versions.to", "--live"]);
    assert_eq!(server.answer("a"), "a v1 1 loop 0");
    let pid = server.pid();
    let edited = |round: usize| {
        edit(&file, &format!("loop {}", round - 1), &format!("loop {round}"));
        edit(&file, &format!("\"v{round} "), &format!("\"v{} ", round + 1));
        let (done, said) = reload(&dir, &pid);
        assert!(done && said.contains("2 changed (main, shown)"), "{said}");
        replaced(&dir, &pid)
    };
    // `main` waits in the first, and what the last patch replaced goes with the next.
    for round in 1..=10 {
        let left = edited(round);
        let expected: &[&str] = if round == 1 { &["main", "shown"] } else { &["main", "main", "shown"] };
        assert_eq!(left, expected, "round {round}");
    }
    // The statement it waited in is the first's still, and the next of the newest.
    assert_eq!(server.answer("b"), "b v11 1 loop 0");
    assert_eq!(server.answer("c"), "c v11 1 loop 10");
    // Its frame moved, and the versions it was in go too.
    for round in 11..=13 {
        assert_eq!(edited(round), ["main", "shown"], "round {round}");
        assert_eq!(server.answer("d"), format!("d v{} 1 loop {}", round + 1, round - 1));
        assert_eq!(server.answer("e"), format!("e v{} 1 loop {round}", round + 1));
    }
    server.stop();
}

const STARTS: &str = r#"import std.console

fn stays(id: Int, gate: Receiver[Unit], told: Sender[String]) {
    _ = gate.receive()
    told.send("stays 0 {id}")
}

fn main() {
    let (told, tells) = channel[String](1)
    var gates: Array[Sender[Unit]] = []
    for {
        let line = console.readLine() ?? break
        var said = "main 0"
        if line == "start" {
            let (gate, inbox) = channel[Unit](1)
            spawn detached stays(gates.length(), inbox, told.copy())
            gates.push(gate)
        }
        if line == "end" {
            for gate in gates {
                gate.send(())
                said = "{said}, {tells.receive() ?? "none"}"
            }
            gates = []
        }
        console.println(said)
    }
}
"#;

/// A server's: each version of `main` starts a task that lives on, and no edit
/// leaves more versions than the one before. What a task is in stays, once, until
/// it goes to the newest code.
#[test]
fn a_task_that_lives_on_keeps_only_the_version_it_runs() {
    let dir = dir("live_started");
    let file = dir.join("starts.to");
    std::fs::write(&file, STARTS).unwrap();
    let mut server = Running::start(&dir, &["run", "starts.to", "--live"]);
    assert_eq!(server.answer("start"), "main 0");
    let pid = server.pid();
    let edited = |what: &str, round: usize| {
        edit(&file, &format!("\"{what} {}", round - 1), &format!("\"{what} {round}"));
        let (done, said) = reload(&dir, &pid);
        assert!(done, "{said}");
        replaced(&dir, &pid)
    };
    let mut left = Vec::new();
    for round in 1..=12 {
        left.push(edited("main", round));
        assert_eq!(server.answer("start"), format!("main {round}"));
    }
    assert_eq!(left[11], left[1], "{left:?}");
    // Thirteen tasks are in the first of three versions, which stays, and no other.
    let stays = |left: &[String]| left.iter().filter(|&name| name == "stays").count();
    assert_eq!(stays(&edited("stays", 1)), 1);
    assert_eq!(stays(&edited("stays", 2)), 2);
    assert_eq!(stays(&edited("main", 13)), 1);
    let told: Vec<String> = (0..13).map(|id| format!("stays 2 {id}")).collect();
    assert_eq!(server.answer("end"), format!("main 13, {}", told.join(", ")));
    assert_eq!(stays(&edited("main", 14)), 0);
    server.stop();
}

const MADE_FIRST: &str = r#"import std.console

fn maker(): fn(String): String {
    (line) { "closure 0 {line}" }
}

fn named(line: String): String {
    "named 0 {line}"
}

fn weighed(n: Int): Int {
    1000 + n
}

fn main() {
    let closure = maker()
    let function: fn(String): String = named
    let pointer: extern fn(Int): Int = weighed
    for {
        match console.readLine() {
            some(line) => {
                let given = unsafe { pointer(7) }
                console.println("{closure(line)}, {function(line)}, {given}")
            }
            none => break
        }
    }
}
"#;

/// A closure, a function's value and a pointer to C's convention, all made of the
/// first version, run the newest after eighty edits that called none of them:
/// what each keeps is where its code is told, and not the code, so none of the
/// versions between has to stay.
#[test]
fn what_keeps_a_function_runs_its_newest_code_after_many_reloads() {
    let dir = dir("live_kept");
    let file = dir.join("kept.to");
    std::fs::write(&file, MADE_FIRST).unwrap();
    let mut server = Running::start(&dir, &["run", "kept.to", "--live"]);
    assert_eq!(server.answer("a"), "closure 0 a, named 0 a, 1007");
    let pid = server.pid();
    for round in 1..=80 {
        let text = MADE_FIRST.replace("closure 0", &format!("closure {round}"));
        let text = text.replace("named 0", &format!("named {round}")).replace("1000 +", &format!("{} +", 1000 + round));
        save(&file, &text);
        let (done, said) = reload(&dir, &pid);
        assert!(done && said.contains("3 changed"), "round {round}: {said}");
        let left = replaced(&dir, &pid);
        assert_eq!(left, ["closure in maker", "named", "weighed"], "round {round}");
    }
    assert_eq!(server.answer("b"), "closure 80 b, named 80 b, 1087");
    server.stop();
}

/// A frame that waits as its code changes goes to the new code whatever comes
/// before it goes on: the runtime has the moves of the last patch alone, and one
/// that left its function as it was took them away, so that it stayed on the old
/// code for good. A `let` above its loop runs again as it goes, too.
#[test]
fn a_frame_that_waits_moves_past_the_patches_of_others() {
    let dir = dir("live_waits");
    let file = dir.join("waits.to");
    let source = GROWS.replace("    for {", "    let greets = \"hello 0\"\n    for {");
    let arm = "{\n                let said = shown(state)\n                console.println(\"{line} {said} {greets} loop 0\")\n            }";
    let source = source.replace("console.println(\"{line} {shown(state)}\")", arm);
    std::fs::write(&file, source).unwrap();
    let mut server = Running::start(&dir, &["run", "waits.to", "--live"]);
    assert_eq!(server.answer("a"), "a v1 1 hello 0 loop 0");
    let pid = server.pid();
    let brought = |what: &str| {
        let (done, said) = reload(&dir, &pid);
        assert!(done && said.contains(what), "{said}");
    };
    let mut shown = 1;
    let orders: [&[&str]; 5] = [&["same"], &["eval"], &["other"], &["eval", "other"], &["other", "same", "eval"]];
    let changes = ["hello", "loop"];
    let mut now = [0, 0];
    for (round, (order, change)) in orders.iter().flat_map(|order| changes.map(|change| (order, change))).enumerate() {
        let which = usize::from(change == "loop");
        edit(&file, &format!("{change} {}", now[which]), &format!("{change} {}", round + 1));
        now[which] = round + 1;
        brought("1 changed (main)");
        for step in *order {
            match *step {
                "same" => brought("no function changed"),
                "other" => {
                    edit(&file, &format!("\"v{shown} "), &format!("\"v{} ", shown + 1));
                    shown += 1;
                    brought("1 changed (shown)");
                }
                _ => {
                    let told = common::command(env!("CARGO_BIN_EXE_tondo")).args(["eval", &pid, "1 + 1"]).output();
                    assert_eq!(String::from_utf8_lossy(&told.unwrap().stdout), "2\n");
                }
            }
        }
        // The line it waited for is read by the new code.
        let line = format!("{round} v{shown} 1 hello {} loop {}", now[0], now[1]);
        assert_eq!(server.answer(&round.to_string()), line, "after {change} changed, {order:?}");
    }
    server.stop();
}

const LOCKED: &str = r#"import std.console
import std.sync

type State = { hits: Int }

let state: sync.Mutex[State] = sync.Mutex(State { hits: 0 })
for {
    match console.readLine() {
        some(line) => {
            let said = state.update((s) {
                s.hits += 1
                "v1 {line} {s.hits}"
            })
            console.println(said)
        }
        none => break
    }
}
"#;

/// A place inside a `lock` keeps its frame on the old code, and the report
/// says so, rather than naming the lock's own value.
#[test]
fn a_frame_inside_a_lock_stays() {
    let dir = dir("live_locked");
    let file = dir.join("locked.to");
    std::fs::write(&file, LOCKED).unwrap();
    let mut server = Running::start(&dir, &["run", "locked.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "type State = { hits: Int }", "type State = { hits: Int, last: String }");
    edit(&file, "State { hits: 0 }", "State { hits: 0, last: \"\" }");
    edit(&file, "\"v1 {line} {s.hits}\"", "\"v2 {line} {s.hits} [{s.last}]\"");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("it is inside a `lock` or borrows a value there"), "{said}");
    assert!(!said.contains("is not a type of the new code"), "{said}");
    assert_eq!(server.answer("b"), "v2 b 2 []");
    server.stop();
}

const GIVEN: &str = r#"import std.console

fn consume(tx: Sender[Int]) {
    tx.send(1)
}

fn main() {
    let (tx, rx) = channel[Int](4)
    let mine = tx
    consume(mine)
    for {
        match console.readLine() {
            some(line) => {
                console.println("v1 {line} {rx.receive() ?? -1}")
            }
            none => break
        }
    }
}
"#;

/// What a reload says of `source` with `edits`, after a first line, and
/// what the program answers to a second and a third.
fn given_away(name: &str, source: &str, edits: &[(&str, &str)]) -> (String, [String; 2]) {
    let dir = dir(name);
    let file = dir.join("given.to");
    std::fs::write(&file, source).unwrap();
    let mut server = Running::start(&dir, &["run", "given.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edits.iter().for_each(|(old, new)| edit(&file, old, new));
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    let answers = [server.answer("b"), server.answer("c")];
    server.stop();
    (said, answers)
}

const READS: (&str, &str) = (
    "                console.println(\"v1 {line}",
    "                mine.send(2)\n                console.println(\"v2 {line}",
);

/// A frame that gave a binding away has zeros in its place: it stays on the
/// old code when the new one reads it, and the reload says which it is.
#[test]
fn a_frame_that_gave_a_binding_away_stays() {
    let (said, answers) = given_away("live_given", GIVEN, &[("    consume(mine)\n", ""), READS]);
    assert!(
        said.contains(
            "`mine` may have been given away by then, and the new code reads it: start the program again for the change to take effect"
        ),
        "{said}"
    );
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);
    // A binding the new code gives it to is one a later change may read.
    let kept = ("    consume(mine)\n", "    let kept = mine\n");
    let (said, answers) = given_away("live_given_kept", GIVEN, &[kept, ("v1 {line}", "v2 {line}")]);
    assert!(said.contains("`mine` may have been given away by then"), "{said}");
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);
}

/// Given away in one branch only, it may be gone, whichever ran.
#[test]
fn a_frame_that_may_have_given_a_binding_away_stays() {
    let given = "    if always() {\n        consume(mine)\n    }\n";
    let source = GIVEN.replace("    consume(mine)\n", given) + "\nfn always(): Bool {\n    true\n}\n";
    let (said, answers) = given_away("live_given_branch", &source, &[(given, ""), READS]);
    assert!(said.contains("`mine` may have been given away by then"), "{said}");
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);
}

/// New code that only lets go of what the frame gave away takes it. A later
/// change that reads it finds the frame without it still, and it stays.
#[test]
fn a_frame_moves_where_what_it_gave_away_is_not_read() {
    let dir = dir("live_given_dropped");
    let file = dir.join("given.to");
    std::fs::write(&file, GIVEN).unwrap();
    let mut server = Running::start(&dir, &["run", "given.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "    consume(mine)\n", "");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{said}");
    // The first answer may be of the statement it waited in.
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c -1");
    edit(
        &file,
        "                console.println(\"v2",
        "                mine.send(2)\n                console.println(\"v3",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`mine` may have been given away by then"), "{said}");
    assert_eq!(server.answer("d"), "v2 d -1");
    assert_eq!(server.answer("e"), "v2 e -1");
    server.stop();
}

/// What a frame gave away and assigned again, or what an earlier turn of its
/// loop gave away and this one made, has a value: the frame moves with it.
#[test]
fn a_frame_moves_with_what_it_has_again() {
    let assigned = GIVEN.replace(
        "    let mine = tx\n    consume(mine)\n",
        "    let (other, seen) = channel[Int](4)\n    var mine = tx\n    consume(mine)\n    mine = other\n",
    );
    let sends = (
        "console.println(\"v1 {line} {rx.receive() ?? -1}\")",
        "mine.send(7)\n                console.println(\"v2 {line} {seen.receive() ?? -1}\")",
    );
    let (said, answers) = given_away("live_given_again", &assigned, &[sends]);
    assert!(!said.contains("stays on the old code"), "{said}");
    assert_eq!(answers[1], "v2 c 7");

    let turns = r#"import std.console

fn consume(tx: Sender[Int]) {
    tx.send(1)
}

fn main() {
    for {
        let (tx, rx) = channel[Int](4)
        let mine = tx
        let line = match console.readLine() {
            some(line) => line
            none => break
        }
        consume(mine)
        console.println("v1 {line} {rx.receive() ?? -1}")
    }
}
"#;
    let sends =
        ("        consume(mine)\n        console.println(\"v1", "        mine.send(7)\n        console.println(\"v2");
    let (said, answers) = given_away("live_given_turn", turns, &[sends]);
    assert!(!said.contains("given away"), "{said}");
    assert_eq!(answers, ["v2 b 7", "v2 c 7"]);
}

/// A `for` over senders takes each out of the array it goes over, which is not
/// gone for that: a frame in its body moves, with the element it has.
#[test]
fn a_frame_in_a_for_over_what_is_not_copied_moves() {
    let source = r#"import std.console

fn main() {
    let (tx, rx) = channel[Int](4)
    let senders = [tx]
    for mine in senders {
        mine.send(1)
        for {
            match console.readLine() {
                some(line) => {
                    console.println("v1 {line} {rx.receive() ?? -1}")
                }
                none => break
            }
        }
    }
}
"#;
    let (said, answers) = given_away("live_given_element", source, &[READS]);
    assert!(!said.contains("given away"), "{said}");
    assert_eq!(answers, ["v2 b 2", "v2 c 2"]);
}

/// A closure that gives a capture away holds it no more, called or running:
/// a frame stays on the old code when the new one calls the closure again, and
/// so does the closure's own when its new code still has the capture there.
#[test]
fn a_closure_that_gave_its_capture_away_does_not_hold_it() {
    let called = GIVEN.replace("    consume(mine)\n", "    let give = () { consume(mine) }\n    give()\n");
    let source = called.replace(
        "            none => break\n        }\n",
        "            none => break\n        }\n        if done() {\n            break\n        }\n",
    );
    assert_ne!(source, called);
    let source = source + "\nfn done(): Bool {\n    false\n}\n";
    let edits = [
        ("    give()\n", ""),
        ("                console.println(\"v1", "                give()\n                console.println(\"v2"),
        ("        if done() {\n            break\n        }\n", "        break\n"),
    ];
    let (said, answers) = given_away("live_given_called", &source, &edits);
    assert!(said.contains("`give` may have been given away by then"), "{said}");
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);

    let within =
        GIVEN.replace("    consume(mine)\n    for", "    let give = () {\n    consume(mine)\n    for").replace(
            "            none => break\n        }\n    }\n",
            "            none => break\n        }\n    }\n    }\n    give()\n",
        );
    let (said, answers) = given_away("live_given_within", &within, &[("    consume(mine)\n", ""), READS]);
    assert!(said.contains("`mine`, which its closure captured, may have been given away by then"), "{said}");
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);
}

/// The debugger's `goto` does not take a frame above the line that gave a
/// binding away, which would read it.
#[test]
fn a_frame_does_not_go_back_to_what_it_gave_away() {
    let dir = dir("live_given_goto");
    std::fs::write(dir.join("given.to"), GIVEN).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "given.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break given.to:12\ncontinue\ngoto 10\ndelete 1\ncontinue\n";
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("the frame does not go to line 10: `mine` may have been given away"), "{text}");
    assert!(!text.contains("SIGSEGV"), "{text}");
}

const TWO_CAPTURES: &str = r#"import std.console

fn main() {
    let (a, seenA) = channel[Int](8)
    let (b, seenB) = channel[Int](8)
    let once = () {
        a.send(1)
        b.send(1)
        _ = a
        for {
            match console.readLine() {
                some(line) => {
                    b.send(2)
                    console.println("v1 {line} {if seenA.isClosed() { 1 } else { 0 }}")
                }
                none => break
            }
        }
        _ = b
        console.println("last {seenA.isClosed()} {seenB.isClosed()}")
    }
    once()
}
"#;

/// Of what a closure captured, the frame knows which it gave away: new code
/// that gives another away instead, and reads the first, does not take it;
/// one that only reads what the frame has does.
#[test]
fn a_closure_s_frame_knows_which_capture_it_gave_away() {
    let swapped = [
        ("        _ = a\n", "        _ = other\n"),
        ("        _ = b\n", "        _ = a\n"),
        ("        _ = other\n", "        _ = b\n"),
        ("b.send(2)", "a.send(2)"),
        ("v1 {line}", "v2 {line}"),
    ];
    let (said, answers) = given_away("live_given_capture", TWO_CAPTURES, &swapped);
    assert!(said.contains("`a`, which its closure captured, may have been given away by then"), "{said}");
    assert_eq!(answers, ["v1 b 1", "v1 c 1"]);
    let sends = [("b.send(2)", "b.send(3)"), ("v1 {line}", "v2 {line}")];
    let (said, answers) = given_away("live_kept_capture", TWO_CAPTURES, &sends);
    assert!(!said.contains("stays on the old code"), "{said}");
    assert_eq!(answers[1], "v2 c 1");

    // It goes to a closure that gives none away, which does not read it,
    // and the next change still knows that it went without it.
    let dir = dir("live_given_capture_dropped");
    let file = dir.join("given.to");
    std::fs::write(&file, TWO_CAPTURES).unwrap();
    let mut server = Running::start(&dir, &["run", "given.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "        _ = a\n", "");
    edit(&file, "        _ = b\n", "");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{said}");
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c 1");
    edit(&file, "b.send(2)", "a.send(2)");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("`a`, which its closure captured, may have been given away by then"), "{said}");
    assert_eq!(server.answer("d"), "v2 d 1");
    server.stop();
}

/// It knows it too where the closure captures the same in another order: the
/// places of the captures are others there.
#[test]
fn a_capture_given_away_is_known_in_another_order() {
    let dir = dir("live_given_capture_order");
    let file = dir.join("given.to");
    std::fs::write(&file, TWO_CAPTURES).unwrap();
    let mut server = Running::start(&dir, &["run", "given.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "        _ = a\n", "");
    edit(&file, "        _ = b\n", "");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{said}");
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c 1");
    edit(&file, "        a.send(1)\n        b.send(1)\n", "        b.send(1)\n        a.send(1)\n");
    edit(&file, "b.send(2)", "a.send(2)");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("what the closure captures has another shape now"), "{said}");
    assert_eq!(server.answer("d"), "v2 d 1");
    server.stop();
}

/// A `recover` does not have its block's statements read again after it: the
/// frame of a closure moves within it, where nothing reads what it gave away.
#[test]
fn a_frame_moves_in_a_recover_that_reads_no_more_what_it_gave_away() {
    let source = r#"import std.console

fn main() {
    let (out, inbox) = channel[Int](8)
    let once = () {
        _ = recover {
            out.send(1)
            _ = out
            for {
                match console.readLine() {
                    some(line) => {
                        console.println("v1 {line} {inbox.receive() ?? -1}")
                    }
                    none => break
                }
            }
        }
    }
    once()
}
"#;
    let edits = [("            _ = out\n", ""), ("v1 {line}", "v2 {line}")];
    let (said, answers) = given_away("live_given_recover", source, &edits);
    assert!(!said.contains("stays on the old code"), "{said}");
    assert_eq!(answers[1], "v2 c -1");
}

/// An array whose elements leave it one at a time, as those of a `for` or of
/// a pattern that takes a remainder, is not converted: the places they left
/// hold nothing. The frame stays, and goes on with the elements it has.
#[test]
fn a_frame_stays_where_elements_left_an_array_of_a_changed_type() {
    let head = r#"import std.console

enum Tree {
    Node(Tree, Int)
    Leaf
}

type Own = {
    tree: Tree
    out: Sender[Int]
}

fn make(n: Int, out: Sender[Int]): Own {
    Own { tree: Tree.Node(Tree.Leaf, n), out }
}

fn main() {
    let (out, inbox) = channel[Int](capacity: 8)
"#;
    let each = r#"    for own in [make(1, out.copy()), make(2, out.copy()), make(3, out.copy()), make(4, out)] {
        match console.readLine() {
            some(line) => console.println("v1 {line} {own.tree}")
            none => break
        }
    }
    console.println("end {inbox.isClosed()}")
}
"#;
    let rest = r#"    match [make(1, out.copy()), make(2, out.copy()), make(3, out)] {
        [first, ..rest] => {
            for {
                match console.readLine() {
                    some(line) => console.println("v1 {line} {first.tree} {rest.length()}")
                    none => break
                }
            }
        }
        _ => {}
    }
    console.println("end {inbox.isClosed()}")
}
"#;
    let wants = [["Node(Leaf, 1)", "Node(Leaf, 2)", "Node(Leaf, 3)"], ["Node(Leaf, 1) 2"; 3]];
    for (name, body, wants) in [("live_holed_for", each, wants[0]), ("live_holed_rest", rest, wants[1])] {
        let dir = dir(name);
        let file = dir.join("holed.to");
        std::fs::write(&file, format!("{head}{body}")).unwrap();
        let variables = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
        let mut server = Running::with(&dir, &["run", "holed.to", "--live"], &variables);
        assert_eq!(server.answer("a"), format!("v1 a {}", wants[0]));
        edit(&file, "    Leaf\n}", "    Leaf\n    More(Int, Int, Int)\n}");
        edit(&file, "v1 {line}", "v2 {line}");
        let (done, said) = reload(&dir, &server.pid());
        let why = "an element of what a `for` or a pattern there takes apart may have been given away by then, and the rest, whose type changed, cannot be converted without it";
        assert!(done && said.contains(why), "{said}");
        assert_eq!(server.answer("b"), format!("v1 b {}", wants[1]));
        assert_eq!(server.answer("c"), format!("v1 c {}", wants[2]));
        assert_eq!(server.ended(), ["end true"]);
    }
}

/// What a pattern left of the temporary that a `match` looks at is not
/// converted either: its payload went to the binding, which is. The new code
/// only lets go of it, so the frame moves without it.
#[test]
fn a_frame_moves_in_an_arm_that_took_a_payload_of_a_changed_type() {
    let source = r#"import std.console

enum Tree {
    Node(Tree, Int)
    Leaf
}

fn find(n: Int): Tree? {
    if n > 100 { none } else { some(Tree.Node(Tree.Leaf, n)) }
}

fn main() {
    match find(1) {
        some(tree) => {
            for {
                match console.readLine() {
                    some(line) => console.println("v1 {line} {tree}")
                    none => break
                }
            }
        }
        none => {}
    }
    console.println("end")
}
"#;
    let pair = source
        .replace("Int): Tree?", "Int): (Tree, Tree)?")
        .replace("some(Tree.Node(Tree.Leaf, n))", "some((Tree.Node(Tree.Leaf, n), Tree.Leaf))")
        .replace("some(tree)", "some((tree, _))");
    assert_ne!(pair, source);
    for (name, source) in [("live_spent", source), ("live_spent_pair", pair.as_str())] {
        let dir = dir(name);
        let file = dir.join("spent.to");
        std::fs::write(&file, source).unwrap();
        let variables = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
        let mut server = Running::with(&dir, &["run", "spent.to", "--live"], &variables);
        assert_eq!(server.answer("a"), "v1 a Node(Leaf, 1)");
        edit(&file, "    Leaf\n}", "    Leaf\n    More(Int, Int, Int)\n}");
        edit(&file, "v1 {line}", "v2 {line}");
        let (done, said) = reload(&dir, &server.pid());
        assert!(done && !said.contains("frame of `main` stays"), "{said}");
        server.answer("b");
        assert_eq!(server.answer("c"), "v2 c Node(Leaf, 1)");
        assert_eq!(server.ended(), ["end"]);
    }
}

/// New code that gives a capture away does not take a frame whose captures
/// it would convert: it would give a copy away, and the closure, which its
/// caller still has, would hold what the program gave.
#[test]
fn a_closure_that_gives_a_capture_away_now_does_not_convert_them() {
    let source = r#"import std.console

fn main() {
    let (a, seenA) = channel[Int](8)
    let (b, seenB) = channel[Int](8)
    let twice = () {
        a.send(1)
        b.send(1)
        for {
            match console.readLine() {
                some(line) => {
                    console.println("v1 {line} {if seenA.isClosed() { 0 } else { 1 }}")
                }
                none => break
            }
        }
        console.println("left {seenA.isClosed()} {seenB.isClosed()}")
    }
    twice()
}
"#;
    let edits = [
        ("        a.send(1)\n        b.send(1)\n", "        b.send(1)\n        a.send(1)\n"),
        ("        console.println(\"left", "        _ = a\n        console.println(\"left"),
        ("v1 {line}", "v2 {line}"),
    ];
    let (said, answers) = given_away("live_gives_now", source, &edits);
    assert!(said.contains("it gives its captures away, and they have another shape now"), "{said}");
    assert_eq!(answers, ["v1 b 1", "v1 c 1"]);
}

const PARAMETER: &str = r#"import std.console

fn consume(out: Sender[Int]) {
    out.send(1)
}

fn work(out: Sender[Int], inbox: Receiver[Int]) {
    consume(out)
    for {
        match console.readLine() {
            some(line) => {
                console.println("v1 {line} {inbox.receive() ?? -1}")
            }
            none => break
        }
    }
}

fn main() {
    let (out, inbox) = channel[Int](4)
    work(out, inbox)
}
"#;

/// A frame that gave a parameter away moves where the new code does not read
/// it, with a `let` added above that runs again too, unless that `let` reads
/// it. The parameter is gone in the new code as well: a later change that
/// reads it finds the frame without it.
#[test]
fn a_frame_moves_where_the_parameter_it_gave_away_is_not_read() {
    let shows = ("v1 {line}", "v2 {line} {extra}");
    let added = ("    consume(out)\n", "    consume(out)\n    let extra = \"new\"\n");
    let (said, answers) = given_away("live_parameter_let", PARAMETER, &[added, shows]);
    assert!(said.contains("`extra` at line 9 runs again") && !said.contains("stays on the old code"), "{said}");
    assert_eq!(answers[1], "v2 c new -1");
    let reads = ("    consume(out)\n", "    let extra = out.isAbandoned()\n    consume(out)\n");
    let (said, answers) = given_away("live_parameter_let_reads", PARAMETER, &[reads, shows]);
    assert!(said.contains("its parameter `out` may have been given away by then, and the new code reads it"), "{said}");
    assert_eq!(answers, ["v1 b -1", "v1 c -1"]);

    let dir = dir("live_parameter_dropped");
    let file = dir.join("given.to");
    std::fs::write(&file, PARAMETER).unwrap();
    let mut server = Running::start(&dir, &["run", "given.to", "--live"]);
    assert_eq!(server.answer("a"), "v1 a 1");
    edit(&file, "    consume(out)\n", "");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("stays on the old code"), "{said}");
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c -1");
    edit(
        &file,
        "                console.println(\"v2",
        "                out.send(2)\n                console.println(\"v3",
    );
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && said.contains("its parameter `out` may have been given away by then"), "{said}");
    assert_eq!(server.answer("d"), "v2 d -1");
    server.stop();
}

/// Where a frame went with a parameter given away, the debugger does not
/// restart it, though the code there says that it has the parameter.
#[test]
fn a_frame_that_went_without_its_parameter_does_not_restart() {
    let dir = dir("live_given_went");
    let program = r#"import std.console

fn work(out: Sender[Int], inbox: Receiver[Int], left: Bool) {
    if left {
        _ = out
        console.println("gave {inbox.isClosed()}")
    } else {
        console.println("has {inbox.isClosed()}")
    }
}

fn main() {
    let (out, inbox) = channel[Int](4)
    work(out, inbox, true)
}
"#;
    std::fs::write(dir.join("given.to"), program).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "given.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break given.to:6\ncontinue\ngoto 8\nrestart\ndelete 1\ncontinue\n";
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("the frame gave its parameter `out` away, so it cannot restart"), "{text}");
    assert!(text.contains("has true") && !text.contains("SIGSEGV"), "{text}");
}

/// A frame whose parameters it owns moves with those of a type of another
/// shape converted, and the others as they are: each is let go of once, by
/// the new code.
#[test]
fn a_frame_moves_with_what_it_owns_converted() {
    let source = r#"import std.console

type Item = { n: Int }

type Box = { out: Sender[Int], items: Array[Item] }

type Pair = { out: Sender[Int], name: String }

fn work(box: Box, pair: Pair, a: Receiver[Int], b: Receiver[Int]) {
    for {
        match console.readLine() {
            some(line) => {
                box.out.send(1)
                pair.out.send(1)
                console.println("v1 {line} {box.items.length() - 1} {pair.name}")
            }
            none => break
        }
    }
    _ = box
    console.println("box {a.isClosed()} {b.isClosed()}")
}

fn main() {
    let (first, a) = channel[Int](8)
    let (second, b) = channel[Int](8)
    let items = [Item { n: 1 }, Item { n: 1 + 1 }]
    work(Box { out: first, items }, Pair { out: second, name: "p{a.isClosed()}" }, a, b)
    console.println("done {a.isClosed()} {b.isClosed()}")
}
"#;
    let dir = dir("live_owned_converted");
    let file = dir.join("owned.to");
    std::fs::write(&file, source).unwrap();
    let variables = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
    let mut server = Running::with(&dir, &["run", "owned.to", "--live"], &variables);
    assert_eq!(server.answer("a"), "v1 a 1 pfalse");
    edit(&file, "type Item = { n: Int }", "type Item = { n: Int, more: String }");
    edit(&file, "Item { n: 1 }", "Item { n: 1, more: \"\" }");
    edit(&file, "Item { n: 1 + 1 }", "Item { n: 1 + 1, more: \"\" }");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    // Only past where it gave one away does a frame stay.
    assert!(done && said.contains("stays on the old code at line 21 of owned.to: its parameter `box`"), "{said}");
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c 1 pfalse");
    assert_eq!(server.ended(), ["box true false", "done true true"]);
}

/// A function that takes what it was lent, or the other way around, is
/// another to the code that calls it: a frame that goes on with the old code
/// calls the one that it was made for, or the value would go twice, or never.
#[test]
fn a_parameter_taken_or_lent_now_is_another_function() {
    let source = r#"import std.console

fn consume(out: Sender[Int]) {
    out.send(1)
}

fn work(out: Sender[Int], inbox: Receiver[Int]) {
    out.send(1)
    console.println("v1 {inbox.receive() ?? -1}")
}

fn main() {
    let (given, _seen) = channel[Int](4)
    consume(given)
    for {
        if console.readLine() == none {
            break
        }
        let (out, inbox) = channel[Int](4)
        work(out, inbox)
        console.println("closed {inbox.isClosed()}")
    }
}
"#;
    let lent =
        source.replace("work(out: Sender", "work(out: ref Sender").replace("work(out, inbox)", "work(ref out, inbox)");
    assert_eq!(lent.matches("ref ").count(), 2);
    for (name, from, to) in [("live_lent_now", source, lent.as_str()), ("live_taken_now", lent.as_str(), source)] {
        let dir = dir(name);
        let file = dir.join("mode.to");
        std::fs::write(&file, from).unwrap();
        let variables = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
        let mut server = Running::with(&dir, &["run", "mode.to", "--live"], &variables);
        assert_eq!(server.answer("a"), "v1 1");
        let closed = format!("closed {}", from == source);
        assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), closed);
        // The new `main` reads what its frame gave away, so the frame stays.
        let to =
            to.replace("    consume(given)\n", "").replace("        work(", "        given.send(1)\n        work(");
        save(&file, &to);
        let (done, said) = reload(&dir, &server.pid());
        assert!(done && said.contains("`given` may have been given away by then"), "{said}");
        for line in ["b", "c"] {
            assert_eq!(server.answer(line), "v1 1");
            assert_eq!(server.lines.recv_timeout(BUILDING).unwrap(), closed);
        }
        assert_eq!(server.ended(), Vec::<String>::new());
    }
}

/// A record that a frame owns goes with it to the new code, whole: it is
/// passed in memory, where the frame clears it as it gives it on.
#[test]
fn a_frame_moves_with_the_record_it_owns() {
    let source = r#"import std.console

type Box = { out: Sender[Int], name: String }

fn work(box: Box, inbox: Receiver[Int]) {
    for {
        match console.readLine() {
            some(line) => {
                box.out.send(1)
                console.println("v1 {line} {box.name} {inbox.receive() ?? -1}")
            }
            none => break
        }
    }
}

fn main() {
    let (out, inbox) = channel[Int](8)
    work(Box { out, name: "b{inbox.isClosed()}" }, inbox)
    console.println("done {inbox.isClosed()}")
}
"#;
    let dir = dir("live_owned_record");
    let file = dir.join("owned.to");
    std::fs::write(&file, source).unwrap();
    let variables = [("TONDO_HEAP_CHECK", "1"), ("TONDO_RT_CHECK_LEAKS", "1")];
    let mut server = Running::with(&dir, &["run", "owned.to", "--live"], &variables);
    assert_eq!(server.answer("a"), "v1 a bfalse 1");
    edit(&file, "v1 {line}", "v2 {line}");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done && !said.contains("old code"), "{said}");
    server.answer("b");
    assert_eq!(server.answer("c"), "v2 c bfalse 1");
    assert_eq!(server.ended(), ["done true"]);
}

/// A module of the package called as one of the library's has names of its
/// own whatever the program imports, so an edit that imports the library's
/// too does not make its types others.
#[test]
fn a_reload_that_imports_a_standard_module_renames_nothing() {
    let dir = dir("live_own_json");
    let write = |path: &str, text: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("tondo.toml", "[package]\nname = \"app\"\n");
    let own = "pub type Value = { n: Int }\n\npub fn Value.shown(self): String {\n    \"v1 {self.n}\"\n}\n";
    write("src/json/json.to", own);
    let main = r#"import app.json
import std.console

fn main() {
    let held = Ref(json.Value { n: 7 })
    for {
        match console.readLine() {
            some(line) => console.println("{line} {held.value.shown()}")
            none => break
        }
    }
}
"#;
    write("src/main.to", main);
    let mut server = Running::start(&dir, &["run", ".", "--live"]);
    assert_eq!(server.answer("a"), "a v1 7");
    let file = dir.join("src/json/json.to");
    edit(&file, "\"v1 {self.n}\"", "\"v2 {self.n} {wire.encode(self.n) ?? \"none\"}\"");
    edit(&file, "pub type", "import std.json as wire\n\npub type");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert_eq!(server.answer("b"), "b v2 7 7");
    assert_eq!(server.ended(), Vec::<String>::new());
}

/// A type of a module that the compiler implements keeps its name when the
/// program's first import of the module gives it another.
#[test]
fn a_reload_that_renames_an_import_renames_no_type() {
    let dir = dir("live_import_as");
    let write = |path: &str, text: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("tondo.toml", "[package]\nname = \"app\"\n");
    let work = r#"import std.sync
import std.time

pub type Held = { all: sync.Mutex[Array[time.Duration]] }

pub fn start(): Ref[Held] {
    Ref(Held { all: sync.Mutex([time.seconds(1)]) })
}

pub fn shown(held: Ref[Held]): String {
    "v1 {held.value.all.get()[0]}"
}
"#;
    write("src/work/work.to", work);
    let main = r#"import app.work
import std.console

fn main() {
    let held = work.start()
    for {
        match console.readLine() {
            some(line) => console.println("{line} {work.shown(held)}")
            none => break
        }
    }
}
"#;
    write("src/main.to", main);
    let mut server = Running::start(&dir, &["run", ".", "--live"]);
    assert_eq!(server.answer("a"), "a v1 1s");
    edit(&dir.join("src/main.to"), "import std.console\n", "import std.console\nimport std.time as t\n");
    edit(&dir.join("src/main.to"), "{line} ", "{line} {t.milliseconds(2)} ");
    edit(&dir.join("src/work/work.to"), "v1", "v2");
    let (done, said) = reload(&dir, &server.pid());
    assert!(done, "{said}");
    assert!(server.answer("b").ends_with("v2 1s"));
    assert_eq!(server.ended(), Vec::<String>::new());
}
