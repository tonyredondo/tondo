//! `tondo ps` and `tondo counters` look at a running program through its
//! socket, and the socket goes when the program ends.

mod common;

use common::{Started, until, until_showing};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

const PROGRAM: &str = r#"import std.console
import std.diagnostics
import std.net

fn main(): Unit ! net.NetError {
    let orders = diagnostics.counter("orders")
    orders.add()
    orders.add(41)
    diagnostics.gauge("queue length").set(5)
    let listener = net.listen("127.0.0.1", 0)?
    console.println("ready")
    let _ = console.flush()
    let _ = console.readLine()
    listener.close()
}
"#;

fn tondo(args: &[&str]) -> Value {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).output().unwrap();
    let said = || format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{}", said());
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Asks the program `pid` for dumps into `file` until `count` of its tasks
/// wait, which a program cannot say itself once it waits: their `tasks`,
/// as `dump read` gives them. The cap only bounds tasks that never wait.
fn until_waiting(pid: u32, count: usize, file: &Path) -> Value {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["dump", &pid.to_string(), "--output"])
            .arg(file)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let tasks = tondo(&["dump", "read", file.to_str().unwrap(), "tasks", "--json"])["tasks"].clone();
        if tasks.as_array().unwrap().iter().filter(|task| task["state"] == "waits").count() >= count {
            return tasks;
        }
        assert!(std::time::Instant::now() < until, "{count} tasks never waited: {tasks}");
    }
}

/// A port for a server a test starts, out of the range the system gives: one
/// it gave and took back can go to another test before the server binds it.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    loop {
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let port = 20000 + (std::process::id() % 1000) as u16 * 10 + next;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// The dumps a directory holds, but those still being written aside.
fn dumps_in(dir: &Path) -> Vec<std::path::PathBuf> {
    let finished = |path: &std::path::PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        !name.starts_with('.') && (name.ends_with(".dump.json.gz") || name.ends_with(".dump.json"))
    };
    std::fs::read_dir(dir).unwrap().flatten().map(|entry| entry.path()).filter(finished).collect()
}

/// What a program that should go on and does not is doing: its threads,
/// read first, as they need no answer from it; its workers, by `tondo
/// blocked`; and its tasks, by a dump, which under `TONDO_WAKES=1` has the
/// last waits and wakes also of those that wait for time, as `tondo blocked`
/// does not.
fn standing(pid: u32) -> String {
    let dump = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("standing-{pid}.dump.json"));
    let (pid, dump) = (pid.to_string(), dump.to_str().unwrap());
    let mut told = format!("\nthreads of {pid}:\n{}\n", threads_of(&pid));
    for args in [&["blocked", &pid][..], &["dump", &pid, "--output", dump], &["dump", "read", dump, "tasks"]] {
        let mut asked = common::command(env!("CARGO_BIN_EXE_tondo"));
        let asked = asked.args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let (id, (done, output)) = (asked.id(), std::sync::mpsc::channel());
        std::thread::spawn(move || done.send(asked.wait_with_output()));
        // A program that stands still may never answer.
        let said = match output.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(output) => {
                let output = output.unwrap();
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
                format!("{}\n{}{}", output.status, text(&output.stdout), text(&output.stderr))
            }
            Err(_) => {
                unsafe { libc::kill(id as i32, libc::SIGKILL) };
                "no answer in 30 s\n".to_string()
            }
        };
        told.push_str(&format!("\ntondo {}: {said}", args.join(" ")));
    }
    told
}

fn listed(pid: u32) -> bool {
    tondo(&["ps", "--json"])["programs"].as_array().unwrap().iter().any(|p| p["pid"] == pid)
}

#[test]
fn ps_and_counters() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("observe");
    std::fs::create_dir_all(&dir).unwrap();
    // A name no other program running has, as the test asks for it by
    // name: with a fixed one, the same test of another run of this suite
    // answered to it too, and `counters` named two programs.
    let name = format!("watched-{}", std::process::id());
    std::fs::write(dir.join(format!("{name}.to")), PROGRAM).unwrap();
    let executable = dir.join(&name);
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", &format!("{name}.to"), "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());

    let mut child = common::command(&executable)
        .env("TONDO_DIAGNOSTICS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    assert!(listed(child.id()));

    // By name, as one program has it.
    let sample = tondo(&["counters", &name, "--count", "1", "--interval", "0.1", "--json"]);
    let value = |name: &str| {
        let counters = sample["counters"].as_array().unwrap();
        counters.iter().find(|c| c["name"] == name).map(|c| c["value"].as_i64().unwrap())
    };
    assert_eq!(sample["pid"], child.id());
    assert_eq!(value("program.orders"), Some(42));
    assert_eq!(value("program.queue length"), Some(5));
    assert_eq!(value("sockets.listening"), Some(1));
    assert_eq!(value("tasks.live"), Some(1));
    assert!(value("memory.held").unwrap() > 0);

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert!(!listed(child.id()));

    // Off unless asked for.
    let mut child = common::command(&executable).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert!(!listed(child.id()));
    drop(child.stdin.take());
    child.wait().unwrap();
    let _ = std::fs::remove_file(&executable);
    let _ = std::fs::remove_file(dir.join(format!("{name}.to")));
}

const IN_REGIONS: &str = r#"import std.console

fn work(count: Int): Int {
    var values: Array[Int] = []
    for i in 0..count {
        values.push(i * 2)
    }
    console.println("ready")
    let _ = console.flush()
    let _ = console.readLine()
    values.length()
}

fn main() {
    console.println("{work(200000)}")
}
"#;

/// A program that waits, with a task that waits too, until a line comes:
/// it says it is ready once its task has run.
const WAITING: &str = r#"import std.console

fn waits(started: Sender[Bool], stop: Receiver[Bool]) {
    started.send(true)
    _ = stop.receive()
}

fn main() {
    let (started, running) = channel[Bool](1)
    let (tell, stop) = channel[Bool](1)
    let job = spawn waits(started, stop)
    _ = running.receive()
    console.println("ready")
    let _ = console.flush()
    let _ = console.readLine()
    tell.close()
    job.wait()
}
"#;

/// Cancellation of a spawner parked on a full limit, which starts no task,
/// then of a task admitted under both limits. The spawner entered the first
/// limit twice, around the full one. Both limits must be free for the last
/// spawn and the parent must see the last sender go in either case. A
/// spawner cancelled once its spawn took a place is the case
/// tasks_limit_spawner_cancelled.to.
#[test]
fn cancellation_while_waiting_for_a_place_starts_no_task() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cancel-place");
    std::fs::create_dir_all(&dir).unwrap();
    let program = r#"import std.console
import std.sync
import std.tasks

fn hold(gate: Receiver[Unit]) {
    _ = gate.receive()
}

fn run(count: sync.Atomic[Int], moved: Sender[Int]) {
    _ = count.add(1)
    moved.send(1)
}

fn start(first: tasks.Limit, limit: tasks.Limit, count: sync.Atomic[Int], moved: Sender[Int]) {
    within first {
        within limit {
            within first {
                let job = spawn run(count, moved)
                _ = count.add(10)
                job.wait()
            }
        }
    }
}

fn main() {
    let count = sync.Atomic(0)
    let first = tasks.limit(1)
    let limit = tasks.limit(1)
    let (release, gate) = channel[Unit](1)
    let holder = within limit { spawn hold(gate) }
    let (send, received) = channel[Int](1)
    let waiting = spawn start(first, limit, count, send)
    console.println("ready")
    _ = console.flush()
    _ = console.readLine()
    waiting.cancel()
    console.println("cancelled {count.load()}, sent {received.receive() ?? 0}")
    release.close()
    holder.wait()

    let (tell, told) = channel[Int](1)
    let admitted = within first { within limit { spawn run(count, tell) } }
    _ = told.receive()
    admitted.cancel()
    console.println("admitted {count.load()}")
}
"#;
    std::fs::write(dir.join("place.to"), program).unwrap();
    let executable = dir.join("place");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "place.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = Started::new(
        common::command(&executable)
            .env("TONDO_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    // All three tasks wait: main for input, the holder on its channel
    // and the spawner for the holder's place.
    until_waiting(child.id(), 3, &dir.join("place.dump.json"));
    drop(child.stdin.take());
    let output = common::ended(child.take(), "the cancelled spawner");
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "cancelled 0, sent 0\nadmitted 1\n");
}

/// A profile of the tasks with no `--duration` shows those of a program
/// that runs at once; for one the command starts, which has only `main`
/// yet, it says to give one.
#[test]
fn a_tasks_profile_without_a_duration() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tasks_at_once");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("waiting.to"), WAITING).unwrap();
    let executable = dir.join("waiting");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "waiting.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = Started::new(
        common::command(&executable)
            .env("TONDO_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let file = dir.join("now.pprof");
    let pid = child.id().to_string();
    tondo(&["profile", &pid, "--tasks", "--output", file.to_str().unwrap(), "--json"]);
    let tasks = tondo(&["profile", "show", file.to_str().unwrap(), "--json"]);
    assert_eq!(tasks["total"], 2, "{tasks}");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let started = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "--tasks", "--", "waiting.to"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&started.stderr);
    assert!(!started.status.success() && said.contains("give `--duration <seconds>`"), "{said}");
}

const WALKING: &str = r#"import std.console
import std.env
import std.fs
import std.reflect
import std.time

fn nameOf[T: reflect.Reflect](): String {
    reflect.typeInfo[T]().qualifiedName()
}

/// Called by the library, from a module that no program imports.
fn held(entry: fs.Entry): Bool {
    match env.args().first() ?? "" {
        "falls" => panic("in a walk")
        "waits" => {
            console.println("ready")
            _ = console.readLine()
        }
        _ => {
            var sum = 0
            for n in 0..300000000 {
                sum = sum * 31 % 1000003 + n
            }
            console.println("{sum}")
        }
    }
    entry.path.isEmpty()
}

fn main(): !time.TimeError {
    if env.args().first() == "names" {
        console.println("{nameOf[time.DateTime]()} {nameOf[time.ZonedDateTime]()} {nameOf[time.TimeError]()}")
        _ = time.parseDateTime("no date")?
    }
    _ = fs.walk("tree", enter: held)
}
"#;

/// What a program's reader sees of a module that the library keeps for
/// itself is its short name, `files.walk`, in a trace, a dump, a profile and
/// an error, though the compiler's tables have it whole.
#[test]
fn the_librarys_own_modules_show_by_their_short_names() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("own_modules");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tree/inside")).unwrap();
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::write(dir.join("walking.to"), WALKING).unwrap();
    let command = |program: &str| {
        let mut command = common::command(program);
        command.current_dir(&dir).env("TONDO_DUMP", "off").env_remove("TONDO_PANIC_FORMAT");
        command
    };
    let run = |mut command: std::process::Command| {
        let output = command.output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    };
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let mut build = command(tondo);
    build.args(["build", "walking.to", "--output", "walking"]);
    assert!(build.status().unwrap().success());
    let executable = dir.join("walking");
    let walking = |mode: &str| {
        let mut command = command(executable.to_str().unwrap());
        command.arg(mode);
        command
    };
    let mut seen: Vec<(&str, String)> = Vec::new();

    // Types and an error that ends the program, as text and as JSON.
    let names = run(walking("names"));
    assert!(names.starts_with("time.DateTime time.ZonedDateTime time.TimeError\n"), "{names}");
    let mut ends = walking("names");
    ends.env("TONDO_PANIC_FORMAT", "json");
    let ended = run(ends);
    assert!(ended.contains("\"error_type\":\"time.TimeError\""), "{ended}");

    // A panic under a function of the library, as text, as JSON and as a dump.
    let mut falls = walking("falls");
    falls.env("TONDO_DUMP", dir.join("dumps"));
    seen.push(("the trace", run(falls)));
    let mut json = walking("falls");
    json.env("TONDO_PANIC_FORMAT", "json");
    seen.push(("the trace as JSON", run(json)));
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    seen.push(("the dump", std::fs::read_to_string(&dump).unwrap()));
    for view in ["stacks", "tasks"] {
        let mut read = command(tondo);
        read.args(["dump", "read", dump.to_str().unwrap(), view]);
        seen.push((view, run(read)));
    }

    // Where the time goes.
    let mut profile = command(tondo);
    profile.args(["profile", "--cpu", "--output", "cpu.pprof", "--", "./walking", "computes"]);
    assert!(profile.status().unwrap().success());
    let mut show = command(tondo);
    show.args(["profile", "show", "cpu.pprof", "--json"]);
    seen.push(("the profile", run(show)));

    // And in a program that runs: `ps`, a dump and a profile of its tasks.
    let mut waits = walking("waits");
    waits.env("TONDO_DIAGNOSTICS", "1").stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = Started::new(waits.spawn().unwrap());
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let pid = child.id().to_string();
    let mut ps = command(tondo);
    ps.args(["ps", "--json"]);
    let listed = run(ps);
    let live = dir.join("live.json");
    until_waiting(child.id(), 1, &live);
    seen.push(("the live dump", std::fs::read_to_string(&live).unwrap()));
    let mut tasks = command(tondo);
    tasks.args(["profile", &pid, "--tasks", "--output", "tasks.pprof"]);
    assert!(tasks.status().unwrap().success());
    let mut show = command(tondo);
    show.args(["profile", "show", "tasks.pprof", "--json"]);
    seen.push(("the profile of the tasks", run(show)));
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());

    for (what, text) in &seen {
        assert!(text.contains("files.walk"), "{what} does not name `files.walk`: {text}");
    }
    seen.extend([("the names", names), ("the error as JSON", ended), ("ps", listed)]);
    for (what, text) in &seen {
        for own in ["files", "datetime", "zoned", "environment", "streams", "formats", "panics"] {
            assert!(!text.contains(&format!("std.{own}.")), "{what} says `std.{own}`: {text}");
        }
    }
}

/// What regions hold shows beside the heap: the counters give the bytes
/// regions hold now and the values they made, and a dump what they hold
/// by site, sampled.
const COMPUTING: &str = "import std.console

fn spin(n: Int): Int {
    var total = 0
    for i in 0..n {
        total += i % 7
    }
    total
}

fn main() {
    var jobs = [spawn spin(4_000_000_000_000)]
    for _ in 1..8 {
        jobs.push(spawn spin(4_000_000_000_000))
    }
    console.println(\"started\")
    let _ = console.flush()
    _ = jobs.wait()
}
";

/// A dump on demand shows where each ready task waits and what each worker
/// runs, `blocked` says so, and nothing is a wake lost where no worker
/// sleeps: eight tasks that compute on one worker, and one the monitor puts
/// beside it, leave six ready. `why` names a task lost only once it stayed
/// ready through a hundred looks.
#[test]
fn a_dump_shows_the_schedulers_state() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-view");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("computing.to"), COMPUTING).unwrap();
    let executable = dir.join("computing");
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "computing.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(&executable)
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_WORKERS", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "started\n");
    let pid = child.id().to_string();
    let file = dir.join("computing.dump.json");
    tondo(&["dump", &pid, "--output", file.to_str().unwrap(), "--json"]);
    let mut dump: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let tasks = dump["tasks"].as_array().unwrap().clone();
    let workers = dump["scheduler"]["workers"].as_array().unwrap().clone();
    assert!(!workers.is_empty() && dump["scheduler"]["monitor"].is_string(), "{}", dump["scheduler"]);
    // Each worker's task runs, and each ready task is in the place of one of
    // them, as none retires here, or in the shared queue.
    for worker in workers.iter().filter(|worker| worker["task"].is_number()) {
        let task = tasks.iter().find(|task| task["id"] == worker["task"]).unwrap();
        assert_eq!(task["state"], "runs", "{worker} {task}");
    }
    let ready: Vec<&Value> = tasks.iter().filter(|task| task["ready"].is_object()).collect();
    assert!(ready.len() >= 6, "{}", dump["scheduler"]);
    for task in &ready {
        let at = &task["ready"];
        match at["in"].as_str().unwrap() {
            "next" | "own" => assert!(workers.iter().any(|worker| worker["worker"] == at["worker"]), "{task}"),
            place => assert_eq!(place, "shared", "{task}"),
        }
    }
    let why = tondo(&["dump", "read", file.to_str().unwrap(), "why", "--json"]);
    assert_eq!(why["why"]["lost"], json!([]), "{}", why["why"]);
    // Main's wait, the longest, then the ready tasks and the workers, each
    // on a line of its own; a task has its line once it has been still a
    // second.
    let said = until("a ready task's line in `blocked`", || {
        let blocked = common::command(env!("CARGO_BIN_EXE_tondo")).args(["blocked", &pid]).output().unwrap();
        let said = String::from_utf8_lossy(&blocked.stdout).into_owned();
        said.contains(" is ready ").then_some(said)
    });
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.iter().any(|line| line.starts_with("the longest wait: task 1,")), "{said}");
    assert!(lines.iter().any(|line| line.starts_with("workers: ") && line.contains("; monitor ")), "{said}");
    assert!(lines.iter().any(|line| line.starts_with("task ") && line.contains(" is ready ")), "{said}");
    for line in lines.iter().filter(|line| line.contains(" is ready ") || line.contains(" ready: ")) {
        assert!(line.starts_with("task ") || line.chars().next().is_some_and(|c| c.is_ascii_digit()), "{said}");
    }
    // Under a task's own line, the place alone.
    let read =
        common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", "read"]).arg(&file).arg("tasks").output().unwrap();
    let read = String::from_utf8_lossy(&read.stdout);
    assert!(read.contains("\n  in worker ") || read.contains("\n  beside worker "), "{read}");
    assert!(!read.contains("\n  task "), "{read}");
    // Through a hundred looks a task is a wake lost; through 99, not yet.
    let at = tasks.iter().position(|task| task["ready"].is_object()).unwrap();
    let id = dump["tasks"][at]["id"].clone();
    for (looks, lost) in [(99, false), (100, true)] {
        dump["tasks"][at]["ready"]["unmoved_looks"] = json!(looks);
        let marked = dir.join(format!("lost-{looks}.dump.json"));
        std::fs::write(&marked, dump.to_string()).unwrap();
        let why = tondo(&["dump", "read", marked.to_str().unwrap(), "why", "--json"]);
        let named: Vec<&Value> = why["why"]["lost"].as_array().unwrap().iter().map(|l| &l["task"]).collect();
        assert_eq!(named == [&id], lost, "{looks} looks: {}", why["why"]["lost"]);
        let text = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["dump", "read"])
            .arg(&marked)
            .arg("why")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&text.stdout);
        let sentence = format!("task {id} stayed ready ");
        assert_eq!(
            text.contains(&sentence) && text.contains("a wake the scheduler lost, not the program's"),
            lost,
            "{text}"
        );
    }
    // The tools give each place's fields as the runtime writes them, the
    // names they are read by: one shape of `ready` for each place.
    let places = [
        json!({ "in": "next", "worker": 0, "waited_ms": 5 }),
        json!({ "in": "own", "worker": 1, "untaken_ms": 7, "unmoved_looks": 3 }),
        json!({ "in": "shared" }),
    ];
    for (index, place) in places.iter().enumerate() {
        dump["tasks"][index]["ready"] = place.clone();
    }
    let placed = dir.join("placed.dump.json");
    std::fs::write(&placed, dump.to_string()).unwrap();
    let read = tondo(&["dump", "read", placed.to_str().unwrap(), "tasks", "--json"]);
    for (index, place) in places.iter().enumerate() {
        assert_eq!(&read["tasks"][index]["ready"], place, "{}", read["tasks"][index]);
    }
}

#[test]
fn counters_and_dumps_show_what_regions_hold() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("in_regions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("in_regions.to"), IN_REGIONS).unwrap();
    let executable = dir.join("in_regions");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "in_regions.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    // A sample every 4 KiB: at the default 512 KiB, the one value of 1.6 MB
    // is sampled in 96 runs of 100.
    let mut child = Started::new(
        common::command(&executable)
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_HEAP_RATE", "4096")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let pid = child.id().to_string();
    let sample = tondo(&["counters", &pid, "--count", "1", "--json"]);
    let value = |name: &str| {
        let counters = sample["counters"].as_array().unwrap();
        counters.iter().find(|c| c["name"] == name).map(|c| c["value"].as_i64().unwrap())
    };
    // 200,000 numbers, given their room before the loop: one value.
    assert!(value("memory.regions").unwrap() >= 1_600_000, "{sample}");
    assert_eq!(value("memory.region_allocations"), Some(1), "{sample}");
    let file = dir.join("in_regions.dump.json");
    let _ = std::fs::remove_file(&file);
    tondo(&["dump", &pid, "--output", file.to_str().unwrap(), "--json"]);
    let heap = tondo(&["dump", "read", file.to_str().unwrap(), "heap", "--json"]);
    let regions = &heap["heap"]["regions"];
    assert!(regions["bytes"].as_f64().unwrap() >= 1_000_000.0, "{heap}");
    assert_eq!(regions["sites"][0]["site"], "in_regions.to:6 in work", "{heap}");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

/// A program that computes until the profile of a tool has sampled it,
/// as its metrics say, rather than for a time a busy machine may outlast;
/// the turns are bounded only against a hang. `crunch` does a thousand
/// turns first, some 50 ms of a processor, which a loaded machine does
/// not shorten, and counts only the samples taken since it began: those of
/// the program's start, and of the workers its spawn starts, which a loaded
/// machine makes slow, are not its own, and once they were 20 it stopped
/// after 16 turns with none of its own.
const TRACED: &str = r#"import std.console
import std.diagnostics

fn fib(n: Int): Int {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

fn main() {
    let job = spawn crunch()
    console.println("{job.wait()}")
}

fn crunch(): Int {
    let before = sampled()
    var total = 0
    for i in 0..100_000 {
        total = total + fib(20 + i % 4)
        if i >= 1023 and i % 16 == 15 and sampled() - before >= 20 {
            break
        }
    }
    total
}

fn sampled(): Int {
    for metric in diagnostics.metrics() {
        if metric.name == "profile.samples" {
            return metric.value
        }
    }
    0
}
"#;

#[test]
fn trace_of_a_started_program() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trace");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("traced.to"), TRACED).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["trace", "--output", "out", "--", "traced.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let timeline: Value = serde_json::from_slice(&std::fs::read(dir.join("out.json")).unwrap()).unwrap();
    let events = timeline["traceEvents"].as_array().unwrap();
    let named = |name: &str| events.iter().any(|e| e["name"] == name);
    let missing: Vec<&str> = ["crunch", "main", "spawns crunch"].into_iter().filter(|n| !named(n)).collect();
    let names: Vec<&Value> = events.iter().map(|e| &e["name"]).collect();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(missing.is_empty() && !said.contains("the program"), "missing {missing:?} among {names:?}; {said}");
    let waits = events.iter().find(|e| e["name"] == "main" && e["args"]["then"] != "finished").unwrap();
    assert_eq!(waits["args"]["then"], "waits at traced.to:10 in main");
    let profile = std::fs::read_to_string(dir.join("out.folded")).unwrap();
    assert!(profile.lines().any(|line| line.contains(";crunch;fib")), "{profile}{said}");
    // A program that does not end well says how it ended; the name of one
    // of the files names both, its dots kept.
    std::fs::write(dir.join("fails.to"), "fn main() {\n    panic(\"no\")\n}\n").unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["trace", "--output", "fails.trace.json", "--", "fails.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && said.contains("; the program exited with status 101"), "{said}");
    assert!(dir.join("fails.trace.json").is_file() && dir.join("fails.trace.folded").is_file(), "{said}");
}

// Its texts are sent to a channel, which keeps them on the heap that the
// tools measure: in an array that `main` only pushes to, a region of
// `main` would take them.
const ALLOCATING: &str = r#"import std.console
import std.time

fn chunk(i: Int): String {
    "item {i} ".repeat(50)
}

fn sleeper() {
    time.sleep(time.seconds(10))
}

fn main() {
    let (keep, kept) = channel[String](20000)
    for i in 0..20000 {
        keep.send(chunk(i))
    }
    let jobs = [spawn sleeper(), spawn sleeper()]
    console.println("{kept.isClosed()}")
    time.sleep(time.seconds(10))
    _ = jobs
}
"#;

/// A profile of the processor counts the time its program took: each sample
/// weighs what its thread took since its sample before, by the thread's
/// own clock, so a sampler whose rounds come late, as macOS's came every
/// 8 ms for every 1, still adds up to the time that passed. The measure is
/// that clock: the program reads its thread's around `fib`, on its one
/// worker, which keeps `fib` on that thread, and the profile's weight of
/// `fib` is held to it. The program first computes until it was sampled, as
/// a thread's first sample weighs a period whatever the thread took before.
/// The process's clock, C's `clock()`, was the measure before, and it counts
/// what the profile leaves out by design: the start before the sampling, and
/// the thread that sends the profile to the tool, whose time is the
/// profile's own. With four loops busy on the program's two processors, the
/// profile counted down to 0.62 of the process's time in 40 runs, where it
/// counted 0.99 to 1.00 of the thread's in all 40; in other such runs the
/// thread that sends the profile took up to 13 ms while `fib` took 131.
#[test]
fn a_cpu_profile_counts_the_processor_time_taken() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-time");
    std::fs::create_dir_all(&dir).unwrap();
    let program = r#"import std.console
import std.diagnostics
import std.env
import std.ffi

extern type Timespec = { seconds: Int, nanoseconds: Int }

extern fn clock_gettime(clock: ffi.CInt, at: Pointer[Timespec]): ffi.CInt

/// The processor time the thread that runs has taken, in microseconds, by
/// C's `CLOCK_THREAD_CPUTIME_ID`, 16 on macOS and 3 on Linux.
fn threadTime(): Int {
    let thread: ffi.CInt = if env.build().target.endsWith("macos") { 16 } else { 3 }
    let at = ffi.allocate[Timespec]()
    let time = unsafe {
        _ = clock_gettime(thread, at)
        at.read()
    }
    unsafe { ffi.free(at) }
    time.seconds * 1_000_000 + time.nanoseconds / 1000
}

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

fn sampled(): Int {
    for metric in diagnostics.metrics() {
        if metric.name == "profile.samples" {
            return metric.value
        }
    }
    0
}

/// Computes until the profile has taken two samples since it began; the
/// turns are bounded only against a hang.
fn warm(): Int {
    let before = sampled()
    var total = 0
    for i in 0..1_000_000_000 {
        total = total + i % 7
        if i % 1024 == 0 and sampled() - before >= 2 {
            break
        }
    }
    total
}

fn main() {
    _ = warm()
    let before = threadTime()
    let found = fib(38)
    let used = threadTime() - before
    console.println("{found}")
    console.println("took {used}")
}
"#;
    std::fs::write(dir.join("clocked.to"), program).unwrap();
    let tondo = |args: &[&str], workers: Option<&str>| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(args).current_dir(&dir);
        if let Some(workers) = workers {
            command.env("TONDO_WORKERS", workers);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    tondo(&["build", "clocked.to", "--output", "clocked"], None);
    // The program writes its number and the processor time `fib` took, in
    // microseconds, on one worker.
    let out = tondo(&["profile", "--cpu", "--json", "--output", "clocked.pprof", "--", "./clocked"], Some("1"));
    let took: i64 =
        out.lines().find_map(|line| line.strip_prefix("took ")?.parse::<i64>().ok()).expect("its time") / 1000;
    let shown: Value = serde_json::from_str(&tondo(&["profile", "show", "clocked.pprof", "--json"], None)).unwrap();
    let functions = shown["functions"].as_array().expect("the functions of the profile");
    let fib = functions.iter().find(|function| function["function"] == "fib").expect("fib in the profile");
    let counted = fib["cum"].as_i64().expect("the time of fib") / 1_000_000;
    // Within a tenth over, for the clocks' rounding. Under by up to a
    // quarter: what the thread took after its last sample in `fib` is
    // counted in the sample after it, which is not in `fib`; on CI's virtual
    // Macs, whose sampler wakes every 8 to 13 ms, that is up to a round.
    assert!(
        counted * 4 >= took * 3 && counted * 10 <= took * 11,
        "the profile counts {counted} ms of processor time in fib, and fib took {took} ms of its thread's: {fib}"
    );
}

/// A program that waits while its processor is profiled gives no sample,
/// and the profile says that it waited and how to see where, never that
/// tondo's sampling failed it. One the command starts may give a sample or
/// two of its start. Of its threads, only those that serve the tools, as
/// the one that sends the profile, are not sampled; the monitor sleeps while
/// the program waits, and the checker's looks take far less than a sample.
#[test]
fn a_cpu_profile_of_a_program_that_waits_says_it_waited() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-waits");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn main() {\n    console.println(\"waiting\")\n    \
                   let _ = console.flush()\n    time.sleep(time.seconds(30))\n}\n";
    std::fs::write(dir.join("sleeping.to"), program).unwrap();
    let executable = dir.join("sleeping");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "sleeping.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let waited = |profile: &Value| {
        let why = profile["no_samples"].as_str().unwrap_or_default();
        assert!(
            profile["samples"] == 0 && why.contains("it waited") && why.contains("--tasks") && !why.contains("tondo's"),
            "{profile}"
        );
    };
    let mut child = Started::new(
        common::command(&executable).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "waiting\n");
    let file = dir.join("attached.pprof");
    let pid = child.id().to_string();
    waited(&tondo(&["profile", &pid, "--cpu", "--duration", "1", "--output", file.to_str().unwrap(), "--json"]));
    drop(child);
    let started = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "--cpu", "--duration", "1", "--output", "started.pprof", "--json", "--", "./sleeping"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&started.stdout);
    assert!(started.status.success(), "{out}{}", String::from_utf8_lossy(&started.stderr));
    let line = out.lines().find(|line| line.starts_with('{')).expect("the profile's JSON");
    let profile: Value = serde_json::from_str(line).unwrap();
    if profile["samples"] == 0 {
        waited(&profile);
    }
}

#[test]
fn profiles_time_memory_and_tasks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("busy.to"), TRACED).unwrap();
    std::fs::write(dir.join("allocating.to"), ALLOCATING).unwrap();
    let run = |args: &[&str]| {
        let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let show = |args: &[&str]| -> Value {
        serde_json::from_str(&run(&[&["profile", "show"], args, &["--json"]].concat())).unwrap()
    };
    // Processor time, by function and by the program's own lines.
    // `crunch` has little time of its own, so it ranks after most functions
    // that have some, which an emulator gives more of.
    run(&["profile", "--output", "cpu.pprof", "--", "busy.to"]);
    let cpu = show(&["cpu.pprof", "--top", "1000"]);
    assert_eq!(
        (&cpu["format"], &cpu["type"], &cpu["unit"]),
        (&json!("tondo-profile-show-0.1/1"), &json!("cpu"), &json!("nanoseconds"))
    );
    let functions: Vec<&str> =
        cpu["functions"].as_array().unwrap().iter().map(|f| f["function"].as_str().unwrap()).collect();
    assert!(functions.contains(&"fib") && functions.contains(&"crunch"), "{cpu}");
    // The runtime's functions have their names too, from the executable's
    // symbols, on macOS as elsewhere.
    assert!(functions.iter().any(|f| f.starts_with("tondo_runtime::")), "{cpu}");
    let fib = cpu["lines"].as_array().unwrap().iter().find(|l| l["function"] == "fib").expect("a line of fib");
    assert_eq!((&fib["file"], &fib["line"]), (&json!("busy.to"), &json!(5)), "{cpu}");
    assert!(fib["source"].as_str().unwrap().contains("fib(n - 1) + fib(n - 2)"), "{fib}");
    let text = run(&["profile", "show", "cpu.pprof", "--lines", "--top", "3"]);
    assert!(text.contains("busy.to:5 in fib  if n < 2 { n } else { fib(n - 1) + fib(n - 2) }"), "{text}");
    run(&["profile", "show", "cpu.pprof", "--html", "flame.html"]);
    let page = std::fs::read_to_string(dir.join("flame.html")).unwrap();
    assert!(page.contains("<svg") && page.contains("<title>fib") && !page.contains("<script"), "{page}");
    // By the instructions each thread runs, which a busy machine does not
    // move: Linux's, where the system lets a program count them; and as
    // where it does not, which the profile says and refuses.
    for uncounted in [false, true] {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command
            .args(["profile", "--instructions", "--output", "instructions.pprof", "--", "busy.to"])
            .current_dir(&dir);
        if uncounted {
            common::uncounted(&mut command);
        }
        let counted = command.output().unwrap();
        let said = String::from_utf8_lossy(&counted.stderr);
        if uncounted || !cfg!(target_os = "linux") || said.contains("profile by time with --cpu") {
            assert!(said.contains("profile by time with --cpu") && !counted.status.success(), "{said}");
        } else {
            assert!(counted.status.success(), "{said}");
            let instructions = show(&["instructions.pprof", "--top", "1000"]);
            assert_eq!((&instructions["type"], &instructions["unit"]), (&json!("instructions"), &json!("count")));
            let fib = instructions["lines"].as_array().unwrap().iter().find(|l| l["function"] == "fib");
            assert!(fib.is_some_and(|l| l["line"] == 5), "{instructions}");
        }
    }
    // Memory, as the program left it: what it holds and what it allocated.
    // A sample every 64 KiB: at the default 512 KiB, the 11 MB it holds are
    // about 21 samples, and one run in a few thousand passed the bounds.
    let sampled = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "--memory", "--duration", "2", "--output", "memory.pprof", "--", "allocating.to"])
        .env("TONDO_HEAP_RATE", "65536")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(sampled.status.success(), "{}", String::from_utf8_lossy(&sampled.stderr));
    let memory = show(&["memory.pprof"]);
    assert_eq!(memory["type"], "inuse_space", "{memory}");
    let types = ["alloc_objects", "alloc_space", "inuse_objects", "inuse_space", "region_objects", "region_space"];
    assert_eq!(memory["types"], json!(types));
    // Twenty thousand strings of about 550 bytes, estimated from samples.
    let held = memory["total"].as_i64().unwrap();
    assert!((4_000_000..20_000_000).contains(&held), "{memory}");
    let line = &memory["lines"][0];
    assert_eq!((&line["file"], &line["line"]), (&json!("allocating.to"), &json!(5)), "{memory}");
    // Where each task waits.
    run(&["profile", "--tasks", "--duration", "1", "--output", "tasks.pprof", "--", "allocating.to"]);
    let tasks = show(&["tasks.pprof"]);
    assert_eq!(tasks["total"], 3, "{tasks}");
    let sleeping = tasks["lines"].as_array().unwrap().iter().find(|l| l["line"] == 9).expect("the sleepers' line");
    assert_eq!(sleeping["flat"], 2, "{tasks}");
    // Whether the program stood still for its tasks to be seen, as data.
    let told = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "--tasks", "--duration", "1", "--output", "still.pprof", "--json", "--", "allocating.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    // The program's own output comes first.
    let said = String::from_utf8_lossy(&told.stdout);
    let told: Value = serde_json::from_str(said.lines().last().unwrap_or_default()).unwrap_or_default();
    assert_eq!(told["stopped"], true, "{said}");
    // What goes with what.
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "--cpu", "--memory", "--", "busy.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("a profile is of one thing"));
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["profile", "show", "cpu.pprof", "--sample", "space"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("the profile has no `space`: it has samples, cpu"));
}

const HOST_SAMPLED: &str = r#"import std.console
import std.env
import std.http
import std.profile

fn hellos(client: http.Client): Int ! http.HttpError {
    var length = 0
    for _ in 0..10 {
        length += client.get("/hello")?.text()?.length()
    }
    length
}

fn served(client: http.Client): Int ! http.HttpError {
    var length = 0
    for read in (for _ in 0..16 { spawn hellos(client) }).waitOrCancel()? {
        length += read
    }
    length
}

fn main(): !http.HttpError {
    let late = env.args().contains("late")
    if not late {
        profile.startMemory(every: 1)
    }
    var app = http.App()
    app.get("/hello", () => "hello")
    let server = app.start()?
    let client = http.Client(baseUrl: server.url())
    var length = served(client)?
    if late {
        profile.startMemory(every: 1)
        length += served(client)?
    }
    server.stop()
    let stacks = profile.memory().folded().lines()
    let polled = stacks.filter(s => s.contains("turn_host") and not s.contains("tondo_rt_main"))
    // A task's own stack names them too, as it hands the future over.
    let bound = stacks.filter(
        s =>
            s.contains("tokio::runtime::scheduler") and
                s.contains("tondo_rt_http_listen") and
                not s.contains("tasks::trampoline"),
    )
    let (workers, threads) = (polled.length() > 0, bound.length() > 0)
    console.println("{length} bytes, on workers {workers}, on the runtime's threads {threads}")
}
"#;

/// A profile of the processor time takes a few blocks of the heap however
/// many samples it has, so that one taken under the heap's check leaves it the
/// blocks it checks.
#[test]
fn a_profile_leaves_the_heaps_check_its_blocks() {
    let program = "\
import std.console
import std.env
import std.profile

fn spin(rounds: Int): Int {
    var total = 0
    for n in 0..rounds {
        total = (total + n * 7) % 1_000_003
    }
    total
}

fn main() {
    let cpu = profile.startCpu()
    var total = 0
    for _ in 0..(Int.parse(env.args()[0]) ?? 1) {
        total += spin(1_000_000)
    }
    var nanos = 0
    for line in cpu.stop().folded().lines() {
        nanos += Int.parse(line.split(\" \").last() ?? \"\") ?? 0
    }
    console.println(\"{total} {nanos / 1_000_000}\")
}
";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-blocks");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("spins.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "spins.to", "--output", "spins"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The names of the runtime's functions take some 4,000 blocks, whatever
    // was sampled. With a sample for each millisecond, or for four where the
    // system's clock is slower, ten blocks for each went past the bound in
    // these three seconds.
    const BLOCKS: u64 = 10_000;
    // Twice the rounds until there are as many, up to eight times the first,
    // which take the fastest machine longer than that: samples that stop
    // coming fail the test soon.
    let mut took = 0;
    for rounds in (0..4).map(|n| 800 << n) {
        let run = common::command(dir.join("spins"))
            .arg(rounds.to_string())
            .env("TONDO_HEAP_CHECK", "1")
            .env("TONDO_HEAP_CHECK_BLOCKS", BLOCKS.to_string())
            .output()
            .unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(run.status.success() && stderr.is_empty(), "{rounds} rounds: {stdout}{stderr}");
        took = stdout.split_whitespace().last().and_then(|ms| ms.parse().ok()).expect(&stdout);
        if took > 3000 {
            break;
        }
    }
    assert!(took > 3000, "only {took} ms sampled");
}

/// What a profile takes to be made is not the program's: no profile of memory
/// has it, neither the first, which looks up the names of the runtime's
/// functions for all, nor one after it, nor the difference of two, whichever
/// other profiles are taken between them.
#[test]
fn no_profile_of_memory_has_the_work_of_a_profile() {
    let program = r#"import std.console
import std.profile
import std.time

fn fill(send: Sender[String]) {
    for n in 0..64 {
        send.send("entry {n} ".repeat(600))
    }
}

fn own(made: profile.Profile): Array[String] {
    made
        .folded()
        .lines()
        .filter(s => s.contains("tondo_rt_profile") or s.contains("::profiling::") or s.contains("::symbols::"))
        // What it gives the program is the program's.
        .filter(s => not s.contains("profile_folded"))
}

fn main() {
    profile.startMemory(every: 1)
    profile.startBlocking(every: time.nanoseconds(1))
    profile.startContention(every: time.nanoseconds(1))
    let cpu = profile.startCpu()
    let (send, receive) = channel[String](64)
    (spawn fill(send)).wait()
    let first = profile.memory()
    let others = [cpu.period(), profile.tasks(), profile.blocking(), profile.contention(), cpu.stop()]
    let second = profile.memory()
    let since = profile.memory().since(second)
    let last = profile.memory()
    for made in [first, second, since, last] {
        for stack in own(made) {
            console.println(stack)
        }
    }
    let filled = first.folded().lines().filter(s => s.contains("fill")).length() > 0
    console.println("{filled} {others.length()} {(receive.receive() ?? "").length()}")
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-own-work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("own.to"), program).unwrap();
    let run = common::command(env!("CARGO_BIN_EXE_tondo")).args(["run", "own.to"]).current_dir(&dir).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert_eq!(stdout, "true 5 4800\n", "{stderr}");
}

/// What the host's futures allocate, outside any task, is sampled with its
/// stack. A worker polls them in its turns: one that ran before the
/// sampling began, with no tools to watch it, looks its stack up at its
/// first turn after. The threads of the runtime of HTTP, as the one that
/// polls what binds the server's socket, look theirs up as they start,
/// while the sampling runs. The cases cannot hold the first, as they run
/// with the tools from the start, and their schedules with no workers.
#[test]
fn a_memory_profile_samples_the_hosts_futures_with_their_stacks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-host");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sampled.to"), HOST_SAMPLED).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "sampled.to", "--output", "sampled"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = |when: &str| {
        let output = common::command(dir.join("sampled"))
            .arg(when)
            .env_remove("TONDO_DIAGNOSTICS")
            .env("TONDO_WORKERS", "4")
            .output()
            .unwrap();
        assert!(output.status.success(), "{when}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(run("late"), "1600 bytes, on workers true, on the runtime's threads false\n");
    assert_eq!(run("early"), "800 bytes, on workers true, on the runtime's threads true\n");
}

const LABELED: &str = r#"import std.profile

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

// A context's field marked `@label` is a label too (language 11.16).
context Route = {
    @label("endpoint") path: String = ""
}

fn users(): Int {
    with Route { path: "/users" }
    fib(25)
}

fn main() {
    for _ in 0..4000 {
        users()
        profile.withLabels(["endpoint": "/orders"], () { fib(23) })
    }
}
"#;

#[test]
fn profiles_carry_labels() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("profile-labels");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("labeled.to"), LABELED).unwrap();
    let run = |args: &[&str]| {
        let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    run(&["profile", "--output", "labeled.pprof", "--", "labeled.to"]);
    let shown: Value = serde_json::from_str(&run(&["profile", "show", "labeled.pprof", "--json"])).unwrap();
    let labels: Vec<(&str, &str, i64)> = shown["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["label"].as_str().unwrap(), l["value"].as_str().unwrap(), l["total"].as_i64().unwrap()))
        .collect();
    // fib(25) takes more than twice what fib(23) does.
    let [("endpoint", "/users", users), ("endpoint", "/orders", orders)] = labels[..] else { panic!("{shown}") };
    assert!(users > orders, "{shown}");
    let text = run(&["profile", "show", "labeled.pprof"]);
    assert!(text.contains("by label:\n") && text.contains("%  endpoint=/users\n"), "{text}");
}

// Its texts are sent to a channel, which keeps them on the heap that the
// tools measure: in an array that `main` only pushes to, a region of
// `main` would take them.
const DUMPED: &str = r#"import std.console

context Request = {
    id: String = ""
}

fn sleeper(woken: Receiver[Int]) {
    let _ = woken.receive()
}

fn main() {
    let (keep, kept) = channel[String](80000)
    for i in 0..80000 {
        keep.send("entry {i} ".repeat(10))
    }
    let (wake, woken) = channel[Int]()
    with Request { id: "r9" }
    let job = spawn sleeper(woken)
    console.println("ready {kept.isClosed()}")
    let _ = console.flush()
    let _ = console.readLine()
    wake.send(0)
    _ = job
}
"#;

#[test]
fn dumps_of_a_running_program_and_at_a_panic() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dumped.to"), DUMPED).unwrap();
    let executable = dir.join("dumped");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "dumped.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = common::command(&executable)
        .env("TONDO_DIAGNOSTICS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    let file = dir.join("running.dump.json");
    let read = |view: &[&str]| tondo(&[&["dump", "read", file.to_str().unwrap()], view, &["--json"]].concat());
    // The tasks get to their waits after the program says it is ready.
    let tasks = until_waiting(child.id(), 2, &file);
    drop(child.stdin.take());
    child.wait().unwrap();

    let task = |runs: &str| {
        let found = tasks.as_array().unwrap().iter().find(|t| t["runs"] == runs);
        found.unwrap_or_else(|| panic!("no task runs {runs} in {tasks}")).clone()
    };
    assert_eq!(task("main")["state"], "waits");
    assert_eq!(task("main")["at"], "dumped.to:21 in main");
    assert_eq!(task("sleeper")["at"], "dumped.to:8 in sleeper");
    assert_eq!(task("sleeper")["spawned"][0], "dumped.to:18 in main");
    // The task it starts has its contexts.
    let contexts = json!([{ "name": "Request", "fields": { "id": "\"r9\"" } }]);
    assert_eq!(task("main")["contexts"], contexts);
    assert_eq!(task("sleeper")["contexts"], contexts);
    // About 8 MiB of strings, from where the program made them: with a
    // sample every 512 KiB, a run without one is as good as impossible.
    let heap = read(&["heap"])["heap"].clone();
    let strings = heap["sites"].as_array().unwrap().iter().find(|s| s["kind"] == "String");
    let strings = strings.unwrap_or_else(|| panic!("no strings in {heap}"));
    assert_eq!(strings["site"], "dumped.to:14 in main");
    assert!(heap["bytes"].as_f64().unwrap() > 500_000.0, "{heap}");

    // At a panic, with TONDO_DUMP.
    std::fs::write(dir.join("panics.to"), "fn main() {\n    let values = [1]\n    let _ = values[3]\n}\n").unwrap();
    let crashes = dir.join("crashes");
    std::fs::create_dir_all(&crashes).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "panics.to"])
        .env("TONDO_DUMP", &crashes)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("a dump of the program is in"));
    let dump = std::fs::read_dir(&crashes).unwrap().next().unwrap().unwrap().path();
    let summary = tondo(&["dump", "read", dump.to_str().unwrap(), "--json"]);
    let summary = summary["summary"].as_str().unwrap();
    assert!(summary.contains("dumped at a panic") && summary.contains("1 runs panics.to:3 in main"), "{summary}");
}

/// A task that waits, deep in the runtime, keeps in a dump what its code
/// had in registers: the runtime's frames saved them, and the tables of
/// unwinding of the executable say where, on Linux and on macOS. The other
/// task fails only once a dump has shown both waiting, `main` in its wait for
/// it: on a busy machine `main` may otherwise not have reached its wait yet.
#[test]
fn a_dump_keeps_the_bindings_of_a_task_that_waits() {
    use std::io::Write;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-waits");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn total(items: Array[String]): Int {\n    let prices = [3, 4]\n    _ = console.readLine()\n    prices[items.length()]\n}\n\nfn main() {\n    let items = [\"a\", \"b\", \"c\"]\n    let job = spawn total(items)\n    console.println(\"ready\")\n    let _ = console.flush()\n    console.println(\"{items.length()} {job.wait()}\")\n}\n";
    std::fs::write(dir.join("waits.to"), program).unwrap();
    let executable = dir.join("waits");
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "waits.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let dumps = dir.join("dumps");
    std::fs::create_dir_all(&dumps).unwrap();
    let mut child = common::command(&executable)
        .env("TONDO_DUMP", &dumps)
        .env("TONDO_DIAGNOSTICS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // It serves the tools from its start, which its first line comes after.
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    until_waiting(child.id(), 2, &dir.join("waiting.dump.json"));
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    assert!(!child.wait().unwrap().success());
    let dump = dumps_in(&dumps).pop().expect("the dump of the panic");
    let locals = tondo(&["dump", "read", dump.to_str().unwrap(), "locals", "1", "--json"]);
    assert_eq!(locals["locals"]["at"], "waits.to:14 in main", "{locals}");
    let bindings: Vec<String> = locals["locals"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            format!(
                "{}: {} = {}",
                b["name"].as_str().unwrap(),
                b["type"].as_str().unwrap(),
                b["value"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(bindings, ["items: Array[String] = [\"a\", \"b\", \"c\"]", "job: Join[Int] = Join[Int]"], "{locals}");
}

/// A task that ends lets go of its contexts, which may wait: a dump meanwhile
/// reads none of what is gone, where the heap's check ends the program.
#[test]
fn a_dump_of_a_task_that_lets_go_of_its_contexts() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-contexts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let executable = dir.join("ends");
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases/run/context_end_waits.to"))
        .arg("--output")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command(&executable)
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_HEAP_CHECK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut wrote = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    wrote.read_line(&mut line).unwrap();
    // `main` for a line, `long` for its channel and `last` for `long`.
    let tasks = until_waiting(child.id(), 3, &dir.join("ends.dump.json"));
    assert!(!tasks.to_string().contains("name name"), "{tasks}");
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut rest = String::new();
    wrote.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(rest, "ended 2\n");
}

/// A program in another file system, as another container's whose
/// processes this one shares (`kubectl debug`, `docker run
/// --pid=container:`), is reached through `/proc`: here, one in a
/// namespace of its own with a `/tmp` of its own, as `unshare` makes,
/// where a machine allows it.
#[test]
#[cfg(target_os = "linux")]
fn the_tools_reach_a_program_in_another_file_system() {
    let isolated = |command: &str| {
        let mut unshare = common::command("unshare");
        unshare.args(["--user", "--map-root-user", "--mount", "sh", "-c"]);
        unshare.arg(format!("mount -t tmpfs none /tmp && {command}"));
        unshare
    };
    if !isolated("true").output().is_ok_and(|output| output.status.success()) {
        eprintln!("not checked: this machine makes no namespaces for a user");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("elsewhere");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("isolated.to"), PROGRAM).unwrap();
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "isolated.to", "--output", "isolated"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = isolated(&format!("exec {}", dir.join("isolated").display()))
        .env("TONDO_DIAGNOSTICS", "1")
        .env_remove("TMPDIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    assert!(listed(child.id()));
    let sample = tondo(&["counters", &child.id().to_string(), "--count", "1", "--json"]);
    let orders = sample["counters"].as_array().and_then(|c| c.iter().find(|c| c["name"] == "program.orders"));
    assert_eq!(orders.map(|c| &c["value"]), Some(&serde_json::json!(42)), "{sample}");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

/// With no `TONDO_DUMP`, a crash leaves its dump, values and all, in the
/// cache of Tondo, where only its user can read it, the latest 20 kept; with
/// `TONDO_DUMP=off`, none.
#[test]
fn a_crash_leaves_a_dump_by_itself() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("crash-dumps");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "type Order = { id: Int }\n\nfn main() {\n    let order = Order { id: 42 }\n    let values = [order.id]\n    let _ = values[3]\n}\n";
    std::fs::write(dir.join("falls.to"), program).unwrap();
    let cache = dir.join("cache");
    let dumps = cache.join("tondo/dumps");
    let run = |dump: Option<&str>| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["run", "falls.to"]).env("XDG_CACHE_HOME", &cache).env_remove("TONDO_DUMP").current_dir(&dir);
        command.envs(dump.map(|value| ("TONDO_DUMP", value)));
        String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned()
    };
    let said = run(None);
    assert!(said.contains(&format!("a dump of the program is in {}", dumps.display())), "{said}");
    let mode = std::fs::metadata(&dumps).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
    let dump = std::fs::read_dir(&dumps).unwrap().next().unwrap().unwrap().path();
    let locals = tondo(&["dump", "read", dump.to_str().unwrap(), "locals", "--json"]);
    assert!(locals.to_string().contains("42"), "{locals}");
    // Of many, the latest 20 stay.
    for n in 0..25 {
        std::fs::write(dumps.join(format!("old-{n}.dump.json")), "{}").unwrap();
    }
    run(None);
    assert_eq!(std::fs::read_dir(&dumps).unwrap().count(), 20);
    // None when asked so.
    let before = std::fs::read_dir(&dumps).unwrap().count();
    assert!(!run(Some("off")).contains("a dump of the program"));
    assert_eq!(std::fs::read_dir(&dumps).unwrap().count(), before);
    // In the error output, which the logs of a container or of CI keep:
    // read back from the log, as one prefixes each line with its time.
    let said = run(Some("stderr"));
    assert!(said.contains("-----BEGIN TONDO DUMP-----") && !said.contains("a dump of the program is in"), "{said}");
    let log = dir.join("program.log");
    let prefixed: String = said.lines().map(|line| format!("2026-11-14T10:00:00Z stderr F {line}\n")).collect();
    std::fs::write(&log, prefixed).unwrap();
    let locals = tondo(&["dump", "read", log.to_str().unwrap(), "locals", "--json"]);
    assert!(locals.to_string().contains("42"), "{locals}");
    // A directory given that is not there yet is made, for its user alone.
    let given = dir.join("volume/dumps");
    assert!(run(given.to_str()).contains(&format!("a dump of the program is in {}", given.display())));
    assert_eq!(std::fs::metadata(&given).unwrap().permissions().mode() & 0o777, 0o700);
    // Where none can be made, as in a container whose files are read-only,
    // it says why and what to give instead.
    std::fs::write(dir.join("not-a-directory"), "").unwrap();
    let said = run(dir.join("not-a-directory/dumps").to_str());
    assert!(said.contains("cannot write a dump to") && !said.contains("chmod"), "{said}");
    let built = common::command(env!("CARGO_BIN_EXE_tondo")).args(["build", "falls.to"]).current_dir(&dir).status();
    assert!(built.unwrap().success());
    let mut command = common::command(dir.join("falls"));
    command.env("XDG_CACHE_HOME", dir.join("not-a-directory")).env_remove("TONDO_DUMP");
    let said = String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned();
    assert!(said.contains("cannot be made") && said.contains("give TONDO_DUMP `stderr`"), "{said}");
    // Nor in the temporary directory, where there is no `HOME`: what works in that
    // container goes first.
    let mut command = common::command(dir.join("falls"));
    command.env_remove("XDG_CACHE_HOME").env_remove("TONDO_DUMP").env("HOME", "").env("TMPDIR", dir.join("nowhere"));
    let said = String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned();
    let advice = ["cannot be made", "give TONDO_DUMP `stderr`", "a volume", "`off`", "set XDG_CACHE_HOME or HOME"];
    let places = advice.map(|words| said.find(words));
    assert!(places.is_sorted() && places[0].is_some(), "{said}");
    // In a container, how the dump leaves it.
    let mut command = common::command(dir.join("falls"));
    command.env("TONDO_DUMP", dir.join("contained")).env("KUBERNETES_SERVICE_HOST", "10.0.0.1");
    let said = String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned();
    assert!(said.contains("it leaves the container with `docker cp <container>:"), "{said}");
    // Which does not reach a tmpfs, as Linux's /dev/shm is.
    if cfg!(target_os = "linux") && Path::new("/dev/shm").is_dir() {
        let shm = Path::new("/dev/shm").join(format!("tondo-observe-{}", std::process::id()));
        let mut command = common::command(dir.join("falls"));
        command.env("TONDO_DUMP", &shm).env("KUBERNETES_SERVICE_HOST", "10.0.0.1");
        let said = String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned();
        let _ = std::fs::remove_dir_all(&shm);
        assert!(
            said.contains("it is on a tmpfs, which `docker cp` does not reach") && !said.contains("docker cp <"),
            "{said}"
        );
    }
}

/// The directory of a program, `app`, built with a library of C, `code` its
/// source, with `options`; nothing without a compiler of C.
fn built_with_c(name: &str, code: &str, program: &str, options: &[&str]) -> Option<PathBuf> {
    if common::command("cc").arg("--version").output().is_err() {
        return None;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("part.c"), code).unwrap();
    let mut compiles = common::command("cc");
    compiles.args(["-c", "-O1", "part.c", "-o", "part.o"]).current_dir(&dir);
    if options.contains(&"--static") {
        // A static program has musl, which lacks the checked names that glibc's headers
        // give, as Ubuntu's compiler asks by itself.
        compiles.arg("-U_FORTIFY_SOURCE");
    }
    let compiled = compiles.output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let archived = common::command("ar").args(["rcs", "libpart.a", "part.o"]).current_dir(&dir).output().unwrap();
    assert!(archived.status.success(), "{}", String::from_utf8_lossy(&archived.stderr));
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n\n[native]\nlibraries = [\"libpart.a\"]\n")
        .unwrap();
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", ".", "--output", "app"]).args(options).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    Some(dir)
}

/// A program built with a library of C, `code` its source, run to its end:
/// its exit's signal, its output and its error output.
fn with_c(name: &str, code: &str, program: &str) -> Option<(Option<i32>, String, String)> {
    use std::os::unix::process::ExitStatusExt;
    let dir = built_with_c(name, code, program, &[])?;
    let child = common::command(dir.join("app"))
        .env("TONDO_DUMP", dir.join("dumps"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = common::ended(child, name);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Some((output.status.signal(), text(&output.stdout), text(&output.stderr)))
}

/// A fault at the program's exit, in a destructor of C, which musl runs
/// with the dynamic linker's lock held, ends with its report and its
/// dump: the copy that reads the values takes no lock of libc's, where
/// `fork` waited for that one forever.
#[test]
fn a_fault_at_exit_ends_with_its_report() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let code = "static volatile int armed;\n\nvoid arm(void) {\n    armed = 1;\n}\n\n\
        __attribute__((destructor)) static void at_exit(void) {\n    if (armed) {\n        \
        volatile int *nowhere = 0;\n        *nowhere = 1;\n    }\n}\n";
    let program = "import std.console\n\nextern fn arm()\n\nfn main() {\n    unsafe { arm() }\n    console.println(\"armed\")\n}\n";
    let Some((signal, stdout, stderr)) = with_c("fault-at-exit", code, program) else { return };
    assert_eq!(signal, Some(libc::SIGSEGV), "{stderr}");
    assert_eq!(stdout, "armed\n");
    assert!(stderr.contains("fatal: SIGSEGV: invalid memory access at 0x0"), "{stderr}");
    assert!(stderr.contains("a dump of the program is in") && !stderr.contains("did not finish"), "{stderr}");
}

/// A fault at a function's first instruction, as arm64 has a stack overflow,
/// is in that function: its dump names it, and no line says that it is in the
/// runtime. Here C, which the function calls once, makes that instruction one
/// that the processor refuses: it is where the function keeps its caller's
/// frame, the nearest such place before the call.
#[test]
fn a_fault_at_a_functions_first_instruction_is_in_it() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let code = r#"
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#if defined(__x86_64__)
static const unsigned char keeps[] = {0x55, 0x48, 0x89, 0xe5}, refused[] = {0x0f, 0x0b};
#else
static const unsigned char keeps[] = {0xfd, 0x7b, 0xbf, 0xa9}, refused[] = {0, 0, 0, 0};
#endif

int spoils(void) {
    char *at = __builtin_return_address(0);
    while (memcmp(at, keeps, sizeof keeps) != 0) at--;
    uintptr_t size = sysconf(_SC_PAGESIZE);
    if (mprotect((void *)((uintptr_t)at & ~(size - 1)), size, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) return 1;
    memcpy(at, refused, sizeof refused);
#if defined(__aarch64__)
    // `__builtin___clear_cache` calls libgcc, which not every link has.
    __asm__ volatile("dc cvau, %0\n dsb ish\n ic ivau, %0\n dsb ish\n isb" : : "r"(at) : "memory");
#endif
    return 0;
}
"#;
    let program = "import std.console\nimport std.ffi\n\nextern fn spoils(): ffi.CInt\n\n\
        fn first(n: Int): Int {\n    if n > 0 {\n        return n\n    }\n    Int(unsafe { spoils() })\n}\n\n\
        fn main() {\n    console.println(\"spoilt: {first(0)}\")\n    \
        console.println(\"went on: {first(1)}\")\n}\n";
    // A debug build inlines nothing.
    let Some(dir) = built_with_c("first-instruction", code, program, &["--debug"]) else { return };
    let mut command = common::command(dir.join("app"));
    command.env("TONDO_DUMP", dir.join("dumps")).stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = common::ended(command.spawn().unwrap(), "first-instruction");
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(stdout, "spoilt: 0\n", "{stderr}");
    assert!(stderr.contains("fatal: SIGILL: illegal instruction at"), "{stderr}");
    let dump = std::fs::read(dumps_in(&dir.join("dumps")).pop().expect("a dump")).unwrap();
    let dump: Value = serde_json::from_slice(&dump).unwrap();
    let task = dump["tasks"].as_array().unwrap().iter().find(|task| task["main"] == true).unwrap();
    let stopped = &dump["frames"][task["stack"][0].as_str().unwrap()];
    assert_eq!(stopped["function"], "first", "{stopped}: {stderr}");
    assert!(!stderr.contains("the fault is in"), "{stderr}");
}

/// A signal of a fault that was sent, which no instruction brings back when
/// its report returns, ends the program by it, and no line after it runs.
#[test]
fn a_fault_that_was_sent_ends_the_program() {
    for (name, signal) in
        [("SIGSEGV", libc::SIGSEGV), ("SIGBUS", libc::SIGBUS), ("SIGILL", libc::SIGILL), ("SIGFPE", libc::SIGFPE)]
    {
        let code = format!("#include <signal.h>\n\nvoid sends(void) {{\n    raise({name});\n}}\n");
        let program = "import std.console\n\nextern fn sends()\n\nfn main() {\n    unsafe { sends() }\n    console.println(\"went on\")\n}\n";
        let Some((ended, stdout, stderr)) = with_c(&format!("sent-{name}"), &code, program) else { return };
        assert_eq!((ended, stdout.as_str()), (Some(signal), ""), "{stderr}");
        assert!(
            stderr.contains(&format!("fatal: {name}")) && stderr.contains("a dump of the program is in"),
            "{stderr}"
        );
    }
}

/// The first process of a container, which the system spares a signal that
/// was sent once the report gives it back, ends with the status a shell gives
/// of that signal, and not as if all were well.
#[test]
fn a_fault_that_was_sent_ends_the_first_process_of_a_container() {
    let contained = |program: &Path| {
        let mut command = common::command("unshare");
        command.args(["--user", "--map-root-user", "--pid", "--fork"]).arg(program);
        command.env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    };
    if !contained(Path::new("true")).output().is_ok_and(|made| made.status.success()) {
        eprintln!("not checked: the system gives no processes of their own to this user");
        return;
    }
    let code = "#include <signal.h>\n\nvoid sends(int n) {\n    raise(n);\n}\n";
    let program = "import std.console\nimport std.env\nimport std.ffi\n\nextern fn sends(n: ffi.CInt)\n\nfn main() {\n    \
        unsafe { sends(Int32(Int.parse(env.args()[0]) ?? 0) ?? 0i32) }\n    console.println(\"went on\")\n}\n";
    let Some(dir) = built_with_c("sent-first", code, program, &[]) else { return };
    for signal in [libc::SIGSEGV, libc::SIGFPE, libc::SIGABRT, libc::SIGTRAP] {
        let child = contained(&dir.join("app")).arg(signal.to_string()).spawn().unwrap();
        let output = common::ended(child, "sent-first");
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(stderr.contains("fatal: SIG"), "{signal}: {stderr}");
        assert_eq!((output.status.code(), &*stdout), (Some(128 + signal), ""), "{signal}: {stderr}");
    }
}

/// Functions of C that call the program back: one built without frame
/// pointers that leaves the register as it is, so that a walk by them
/// passes the function that called it, and on x86-64 Linux one that uses it
/// for a value, where the walk ends. The last one faults once the program
/// has returned to it.
const CALLS_BACK: &str = r#"
__attribute__((optimize("omit-frame-pointer"))) int kept(int (*f)(int), int n) { return f(n) + 1; }
int breaks(int (*f)(int), int n) { return f(n) + *(volatile int *)16; }
#if defined(__x86_64__) && defined(__linux__)
__asm__(".text\n.globl ended\nended:\n push %rbp\n mov %rdi, %rax\n mov %esi, %edi\n"
        " mov $1, %ebp\n call *%rax\n pop %rbp\n ret\n");
#else
int ended(int (*f)(int), int n) { return f(n) + 1; }
#endif
const char *nowhere(void) { return (const char *)16; }
"#;

const CALLED_BACK: &str = r#"import std.console
import std.env
import std.ffi
import std.profile

extern fn kept(f: extern fn(ffi.CInt): ffi.CInt, n: ffi.CInt): ffi.CInt
extern fn ended(f: extern fn(ffi.CInt): ffi.CInt, n: ffi.CInt): ffi.CInt
extern fn breaks(f: extern fn(ffi.CInt): ffi.CInt, n: ffi.CInt): ffi.CInt
extern fn nowhere(): ffi.CString

fn broken() {
    panic("spawned under C")
}

fn work(n: Int): Int {
    var text = ""
    for i in 0..n {
        text = "{text}{i}é"
    }
    text.length()
}

fn back(n: ffi.CInt): ffi.CInt {
    match n {
        1 => console.println(profile.tasks().folded().lines()[0])
        2 => panic("under C")
        4 => {
            for i in 0..5_000 {
                _ = work(2_000 + i)
            }
        }
        5 => {}
        6 => {
            _ = unsafe { breaks(back, 5) }
        }
        7 => (spawn broken()).wait()
        _ => console.println(unsafe { ffi.fromCString(nowhere()) })
    }
    0
}

fn outer(way: String, n: ffi.CInt) {
    if way == "ended" {
        _ = unsafe { ended(back, n) }
    } else if way == "breaks" {
        _ = unsafe { breaks(back, n) }
    } else {
        _ = unsafe { kept(back, n) }
    }
    console.println("after")
}

fn main() {
    let args = env.args()
    outer(args[0], Int32(Int.parse(args[1]) ?? 1) ?? 1i32)
}
"#;

/// The running task's own stack goes through C built without frame
/// pointers: a profile it takes, the report and the dump of its panic, and
/// those of a fault in the runtime, which the function that C called back
/// called, name every function on both sides of the call of C, as the origin
/// of a task spawned there does.
#[test]
fn a_running_task_shows_its_stack_through_c() {
    let Some(dir) = built_with_c("through-c", CALLS_BACK, CALLED_BACK, &[]) else { return };
    let in_order = |text: &str, frames: [&str; 3]| {
        let mut rest = text;
        frames.iter().all(|frame| rest.split_once(frame).map(|(_, after)| rest = after).is_some())
    };
    for way in ["kept", "ended"] {
        for (n, what) in [("1", "profile"), ("2", "panic"), ("3", "fault"), ("7", "spawned")] {
            let dumps = dir.join(format!("dumps-{way}-{what}"));
            let mut command = common::command(dir.join("app"));
            command.args([way, n]).env("TONDO_DUMP", &dumps).stdout(Stdio::piped()).stderr(Stdio::piped());
            let output = common::ended(command.spawn().unwrap(), "through-c");
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            let (stdout, stderr) = (text(&output.stdout), text(&output.stderr));
            if what == "profile" {
                assert!(in_order(&stdout, ["main;", "outer;", "back;"]), "{way}: {stdout}{stderr}");
                continue;
            }
            let shown = match what {
                "spawned" => stderr.split_once("in a task spawned at:").expect("an origin").1,
                _ => &stderr,
            };
            assert!(in_order(shown, ["\n  back ", "\n  outer ", "\n  main "]), "{way}, {what}: {stderr}");
            let dump = dumps_in(&dumps).pop().expect("a dump");
            let dump: Value = serde_json::from_slice(&std::fs::read(dump).unwrap()).unwrap();
            let task = dump["tasks"].as_array().unwrap().iter().find(|task| task["main"] == true).unwrap();
            let mut functions = String::new();
            for address in task["stack"].as_array().unwrap() {
                let frame = &dump["frames"][address.as_str().unwrap()];
                let inlined = frame["inlined"].as_array().into_iter().flatten();
                for function in std::iter::once(frame).chain(inlined).filter_map(|frame| frame["function"].as_str()) {
                    functions += &format!("{function};");
                }
            }
            assert!(in_order(&functions, ["back;", "outer;", "main;"]), "{way}, {what}: {functions}");
        }
    }
}

/// A fault in a function of libc's that the runtime called, in a program that nothing
/// watches: no table of the executable says what called it, which the report says, and
/// the calls are there by their frames.
#[test]
fn a_fault_in_libc_under_the_runtime_has_the_calls() {
    let Some(dir) = built_with_c("under-the-runtime", CALLS_BACK, CALLED_BACK, &[]) else { return };
    let mut command = common::command(dir.join("app"));
    command.args(["kept", "3"]).env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = common::ended(command.spawn().unwrap(), "under-the-runtime");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let names = stderr.lines().filter_map(|line| line.strip_prefix("  ")?.split(' ').next());
    let named: Vec<&str> = names.filter(|name| ["back", "outer", "main"].contains(name)).collect();
    assert_eq!(named, ["back", "outer", "main"], "{stderr}");
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        assert!(stderr.contains("no table says what called it; the calls known before it: "), "{stderr}");
    }
}

/// Once a function that it called back has returned, C is C again: a fault
/// there says so, and names what called it, also where that is itself a
/// function that C called back.
#[test]
fn a_fault_after_a_callback_returns_is_inside_c() {
    let Some(dir) = built_with_c("after-callback", CALLS_BACK, CALLED_BACK, &[]) else { return };
    for (n, frames) in [("5", "outer main"), ("6", "back outer main")] {
        let mut command = common::command(dir.join("app"));
        command.args(["breaks", n]).env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = common::ended(command.spawn().unwrap(), "after-callback");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("fatal: SIGSEGV: invalid memory access at 0x10, inside a function of C"), "{stderr}");
        let named: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("  ")?.split(' ').next())
            .filter(|name| ["back", "outer", "main"].contains(name))
            .collect();
        assert_eq!(named.join(" "), frames, "{stderr}");
    }
}

/// A profile gives the function that C called back the time of the runtime's
/// code that it calls, which is not C's: here nearly all of the program's.
#[test]
fn a_profile_gives_a_callback_its_time_in_the_runtime() {
    let Some(dir) = built_with_c("callback-profile", CALLS_BACK, CALLED_BACK, &[]) else { return };
    for way in ["kept", "ended"] {
        let profile = dir.join(format!("{way}.pprof"));
        let profile = profile.to_str().unwrap();
        let tondo = |args: &[&str]| {
            let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
            assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        tondo(&["profile", "--cpu", "--output", profile, "--", "./app", way, "4"]);
        let shown: Value =
            serde_json::from_str(&tondo(&["profile", "show", profile, "--top", "1000", "--json"])).unwrap();
        let time = |name: &str| {
            let functions = shown["functions"].as_array().expect("the functions of the profile");
            let function = functions.iter().find(|function| function["function"] == name);
            function.and_then(|function| function["cum"].as_i64()).unwrap_or(0)
        };
        let (back, outer) = (time("back"), time("outer"));
        assert!(outer > 0 && back * 4 >= outer * 3, "{way}: back has {back} ns of outer's {outer}: {shown}");
    }
}

/// A function of C whose frame register holds the address of a buffer of its
/// stack that it has not written, where the frames of calls that returned
/// before it lie: it looks for one of them, computes for `rounds` with its
/// address there, and faults with none.
const FINDS_FRAMES: &str = r#"
#if defined(__x86_64__)
#define FAULTS(at) __asm__ volatile("mov %0, %%rbp\n mov 16, %%rax" : : "r"(at) : "rax", "memory")
#define COMPUTES(at, rounds) __asm__ volatile( \
    "lea -128(%%rsp), %%rsp\n push %%rbp\n mov %0, %%rbp\n1: dec %1\n jnz 1b\n pop %%rbp\n lea 128(%%rsp), %%rsp" \
    : : "r"(at), "r"(rounds) : "cc", "memory")
#else
#define FAULTS(at) __asm__ volatile("mov x29, %0\n mov x9, #16\n ldr x9, [x9]" : : "r"(at) : "x9", "memory")
#define COMPUTES(at, rounds) __asm__ volatile( \
    "mov x10, x29\n mov x9, %1\n mov x29, %0\n1: subs x9, x9, #1\n b.ne 1b\n mov x29, x10" \
    : : "r"(at), "r"(rounds) : "x9", "x10", "cc", "memory")
#endif
long finds(long rounds) {
    long left[1024];
    __asm__ volatile("" : : "r"(left) : "memory");
    for (long *at = left; at < left + 1022; at++) {
        long *next = (long *)at[0];
        if (next <= at || next >= left + 1022 || at[1] == 0 || (long *)next[0] <= next) continue;
        if (rounds == 0) FAULTS(at);
        COMPUTES(at, rounds);
        return 1;
    }
    return 0;
}
"#;

const LEFT_FRAMES: &str = r#"import std.console
import std.env
import std.ffi

extern fn finds(rounds: ffi.CLong): ffi.CLong

// Its frames stay on the stack when it returns, below those of what runs
// next.
fn returned(n: Int, seed: Int): Int {
    if n == 0 {
        return seed
    }
    (returned(n - 1, seed + n) * 3 + n) % 1_000_003
}

fn asks(rounds: Int): Int {
    unsafe { finds(rounds) }
}

fn main() {
    let rounds = Int.parse(env.args()[0]) ?? 0
    let sum = returned(400, 1)
    console.println("{sum > 0}")
    console.println("found {asks(rounds)}")
}
"#;

/// C is in C whatever its frame register holds: with the address of frames
/// that calls before it left on the stack, a fault is inside a function of
/// C, called where the program called it, and a profile gives its time to
/// that, not to what had returned.
#[test]
fn frames_that_returned_are_not_taken_for_the_program_under_c() {
    let Some(dir) = built_with_c("left-frames", FINDS_FRAMES, LEFT_FRAMES, &[]) else { return };
    let mut command = common::command(dir.join("app"));
    command.arg("0").env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = common::ended(command.spawn().unwrap(), "left-frames");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\n", "no frame was found: {stderr}");
    assert!(stderr.contains("fatal: SIGSEGV: invalid memory access at 0x10, inside a function of C"), "{stderr}");
    assert!(stderr.contains("\n  asks ") && !stderr.contains("returned"), "{stderr}");
    let profile = dir.join("app.pprof");
    let profile = profile.to_str().unwrap();
    let tondo = |args: &[&str]| {
        let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let ran = tondo(&["profile", "--cpu", "--output", profile, "--", "./app", "1000000000"]);
    assert!(ran.contains("found 1"), "{ran}");
    let shown: Value = serde_json::from_str(&tondo(&["profile", "show", profile, "--top", "1000", "--json"])).unwrap();
    let time = |name: &str| {
        let functions = shown["functions"].as_array().expect("the functions of the profile");
        let function = functions.iter().find(|function| function["function"] == name);
        function.and_then(|function| function["cum"].as_i64()).unwrap_or(0)
    };
    assert!(time("asks") > 0 && time("returned") * 10 < time("asks"), "{shown}");
}

/// A trap that C reaches to end the program on purpose, as `__builtin_trap`
/// or `int3`, is reported as a trap, with the output written before it and
/// the trap's own signal: the system's allocator ends so on a block freed
/// twice.
#[test]
fn a_trap_in_c_is_reported() {
    let code = "void stop(void) {\n#if defined(__x86_64__)\n    __asm__ volatile(\"int3\");\n#else\n    \
        __builtin_trap();\n#endif\n}\n";
    let program = "import std.console\n\nextern fn stop()\n\nfn main() {\n    console.println(\"before\")\n    unsafe { stop() }\n}\n";
    let Some((signal, stdout, stderr)) = with_c("trap-in-c", code, program) else { return };
    assert_eq!(signal, Some(libc::SIGTRAP), "{stderr}");
    assert_eq!(stdout, "before\n");
    assert!(stderr.contains("fatal: SIGTRAP: the program reached a trap at"), "{stderr}");
    assert!(stderr.contains(", inside a function of C, which C code and the system's allocator use"), "{stderr}");
    assert!(stderr.contains("  main  src/main.to:7:14"), "{stderr}");
}

/// A dump names a task that ended with an error nobody read, what another
/// task often waits for in its place, with where it was spawned.
#[test]
fn a_dump_names_an_error_nobody_read() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unread");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.fs\n\nfn main() {\n    let slow = spawn fs.readText(\"/nonexistent/file\")\n    let (kept, never) = channel[Int](1)\n    _ = never.receive()\n    kept.send(1)\n    _ = slow.wait()\n}\n";
    std::fs::write(dir.join("waits.to"), program).unwrap();
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["run", "waits.to"]).env("TONDO_DUMP", &dir).current_dir(&dir);
    let said = String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned();
    assert!(said.contains("task 2 ended with an error nobody read: err(fs.FsError.NotFound)"), "{said}");
    let dump = dumps_in(&dir).pop().expect("a dump");
    let why = tondo(&["dump", "read", dump.to_str().unwrap(), "why", "--json"]);
    let unread = &why["why"]["unread"][0];
    assert_eq!((unread["task"].as_u64(), unread["spawned"].as_str()), (Some(2), Some("waits.to:4 in main")), "{why}");
    assert_eq!(unread["result"], "err(fs.FsError.NotFound)", "{why}");
    let tasks = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", "read"]).arg(&dump).arg("tasks").output();
    let tasks = String::from_utf8_lossy(&tasks.unwrap().stdout).into_owned();
    let named = "task 2, spawned at waits.to:4 in main, ended with an error nobody read: err(fs.FsError.NotFound)";
    assert!(tasks.contains(named), "{tasks}");
}

/// A program asked to serve the tools that cannot, as one whose `TMPDIR`
/// it cannot write in a container, says so and why, and runs on.
#[test]
fn a_program_the_tools_cannot_reach_says_why() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unreachable");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ends.to"), "import std.console\n\nfn main() {\n    console.println(\"ran\")\n}\n")
        .unwrap();
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "ends.to", "--output", "ends"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(dir.join("not-a-directory"), "").unwrap();
    let output = common::command(dir.join("ends"))
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TMPDIR", dir.join("not-a-directory"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("the tools cannot reach this program") && said.contains("TMPDIR"), "{said}");
    assert_eq!((output.status.code(), String::from_utf8_lossy(&output.stdout).as_ref()), (Some(0), "ran\n"));
}

const DEBUGGED: &str = r#"import std.console

type User = { name: String, age: Int }

fn older(user: User): User {
    let next = User { name: user.name, age: user.age + 1 }
    next
}

fn main() {
    with Trace { depth: 2 }
    let ada = User { name: "Ada", age: 36 }
    let names = ["a", "b"]
    let aged = older(ada)
    console.println("{aged.age} {names.length()}")
}

context Trace = {
    depth: Int = 0
    path: String = "/"
    tags: Array[String] = ["start"]
}
"#;

#[test]
fn debugger_session() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("debugged.to"), DEBUGGED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "debugged.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break debugged.to:14\ncontinue\nlocals\nstep\nstack\nprint user\ncontext\nframe 1\nprint ada.name\nchildren names\nframe 0\nfinish\ndelete 1\ndelete 1\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<&Value> = lines.iter().filter_map(|l| l.get("stopped")).collect();
    assert_eq!(stops[0]["why"], "start");
    assert_eq!(stops[1]["at"], "debugged.to:14 in main");
    assert_eq!(stops[2]["at"], "debugged.to:6 in older");
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap();
    let shown: Vec<String> = locals.iter().map(|l| format!("{} = {}", l["name"], l["value"])).collect();
    assert_eq!(shown, [r#""ada" = "User { name: \"Ada\", age: 36 }""#, r#""names" = "[\"a\", \"b\"]""#]);
    let stack = lines.iter().find_map(|l| l["stack"].as_array()).unwrap();
    assert_eq!(stack[..2], [json!("debugged.to:6 in older"), json!("debugged.to:14 in main")]);
    let user = lines.iter().find(|l| l["name"] == "user").unwrap();
    assert_eq!(user["value"], "User { name: \"Ada\", age: 36 }");
    assert_eq!(user["children"], 2);
    // The task's contexts: what a `with` set, and where.
    let contexts = lines.iter().find_map(|l| l["contexts"].as_array()).unwrap();
    assert_eq!(contexts[0]["name"], "Trace");
    let fields: Vec<(&str, &str, &Value)> = contexts[0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["name"].as_str().unwrap(), f["value"].as_str().unwrap(), &f["set"]))
        .collect();
    assert_eq!(
        fields,
        [
            ("depth", "2", &json!("debugged.to:11:5 in main")),
            ("path", "\"/\"", &Value::Null),
            ("tags", "[\"start\"]", &Value::Null)
        ]
    );
    assert_eq!(contexts[0]["fields"][2]["children"], 1);
    // The caller's frame, and parts of its bindings by their paths.
    assert!(lines.iter().any(|l| l["selected"] == json!({ "task": 1, "frame": 1 })), "{lines:?}");
    let name = lines.iter().find(|l| l["name"] == "ada.name").unwrap();
    assert_eq!((&name["value"], &name["type"]), (&json!("\"Ada\""), &Value::Null));
    let parts = lines.iter().find_map(|l| l["children"].as_array()).unwrap();
    let parts: Vec<(&str, &str)> =
        parts.iter().map(|p| (p["path"].as_str().unwrap(), p["value"].as_str().unwrap())).collect();
    assert_eq!(parts, [("names[0]", "\"a\""), ("names[1]", "\"b\"")]);
    // A breakpoint deleted twice: the second time, there was none.
    let deleted: Vec<&Value> = lines.iter().filter(|l| l.get("deleted").is_some()).collect();
    assert_eq!(deleted, [&json!({ "deleted": 1, "missing": false }), &json!({ "deleted": 1, "missing": true })]);
    assert!(lines.iter().any(|l| l.get("exited").is_some()));
}

const CLOSED: &str = r#"fn total(items: Array[Int]): Array[Int] {
    let offset = 3
    let label = "total"
    items.map((item) { item + offset })
}

fn main() {
    _ = total([1, 2])
}
"#;

/// A closure's frame shows what it captured as its own bindings, and the
/// bindings of the function it is written in, whose frame is below it.
#[test]
fn debugger_shows_what_a_block_can_use() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-closure");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("closed.to"), CLOSED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "closed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break closed.to:4\ncontinue\ncontinue\nlocals\nprint label\ndelete 1\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<&Value> = lines.iter().filter_map(|l| l.get("stopped")).collect();
    assert_eq!(stops[2]["at"], "closed.to:4 in closure in total");
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap();
    let shown: Vec<String> = locals.iter().map(|l| format!("{} = {} {}", l["name"], l["value"], l["from"])).collect();
    assert_eq!(
        shown,
        [
            r#""item" = "1" null"#,
            r#""offset" = "3" null"#,
            r#""items" = "[1, 2]" "total""#,
            r#""label" = "\"total\"" "total""#
        ]
    );
    let label = lines.iter().find(|l| l["name"] == "label").unwrap();
    assert_eq!(label["value"], "\"total\"");
    // A breakpoint's condition and message read them too.
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "closed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break closed.to:4 if label == \"total\" log {label}: {item}\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let logged: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|l| l["logged"].as_str().map(String::from))
        .collect();
    assert_eq!(logged, ["total: {item?}", "total: 1", "total: 2"]);
}

/// One message of the Debug Adapter Protocol.
fn dap_read(reader: &mut impl BufRead) -> Value {
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        length = line.strip_prefix("Content-Length: ").unwrap().parse().unwrap();
    }
    let mut body = vec![0; length];
    std::io::Read::read_exact(reader, &mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// A program that ends as the editor asks for its tasks, again and again,
/// on one core where it can: each session hears the end, from the program.
/// Its end and its answers once went out on one socket as lines another
/// could cut, which the adapter could not read, and the session never
/// ended: one session in sixty to a hundred on one core, so that three
/// hundred catch it 19 runs in 20. The adapter now ends such a session and
/// says why, which this holds to never happening.
/// The adapter `adapter` and the processes it started: each one's state
/// and processor time, its threads' stacks (`sample` on macOS, the kernel's
/// view on Linux), and a dump of the program, as `tondo dump` takes it.
fn stuck_processes(tondo: &str, adapter: u32) -> (Vec<String>, String) {
    let children = common::command("pgrep").arg("-P").arg(adapter.to_string()).output();
    let children = children.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let pids: Vec<String> =
        std::iter::once(adapter.to_string()).chain(children.split_whitespace().map(String::from)).collect();
    let mut told = format!("10 s in:\n{}", run_states(&pids));
    for pid in &pids {
        told.push_str(&format!("\nthreads of {pid}:\n{}", threads_of(pid)));
    }
    if let Some(program) = pids.get(1) {
        let dump = common::command(tondo).args(["dump", program.as_str(), "--json"]).output();
        let dump = dump.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        told.push_str(&format!("\ndump of {program}:\n{}", dump.chars().take(4000).collect::<String>()));
    }
    (pids, told)
}

/// A process's threads: their stacks on macOS, as `sample` gives them, and
/// on Linux each one's name, its state and where in the kernel it waits.
fn threads_of(pid: &str) -> String {
    let stacks = match cfg!(target_os = "macos") {
        true => common::command("sample").args([pid, "1"]).output(),
        false => common::command("sh")
            .arg("-c")
            .arg(format!(
                "for t in /proc/{pid}/task/*; do \
                 echo \"$t $(cat $t/comm) $(sed 's/.*) //; s/ .*//' $t/stat) $(cat $t/wchan 2>/dev/null)\"; done"
            ))
            .output(),
    };
    let stacks = stacks.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    stacks.lines().take(120).collect::<Vec<_>>().join("\n")
}

/// Each process's state and the processor time it has used: one that did
/// not run is told from one that waits by its state, R or S.
fn run_states(pids: &[String]) -> String {
    let shown = common::command("ps").args(["-o", "pid=,state=,time=", "-p", &pids.join(",")]).output();
    shown.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// What the rounds have left behind: processes whose command holds the
/// project's name, `dapends`, which the debuggees' does, and adapters this
/// test started that are still there, as `ps` lists them.
fn left_behind() -> Vec<String> {
    let me = std::process::id().to_string();
    let shown = common::command("ps").args(["-A", "-o", "pid=,ppid=,state=,command="]).output();
    let shown = shown.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    shown
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let ours = fields.get(1) == Some(&me.as_str()) && line.contains(" dap");
            (line.contains("dapends") || ours) && !line.contains(" ps ")
        })
        .map(|line| line.trim().to_string())
        .collect()
}

/// How many shared segments, semaphores and queues of messages the system
/// holds, as `ipcs -a` lists them: what a killed process can leave behind,
/// of which macOS allows few.
fn ipc_counts() -> String {
    let shown = common::command("ipcs").arg("-a").output();
    let shown = shown.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let count = |kind: &str| shown.lines().filter(|line| line.trim_start().starts_with(kind)).count();
    format!("{} shared segments, {} semaphores, {} queues", count("m "), count("s "), count("q "))
}

/// Which way a round of `every_debugged_program_s_end_reaches_the_editor`
/// ended.
#[derive(Debug)]
enum RoundEnd {
    Terminated,
    Deadline,
    /// A request could not be written: the adapter's input is closed.
    SendFailed(String),
    /// The thread that reads the adapter ended without `terminated`: its
    /// output closed.
    ReaderEnded,
}

#[test]
fn every_debugged_program_s_end_reaches_the_editor() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dapends");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"dapends\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "import std.console\n\nfn main() {\n    console.println(\"hello\")\n}\n")
        .unwrap();
    let program = dir.join("src/main.to");
    let tondo = env!("CARGO_BIN_EXE_tondo");
    // This thread, the adapter and the program on one core, as a small
    // runner is, where the two lines meet most often.
    #[cfg(target_os = "linux")]
    unsafe {
        let mut one: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(0, &mut one);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &one);
    }
    // The program's debug build, made once here where the adapter's launch
    // finds it, so that no round's time holds a build: the first round's
    // took 16 s and more of its 20 under emulation, beside the other tests.
    let built = common::command(tondo).args(["run", "--debug"]).arg(&program).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ipc_first = ipc_counts();
    let mut left_before = 0;
    let errors = dir.join("adapter.err");
    for round in 1..=300 {
        let mut child = common::command(tondo)
            .arg("dap")
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (heard, ends) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let message = dap_read(&mut output);
                let ended = message["event"] == "terminated";
                if heard.send(message).is_err() || ended {
                    return;
                }
            }
        });
        let mut seq = 0;
        let mut send = |command: &str, arguments: Value| {
            seq += 1;
            let text = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
            std::io::Write::write_all(&mut input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
        };
        send("initialize", json!({ "adapterID": "tondo" })).unwrap();
        send("launch", json!({ "program": program })).unwrap();
        send("configurationDone", json!({})).unwrap();
        // As VS Code does while a program runs: its tasks, often. A round
        // takes well under a second, its build from the cache: 20 s is a
        // hang's.
        let begun = std::time::Instant::now();
        let deadline = begun + std::time::Duration::from_secs(20);
        let mut said = Vec::new();
        let mut looked: Option<(Vec<String>, String)> = None;
        let ended = loop {
            // Half way without an end: where the adapter and the program
            // stand, and whether they run, for the failure to say.
            if looked.is_none() && begun.elapsed() > std::time::Duration::from_secs(10) {
                looked = Some(stuck_processes(tondo, child.id()));
            }
            match ends.recv_timeout(std::time::Duration::from_millis(1)) {
                Ok(message) => {
                    let ended = message["event"] == "terminated";
                    said.push(message);
                    if ended {
                        break RoundEnd::Terminated;
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break RoundEnd::ReaderEnded,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if std::time::Instant::now() > deadline {
                break RoundEnd::Deadline;
            }
            if let Err(error) = send("threads", json!({})) {
                break RoundEnd::SendFailed(error.to_string());
            }
        };
        let after = begun.elapsed();
        // Whether the adapter had ended by itself before it is killed.
        let exited = child.try_wait().ok().flatten();
        let _ = send("disconnect", json!({ "terminateDebuggee": true }));
        let _ = child.kill();
        let status = child.wait();
        // What this round left, said as it changes.
        let left = left_behind();
        if left.len() != left_before {
            eprintln!("round {round}: {} left behind\n{}", left.len(), left.join("\n"));
            left_before = left.len();
        }
        let shown: Vec<String> = said
            .iter()
            .filter(|m| m["command"] != "threads")
            .map(|m| format!("{} {} {}", m["type"], m["command"], m["event"]))
            .collect();
        let stood = match &looked {
            Some((pids, first)) => format!("\n{first}\nat the deadline:\n{}", run_states(pids)),
            None => String::new(),
        };
        if !matches!(ended, RoundEnd::Terminated) {
            let errors = std::fs::read_to_string(&errors).unwrap_or_default();
            let ended = match &ended {
                RoundEnd::SendFailed(error) => format!("a request it could not write: {error}"),
                other => format!("{other:?}"),
            };
            panic!(
                "round {round}: the session did not end: {shown:?}{stood}\nended by {ended} after {after:?}; \
                 the adapter had {} before it was killed, and {status:?} after\nits standard error:\n{}\n\
                 left behind:\n{}\nat the first round {ipc_first}, now {}",
                exited.map_or("not exited".to_string(), |status| format!("exited with {status}")),
                errors.chars().take(4000).collect::<String>(),
                left.join("\n"),
                ipc_counts(),
            );
        }
        let unread = said.iter().find(|m| m["body"]["output"].as_str().is_some_and(|o| o.contains("could not read")));
        assert!(unread.is_none(), "round {round}: {unread:?}");
    }
}

/// A server whose peer stopped reading writes into a closed pipe: it ends
/// as its input ends, not by SIGPIPE, which `tondo` leaves at its default
/// for a command whose output goes to `head`. The debug adapter met it on
/// macOS, where a short program's end took it down without a word; now it
/// says, once, which end it could not write to.
#[test]
fn a_closed_pipe_ends_no_server() {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    let framed = |text: &str| format!("Content-Length: {}\r\n\r\n{text}", text.len());
    let dap = framed(r#"{"seq":1,"type":"request","command":"initialize","arguments":{"adapterID":"tondo"}}"#);
    let lsp = framed(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let mcp = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n".to_string();
    for (command, request) in [("dap", dap), ("lsp", lsp), ("mcp", mcp)] {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        // The peer reads no more.
        drop(child.stdout.take());
        for _ in 0..3 {
            let _ = input.write_all(request.as_bytes());
        }
        drop(input);
        let ended = child.wait_with_output().unwrap();
        assert_eq!(ended.status.signal(), None, "`tondo {command}` ended by a signal: {}", ended.status);
        // The adapter says, once, which end closed.
        if command == "dap" {
            let said = String::from_utf8_lossy(&ended.stderr);
            assert_eq!(said.matches("tondo dap: could not write to the editor: ").count(), 1, "{said}");
        }
    }
}

/// The debugger runs one test of a project, stopping in it, and says how
/// it ended.
#[test]
fn debug_adapter_runs_a_test() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("daptests");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.to"), "pub fn add(a: Int, b: Int): Int {\n    a + b\n}\n\nfn main() {}\n")
        .unwrap();
    let tests = "test adds {\n    assert(add(1, 2) == 3)\n}\n\nsuite sums {\n    let base = 1\n    let unused = 5\n    test fails {\n        let sum = add(base, 2)\n        assert(sum == 4, \"wrong sum\")\n    }\n}\n";
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut seq = 0;
    let mut send = |command: &str, arguments: Value| {
        seq += 1;
        let text = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        std::io::Write::write_all(&mut input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
            .unwrap();
    };
    let mut events = Vec::new();
    let response = |output: &mut BufReader<_>, command: &str, events: &mut Vec<Value>| loop {
        let message = dap_read(output);
        if message["type"] == "response" && message["command"] == command {
            assert_eq!(message["success"], true, "{message}");
            return message;
        }
        events.push(message);
    };
    send("initialize", json!({ "adapterID": "tondo" }));
    response(&mut output, "initialize", &mut events);
    send("launch", json!({ "program": ".", "cwd": dir, "test": "daptests::unit::daptests::sums::fails" }));
    response(&mut output, "launch", &mut events);
    let path = dir.join("src/main_test.to");
    send("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 10 }] }));
    response(&mut output, "setBreakpoints", &mut events);
    // A file of the other system has no code in the program.
    let (here, other) = if cfg!(target_os = "macos") { ("macOS", "linux") } else { ("Linux", "macos") };
    let elsewhere = dir.join(format!("src/only_{other}.to"));
    std::fs::write(&elsewhere, "fn only() {}\n").unwrap();
    send("setBreakpoints", json!({ "source": { "path": elsewhere }, "breakpoints": [{ "line": 1 }] }));
    let set = response(&mut output, "setBreakpoints", &mut events);
    let shown = if other == "macos" { "macOS" } else { "Linux" };
    assert_eq!(
        set["body"]["breakpoints"],
        json!([{ "verified": false, "line": 1, "message": format!("this file is for {shown}; the program runs on {here}") }])
    );
    // One of another architecture, on this machine's system: both named.
    let (arch, other_arch) = if cfg!(target_arch = "aarch64") { ("arm64", "x64") } else { ("x64", "arm64") };
    let elsewhere = dir.join(format!("src/only_{}_{other_arch}.to", here.to_lowercase()));
    std::fs::write(&elsewhere, "fn only() {}\n").unwrap();
    send("setBreakpoints", json!({ "source": { "path": elsewhere }, "breakpoints": [{ "line": 1 }] }));
    let set = response(&mut output, "setBreakpoints", &mut events);
    let message = format!("this file is for {here} {other_arch}; the program runs on {here} {arch}");
    assert_eq!(set["body"]["breakpoints"], json!([{ "verified": false, "line": 1, "message": message }]));
    send("configurationDone", json!({}));
    response(&mut output, "configurationDone", &mut events);
    let stopped = loop {
        let message = events.pop().unwrap_or_else(|| dap_read(&mut output));
        if message["event"] == "stopped" {
            break message;
        }
    };
    send("stackTrace", json!({ "threadId": stopped["body"]["threadId"] }));
    let trace = response(&mut output, "stackTrace", &mut events);
    assert_eq!(trace["body"]["stackFrames"][0]["line"], 10, "{trace}");
    assert_eq!(trace["body"]["stackFrames"][1]["name"], "suite sums", "{trace}");
    // The test's bindings, what it captured of its suite among them, then
    // the rest of its suite's, and the contexts.
    send("scopes", json!({ "frameId": trace["body"]["stackFrames"][0]["id"] }));
    let scopes = response(&mut output, "scopes", &mut events)["body"]["scopes"].clone();
    let names: Vec<&str> = scopes.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Locals", "suite sums", "Context"]);
    let mut shown = |reference: &Value| {
        send("variables", json!({ "variablesReference": reference }));
        let variables = response(&mut output, "variables", &mut events)["body"]["variables"].clone();
        variables.as_array().unwrap().iter().map(|v| format!("{} = {}", v["name"], v["value"])).collect::<Vec<_>>()
    };
    assert_eq!(shown(&scopes[0]["variablesReference"]), [r#""sum" = "3""#, r#""base" = "1""#]);
    assert_eq!(shown(&scopes[1]["variablesReference"]), [r#""unused" = "5""#]);
    assert!(shown(&scopes[2]["variablesReference"]).is_empty());
    // The failing assertion stops on its line again as it reports.
    let mut said = String::new();
    send("continue", json!({ "threadId": 1 }));
    loop {
        let message = if events.is_empty() { dap_read(&mut output) } else { events.remove(0) };
        match message["event"].as_str() {
            Some("output") => said.push_str(message["body"]["output"].as_str().unwrap_or_default()),
            Some("stopped") => send("continue", json!({ "threadId": 1 })),
            Some("terminated") => break,
            _ => {}
        }
    }
    assert!(said.contains("the test failed: panic[P0007]: assertion-failed: wrong sum"), "{said}");
    assert!(!said.contains('\x1e'), "{said}");
    send("disconnect", json!({}));
    drop(input);
    child.wait().unwrap();
}

/// The test can be the first code in the program to look at a context,
/// simply by opening its scope, even when it never reads the context.
#[test]
fn debug_adapter_opens_an_unread_context_in_a_standalone_test() {
    let source = r#"context Marker = {
    id: String = ""
}

test single {
    let answer = 42
    assert(answer == 42)
}
"#;
    let (mut adapter, thread, frames) = Adapter::in_test("dapunread", source, "single", 7);
    let shown = adapter.expand_scopes(&frames[0]["id"], &["Locals", "Context"]);
    assert_eq!(shown["Locals"][0]["value"], "42", "{shown}");
    let fields = adapter.marker(&shown);
    assert_eq!(fields[0]["value"], "\"\"", "{fields}");
    adapter.pass(&thread);
}

/// Opening each scope, including each enclosing suite, leaves the stopped
/// task able to step and continue. A computed default stays unevaluated.
#[test]
fn debug_adapter_opens_every_scope_of_a_suite_test() {
    let source = r#"import std.http

fn initial(): String {
    "computed"
}

context Marker = {
    id: String = ""
    later: String = initial()
}

suite files {
    let _outer = 7

    suite fileServerHttp {
        let client = http.Client()
        let _unused = 5

        test downloadsFiles {
            var app = http.App()
            app.get("/file", _ => http.Reply.text("ok"))
            let server = app.start(port: 0)?
            defer server.stop()
            let response = client.get("{server.url()}/file")?
            let status = response.status()
            assert(status == 200)
        }
    }
}
"#;
    let (mut adapter, thread, frames) =
        Adapter::in_test("dapcontexts", source, "files::fileServerHttp::downloadsFiles", 25);
    let shown = adapter.expand_scopes(&frames[0]["id"], &["Locals", "suite fileServerHttp", "suite files", "Context"]);
    let locals = shown["Locals"].as_array().unwrap();
    assert!(locals.iter().any(|binding| binding["name"] == "client"), "{shown}");
    assert!(locals.iter().any(|binding| binding["name"] == "response"), "{shown}");
    assert_eq!(shown["suite fileServerHttp"][0]["value"], "5", "{shown}");
    assert_eq!(shown["suite files"][0]["value"], "7", "{shown}");
    let fields = adapter.marker(&shown);
    assert_eq!(fields[0]["value"], "\"\"", "{fields}");
    assert_eq!(fields[1]["value"], "(computed when first read)", "{fields}");
    adapter.ask("next", json!({ "threadId": thread }));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "step", "{stopped}");
    assert_eq!(stopped["threadId"], thread, "{stopped}");
    adapter.pass(&thread);
}

#[test]
fn debug_adapter_shows_an_inherited_context_and_a_default_already_read() {
    let source = r#"context Marker = {
    id: String = ""
}

fn read(): String {
    let value = Marker.id
    value
}

test inherited {
    with Marker { id: "in-test" }
    let job = spawn read()
    assert(job.wait() == "in-test")
}

test warm {
    let value = Marker.id
    assert(value == "")
}
"#;
    let (mut adapter, thread, frames) = Adapter::in_test("dapinherited", source, "inherited", 7);
    let shown = adapter.expand_scopes(&frames[0]["id"], &["Locals", "Context"]);
    let fields = adapter.marker(&shown);
    let value = fields[0]["value"].as_str().unwrap();
    assert!(
        value.starts_with("\"in-test\"  (with at ") && value.ends_with("main_test.to:11:5 in test inherited)"),
        "{value}"
    );
    assert_eq!(frames[1]["name"], "spawned at", "{frames}");
    adapter.expand_scopes(&frames[2]["id"], &[]);
    adapter.pass(&thread);

    let (mut adapter, thread, frames) = Adapter::in_test("dapinherited", source, "warm", 18);
    let shown = adapter.expand_scopes(&frames[0]["id"], &["Locals", "Context"]);
    let fields = adapter.marker(&shown);
    assert_eq!(fields[0]["value"], "\"\"", "{fields}");
    adapter.pass(&thread);
}

#[test]
fn debug_adapter() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("debugged.to"), DEBUGGED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut seq = 0;
    let mut send = |command: &str, arguments: Value| {
        seq += 1;
        let text = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        std::io::Write::write_all(&mut input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
            .unwrap();
    };
    // Reads until the response to `command`, keeping the events.
    let mut events = Vec::new();
    let response = |output: &mut BufReader<_>, command: &str, events: &mut Vec<Value>| loop {
        let message = dap_read(output);
        if message["type"] == "response" && message["command"] == command {
            assert_eq!(message["success"], true, "{message}");
            return message;
        }
        events.push(message);
    };
    let until = |output: &mut BufReader<_>, event: &str, events: &mut Vec<Value>| {
        if let Some(at) = events.iter().position(|e| e["event"] == event) {
            return events.remove(at);
        }
        loop {
            let message = dap_read(output);
            if message["event"] == event {
                return message;
            }
        }
    };
    send("initialize", json!({ "adapterID": "tondo" }));
    response(&mut output, "initialize", &mut events);
    send("launch", json!({ "program": "debugged.to", "cwd": dir }));
    response(&mut output, "launch", &mut events);
    until(&mut output, "initialized", &mut events);
    let path = dir.join("debugged.to");
    send("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 14 }] }));
    let set = response(&mut output, "setBreakpoints", &mut events);
    assert_eq!(set["body"]["breakpoints"][0]["verified"], true);
    send("configurationDone", json!({}));
    response(&mut output, "configurationDone", &mut events);
    let stopped = until(&mut output, "stopped", &mut events);
    assert_eq!(stopped["body"]["reason"], "breakpoint");
    let thread = stopped["body"]["threadId"].clone();
    send("stackTrace", json!({ "threadId": thread }));
    let trace = response(&mut output, "stackTrace", &mut events);
    assert_eq!(trace["body"]["stackFrames"][0]["line"], 14);
    // The frame's bindings, and the parts of one, opened.
    let variables =
        |send: &mut dyn FnMut(&str, Value), frame: &Value, output: &mut BufReader<_>, events: &mut Vec<Value>| {
            send("scopes", json!({ "frameId": frame }));
            let scopes = response(output, "scopes", events);
            send("variables", json!({ "variablesReference": scopes["body"]["scopes"][0]["variablesReference"] }));
            response(output, "variables", events)["body"]["variables"].clone()
        };
    let frame = trace["body"]["stackFrames"][0]["id"].clone();
    let locals = variables(&mut send, &frame, &mut output, &mut events);
    assert_eq!(locals[0]["name"], "ada");
    let opened = locals[0]["variablesReference"].clone();
    assert_ne!(opened, 0);
    send("variables", json!({ "variablesReference": opened }));
    let parts = response(&mut output, "variables", &mut events)["body"]["variables"].clone();
    let parts: Vec<(&str, &str)> =
        parts.as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap(), p["value"].as_str().unwrap())).collect();
    assert_eq!(parts, [("name", "\"Ada\""), ("age", "36")]);
    send("evaluate", json!({ "expression": "names[1]", "frameId": frame }));
    let evaluated = response(&mut output, "evaluate", &mut events);
    assert_eq!(evaluated["body"]["result"], "\"b\"");
    // The console completes bindings, a value's fields and methods.
    let mut complete = |text: &str| {
        let column = text.chars().count() + 1;
        send("completions", json!({ "text": text, "column": column, "frameId": frame }));
        let targets = response(&mut output, "completions", &mut events)["body"]["targets"].clone();
        targets.as_array().unwrap().iter().map(|t| t["label"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(complete("1 + na"), ["names"]);
    assert_eq!(complete("ada.a"), ["age"]);
    assert_eq!(complete("names[0].is"), ["isEmpty()", "isSome()", "isNone()", "isOk()", "isErr()"]);
    // Into the call the line makes, by its target: the caller's frame
    // still shows its bindings.
    send("stepInTargets", json!({ "frameId": frame }));
    let targets = response(&mut output, "stepInTargets", &mut events)["body"]["targets"].clone();
    assert_eq!(targets, json!([{ "id": 0, "label": "older" }]));
    send("stepIn", json!({ "threadId": thread, "targetId": 0 }));
    response(&mut output, "stepIn", &mut events);
    until(&mut output, "stopped", &mut events);
    send("stackTrace", json!({ "threadId": thread }));
    let trace = response(&mut output, "stackTrace", &mut events);
    let frames = trace["body"]["stackFrames"].as_array().unwrap().clone();
    assert_eq!((frames[0]["name"].as_str(), frames[1]["name"].as_str()), (Some("older"), Some("main")));
    let outer = variables(&mut send, &frames[1]["id"], &mut output, &mut events);
    assert_eq!(outer[0]["name"], "ada");
    // The task's contexts, a scope of every frame.
    send("scopes", json!({ "frameId": frames[0]["id"] }));
    let scopes = response(&mut output, "scopes", &mut events)["body"]["scopes"].clone();
    let context = scopes.as_array().unwrap().iter().find(|s| s["name"] == "Context").expect("a Context scope");
    send("variables", json!({ "variablesReference": context["variablesReference"] }));
    let contexts = response(&mut output, "variables", &mut events)["body"]["variables"].clone();
    assert_eq!(contexts[0]["name"], "Trace");
    send("variables", json!({ "variablesReference": contexts[0]["variablesReference"] }));
    let fields = response(&mut output, "variables", &mut events)["body"]["variables"].clone();
    let depth = fields[0]["value"].as_str().unwrap();
    assert!(depth.starts_with("2  (with at ") && depth.ends_with("debugged.to:11:5 in main)"), "{fields}");
    assert_eq!((&fields[1]["name"], &fields[1]["value"]), (&json!("path"), &json!("\"/\"")));
    send("continue", json!({ "threadId": 1 }));
    response(&mut output, "continue", &mut events);
    until(&mut output, "terminated", &mut events);
    send("disconnect", json!({}));
    drop(input);
    child.wait().unwrap();
}

const WATCHED: &str = r#"import std.console

enum Problem {
    Empty
}

fn bump(counter: mut Int) {
    counter += 10
}

fn sum(items: Array[Int]): Int {
    var total = 0
    for item in items {
        if item == 3 {
            bump(mut total)
        }
        total += item
    }
    total
}

fn first(items: Array[Int]): Int ! Problem {
    if items.isEmpty() {
        fail Problem.Empty
    }
    items[0]
}

fn parsed(text: String): Int ! Problem {
    let value = Int.parse(text).mapErr((_) { Problem.Empty })?
    value
}

fn main() {
    var many: Array[Int] = []
    for i in 0..250 {
        many.push(i)
    }
    console.println("{sum([1, 2, 3, 4])}")
    match first([]) {
        ok(n) => console.println("{n}")
        err(_) => console.println("empty")
    }
    match parsed("x") {
        ok(n) => console.println("{n}")
        err(_) => console.println("not a number")
    }
}
"#;

/// Expressions in `print` and in conditions, a breakpoint where a function
/// starts, a page of an array's items, a watch that stops after the line
/// that changed its value, also in a call, and stops where errors start.
#[test]
fn debugger_evaluates_watches_and_catches_errors() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-watch");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("summed.to"), WATCHED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "summed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break summed.to:17 if totl > 1\nbreak summed.to:17 if total >\nbreak fn nothing\n\
        break fn sum\ncatch panic error\ncontinue\nprint items.length() * 2 + items[items.length() - 1]\n\
        print items[0] == 1 and not items.isEmpty()\nframe 1\nchildren many 248 5\nframe 0\nnext\nwatch total\ndelete 1\n\
        continue\ncontinue\ncontinue\ndelete 2\ncontinue\ncontinue\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let errors: Vec<&str> = lines.iter().filter_map(|l| l["error"].as_str()).collect();
    assert_eq!(errors.len(), 3, "{lines:?}");
    assert!(errors[0].starts_with("`totl` is not a binding at summed.to:17 in sum; these are: items, total"));
    assert_eq!(errors[1], "the condition: the expression ends too soon");
    assert!(errors[2].starts_with("no function `nothing` has code in the program"), "{}", errors[2]);
    let computed: Vec<(&Value, &Value)> =
        lines.iter().filter(|l| l["name"].is_string()).map(|l| (&l["value"], &l["type"])).collect();
    assert_eq!(computed, [(&json!("12"), &json!("Int")), (&json!("true"), &json!("Bool"))]);
    let page = lines.iter().find(|l| l["children"].is_array()).unwrap();
    assert_eq!(page["total"], 250);
    let paths: Vec<&str> = page["children"].as_array().unwrap().iter().map(|p| p["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["many[248]", "many[249]"]);
    assert_eq!(lines.iter().find_map(|l| l.get("watch")).unwrap()["value"], "0");
    let stops: Vec<(&str, &str)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), s["why"].as_str().unwrap()))
        .collect();
    assert_eq!(
        stops[1..],
        [
            ("summed.to:12 in sum", "breakpoint 1"),
            ("summed.to:13 in sum", "step"),
            ("summed.to:13 in sum", "watch 2: total changed from 0 to 1 at summed.to:17 in sum"),
            ("summed.to:13 in sum", "watch 2: total changed from 1 to 3 at summed.to:17 in sum"),
            ("summed.to:17 in sum", "watch 2: total changed from 3 to 13 at summed.to:8 in bump"),
            ("summed.to:24 in first", "error: Problem.Empty"),
            ("summed.to:30 in parsed", "error: Problem.Empty"),
        ]
    );
    assert!(lines.iter().any(|l| l.get("exited").is_some()));
}

/// A watch names the line that changed its value, not a call that line
/// made before and that could not change it: one of the standard library's,
/// or one with no loan.
#[test]
fn a_watch_names_the_line_that_changed_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-watch-line");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn plus(a: Int, b: Int): Int {\n    a + b\n}\n\nfn main() {\n    \
        var counts: Map[String, Int] = [:]\n    for word in [\"a\", \"b\"] {\n        \
        counts[word] = plus(counts.get(word) ?? 0, 1)\n    }\n}\n";
    std::fs::write(dir.join("counted.to"), program).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "counted.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break counted.to:7\ncontinue\nwatch counts\ndelete 1\ncontinue\ncontinue\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let whys: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|l| l["stopped"]["why"].as_str().map(str::to_string))
        .filter(|why| why.starts_with("watch"))
        .collect();
    assert_eq!(
        whys,
        [
            "watch 2: counts changed from [:] to [\"a\": 1] at counted.to:8 in main",
            "watch 2: counts changed from [\"a\": 1] to [\"a\": 1, \"b\": 1] at counted.to:8 in main",
        ]
    );
}

/// The adapter's function breakpoints, errors as exceptions, pages of an
/// array, expressions, and watches as data breakpoints.
#[test]
fn debug_adapter_watches_and_pages() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-watch");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("summed.to"), WATCHED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (mut seq, mut events) = (0, Vec::new());
    // The body of the response to a request; with no command, of the next
    // stop.
    let mut ask = move |command: &str, arguments: Value| -> Value {
        if command.is_empty() {
            if let Some(at) = events.iter().position(|e: &Value| e["event"] == "stopped") {
                return events.remove(at)["body"].clone();
            }
            loop {
                let message = dap_read(&mut output);
                if message["event"] == "stopped" {
                    return message["body"].clone();
                }
            }
        }
        seq += 1;
        let text = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        std::io::Write::write_all(&mut input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
            .unwrap();
        loop {
            let message = dap_read(&mut output);
            if message["type"] == "response" && message["command"] == command {
                assert_eq!(message["success"], true, "{message}");
                return message["body"].clone();
            }
            events.push(message);
        }
    };
    ask("initialize", json!({ "adapterID": "tondo" }));
    ask("launch", json!({ "program": "summed.to", "cwd": dir, "record": 1000 }));
    let set = ask("setFunctionBreakpoints", json!({ "breakpoints": [{ "name": "sum" }] }));
    assert_eq!((&set["breakpoints"][0]["verified"], &set["breakpoints"][0]["line"]), (&json!(true), &json!(12)));
    let caught = json!({ "filters": ["panic"], "filterOptions": [{ "filterId": "error", "condition": "Problem" }] });
    ask("setExceptionBreakpoints", caught);
    ask("configurationDone", json!({}));
    assert_eq!(ask("", Value::Null)["reason"], "breakpoint");
    let trace = ask("stackTrace", json!({ "threadId": 1 }));
    let frames = trace["stackFrames"].as_array().unwrap().clone();
    let scopes = ask("scopes", json!({ "frameId": frames[1]["id"] }));
    let locals = ask("variables", json!({ "variablesReference": scopes["scopes"][0]["variablesReference"] }));
    let many = locals["variables"].as_array().unwrap().iter().find(|v| v["name"] == "many").unwrap().clone();
    assert_eq!(many["indexedVariables"], 250);
    let page = ask(
        "variables",
        json!({ "variablesReference": many["variablesReference"], "filter": "indexed", "start": 248, "count": 2 }),
    );
    let names: Vec<&str> = page["variables"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["[248]", "[249]"]);
    let evaluated = ask("evaluate", json!({ "expression": "items.length() + 1", "frameId": frames[0]["id"] }));
    assert_eq!((&evaluated["result"], &evaluated["type"]), (&json!("5"), &json!("Int")));
    // `total` holds a value from the next line on.
    ask("next", json!({ "threadId": 1 }));
    ask("", Value::Null);
    let trace = ask("stackTrace", json!({ "threadId": 1 }));
    let frames = trace["stackFrames"].as_array().unwrap().clone();
    let scopes = ask("scopes", json!({ "frameId": frames[0]["id"] }));
    let reference = scopes["scopes"][0]["variablesReference"].clone();
    let info = ask("dataBreakpointInfo", json!({ "variablesReference": reference, "name": "total" }));
    assert_eq!(info["description"], "total");
    let set = ask("setDataBreakpoints", json!({ "breakpoints": [{ "dataId": info["dataId"] }] }));
    assert_eq!(set["breakpoints"][0]["verified"], true);
    ask("setFunctionBreakpoints", json!({ "breakpoints": [] }));
    ask("continue", json!({ "threadId": 1 }));
    let stopped = ask("", Value::Null);
    assert_eq!(stopped["reason"], "data breakpoint", "{stopped}");
    let why = stopped["description"].as_str().unwrap();
    assert!(why.starts_with("watch 2: total changed from 0 to 1 at ") && why.ends_with("summed.to:17 in sum"), "{why}");
    // A line back in the history, where `total` changed, and forward to
    // the present again.
    ask("stepBack", json!({ "threadId": 1 }));
    assert_eq!(ask("", Value::Null)["reason"], "step");
    let stack = ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(stack["stackFrames"][0]["line"], 17);
    // History keeps bindings only for the innermost frame. The caller
    // still has its scopes and can show the task's contexts.
    let caller = &stack["stackFrames"][1];
    assert_eq!(caller["name"], "main", "{stack}");
    let scopes = ask("scopes", json!({ "frameId": caller["id"] }));
    assert_eq!(scopes["scopes"][0]["name"], "Locals", "{scopes}");
    let context = &scopes["scopes"][1];
    assert_eq!(context["name"], "Context", "{scopes}");
    let values = ask("variables", json!({ "variablesReference": context["variablesReference"] }));
    assert_eq!(values["variables"], json!([]), "{values}");
    ask("next", json!({ "threadId": 1 }));
    ask("", Value::Null);
    assert_eq!(ask("stackTrace", json!({ "threadId": 1 }))["stackFrames"][0]["line"], 13);
    // The line that gave `total` its value, of the variable's menu, in the
    // history too; and on again.
    let frame = ask("stackTrace", json!({ "threadId": 1 }))["stackFrames"][0]["id"].clone();
    let why = ask("why", json!({ "expression": "total", "frameId": frame }));
    assert!(why["at"].as_str().unwrap().ends_with("summed.to:17 in sum"), "{why}");
    assert_eq!(why["why"], "`total` became 1 on this line", "{why}");
    ask("", Value::Null);
    ask("next", json!({ "threadId": 1 }));
    ask("", Value::Null);
    assert_eq!(ask("stackTrace", json!({ "threadId": 1 }))["stackFrames"][0]["line"], 13);
    // Beside each line of the call, what it changed the last time it ran.
    let effects = ask("effects", json!({ "frameId": frame }));
    let text = |line: u64| {
        let lines = effects["lines"].as_array().unwrap();
        lines.iter().find(|l| l["line"] == line).map(|l| l["text"].as_str().unwrap().to_string())
    };
    assert_eq!((text(13), text(14), text(17)), (Some("item = 1".into()), None, Some("total = 1".into())), "{effects}");
    assert!(effects["lines"][0]["path"].as_str().unwrap().ends_with("summed.to"), "{effects}");
    ask("setDataBreakpoints", json!({ "breakpoints": [] }));
    // Out of `sum`, its frame's scope shows what it returned.
    ask("stepOut", json!({ "threadId": 1 }));
    assert_eq!(ask("", Value::Null)["reason"], "step");
    let trace = ask("stackTrace", json!({ "threadId": 1 }));
    let scopes = ask("scopes", json!({ "frameId": trace["stackFrames"][0]["id"] }));
    let locals = ask("variables", json!({ "variablesReference": scopes["scopes"][0]["variablesReference"] }));
    assert_eq!(
        (&locals["variables"][0]["name"], &locals["variables"][0]["value"]),
        (&json!("(sum returned)"), &json!("20"))
    );
    // An item changed in place, by what an expression gives.
    let frame = trace["stackFrames"][0]["id"].clone();
    let set = ask("setExpression", json!({ "expression": "many[1]", "value": "many[2] * 10", "frameId": frame }));
    assert_eq!(set["value"], "20");
    ask("continue", json!({ "threadId": 1 }));
    let stopped = ask("", Value::Null);
    assert_eq!((&stopped["reason"], &stopped["text"]), (&json!("exception"), &json!("error: Problem.Empty")));
    let info = ask("exceptionInfo", json!({ "threadId": 1 }));
    assert_eq!(info["exceptionId"], "error");
    ask("disconnect", json!({}));
    drop(ask);
    child.wait().unwrap();
}

const WAITED: &str = r#"import std.console
import std.json

type Point = { x: Int, y: Int }

fn waiter(ready: Sender[Bool], inbox: Receiver[Int]) {
    let label = "waiter"
    let (_, got) = (ready.send(true), inbox.receive())
    console.println("{label} {got}")
}

fn twice(n: Int): Int {
    n * 2
}

fn main() {
    let (ready, started) = channel[Bool](1)
    let (outbox, inbox) = channel[Int](1)
    spawn waiter(ready, inbox)
    _ = started.receive()
    let sent = 1
    let text = json.encode(Point { x: 1, y: 2 }).expect("JSON text")
    let doubled = twice(21)
    outbox.send(sent + doubled)
}
"#;

/// A task that waits shows where and its bindings; steps go over the
/// standard library's and derived code, stop on a line that computes
/// nothing, and say what a function returned.
#[test]
fn debugger_shows_waiting_tasks_and_returned_values() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-wait");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("waited.to"), WAITED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "waited.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break waited.to:21\ncontinue\ntasks\nstack 2\ntask 2\nprint label\ntask 1\nnext\nstep\nstep\nfinish\n\
        continue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let tasks = lines.iter().find_map(|l| l["tasks"].as_array()).unwrap();
    // It waits in `receive`, or, sent its value, is ready to go there; or
    // the stop found it on another worker at the line's probe, before it.
    let waiter = tasks.iter().find(|task| task["task"] == 2).unwrap_or_else(|| panic!("no task 2 in {lines:?}"));
    assert_eq!(waiter["at"], "waited.to:8 in waiter", "{tasks:?}");
    assert!(["waits", "ready", "held"].contains(&waiter["why"].as_str().unwrap_or_default()), "{tasks:?}");
    assert_eq!(lines.iter().find_map(|l| l["stack"].as_array()).unwrap()[0], "waited.to:8 in waiter");
    assert_eq!(lines.iter().find(|l| l["name"] == "label").unwrap()["value"], "\"waiter\"");
    let stops: Vec<(&str, &Value)> =
        lines.iter().filter_map(|l| l.get("stopped")).map(|s| (s["at"].as_str().unwrap(), &s["returned"])).collect();
    assert_eq!(
        stops[1..],
        [
            ("waited.to:21 in main", &Value::Null),
            ("waited.to:22 in main", &Value::Null),
            ("waited.to:23 in main", &Value::Null),
            ("waited.to:13 in twice", &Value::Null),
            ("waited.to:24 in main", &json!({ "function": "twice", "value": "42" })),
        ]
    );
}

/// A type of the program that has a name of the prelude's shows by the name
/// it is written with, though the compiler tells it from the other.
#[test]
fn debugger_shows_a_type_named_as_one_of_the_prelude() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-prelude-names");
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\n\nenum Command {\n    Serve(Int)\n    Stop\n}\n\ntype Sender = {\n    n: Int\n}\n\n\
        fn main() {\n    let first = Command.Serve(1)\n    let order = Sender { n: 2 }\n    \
        console.println(\"{first} {order}\")\n}\n";
    std::fs::write(dir.join("named.to"), source).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "named.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break named.to:15\ncontinue\nprint first\nprint order\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let shown: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|l| l["value"].is_string())
        .map(|l| l["value"].clone())
        .collect();
    assert_eq!(shown, ["Command.Serve(1)", "Sender { n: 2 }"], "{}", String::from_utf8_lossy(&output.stdout));
}

const NAPPED: &str = r#"import std.console
import std.diagnostics
import std.ffi
import std.time

extern fn usleep(micros: ffi.CUInt): ffi.CInt

fn napper() {
    _ = unsafe { usleep(3000000) }
    console.println("woke")
}

// Whether a worker is inside a call of C: the task's, from the moment it
// called C, past its line.
fn calling(): Bool {
    diagnostics.metrics().any(m => m.name == "workers.in_c" and m.value > 0)
}

fn main() {
    spawn napper()
    for not calling() {
        time.sleep(time.milliseconds(1))
    }
    let mark = 1
    console.println("{mark}")
}
"#;

/// A task inside a call of C stands as still as one that waits while the
/// program is stopped: `tasks` lists it, where it called C, and `stack`
/// shows its frames, without waiting for it to come to a line.
#[test]
fn debugger_shows_tasks_inside_calls_of_c() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-c");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("napped.to"), NAPPED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "napped.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        b"break napped.to:24\ncontinue\ntasks\nstack 2\ncontinue\n",
    )
    .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let tasks = lines.iter().find_map(|l| l["tasks"].as_array()).unwrap();
    let napper = tasks.iter().find(|task| task["task"] == 2).unwrap_or_else(|| panic!("no task 2 in {lines:?}"));
    assert_eq!(napper["why"], "in a call of C", "{tasks:?}");
    assert_eq!(napper["at"], "napped.to:9 in napper", "{tasks:?}");
    assert_eq!(lines.iter().find_map(|l| l["stack"].as_array()).unwrap()[0], "napped.to:9 in napper", "{lines:?}");
}

const CHANGED: &str = r#"import std.console

enum Role {
    Guest
    Admin
}

type User = { name: String, age: Int, role: Role, scores: Array[Int], pair: (Int, Bool) }

fn main() {
    var count = 1
    var user = User { name: "Ada", age: 36, role: Role.Guest, scores: [1, 2, 3], pair: (1, false) }
    let copy = user.scores
    var role = Role.Guest
    console.println("{count} {user.name} {user.age} {user.role} {user.scores} {copy} {role} {user.pair.1}")
}
"#;

/// `set` changes a binding or a part of one to what an expression gives;
/// an array another value shares is copied first.
#[test]
fn debugger_changes_parts_of_values() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-set");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("changed.to"), CHANGED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "changed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break changed.to:15\ncontinue\nset count count + 41\nset user.age = user.age + 1\n\
        set user.name \"Ada L\"\nset user.role Role.Admin\nset role Admin\nset user.pair.1 true\n\
        set user.scores[count - 42] 9\nset user.nope 1\nset count \"x\"\nset user.scores[3] 1\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let set: Vec<(&str, &str)> = lines
        .iter()
        .filter(|l| l["name"].is_string())
        .map(|l| (l["name"].as_str().unwrap(), l["value"].as_str().unwrap()))
        .collect();
    assert_eq!(
        set,
        [
            ("count", "42"),
            ("user.age", "37"),
            ("user.name", "\"Ada L\""),
            ("user.role", "Role.Admin"),
            ("role", "Role.Admin"),
            ("user.pair.1", "true"),
            ("user.scores[count - 42]", "9")
        ]
    );
    let errors: Vec<&str> = lines.iter().filter_map(|l| l["error"].as_str()).collect();
    assert_eq!(
        errors,
        [
            "`user.nope` has no field `nope`",
            "\"x\" is not a value of type Int",
            "3 is not an index of `user.scores[3]`, which has 3 items"
        ]
    );
    assert!(text.contains("42 Ada L 37 Admin [9, 2, 3] [1, 2, 3] Admin true"), "{text}");
}

const TWINS: &str = r#"import std.console

fn shout(text: String): String {
    text.toUpper()
}

fn main() {
    let first = (count: Int, step: Int) { count * step + 1 }
    let second = (word: String) {
        let loud = shout(word)
        loud
    }
    console.println("{first(2, 3)} {second("b")}")
}
"#;

/// A frame below the stop is read as the function its code is of: the two
/// closures of `main` share its name, and the second's frame was read as
/// the first's, at the first's places in it, which showed nothing here and
/// in a larger frame a value that was not there, whose showing crashed.
#[test]
fn a_frame_of_a_closure_shows_its_own_bindings() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-twins");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("twins.to"), TWINS).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "twins.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break twins.to:4\ncontinue\nframe 1\nlocals\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap();
    let shown: Vec<String> = locals.iter().map(|l| format!("{} = {}", l["name"], l["value"])).collect();
    assert_eq!(shown, [r#""word" = "\"b\"""#], "{lines:?}");
}

const SHARED: &str = r#"import std.console
import std.sync

type Box = { count: Int }

fn worker(state: sync.Mutex[Box], go: Receiver[Bool], done: Sender[Bool]) {
    _ = go.receive()
    for i in 0..3 {
        state.update((box) { box.count += 10 })
    }
    done.send(true)
}

fn main() {
    let state = sync.Mutex(Box { count: 1 })
    let (go, going) = channel[Bool](1)
    let (done, finished) = channel[Bool](1)
    spawn worker(state, going, done)
    go.send(true)
    _ = finished.receive()
    var total = 0
    for i in 0..10 {
        total += i
    }
    console.println("{total} {state.get().count}")
}
"#;

/// A `std.sync` cell shows its value, and a watch of it stops the task
/// that changed it; a watch's condition and count of hits choose which
/// changes stop.
#[test]
fn debugger_watches_shared_values() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-shared");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("shared.to"), SHARED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "shared.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The worker changes the cell only once main sends `go`, after the
    // watch is set.
    let script = "break shared.to:19\ncontinue\nprint state\nwatch state.value.count hits 2\ndelete 1\ncontinue\n\
        delete 2\nbreak shared.to:23\ncontinue\nwatch total if total > 10\ndelete 3\ncontinue\ndelete 4\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let state = lines.iter().find(|l| l["name"] == "state").unwrap();
    assert_eq!(state["value"], "sync.Mutex { value: Box { count: 1 } }");
    let watch = lines.iter().find_map(|l| l.get("watch")).unwrap();
    assert_eq!((&watch["value"], &watch["everywhere"]), (&json!("1"), &json!(true)));
    let stops: Vec<(&str, &str, &Value)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), s["why"].as_str().unwrap(), &s["task"]))
        .collect();
    assert_eq!(
        stops[2..],
        [
            ("shared.to:8 in worker", "watch 2: state.value.count changed from 11 to 21", &json!(2)),
            ("shared.to:23 in main", "breakpoint 3", &json!(1)),
            ("shared.to:22 in main", "watch 4: total changed from 10 to 15 at shared.to:23 in main", &json!(1)),
        ]
    );
    assert!(text.contains("45 31"), "{text}");
}

const CAUGHT: &str = r#"enum Problem {
    Empty
}

enum Other {
    Bad
}

fn first(items: Array[Int]): Int ! Problem {
    if items.isEmpty() {
        fail Problem.Empty
    }
    items[0]
}

fn second(): Int ! Other {
    fail Other.Bad
}

fn main() {
    _ = first([]) ?? 0
    _ = second() ?? 0
    let values = [1, 2]
    _ = values[5]
}
"#;

/// `catch` stops at the errors of the types it names and the panics of
/// the codes or names it names.
#[test]
fn debugger_catches_chosen_errors_and_panics() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-caught");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("caught.to"), CAUGHT).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "caught.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "catch panic P0005\ncatch error\ncatch panic bounds error Other\ncatch panic\ncatch nothing\n\
        catch panic bounds error Other\ncontinue\ncontinue\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let caught: Vec<&Value> = lines.iter().filter_map(|l| l.get("catch")).collect();
    assert_eq!(
        caught,
        [
            &json!(["panic P0005"]),
            &json!(["error"]),
            &json!(["panic bounds", "error Other"]),
            &json!(["panic"]),
            &json!(["panic bounds", "error Other"])
        ][..]
    );
    assert!(lines.iter().any(|l| l["error"].as_str().is_some_and(|e| e.starts_with("catch takes"))));
    let stops: Vec<(&str, &str)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), s["why"].as_str().unwrap()))
        .collect();
    assert_eq!(stops[1], ("caught.to:17 in second", "error: Other.Bad"));
    assert_eq!(stops[2].0, "caught.to:24 in main");
    assert!(stops[2].1.starts_with("panic[P0001]: bounds"), "{stops:?}");
}

const DEADLOCKED: &str = r#"fn waiter(inbox: Receiver[Int]) {
    let label = "waiter"
    _ = inbox.receive()
}

fn main() {
    let (outbox, inbox) = channel[Int](1)
    let (other, never) = channel[Int](1)
    spawn waiter(never)
    _ = inbox.receive()
    outbox.send(1)
    other.send(1)
}
"#;

/// A deadlock stops the program before it ends, where each task waits,
/// with their bindings.
#[test]
fn debugger_stops_at_a_deadlock() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-deadlock");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("deadlocked.to"), DEADLOCKED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "deadlocked.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "continue\ntasks\ntask 2\nprint label\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stop = lines.iter().filter_map(|l| l.get("stopped")).nth(1).unwrap();
    assert_eq!(stop["at"], "deadlocked.to:10 in main");
    assert!(stop["why"].as_str().unwrap().starts_with("panic[P0013]: deadlock"), "{stop}");
    let tasks = lines.iter().find_map(|l| l["tasks"].as_array()).unwrap();
    let waits = json!({ "task": 2, "at": "deadlocked.to:3 in waiter", "why": "waits", "for": "a value of a channel that holds 0 of 1", "on": [] });
    // How long it has waited, which changes.
    let mut task = tasks[1].clone();
    assert!(task.as_object_mut().unwrap().remove("ms").unwrap().is_u64(), "{task}");
    assert_eq!(task, waits);
    assert_eq!(lines.iter().find(|l| l["name"] == "label").unwrap()["value"], "\"waiter\"");
    // Going on, the program ends with the deadlock.
    assert!(String::from_utf8_lossy(&output.stderr).contains("panic[P0013]: deadlock"));
}

const HELD: &str = r#"import std.console
import std.time

fn other(started: Sender[Bool]) {
    defer {
        console.println("the other cleans")
        console.println("the other cleaned")
    }
    started.send(true)
    time.sleep(time.hours(1))
}

fn fails() {
    defer {
        console.println("cleaning")
        console.println("cleaned")
    }
    panic("the first")
}

fn main() {
    let (started, starts) = channel[Bool](1)
    let _other = spawn other(started)
    _ = starts.receive()
    spawn detached fails()
    time.sleep(time.hours(1))
}
"#;

/// The five seconds that the cleanups of a program have when a panic ends it
/// (language 11.11) do not go by while a debugger holds it: stopped for longer
/// in one of the task that panicked, and then in one of another, each goes on
/// from there to its end.
#[test]
fn a_debugger_holds_the_time_of_the_cleanups() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-held");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("held.to"), HELD).unwrap();
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "held.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut commands = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
    // It stops at the panic too, before the first.
    let mut go_on = "break held.to:7\nbreak held.to:16\ncontinue\ncontinue\n";
    for at in ["held.to:16 in ", "held.to:7 in "] {
        std::io::Write::write_all(&mut commands, go_on.as_bytes()).unwrap();
        go_on = "continue\n";
        assert!(lines.any(|line| line.contains(at)), "it did not stop at {at}");
        // Time is what is under test: longer than the cleanups have.
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
    std::io::Write::write_all(&mut commands, go_on.as_bytes()).unwrap();
    drop(commands);
    let rest: Vec<String> = lines.collect();
    assert!(rest.iter().any(|line| line.contains("the other cleaned")), "{rest:?}");
    child.wait().unwrap();
}

/// A task whose every turn brings the recording 4 KiB that do not compress,
/// beside a panic whose own cleanup outlasts its time, or a wait for a signal.
const WRITTEN: &str = r#"import std.console
import std.env
import std.random
import std.time

fn works() {
    defer console.println("the other cleaned")
    for {
        _ = random.entropy(4096)
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    spawn detached works()
    time.sleep(time.milliseconds(100))
    if env.args().length() > 0 {
        defer time.sleep(time.hours(1))
        panic("ready")
    }
    console.eprintln("ready")
    time.sleep(time.hours(1))
}
"#;

/// The time that the cleanups of a program have as it ends (language 11.11)
/// does not go by while the one thread of a recorded run writes the recording,
/// with which no task runs. The recording goes here to a pipe that the test
/// leaves unread, as a disk that takes long, from before the other tasks are
/// cancelled until their time would be over: at a panic and at a signal.
#[test]
fn a_recording_that_waits_for_its_disk_takes_no_time_from_the_cleanups() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("written-late");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("written.to"), WRITTEN).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "written.to", "--output", "written"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // Until the pipe is left unread, from there to the end of the program's
    // wait for it, and what the program ends with.
    let ends = |args: &[&str], read: Duration, unread: Duration, status: i32| {
        let calls = dir.join(format!("calls-{status}"));
        let name = std::ffi::CString::new(calls.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let left = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut recording = std::fs::File::open(&calls).unwrap();
                let mut some = vec![0; 1 << 16];
                while recording.read(&mut some).unwrap() > 0 {
                    while left.load(std::sync::atomic::Ordering::SeqCst) {
                        // Time is what is under test: the pipe is left unread.
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            });
            let mut child = common::command(dir.join("written"))
                .args(args)
                .env("TONDO_RT_RECORD", &calls)
                .env("TONDO_DUMP", "off")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok);
            assert!(said.any(|line| line.contains("ready")));
            // Time is what is under test.
            std::thread::sleep(read);
            left.store(true, std::sync::atomic::Ordering::SeqCst);
            if status > 128 {
                // Time is what is under test: its thread comes to the write
                // meanwhile, which nothing outside can see.
                std::thread::sleep(Duration::from_secs(2));
                unsafe { libc::kill(child.id() as i32, status - 128) };
            }
            // Time is what is under test.
            std::thread::sleep(unread);
            left.store(false, std::sync::atomic::Ordering::SeqCst);
            let ended = common::ended(child, "a program whose recording waits");
            assert_eq!(String::from_utf8_lossy(&ended.stdout), "the other cleaned\n", "{status}");
            assert_eq!(ended.status.code(), Some(status));
        });
    };
    std::thread::scope(|scope| {
        scope.spawn(|| ends(&["panics"], Duration::from_secs(4), Duration::from_secs(4), 101));
        scope.spawn(|| ends(&[], Duration::ZERO, Duration::from_secs(7), 128 + libc::SIGTERM));
    });
}

const PAUSED: &str = r#"import std.time

fn main() {
    defer {
        time.sleep(time.hours(1))
    }
    panic("the first")
}
"#;

/// A pause where every task waits stops none, and so holds no program: the
/// time of the cleanups goes by, and the program ends.
#[test]
fn a_pause_that_stops_no_task_holds_no_time() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-paused");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("paused.to"), PAUSED).unwrap();
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "paused.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut commands = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (heard, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || BufReader::new(output).lines().map_while(Result::ok).all(|l| heard.send(l).is_ok()));
    let next = |ends: &[&str]| loop {
        let line = lines.recv_timeout(common::CAP).unwrap_or_else(|_| panic!("none of {ends:?}"));
        if ends.iter().any(|end| line.contains(end)) {
            break line;
        }
    };
    // It stops where it starts and at the panic.
    std::io::Write::write_all(&mut commands, b"continue\ncontinue\n").unwrap();
    next(&["the first"]);
    // Ctrl-C pauses. One that finds the task still on its way to its wait
    // stops it there, which holds the program: it goes on, to another.
    while !next(&["\"running\"", "\"exited\""]).contains("exited") {
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        if next(&["\"stopped\"", "\"exited\""]).contains("exited") {
            break;
        }
        std::io::Write::write_all(&mut commands, b"continue\n").unwrap();
    }
    child.wait().unwrap();
}

/// A program built from `source`, that runs with its output in a pipe and
/// `given` in its environment.
fn piped(name: &str, source: &str, given: &[(&str, &Path)]) -> std::process::Child {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("piped.to"), source).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "piped.to", "--output", "piped"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(dir.join("piped"))
        .current_dir(&dir)
        .envs(given.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// A task that ends the process holds up no stop of the world while C's
/// `exit` runs what is to run then: a dump of the program finds it stopped,
/// where the tools and the end waited for each other for good. The handler
/// here waits until the test lets it go.
#[test]
fn a_program_that_ends_holds_up_no_stop() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let source = "import std.ffi\nimport std.process\nimport std.time\n\n\
                  extern fn system(command: ffi.CString): ffi.CInt\n\n\
                  extern fn __cxa_atexit(\n    function: extern fn(ffi.CString): ffi.CInt,\n    \
                  argument: ffi.CString,\n    image: Pointer[ffi.Void]?,\n): ffi.CInt\n\n\
                  fn leaves() {\n    process.exit(3)\n}\n\nfn main() {\n    unsafe {\n        \
                  _ = __cxa_atexit(system, ffi.toCString(\"echo > leaving; read _ < go\"), none)\n    }\n    \
                  spawn detached leaves()\n    time.sleep(time.hours(1))\n}\n";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ends-late");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let go = dir.join("go");
    let path = std::ffi::CString::new(go.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let child = piped("ends-late", source, &[("TONDO_DIAGNOSTICS", Path::new("1"))]);
    let child = Started::new(child);
    until("the end of the program", || dir.join("leaving").exists().then_some(()));
    let dump = dir.join("dump.json");
    let args = ["dump", &child.id().to_string(), "--output", dump.to_str().unwrap()];
    let dumped = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).output().unwrap();
    std::fs::write(&go, "\n").unwrap();
    assert!(dumped.status.success(), "{dumped:?}");
    let dump: Value = serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
    assert_eq!(dump["stopped"], true);
    assert_eq!(common::ended(child.take(), "a program that ends").status.code(), Some(3));
}

/// A cleanup that writes where nobody reads waits with the output held, and
/// does not keep a program whose panic ends it past its time.
#[test]
fn a_cleanup_that_nobody_reads_does_not_keep_the_program() {
    let source = "import std.console\n\nfn main() {\n    defer {\n        for n in 0..200_000 {\n            \
                  console.println(\"a line of the cleanup {n}\")\n        }\n    }\n    panic(\"the first\")\n}\n";
    let mut child = piped("held-output", source, &[]);
    let unread = child.stdout.take();
    let ended = common::ended(child, "a program whose output nobody reads");
    assert_eq!(ended.status.code(), Some(101), "{}", String::from_utf8_lossy(&ended.stderr));
    drop(unread);
}

/// A panic whose cleanup writes more than a pipe holds, 64 KiB: the first part
/// fits, and the end of the program waits to write the second. With a task,
/// which ends before, come the workers, and with them a hold
/// (`TONDO_RT_STALLS_HOLD`).
#[cfg(target_os = "linux")]
const READ_LATE: &str = r#"import std.console

fn lines() {
    for _ in 0..1000 {
        console.println("0123456789012345678901234567890123456789")
    }
}

fn starts() {}

fn main() {
    let job = spawn starts()
    job.wait()
    defer {
        lines()
        _ = console.flush()
        lines()
    }
    panic("the first")
}
"#;

/// Once the cleanups have run, the output that is left waits for its reader as
/// in any program, however long after the panic it reads, as in a pager.
#[cfg(target_os = "linux")]
#[test]
fn the_output_left_after_a_panic_waits_for_its_reader() {
    let mut child = piped("read-late", READ_LATE, &[]);
    let mut report = BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok);
    assert!(report.any(|line| line.contains("the first")));
    // Time is what is under test: past that of the cleanups.
    std::thread::sleep(Duration::from_secs(8));
    let ended = common::ended(child, "a program whose output is read late");
    assert_eq!(ended.stdout.len(), 2 * 1000 * 41);
    assert_eq!(ended.status.code(), Some(101));
}

/// The same when the time of the cleanups ends once the last task is gone and
/// before the main thread says so, where that one is held
/// (`stalls::Point::Cleaned`): the thread that ends the program looks then. No
/// other task is left at the panic, so that one worker gets to that point too:
/// with a task that waits it would have nothing to do, deliver the output and
/// wait there for its reader.
#[cfg(target_os = "linux")]
#[test]
fn the_output_left_past_the_time_waits_for_its_reader() {
    let notes = Path::new(env!("CARGO_TARGET_TMPDIR")).join("read-past-notes");
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let given = [
        ("TONDO_CHECK_SCHEDULER", Path::new("1")),
        ("TONDO_RT_STALLS_HOLD", Path::new("cleaned 1")),
        ("TONDO_RT_STALLS_NOTE", notes.as_path()),
    ];
    let child = Started::new(piped("read-past", READ_LATE, &given));
    let held = notes.join("cleaned");
    until("the end of the last task", || held.exists().then_some(()));
    // Time is what is under test: past the five seconds of the cleanups, and
    // the second that output held has.
    std::thread::sleep(Duration::from_secs(8));
    std::fs::remove_file(&held).unwrap();
    let ended = common::ended(child.take(), "a program whose output is read past its time");
    assert_eq!(ended.stdout.len(), 2 * 1000 * 41);
    assert_eq!(ended.status.code(), Some(101));
}

/// The numbered lines of the programs below, more than a pipe holds: the
/// first half fits, and nobody reads it. With a task come the other workers.
const WRITES: &str = r#"
fn lines(from: Int) {
    for n in from..from + 1000 {
        console.println("{n} 01234567890123456789012345678901234")
    }
}

fn starts() {}

fn writes() {
    let job = spawn starts()
    job.wait()
    lines(1000)
    _ = console.flush()
    lines(2000)
}
"#;

/// The lines that `writes` wrote, each once and in order.
fn written() -> String {
    (1000..3000).map(|n| format!("{n} 01234567890123456789012345678901234\n")).collect()
}

/// How many bytes a pipe holds that nobody has read.
fn held_in(pipe: &impl std::os::fd::AsRawFd) -> usize {
    let mut held: libc::c_int = 0;
    assert_eq!(unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &raw mut held) }, 0);
    held as usize
}

/// A server with nothing to do but wait answers while nobody reads what it
/// wrote. It all comes once somebody does, and so does what it writes from
/// then on, while it waits.
#[test]
fn a_server_answers_while_nobody_reads_its_output() {
    let main = "\nfn main(): Unit ! net.NetError {\n    let listener = net.listen(\"127.0.0.1\", 0)?\n    \
                console.eprintln(\"{listener.address().port}\")\n    writes()\n    for n in 1..=5 {\n        \
                let connection = listener.accept()?\n        connection.write(\"hello\\n\")?\n        \
                connection.close()?\n        if n > 2 {\n            console.println(\"served {n}\")\n        }\n    }\n}\n";
    let source = format!("import std.console\nimport std.net\n{WRITES}{main}");
    for workers in ["1", "4"] {
        let mut child = piped("idle-server", &source, &[("TONDO_WORKERS", Path::new(workers))]);
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut port = String::new();
        BufReader::new(child.stderr.take().unwrap()).read_line(&mut port).unwrap();
        let child = Started::new(child);
        let answers = || {
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", port.trim().parse().unwrap())).unwrap();
            stream.set_read_timeout(Some(common::CAP)).unwrap();
            let mut answer = String::new();
            std::io::Read::read_to_string(&mut stream, &mut answer).expect("the server is deaf while nobody reads");
            assert_eq!(answer, "hello\n", "{workers} workers");
        };
        // Its second half it gives only as it rests, which is what holds it: a
        // client that comes before says nothing of a server at rest.
        until("a server at rest", || (held_in(output.get_ref()) > 1000 * 41).then_some(()));
        answers();
        answers();
        let (told, comes) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut written = vec![0; 2000 * 41];
            std::io::Read::read_exact(&mut output, &mut written).unwrap();
            told.send(String::from_utf8(written).unwrap()).unwrap();
            output.lines().map_while(Result::ok).try_for_each(|line| told.send(line))
        });
        let line = || comes.recv_timeout(common::CAP).expect("what the server wrote does not come");
        assert!(line() == written(), "{workers} workers: other lines, or in another order");
        for n in 3..=5 {
            answers();
            assert_eq!(line(), format!("served {n}"), "{workers} workers");
        }
        assert!(common::ended(child.take(), "a server that answered all").status.success());
    }
}

/// A task that hears connections, and a program that prints while another
/// worker waits for the network with nothing else to do: it computes a
/// little before it prints, so that one is there. Where none is yet, a
/// round proves less and passes all the same.
const TOLD: &str = r#"import std.console
import std.net

fn serves(listener: net.Listener, told: Sender[Int]): Unit ! net.NetError {
    for n in 1..=5 {
        listener.accept()?.close()?
        told.send(n)
    }
}

fn main(): Unit ! net.NetError {
    let listener = net.listen("127.0.0.1", 0)?
    console.eprintln("{listener.address().port}")
    let (sender, receiver) = channel[Int](8)
    let job = spawn serves(listener, sender)
    for _ in 1..=5 {
        let n = receiver.receive() ?? 0
        var sum = 0
        for i in 0..20_000_000 {
            sum += i % 7
        }
        console.println("told {n} {sum > 0}")
    }
    job.wait()?
}
"#;

/// A function that C calls, which prints and waits, for whoever writes to
/// the pipe `goes`, with C's frames on its stack and its worker with it.
const CALLED: &str = r#"import std.console
import std.ffi
import std.fs

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

unsafe fn called(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    console.println("called")
    match fs.readText("goes") {
        ok(_) => 0
        err(_) => 1
    }
}

fn main() {
    unsafe {
        let values = ffi.allocate[Int](2)
        qsort(values.cast[ffi.Void](), 2u64, 8u64, called)
        ffi.free(values)
    }
}
"#;

/// A thread of C that calls a function which prints, once the input ends,
/// while every worker rests: `main` waits for whoever writes to `goes`.
const THREAD: &str = r#"import std.console
import std.ffi
import std.fs

extern fn getchar(): ffi.CInt

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

unsafe fn prints(_: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    getchar()
    console.println("from C")
    none
}

fn main(): Unit ! fs.FsError {
    unsafe {
        let thread = ffi.allocate[UInt64]()
        pthread_create(thread, none, prints, none)
        ffi.free(thread)
    }
    console.println("rests")
    _ = fs.readText("goes")?
}
"#;

/// What a program printed comes once it has nothing to do, whoever stops
/// last and wherever the other workers rest: each line is read before the
/// program hears what it goes on with.
#[test]
fn what_was_printed_comes_whoever_stops_last() {
    let comes = |child: &mut std::process::Child| {
        let output = BufReader::new(child.stdout.take().unwrap());
        let (told, comes) = std::sync::mpsc::channel();
        std::thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| told.send(line)));
        move |what: &str| comes.recv_timeout(common::CAP).unwrap_or_else(|_| panic!("{what}: a line does not come"))
    };
    let pipe = Path::new(env!("CARGO_TARGET_TMPDIR")).join("last-called").join("goes");
    std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&pipe);
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for workers in ["1", "2", "4"] {
        let given = [("TONDO_WORKERS", Path::new(workers))];
        let mut child = piped("last-polls", TOLD, &given);
        let mut port = String::new();
        BufReader::new(child.stderr.take().unwrap()).read_line(&mut port).unwrap();
        let line = comes(&mut child);
        let child = Started::new(child);
        for n in 1..=5 {
            drop(std::net::TcpStream::connect(("127.0.0.1", port.trim().parse().unwrap())).unwrap());
            assert_eq!(line(&format!("{workers} workers, beside the network")), format!("told {n} true"));
        }
        assert!(common::ended(child.take(), "a program that told all").status.success());

        let mut child = piped("last-called", CALLED, &given);
        let line = comes(&mut child);
        let child = Started::new(child);
        assert_eq!(line(&format!("{workers} workers, called by C")), "called");
        std::fs::write(&pipe, "go").unwrap();
        assert!(common::ended(child.take(), "a program that C called").status.success());

        // The line of `main` comes as the last worker stops: they all rest.
        let mut child = piped("last-called", THREAD, &given);
        let (line, input) = (comes(&mut child), child.stdin.take());
        let child = Started::new(child);
        assert_eq!(line(&format!("{workers} workers, before C")), "rests");
        drop(input);
        assert_eq!(line(&format!("{workers} workers, a thread of C")), "from C");
        std::fs::write(&pipe, "go").unwrap();
        assert!(common::ended(child.take(), "a program with a thread of C").status.success());
    }
}

/// A server whose every worker is then held, as `HOLDS` says: by tasks that
/// compute, that compute and ask, or in C until the input ends, each until the
/// server has answered; or by a function that C calls, which is the server.
const WITHHELD: &str = r#"import std.console
import std.env
import std.ffi
import std.net
import std.sync
import std.tasks

extern fn getchar(): ffi.CInt

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

fn answers(listener: net.Listener): !net.NetError {
    let stream = listener.accept()?
    stream.write("x")?
    stream.close()?
}

fn serves(listener: net.Listener, heard: sync.Atomic[Bool]) {
    _ = answers(listener)
    _ = answers(listener)
    heard.store(true)
}

unsafe fn called(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    let listener = net.listen("127.0.0.1", 0) ?? panic("no listener")
    console.eprintln("{listener.address().port}")
    console.eprintln("held")
    _ = answers(listener)
    _ = answers(listener)
    0
}

fn holds(how: String, heard: sync.Atomic[Bool]) {
    console.eprintln("held")
    for not heard.load() {
        match how {
            "in C" =>
                unsafe {
                    getchar()
                    return
                }
            "asks" => tasks.checkpoint()
            _ => {}
        }
    }
}

fn main(): !net.NetError {
    let how = env.get("HOLDS") ?? ""
    if how == "called" {
        unsafe {
            let values = ffi.allocate[Int](2)
            qsort(values.cast[ffi.Void](), 2u64, 8u64, called)
            ffi.free(values)
        }
        return
    }
    let listener = net.listen("127.0.0.1", 0)?
    let port = listener.address().port
    let heard = sync.Atomic(false)
    let server = spawn serves(listener, heard)
    console.eprintln("{port}")
    _ = net.connect("127.0.0.1", port)?.readText()
    [1, 2].filter(n => n <= env.workers()).map(_ => spawn holds(how, heard)).wait()
    server.wait()
}
"#;

/// A client is answered while every worker is held, computing or in C, and
/// while the server is a function that C called, whose worker waits with it.
#[test]
fn a_client_is_answered_with_every_worker_held() {
    for workers in ["1", "2"] {
        for how in ["computes", "asks", "in C", "called"] {
            let what = format!("{workers} workers, {how}");
            let mut child =
                piped("net-held", WITHHELD, &[("TONDO_WORKERS", Path::new(workers)), ("HOLDS", Path::new(how))]);
            let (input, errors) = (child.stdin.take(), child.stderr.take().unwrap());
            let child = Started::new(child);
            let mut lines = BufReader::new(errors).lines().map(Result::unwrap);
            let port: u16 = lines.next().unwrap().parse().unwrap();
            let (held, clients) = if how == "called" { (1, 2) } else { (workers.parse().unwrap(), 1) };
            assert!(lines.by_ref().take(held).eq(vec!["held"; held]), "{what}");
            for _ in 0..clients {
                let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                client.set_read_timeout(Some(common::CAP)).unwrap();
                let mut answer = String::new();
                client.read_to_string(&mut answer).unwrap_or_else(|_| panic!("{what}: a client is not answered"));
                assert_eq!(answer, "x", "{what}");
            }
            drop(input);
            assert!(common::ended(child.take(), "a server that answered its clients").status.success(), "{what}");
        }
    }
}

const INTO: &str = r#"fn twice(n: Int): Int {
    n * 2
}

fn plus(a: Int, b: Int): Int {
    a + b
}

fn main() {
    let total = plus(twice(1), twice(2)) + [1, 2].map((x) { x * 3 }).length()
    _ = total
}
"#;

/// `step into` goes into the call of a name the line makes, over the
/// others, or on to the next line when the line makes none.
#[test]
fn debugger_steps_into_a_chosen_call() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-into");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("into.to"), INTO).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "into.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break into.to:10\ncontinue\ndelete 1\nstep into plus\nfinish\nstep into nothing\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<(&str, &Value)> =
        lines.iter().filter_map(|l| l.get("stopped")).map(|s| (s["at"].as_str().unwrap(), &s["returned"])).collect();
    assert_eq!(stops[2], ("into.to:6 in plus", &json!({ "function": "twice", "value": "4" })));
    assert_eq!(stops.last().unwrap().0, "into.to:11 in main");
}

/// A program another machine runs, reached by a command that runs
/// `tondo relay` there: here, `env`, as `ssh host` would.
#[test]
fn debugger_reaches_a_program_through_a_relay() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-relay");
    std::fs::create_dir_all(&dir).unwrap();
    let looped = "import std.console\nimport std.time\n\nfn main() {\n    console.println(\"ready\")\n    \
                  let _ = console.flush()\n    var ticks = 0\n    for {\n        ticks += 1\n        \
                  time.sleep(time.milliseconds(10))\n    }\n}\n";
    std::fs::write(dir.join("looped.to"), looped).unwrap();
    let executable = dir.join("looped");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "looped.to", "--debug", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut program = Started::new(
        common::command(&executable).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap(),
    );
    // It serves the tools from before `main`, which says it is ready.
    let mut line = String::new();
    BufReader::new(program.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(listed(program.id()));
    let tools = Path::new(env!("CARGO_BIN_EXE_tondo")).parent().unwrap();
    let via = format!("env PATH={}", tools.display());
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--via", &via, &program.id().to_string()])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break looped.to:9\ncontinue\nprint ticks > 0\ndelete 1\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = common::ended(child, "the debugger through the relay");
    // The other tools that look at a running program reach it so too.
    let (program_id, pid) = (u64::from(program.id()), program.id().to_string());
    // What a tool gives, or what it said when it gave nothing.
    let observed = |args: &[&str]| -> Value {
        let output =
            common::command(env!("CARGO_BIN_EXE_tondo")).args(args).args(["--via", &via, "--json"]).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            let said = [output.stdout, output.stderr].concat();
            Value::String(format!("{}: {}", output.status, String::from_utf8_lossy(&said)))
        })
    };
    let counters = observed(&["counters", &pid, "--count", "1"]);
    let dumped = observed(&["dump", &pid, "--output", dir.join("looped.dump.json").to_str().unwrap()]);
    let listed = observed(&["ps"]);
    let blocked = observed(&["blocked", &pid]);
    // A command that reaches no `tondo` says so, and how to put one there.
    let unreached = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["counters", &pid, "--via", "env PATH=/nonexistent"])
        .output()
        .unwrap();
    let unreached = String::from_utf8_lossy(&unreached.stderr).into_owned();
    let _ = program.kill();
    let _ = program.wait();
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    let lines: Vec<Value> = said.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stop = lines.iter().find_map(|l| l.get("stopped")).unwrap_or_else(|| panic!("{said}"));
    assert_eq!(stop["at"], "looped.to:9 in main");
    let printed = lines.iter().find(|l| l["name"] == "ticks > 0").unwrap_or_else(|| panic!("{said}"));
    assert_eq!(printed["value"], "true");
    assert!(counters["counters"].as_array().is_some_and(|c| !c.is_empty()), "{counters}");
    assert!(dumped["summary"].as_str().is_some_and(|s| s.starts_with("looped (pid ")), "{dumped}");
    let programs = listed["programs"].as_array();
    assert!(programs.is_some_and(|p| p.iter().any(|p| p["pid"].as_u64() == Some(program_id))), "{listed}");
    assert!(blocked.get("ok").is_some(), "{blocked}");
    assert!(
        unreached.contains("did not reach the program") && unreached.contains("no `tondo` is where it reaches"),
        "{unreached}"
    );
}

/// `record` keeps each line a task runs with its bindings; `back`,
/// `reverse` and `forward` go through them, and the present comes back.
#[test]
fn debugger_goes_back_in_history() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-history");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("summed.to"), WATCHED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "summed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "record 1000\nbreak summed.to:17\ncontinue\ncontinue\nback\nprint item\nreverse\nprint total\nstack\n\
        forward 100\nprint total\nrecord off\ndelete 1\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<(&str, &Value)> =
        lines.iter().filter_map(|l| l.get("stopped")).map(|s| (s["at"].as_str().unwrap(), &s["back"])).collect();
    assert_eq!(
        stops[1..4],
        [
            ("summed.to:17 in sum", &Value::Null),
            ("summed.to:17 in sum", &Value::Null),
            ("summed.to:14 in sum", &json!(1))
        ]
    );
    // Back to the breakpoint's line before, then forward to the present.
    assert!(stops[4].0 == "summed.to:17 in sum" && stops[4].1.as_u64() > Some(1), "{stops:?}");
    assert_eq!(stops[5], ("summed.to:17 in sum", &json!(0)));
    let printed: Vec<(&str, &str)> = lines
        .iter()
        .filter(|l| l["name"].is_string())
        .map(|l| (l["name"].as_str().unwrap(), l["value"].as_str().unwrap()))
        .collect();
    assert_eq!(printed, [("item", "2"), ("total", "0"), ("total", "1")]);
    let stack = lines.iter().find_map(|l| l["stack"].as_array()).unwrap();
    assert_eq!(stack[..2], [json!("summed.to:17 in sum"), json!("summed.to:39 in main")]);
}

const JUMPED: &str = r#"import std.console

fn main() {
    var count = 0
    count += 1
    count += 10
    let label = "done"
    console.println("{count} {label}")
}
"#;

/// In a live build, `goto` moves the stopped frame to another line of its
/// function, when what that line uses holds a value; it goes on there.
#[test]
fn debugger_moves_a_frame_to_another_line() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-goto");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("jumped.to"), JUMPED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "jumped.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break jumped.to:6\ncontinue\ngoto 5\nstack\nnext\nprint count\ngoto 8\ndelete 1\ngoto 4\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<(&str, &str)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), s["why"].as_str().unwrap()))
        .collect();
    assert_eq!(
        stops[1..],
        [
            ("jumped.to:6 in main", "breakpoint 1"),
            ("jumped.to:5 in main", "goto"),
            ("jumped.to:6 in main", "breakpoint 1"),
            ("jumped.to:4 in main", "goto"),
        ]
    );
    assert_eq!(lines.iter().find_map(|l| l["stack"].as_array()).unwrap()[0], "jumped.to:5 in main");
    assert_eq!(lines.iter().find(|l| l["name"] == "count").unwrap()["value"], "2");
    let error = lines.iter().find_map(|l| l["error"].as_str()).unwrap();
    assert_eq!(error, "the frame does not go to line 8: `label` holds no value at line 6 yet");
    // From line 4 again, `count` starts over.
    assert!(text.contains("11 done"), "{text}");
    // The editor's `goto`, to a target of the line.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "jumped.to", "cwd": dir, "live": true }));
    let path = dir.join("jumped.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 6 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let targets = adapter.ask("gotoTargets", json!({ "source": { "path": path }, "line": 5 }));
    adapter.ask("goto", json!({ "threadId": 1, "targetId": targets["targets"][0]["id"] }));
    assert_eq!(adapter.until("stopped")["reason"], "goto");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 5);
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const CALLING: &str = r#"import std.console

type User = { name: String, age: Int }

fn describe(user: User): String {
    "{user.name} ({user.age})"
}

fn twice(n: Int): Int {
    n * 2
}

fn main() {
    let ada = User { name: "Ada", age: 36 }
    let count = 21
    console.println(describe(ada))
    console.println("{twice(count)}")
}
"#;

/// In a live build, `call` runs an expression that calls the program's
/// code, on the stopped task, through a patch; the editor's console does
/// for an expression the debugger does not read.
#[test]
fn debugger_calls_the_programs_code() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-call");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("calling.to"), CALLING).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "calling.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script =
        "break calling.to:16\ncontinue\ncall twice(count) + 1\ncall describe(ada)\ncall nothing(count)\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let called: Vec<(&str, &str)> = lines
        .iter()
        .filter(|l| l["name"].is_string())
        .map(|l| (l["name"].as_str().unwrap(), l["value"].as_str().unwrap()))
        .collect();
    assert_eq!(called, [("twice(count) + 1", "43"), ("describe(ada)", "Ada (36)")]);
    let error = lines.iter().find_map(|l| l["error"].as_str()).unwrap();
    assert!(error.contains("unknown name `nothing`"), "{error}");
    // What the program printed, between the debugger's answers, as it
    // flushes its output when it stops or when it ends.
    let printed: Vec<&str> =
        text.lines().filter(|l| serde_json::from_str::<Value>(l).map_or(true, |v| !v.is_object())).collect();
    assert_eq!(printed, ["Ada (36)", "42"], "{text}");
    // The editor's console.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "calling.to", "cwd": dir, "live": true }));
    let path = dir.join("calling.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 16 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    let evaluated =
        adapter.ask("evaluate", json!({ "expression": "twice(count)", "frameId": frame, "context": "repl" }));
    assert_eq!(evaluated["result"], "42");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const CALLED_PANICS: &str = r#"import std.console
import std.ffi

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

fn half(n: Int): Int {
    if n % 2 != 0 {
        panic("{n} is odd")
    }
    n / 2
}

unsafe fn compares(_left: Pointer[ffi.Void], _right: Pointer[ffi.Void]): ffi.CInt {
    console.println("in C {half(4)}")
    0
}

fn sorts() {
    let values = unsafe { ffi.allocate[Int](2) }
    unsafe {
        values.write(2)
        values.offset(1).write(1)
        qsort(values, 2u64, 8u64, compares)
    }
}

fn plain() {
    console.println("plain {half(8)}")
}

fn cleans() {
    defer plain()
    panic("of the program")
}

fn main() {
    plain()
    let inside = recover { plain() }
    let below = recover { sorts() }
    let cleaned = recover { cleans() }
    console.println("{inside.isOk()} {below.isOk()} {cleaned.isErr()}")
}
"#;

/// The panic of an expression that `call` runs is its answer and nothing of
/// the program's, which goes on as if it had not been asked: where no
/// `recover` is around, inside one, in a function that C called, and in a
/// cleanup of a panic of the program, which tells of those that it suppresses.
#[test]
fn a_call_of_the_debugger_that_panics_leaves_the_program_as_it_was() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-call-panics");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("calling.to"), CALLED_PANICS).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "calling.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let asks = "continue\ncall half(5)\ncall half(6)\n";
    let script = format!("break calling.to:19\nbreak calling.to:33\n{}continue\n", asks.repeat(4));
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let (told, printed): (Vec<&str>, Vec<&str>) =
        text.lines().partition(|l| serde_json::from_str::<Value>(l).is_ok_and(|v| v.is_object()));
    let answers: Vec<String> = told
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter_map(|l| l["error"].as_str().or(l["value"].as_str()).map(str::to_string))
        .collect();
    assert_eq!(answers, ["panic[P0008]: explicit-panic: 5 is odd", "3"].repeat(4), "{text}");
    assert_eq!(printed, ["plain 4", "plain 4", "in C 2", "plain 4", "true true true"], "{text}");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!errors.contains("is odd"), "{errors}");
}

const CONDITIONED: &str = r#"import std.console

type Order = { id: Int, total: Int }

fn big(order: Order): Bool {
    order.total > 200
}

fn main() {
    var sum = 0
    for i in 0..12 {
        let order = Order { id: i, total: i * 30 }
        sum += order.total
        console.println("{order.id}")
    }
    console.println("{sum}")
}
"#;

/// In a live build, a breakpoint's condition is compiled, and may call the
/// program's code; after a reload that changes its function, it is compiled
/// again for the new code.
#[test]
fn debugger_compiles_conditions() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("conditioned.to"), CONDITIONED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--live", "conditioned.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut until = |key: &str| loop {
        let mut line = String::new();
        assert!(output.read_line(&mut line).unwrap() > 0, "the debugger ended before `{key}`");
        let value: Value = serde_json::from_str(&line).unwrap_or_default();
        if value.get(key).is_some() || value.get("error").is_some() {
            return value;
        }
    };
    let mut send = |line: &str| std::io::Write::write_all(&mut input, format!("{line}\n").as_bytes()).unwrap();
    until("stopped");
    send("break conditioned.to:13 if nothing(order)");
    let refused = until("breakpoint");
    assert!(refused["error"].as_str().unwrap().contains("unknown name `nothing`"), "{refused}");
    send("break conditioned.to:13 if big(order) and sum < 2000");
    let set = until("breakpoint");
    assert_eq!(set["breakpoint"]["compiled"], true, "{set}");
    send("continue");
    until("stopped");
    send("print order.id");
    assert_eq!(until("value")["value"], "7");
    // `main` changes, and `big` with it: the condition is compiled again
    // for the new code of its line, and `big` says it is bigger now.
    let source = CONDITIONED.replace("> 200", "> 250").replace("\"{order.id}\"", "\"order {order.id}\"");
    std::fs::write(dir.join("conditioned.to"), source).unwrap();
    send("reload");
    let reloaded = until("reloaded");
    assert!(reloaded["reloaded"]["changed"].as_array().unwrap().contains(&json!("main")), "{reloaded}");
    send("continue");
    until("stopped");
    send("print order.id");
    assert_eq!(until("value")["value"], "9");
    send("print sum");
    assert_eq!(until("value")["value"], "1080");
    send("quit");
    child.wait().unwrap();
    // The editor's conditions too.
    std::fs::write(dir.join("conditioned.to"), CONDITIONED).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "conditioned.to", "cwd": dir, "live": true }));
    let path = dir.join("conditioned.to");
    let wanted = json!([{ "line": 13, "condition": "big(order)" }, { "line": 14, "condition": "nothing(order)" }]);
    let set = adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": wanted }));
    assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    assert_eq!(set["breakpoints"][1]["verified"], false, "{set}");
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    let id = adapter.ask("evaluate", json!({ "expression": "order.id", "frameId": frame }));
    assert_eq!(id["result"], "7");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const CONDITION_FAILS: &str = r#"import std.console
import std.ffi

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

fn late(n: Int): Bool {
    if n == 2 {
        panic("no order {n}")
    }
    n == 4
}

fn turns(name: String) {
    for i in 1..6 {
        console.println("{name} {i}")
    }
}

unsafe fn compares(_left: Pointer[ffi.Void], _right: Pointer[ffi.Void]): ffi.CInt {
    turns("in C")
    0
}

fn sorts() {
    let values = unsafe { ffi.allocate[Int](2) }
    unsafe {
        values.write(2)
        values.offset(1).write(1)
        qsort(values, 2u64, 8u64, compares)
    }
}

fn cleans() {
    defer turns("cleanup")
    panic("of the program")
}

fn main() {
    turns("plain")
    let inside = recover { turns("inside") }
    let below = recover { sorts() }
    let cleaned = recover { cleans() }
    console.println("{late(1)} {inside.isOk()} {below.isOk()} {cleaned.isErr()}")
}
"#;

/// A breakpoint's condition that fails does not hold there, and the program
/// goes on as if it had no breakpoint: with no `recover` around, inside one, in
/// a function that C called and in a cleanup of a panic. The debugger says so
/// the first time, whether it reads the condition or a live build runs it.
#[test]
fn a_condition_that_fails_does_not_hold_and_is_told_once() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition-fails");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("failing.to"), CONDITION_FAILS).unwrap();
    let divides = "6 / (i - 2) == 3";
    let trials = [
        (true, "late(i)", "panic[P0008]: explicit-panic: no order 2"),
        (true, divides, "panic[P0003]: integer-division-by-zero: 6 / 0"),
        (false, divides, "division by zero"),
    ];
    let run = |(live, condition, why): (bool, &str, &str)| {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--json"])
            .args(live.then_some("--live"))
            .arg("failing.to")
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let script = format!("break failing.to:20 if {condition}\n{}continue\n", "continue\nprint i\n".repeat(4));
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let (told, printed): (Vec<&str>, Vec<&str>) =
            text.lines().partition(|l| serde_json::from_str::<Value>(l).is_ok_and(|v| v.is_object()));
        let told: Vec<Value> = told.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
        let of = |key: &str| told.iter().filter_map(|l| l[key].as_str()).collect::<Vec<_>>();
        assert_eq!(of("value"), ["4"; 4], "{text}");
        assert_eq!(of("logged"), [format!("the condition of breakpoint 1 failed: {why}")], "{text}");
        let turns = ["plain", "inside", "in C", "cleanup"].map(|name| (1..6).map(move |i| format!("{name} {i}")));
        let mut expected: Vec<String> = turns.into_iter().flatten().collect();
        expected.push("false true true true".into());
        assert_eq!(printed, expected, "{text}");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(!errors.contains("no order") && !errors.contains("division"), "{errors}");
    };
    std::thread::scope(|scope| trials.map(|trial| scope.spawn(move || run(trial))).map(|t| t.join().unwrap()));
}

const CONDITION_WAITS: &str = r#"import std.console

fn same(n: Int): Int {
    n
}

fn third(n: Int): Bool {
    let job = spawn same(n)
    job.wait() % 3 == 2
}

fn turns(name: String) {
    for i in 0..30 {
        console.println("{name} {i}")
    }
}

fn main() {
    let first = spawn turns("a")
    let second = spawn turns("b")
    first.wait()
    second.wait()
}
"#;

/// A compiled condition may wait, as the program's code: the other tasks run
/// meanwhile and their breakpoints ask theirs, with one worker, and with several
/// where it goes on on another thread.
#[test]
fn a_condition_may_wait_while_other_tasks_reach_the_breakpoint() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition-waits");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("waiting.to"), CONDITION_WAITS).unwrap();
    for workers in ["1", "4"] {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--json", "--live", "waiting.to"])
            .env("TONDO_WORKERS", workers)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let script = "break waiting.to:14 if third(i) log {name} {i}\ncontinue\n";
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let told = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
        let mut logged: Vec<String> = told.filter_map(|l| l["logged"].as_str().map(str::to_string)).collect();
        logged.sort();
        let mut expected: Vec<String> =
            ["a", "b"].iter().flat_map(|name| (2..30).step_by(3).map(move |i| format!("{name} {i}"))).collect();
        expected.sort();
        assert_eq!(logged, expected, "{workers} workers: {text}");
    }
}

const CONDITION_HELD: &str = r#"import std.fs
import std.sync
import std.time

fn asks(): Bool {
    let _ = fs.writeText("asked", "")
    for not fs.exists("answer") {
        time.sleep(time.milliseconds(1))
    }
    true
}

fn turns(done: sync.Atomic[Bool]) {
    for not done.load() {
        let _ = fs.exists("passed")
    }
}

fn main() {
    let done = sync.Atomic(false)
    let other = spawn turns(done)
    let _ = fs.writeText("passed", "")
    done.store(true)
    other.wait()
}
"#;

/// While a condition waits, the debugger answers: a pause stops another task,
/// and a breakpoint that is taken out does not stop when its condition holds.
#[test]
fn the_debugger_answers_while_a_condition_waits() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition-held");
    std::fs::create_dir_all(&dir).unwrap();
    for left in ["asked", "answer", "passed"] {
        let _ = std::fs::remove_file(dir.join(left));
    }
    let path = dir.join("held.to");
    std::fs::write(&path, CONDITION_HELD).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "held.to", "cwd": dir, "live": true }));
    let wanted = json!([{ "line": 22, "condition": "asks()" }]);
    let set = adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": wanted }));
    assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    adapter.ask("configurationDone", json!({}));
    common::until("the condition's start", || dir.join("asked").exists().then_some(()));
    adapter.ask("pause", json!({ "threadId": 1 }));
    let stop = adapter.until("stopped");
    assert_eq!(stop["reason"], "pause", "{stop}");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stop["threadId"] }));
    assert_eq!(trace["stackFrames"][0]["name"], "turns", "{trace}");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    std::fs::write(dir.join("answer"), "").unwrap();
    adapter.ask("continue", json!({ "threadId": stop["threadId"] }));
    common::until("the line after the condition", || dir.join("passed").exists().then_some(()));
    adapter.until("terminated");
    let stops = adapter.events.iter().filter(|e| e["event"] == "stopped").count();
    assert_eq!(stops, 0, "{:?}", adapter.events);
    adapter.stop();
}

const CONDITION_CUT: &str = r#"import std.console
import std.sync
import std.time

fn never(asked: sync.Atomic[Bool]): Bool {
    asked.store(true)
    for {
        time.sleep(time.milliseconds(1))
    }
}

fn add(n: sync.Atomic[Int], by: Int) {
    let _ = n.add(by)
}

fn moves(from: sync.Atomic[Int], to: sync.Atomic[Int], _asked: sync.Atomic[Bool]) {
    add(from, -10)
    add(to, 4)
    console.println("half")
    add(to, 6)
}

fn transfers(from: sync.Atomic[Int], to: sync.Atomic[Int], asked: sync.Atomic[Bool]) {
    moves(from, to, asked)
    time.sleep(time.hours(1))
}

fn until(asked: sync.Atomic[Bool]) {
    for not asked.load() {
        time.sleep(time.milliseconds(1))
    }
    asked.store(false)
}

fn fails(asked: sync.Atomic[Bool]) {
    until(asked)
    panic("beside it")
}

fn main() {
    let from = sync.Atomic(100)
    let to = sync.Atomic(0)
    let asked = sync.Atomic(false)
    let task = spawn transfers(from, to, asked)
    until(asked)
    task.cancel()
    console.println("cancelled {from.load()} {to.load()}")
    _ = within time.milliseconds(50) { transfers(from, to, asked) }
    console.println("late {from.load()} {to.load()}")
    let beside = recover {
        spawn fails(asked)
        defer moves(from, to, asked)
        console.println("starts")
    }
    console.println("beside a panic, in a cleanup {beside.isErr()} {from.load()} {to.load()}")
    _ =
        within time.milliseconds(50) {
            defer moves(from, to, asked)
            time.sleep(time.hours(1))
        }
    console.println("in a cleanup {from.load()} {to.load()}")
    if from.load() < 0 {
        console.println("{never(asked)}")
    }
}
"#;

/// The breakpoint's condition waits until something ends that wait: a cancel of
/// the task, the deadline of a `within` around it, or the panic of a task of a
/// `recover` around it, in a cleanup or not. The program's next lines wait for
/// nothing, so all of them run, as without the breakpoint, and the condition's
/// failure is told once.
#[test]
fn what_ends_the_wait_of_a_condition_cuts_no_line_of_the_program() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition-cut");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cut.to"), CONDITION_CUT).unwrap();
    for workers in ["1", "4"] {
        let script =
            "break cut.to:LINE if never(_asked)\ncontinue\n".replace("LINE", &line_of(CONDITION_CUT, "add(from, -10)"));
        let (told, printed) = debugged(&dir, &["--live", "cut.to"], workers, &script);
        let logged: Vec<&str> = told.iter().filter_map(|l| l["logged"].as_str()).collect();
        assert_eq!(
            logged,
            ["the condition of breakpoint 1 failed: its task was cancelled, which ends its waits"],
            "{workers} workers"
        );
        let expected = [
            "half",
            "cancelled 90 10",
            "half",
            "late 80 20",
            "starts",
            "half",
            "beside a panic, in a cleanup true 70 30",
            "half",
            "in a cleanup 60 40",
        ];
        assert_eq!(printed, expected, "{workers} workers");
    }
}

const CALL_CUT: &str = r#"import std.console
import std.time

fn forever(): Bool {
    for {
        time.sleep(time.milliseconds(1))
    }
}

fn moves() {
    console.println("first")
    console.println("second")
}

fn main() {
    let ended =
        within time.milliseconds(300) {
            moves()
            time.sleep(time.hours(1))
        }
    console.println("{ended.isErr()}")
    if ended.isOk() {
        console.println("{forever()}")
    }
}
"#;

/// A `call` that waits past the deadline of a `within` of the program says so,
/// and the program goes on from the line it is stopped at to its next wait.
#[test]
fn a_call_past_a_deadline_says_so_and_cuts_no_line() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-call-cut");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("call.to"), CALL_CUT).unwrap();
    let script =
        format!("break call.to:{}\ncontinue\ncall forever()\ncontinue\n", line_of(CALL_CUT, "println(\"first\")"));
    let (told, printed) = debugged(&dir, &["--live", "call.to"], "1", &script);
    let errors: Vec<&str> = told.iter().filter_map(|l| l["error"].as_str()).collect();
    assert_eq!(errors, ["the deadline of a `within` around it passed while it waited"]);
    assert_eq!(printed, ["first", "second", "true"]);
}

const CONDITION_ALONE: &str = r#"import std.console
import std.env
import std.fs
import std.process
import std.time

fn waits(n: Int): Bool {
    time.sleep(time.milliseconds(5))
    n >= 0
}

fn same(n: Int): Int {
    n
}

fn starts(n: Int): Bool {
    let job = spawn same(n)
    job.wait() == n
}

fn detaches(n: Int): Bool {
    _ = spawn detached same(n)
    n >= 0
}

fn gathers(n: Int): Bool {
    let jobs = [n, n + 1].map(i => spawn same(i))
    jobs.wait().length() == 2
}

fn catches(n: Int): Bool {
    let slept = recover { waits(n) }
    let done = recover { starts(n) }
    slept.isErr() and done.isErr()
}

fn runs(n: Int): Bool {
    let ran = recover { process.command("true").status() }
    n >= 0 and (ran.isErr() or ran.isOk())
}

fn work(name: String, _long: Join[Unit]) {
    for i in 0..4 {
        time.sleep(time.milliseconds(3))
        console.println("{name} {i} {time.utcNow()}")
    }
}

/// Under a debugger attached to it, until the test wrote `name`.
fn until(name: String) {
    for fs.exists("attached") and not fs.exists(name) {
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    if fs.exists("attached") {
        console.println("{env.processId()}")
    }
    until("go")
    let all = ["a", "b", "c"].map(name => spawn work(name, spawn time.sleep(time.milliseconds(60))))
    all.wait()
    until("told")
    if fs.exists("never") {
        console.println("{waits(1)} {starts(1)} {detaches(1)} {gathers(1)} {catches(1)} {runs(1)}")
    }
}
"#;

/// Conditions that hold at each line if they come to their end, and what of
/// them a run that is recorded or replayed refuses.
const ALONE: [(&str, &str); 7] = [
    ("waits(i)", "waits"),
    ("starts(i)", "starts a task"),
    ("detaches(i)", "starts a task"),
    ("gathers(i)", "starts a task"),
    ("catches(i)", "waits"),
    ("runs(i)", "starts a process"),
    ("[_long.cancel()].length() == 1", "cancels a task"),
];

/// What the debugger logs of a condition that such a run refuses, once.
fn refused(what: &str) -> String {
    format!("the condition of breakpoint 1 failed: it {what}, which it cannot in a run that is recorded or replayed")
}

/// A directory with the program of those conditions.
fn alone_in(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("again.to"), CONDITION_ALONE).unwrap();
    dir
}

/// In a replay a condition that waits, or starts something, fails, told once,
/// also where a `recover` of its own is around: no other task runs meanwhile,
/// whose calls would not be the recording's, and the replay prints what the run
/// did.
#[test]
fn a_condition_that_waits_leaves_a_replay_as_the_run_was() {
    let dir = alone_in("debug-condition-replayed");
    let run = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "rec", "again.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let run = String::from_utf8_lossy(&run.stdout);
    let recorded: Vec<&str> = run.lines().collect();
    assert_eq!(recorded.len(), 12);
    let line = line_of(CONDITION_ALONE, "{time.utcNow()}");
    for (condition, what) in ALONE {
        let script = format!("break again.to:{line} if {condition}\ncontinue\n");
        let (told, printed) = debugged(&dir, &["--replay", "rec"], "1", &script);
        assert_eq!(printed, recorded, "{condition}: {told:?}");
        let logged: Vec<&str> = told.iter().filter_map(|l| l["logged"].as_str()).collect();
        assert_eq!(logged, [refused(what)], "{condition}");
        let stops = told.iter().filter(|l| l["stopped"].is_object()).count();
        assert_eq!(stops, 1, "{condition}, but at the start: {told:?}");
    }
}

/// The same conditions, of a debugger attached to a program that is being
/// recorded: it goes to its end, and its recording is a run without them.
#[test]
fn a_condition_ends_no_program_that_is_recorded() {
    let line = line_of(CONDITION_ALONE, "{time.utcNow()}");
    for (index, (condition, what)) in ALONE.into_iter().enumerate() {
        let dir = alone_in(&format!("debug-condition-recorded-{index}"));
        std::fs::write(dir.join("attached"), "").unwrap();
        let mut program = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", "--record", "rec", "again.to"])
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(program.stdout.take().unwrap());
        let mut pid = String::new();
        output.read_line(&mut pid).unwrap();
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--json", pid.trim()])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut asks = debugger.stdin.take().unwrap();
        writeln!(asks, "break again.to:{line} if {condition}").unwrap();
        let mut told = BufReader::new(debugger.stdout.take().unwrap()).lines().map(Result::unwrap);
        let set = told.by_ref().find(|l| l.contains("\"breakpoint\"") || l.contains("\"error\"")).unwrap();
        assert!(set.contains("\"compiled\":true"), "{condition}: {set}");
        std::fs::write(dir.join("go"), "").unwrap();
        // It tells what happens while it goes on.
        writeln!(asks, "continue").unwrap();
        let line = told.find(|l| l.contains("\"logged\"") || l.contains("\"stopped\"")).unwrap();
        // The debugger goes, and lets a program that it stopped go on.
        drop(asks);
        std::fs::write(dir.join("told"), "").unwrap();
        let mut printed = String::new();
        output.read_to_string(&mut printed).unwrap();
        debugger.wait().unwrap();
        let ended = program.wait_with_output().unwrap();
        assert!(ended.status.success(), "{condition}: {}", String::from_utf8_lossy(&ended.stderr));
        assert_eq!(printed.lines().count(), 12, "{condition}: {printed}");
        let line: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(line["logged"], refused(what), "{condition}: {line}");
        let (told, replayed) = debugged(&dir, &["--replay", "rec"], "1", "continue\n");
        let recorded: Vec<&str> = [pid.trim()].into_iter().chain(printed.lines()).collect();
        assert_eq!(replayed, recorded, "{condition}: {told:?}");
    }
}

const CONDITION_GIVEN_NOTHING: &str = r#"import std.console
import std.time

fn long(): Int {
    time.sleep(time.hours(1))
    7
}

fn lines(_job: Join[Int]) {
    console.println("first")
    console.println("second")
    time.sleep(time.milliseconds(1))
    console.println("past its own wait")
}

fn main() {
    let job = spawn long()
    (spawn lines(job)).wait()
}
"#;

/// A condition that waits for a job that the debugger cancelled by its number has
/// no value to go on with: it fails, and the program's task, which waits for no
/// such job, goes on past its next wait.
#[test]
fn a_condition_given_nothing_cancels_no_task_of_the_program() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-condition-nothing");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nothing.to"), CONDITION_GIVEN_NOTHING).unwrap();
    let first = line_of(CONDITION_GIVEN_NOTHING, "println(\"first\")");
    let second = line_of(CONDITION_GIVEN_NOTHING, "println(\"second\")");
    let script = format!(
        "break nothing.to:{first}\ncontinue\ncancel 2\nbreak nothing.to:{second} if _job.wait() == 7\ncontinue\n"
    );
    let why = "it waits for a task that ended with no value";
    for workers in ["1", "4"] {
        let (told, printed) = debugged(&dir, &["--live", "nothing.to"], workers, &script);
        let logged: Vec<&str> = told.iter().filter_map(|l| l["logged"].as_str()).collect();
        assert_eq!(logged, [format!("the condition of breakpoint 2 failed: {why}")]);
        assert_eq!(printed, ["first", "second", "past its own wait"], "{workers} workers");
    }
}

/// The number of the line of `source` that holds `text`.
fn line_of(source: &str, text: &str) -> String {
    (source.lines().position(|l| l.contains(text)).unwrap() + 1).to_string()
}

/// What `tondo debug --json` tells, and what the program prints meanwhile, with
/// `script` as its input.
fn debugged(dir: &Path, args: &[&str], workers: &str, script: &str) -> (Vec<Value>, Vec<String>) {
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json"])
        .args(args)
        .env("TONDO_WORKERS", workers)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let (mut told, mut printed) = (Vec::new(), Vec::new());
    for line in text.lines() {
        match serde_json::from_str::<Value>(line) {
            Ok(value) if value.is_object() => told.push(value),
            _ => printed.push(line.to_string()),
        }
    }
    (told, printed)
}

const ASKED: &str = r#"import std.console
import std.env
import std.sync
import std.time

fn version(): Int {
    1
}

fn asks(key: Int, asked: sync.Atomic[Int]): Bool {
    asked.store(key)
    false
}

fn never(n: Int): Bool {
    n < 0
}

fn work(n: Int, asked: sync.Atomic[Int]): Int {
    let key = n
    let unasked = if asked.load() == n { 0 } else { 1 }
    unasked
}

fn main() {
    let asked = sync.Atomic(-1)
    console.println("program {env.processId()}")
    let _ = console.flush()
    var (n, now, turns, unasked) = (0, 0, 0, 0)
    for {
        time.sleep(time.milliseconds(1))
        unasked += work(n, asked)
        n += 1
        turns += 1
        if version() != now {
            now = version()
            turns = 0
        }
        if turns == 300 {
            console.println("version {now}: {unasked}")
            let _ = console.flush()
        }
    }
}
"#;

/// Relays a tool's requests to a program: its second patch once `go` says so.
const HOLD: &str = r#"here=$(dirname "$0")
patches=0
while IFS= read -r line; do
    case "$line" in
    patch*)
        patches=$((patches + 1))
        if [ $patches = 2 ]; then
            : > "$here/held"
            read -r _ < "$here/go"
        fi
        ;;
    esac
    printf '%s\n' "$line"
done | "$TONDO" "$2" "$3"
"#;

/// A reload brings the breakpoints' conditions compiled for the new code: no
/// turn of a program that goes on passes a line without them, whatever another
/// tool does while they are compiled. One that does not compile for the new
/// code is told, and goes in with the reload that mends it.
#[test]
fn a_reload_brings_the_conditions_of_breakpoints() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-asked");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("asked.to");
    std::fs::write(&path, ASKED).unwrap();
    std::fs::write(dir.join("hold.sh"), HOLD).unwrap();
    let go = std::ffi::CString::new(dir.join("go").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(go.as_ptr(), 0o600) }, 0);
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "asked.to", "cwd": dir, "live": true }));
    let set = |adapter: &mut Adapter, breakpoints: Value| {
        let set = adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": breakpoints }));
        assert!(set["breakpoints"].as_array().unwrap().iter().all(|b| b["verified"] == true), "{set}");
    };
    let both = json!([{ "line": 21, "condition": "asks(key, asked)" }, { "line": 22, "condition": "never(n)" }]);
    set(&mut adapter, both.clone());
    adapter.ask("configurationDone", json!({}));
    let said = |adapter: &mut Adapter, what: &str| loop {
        let output = adapter.until("output")["output"].as_str().unwrap_or_default().to_string();
        if let Some(said) = output.trim().strip_prefix(what) {
            return said.trim().to_string();
        }
    };
    let program = said(&mut adapter, "program");
    let write = |version: usize, source: &str| {
        std::fs::write(&path, source.replace("    1\n", &format!("    {version}\n"))).unwrap();
    };
    let reload_from = |cache: &Path, via: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["reload", &program]).args(via).env("TONDO", env!("CARGO_BIN_EXE_tondo"));
        command.env("XDG_CACHE_HOME", cache);
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    };
    let reload = |via: &[&str]| reload_from(&common::cache(), via);
    let told = |tool| {
        let output = common::ended(tool, "a reload");
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    };
    // A reload refused for a condition its code has not, which has it now.
    let via = format!("sh {}", dir.join("hold.sh").display());
    let held = |cache: &Path| {
        let tool = reload_from(cache, &["--via", &via]);
        common::until("the second patch", || std::fs::remove_file(dir.join("held")).ok());
        tool
    };
    let release = |tool| {
        std::fs::write(dir.join("go"), "go\n").unwrap();
        told(tool)
    };
    assert_eq!(said(&mut adapter, "version 1:"), "0");
    // The function of the lines changes, with the bindings they had.
    let source = ASKED.replace("    unasked\n", "    unasked + 0\n");
    write(2, &source);
    let reloaded = adapter.ask("reload", json!({}));
    assert_eq!(reloaded["changed"], json!(["version", "work"]), "{reloaded}");
    assert_eq!(said(&mut adapter, "version 2:"), "0");
    // One of them has another type, and another tool reloads the program while
    // the condition is compiled for it: one of another machine, as this one
    // that knows of the program from a cache of its own.
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("tondo/live")).unwrap();
    for entry in std::fs::read_dir(common::cache().join("tondo/live")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.contains(&format!("-{program}-")) && name.ends_with(".json") {
            let live = |cache: &Path| cache.join("tondo/live").join(&name);
            std::fs::copy(live(&common::cache()), live(&elsewhere)).unwrap();
        }
    }
    let paired = source
        .replace("let key = n", "let key = (n, n)")
        .replace("asks(key: Int", "asks(key: (Int, Int)")
        .replace("asked.store(key)", "asked.store(key.0)");
    write(3, &paired);
    let tool = held(&elsewhere);
    adapter.ask("reload", json!({}));
    let answer = release(tool);
    assert!(answer.contains("the program changed since the patch was made: reload again"), "{answer}");
    assert_eq!(said(&mut adapter, "version 3:"), "0");
    // The breakpoints are taken away while their conditions are compiled, and
    // another tool of this machine is told to wait.
    write(4, &source);
    let tool = held(&common::cache());
    let refused = adapter.refused("reload", json!({}));
    assert!(refused.contains("another tool is reloading the program: reload again"), "{refused}");
    set(&mut adapter, json!([]));
    let answer = release(tool);
    assert!(answer.starts_with("reloaded: ") && !answer.contains("breakpoint"), "{answer}");
    said(&mut adapter, "version 4:");
    // A condition that no longer compiles is told, and the other goes in.
    set(&mut adapter, both);
    let mut broken = source.replace("asks", "wants").replace("    unasked + 0\n", "    unasked + 1 - 1\n");
    // With a warning, which is no reason of the condition's.
    broken.push_str("\nfn warned() {\n    let spare = 1\n}\n");
    write(5, &broken);
    let answer = told(reload(&[]));
    assert!(answer.contains("asked.to:21 does not stop where the code of its line changed"), "{answer}");
    assert!(answer.contains("does not compile now: error[") && answer.contains("unknown name `asks`"), "{answer}");
    assert!(!answer.contains("asked.to:22"), "{answer}");
    // It is back, and the function of its line as it was: it stops there.
    write(6, &broken.replace("wants", "asks").replace("    false\n", "    true\n"));
    adapter.ask("reload", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 21, "{trace}");
    adapter.stop();
}

const TABLED: &str = r#"import std.console

type User = { name: String, age: Int }

fn main() {
    var users: Array[User] = []
    for i in 0..3 {
        users.push(User { name: "user {i}", age: 30 + i })
    }
    let ages: Map[String, Int] = ["Ada": 36]
    console.println("{users.length()} {ages.length()}")
    console.println("{users.length()}")
}
"#;

/// The editor's table of a value: a row for each part of a page, a column
/// for each field, and only of the stop it was asked at.
#[test]
fn debugger_gives_a_values_table() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-table");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tabled.to"), TABLED).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "tabled.to", "cwd": dir }));
    let path = dir.join("tabled.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 11 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let scopes = adapter.ask("scopes", json!({ "frameId": trace["stackFrames"][0]["id"] }));
    let locals = scopes["scopes"][0]["variablesReference"].clone();
    let variables = adapter.ask("variables", json!({ "variablesReference": locals }));
    let reference = |name: &str| {
        let found = variables["variables"].as_array().unwrap().iter().find(|v| v["name"] == name).unwrap();
        found["variablesReference"].clone()
    };
    let (users, ages) = (reference("users"), reference("ages"));
    let table = adapter.ask("table", json!({ "variablesReference": users, "start": 1, "count": 5 }));
    assert_eq!(table["columns"], json!(["name", "age"]));
    assert_eq!(table["total"], 3);
    let first = &table["rows"][0];
    assert_eq!((first["name"].as_str(), first["cells"]["name"].as_str()), (Some("[1]"), Some("\"user 1\"")));
    assert_eq!(table["rows"][1]["cells"]["age"], "32");
    let map = adapter.ask("table", json!({ "variablesReference": ages }));
    assert_eq!(map["rows"], json!([{ "name": "[\"Ada\"]", "cells": { "value": "36" } }]));
    // The next page of a table is of its stop.
    let stop = table["stop"].clone();
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 12 }] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("stopped");
    let refused = adapter.refused("table", json!({ "variablesReference": users, "start": 2, "stop": stop }));
    assert!(refused.contains("went on"), "{refused}");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const RECORDED: &str = r#"import std.console
import std.fs
import std.random
import std.time

fn main() {
    var dice = random.Random()
    let rolled = dice.int(0..1000000)
    let name = console.readLine() ?? "nobody"
    let path = "{name}.txt"
    fs.writeText(path, "{rolled} at {time.unixTime().nanoseconds()}").expect("written")
    let kept = fs.readText(path).expect("read")
    fs.remove(path).expect("removed")
    console.println("{name} {kept}")
}
"#;

/// On Linux, a run is recorded and replayed under the debugger the same
/// each time, its random numbers, time, input and files as they were, and
/// the replay touches no file.
#[test]
fn debugger_replays_a_recorded_run() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-replay");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("recorded.to"), RECORDED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "recorded.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"ada\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(printed.starts_with("ada "), "{printed}");
    for _ in 0..2 {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--json", "--replay", "run"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut text = String::new();
        let mut until = |key: &str| loop {
            let mut line = String::new();
            assert!(output.read_line(&mut line).unwrap() > 0, "the debugger ended before `{key}`: {text}");
            text.push_str(&line);
            let value: Value = serde_json::from_str(&line).unwrap_or_default();
            assert!(value.get("error").is_none(), "{text}");
            if value.get(key).is_some() {
                return value;
            }
        };
        let mut send = |line: &str| std::io::Write::write_all(&mut input, format!("{line}\n").as_bytes()).unwrap();
        until("stopped");
        send("break recorded.to:13");
        until("breakpoint");
        send("continue");
        until("stopped");
        // The program wrote the file in the recorded run only.
        assert!(!dir.join("ada.txt").exists());
        send("print kept");
        let kept = until("value")["value"].as_str().unwrap().trim_matches('"').to_string();
        assert_eq!(format!("ada {kept}\n"), printed);
        send("continue");
        until("exited");
        drop(input);
        child.wait().unwrap();
        assert!(text.contains(&printed), "{text}");
    }
}

const ROLLED: &str = r#"import std.console
import std.random

fn main() {
    var dice = random.Random()
    var total = 0
    for i in 0..6 {
        let roll = dice.int(1..7)
        total += roll
        console.println("{i}: {roll}")
    }
    console.println("total {total}")
}
"#;

const SENT: &str = r#"fn produce(out: Sender[Int], done: Receiver[Int]) {
    var n = 3
    for i in 0..3 {
        n = n * 2 + i
        out.send(n)
    }
    _ = done.receive()
}

fn main() {
    let (out, inbox) = channel[Int](1)
    let (finish, done) = channel[Int](1)
    spawn produce(out, done)
    var total = 0
    for _ in 0..3 {
        let got = inbox.receive() ?? 0
        total += got
    }
    _ = total
    finish.send(0)
}
"#;

/// In a replay, what a line received comes from the line of the task that
/// sent it, which `why` and `origins` follow into that task.
#[test]
fn a_replay_follows_values_through_channels() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-sent");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sent.to"), SENT).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "sent.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success());
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break sent.to:17\ncontinue\ncontinue\nwhy got\norigins\ntick\ncontinue\ndiff 3\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    let lines: Vec<Value> = output.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let why = lines.iter().filter_map(|l| l.get("stopped")).nth(3).unwrap_or_else(|| panic!("{output}"));
    assert_eq!(why["at"], "sent.to:16 in main", "{output}");
    let received = why["causes"].as_array().unwrap().iter().find(|c| c["received"] == true);
    assert_eq!(received.map(|c| &c["at"]), Some(&json!("sent.to:5 in produce")), "{output}");
    // The origins go on in the task that sent it.
    let origins = lines.iter().find_map(|l| l.get("origins")).unwrap_or_else(|| panic!("{output}"));
    assert!(origins.to_string().contains("sent.to:4 in produce"), "{origins}");
    // What changed since probe 3, in each task.
    let diff = lines.iter().find_map(|l| l.get("diff")).unwrap_or_else(|| panic!("{output}"));
    let changed: Vec<&str> = diff["bindings"].as_array().unwrap().iter().filter_map(|b| b["name"].as_str()).collect();
    assert!(changed.contains(&"total") && changed.contains(&"n"), "{diff}");
}

/// A recording keeps the program's sources, so it runs again elsewhere, as
/// on another machine, with the lines it shows and reads.
#[test]
fn a_recording_replays_elsewhere() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-elsewhere");
    let _ = std::fs::remove_dir_all(&dir);
    let (here, elsewhere) = (dir.join("here"), dir.join("elsewhere"));
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(here.join("rolled.to"), ROLLED).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "rolled.to"])
        .current_dir(&here)
        .output()
        .unwrap();
    assert!(recorded.status.success());
    std::fs::rename(here.join("run"), elsewhere.join("run")).unwrap();
    std::fs::remove_dir_all(&here).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&elsewhere)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break rolled.to:12\ncontinue\nwhy total\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    assert!(output.contains("    9 |         total += roll"), "{output}");
    assert!(output.contains("`roll` was "), "{output}");
}

/// Runs `app` of `dir` recorded, with `held` in its environment, and then
/// replays the recording without it: the replay says what the run said and
/// ends as it did. Gives the run's output and how long it took.
fn recorded_and_replayed(dir: &Path, held: &[(&str, &Path)]) -> (std::process::Output, Duration) {
    let run = |mode: &str, held: &[(&str, &Path)]| {
        let child = common::command(dir.join("app"))
            .env(mode, dir.join("calls"))
            .env("TONDO_RT_SCHEDULE", "1")
            .env("TONDO_DUMP", "off")
            .envs(held.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        common::ended(child, mode)
    };
    let start = Instant::now();
    let recorded = run("TONDO_RT_RECORD", held);
    let took = start.elapsed();
    let replayed = run("TONDO_RT_REPLAY", &[]);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert_eq!(text(&replayed.stderr), text(&recorded.stderr));
    assert_eq!(text(&replayed.stdout), text(&recorded.stdout));
    assert_eq!(replayed.status, recorded.status);
    (recorded, took)
}

/// A signal of a recorded run, kept once its worker took those that came and
/// before it takes the queue again (`stalls::Point::Turn`), wakes nobody, as
/// nobody sleeps yet: the worker, about to, sees it, and the program ends.
/// Each of the turns before the worker's sleep is held in a run of its own:
/// before the task runs, once it waits, and with nothing left to look for,
/// where the signal was lost. The replay has it at the same turn.
#[test]
fn a_signal_kept_as_a_recorded_worker_goes_to_sleep_ends_the_program() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("recorded-signal");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn main() {\n    defer {\n        \
        console.println(\"cleaned\")\n    }\n    time.sleep(time.hours(1))\n}\n";
    std::fs::write(dir.join("app.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "app.to", "--output", "app"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for pass in 1..=3 {
        let (notes, calls) = (dir.join(format!("notes{pass}")), dir.join(format!("calls{pass}")));
        std::fs::create_dir_all(&notes).unwrap();
        let start = |mode: &str| {
            let mut command = common::command(dir.join("app"));
            command.env(mode, &calls).env("TONDO_RT_SCHEDULE", "1").env("TONDO_DUMP", "off");
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            command
        };
        let child = Started::new(
            start("TONDO_RT_RECORD")
                .env("TONDO_RT_STALLS_HOLD", format!("turn {pass}"))
                .env("TONDO_RT_STALLS_NOTE", &notes)
                .spawn()
                .unwrap(),
        );
        let held = notes.join("turn");
        common::until(&format!("the hold of turn {pass}"), || held.exists().then_some(()));
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        common::until("the signal kept", || notes.join("kept").exists().then_some(()));
        std::fs::remove_file(&held).unwrap();
        let recorded = common::ended(child.take(), "the recorded run");
        assert_eq!(recorded.status.code(), Some(143), "turn {pass}: {}", String::from_utf8_lossy(&recorded.stderr));
        assert_eq!(String::from_utf8_lossy(&recorded.stdout), "cleaned\n", "turn {pass}");
        let replayed = common::ended(start("TONDO_RT_REPLAY").spawn().unwrap(), "the replay");
        assert_eq!(replayed.status, recorded.status, "turn {pass}: {}", String::from_utf8_lossy(&replayed.stderr));
        assert_eq!(replayed.stdout, recorded.stdout, "turn {pass}");
    }
}

/// A thread of the runtime that the system has made and that takes long to
/// begin is taken for one of C's that may call back, so a run where every
/// task waits looks again and again before it says the deadlock. The
/// replay, whose own threads begin at once, looks as many times, whether
/// the task waits on a worker or inside a function C called, where another
/// thread stands in for the worker.
#[test]
fn a_replay_looks_for_a_deadlock_as_many_times_as_the_run() {
    const ON_A_WORKER: &str = "fn main() {
    let (kept, never) = channel[Int]()
    _ = never.receive()
    kept.send(1)
}
";
    const IN_C: &str = "import std.ffi

extern fn calls(call: extern fn())

unsafe fn waits() {
    let (kept, never) = channel[Int]()
    _ = never.receive()
    kept.send(1)
}

fn main() {
    unsafe { calls(waits) }
}
";
    // Holds the first thread, the one that takes the signals, between the
    // system's making it and its first step.
    const HOLDS: &str = "#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdlib.h>
#include <unistd.h>

typedef void *body(void *);
struct held { body *start; void *argument; };

static void *begins(void *given) {
    struct held held = *(struct held *)given;
    free(given);
    usleep(350000);
    return held.start(held.argument);
}

static int make(int (*real)(pthread_t *, const pthread_attr_t *, body *, void *), pthread_t *thread,
                const pthread_attr_t *with, body *start, void *argument) {
    static int made;
    if (__atomic_fetch_add(&made, 1, __ATOMIC_SEQ_CST) > 0) return real(thread, with, start, argument);
    struct held *held = malloc(sizeof *held);
    held->start = start;
    held->argument = argument;
    return real(thread, with, begins, held);
}

#if defined(__APPLE__)
static int made(pthread_t *thread, const pthread_attr_t *with, body *start, void *argument) {
    return make(pthread_create, thread, with, start, argument);
}
__attribute__((used, section(\"__DATA,__interpose\"))) static const void *const instead[2] = {
    (const void *)made, (const void *)pthread_create};
#else
int pthread_create(pthread_t *thread, const pthread_attr_t *with, body *start, void *argument) {
    return make(dlsym(RTLD_NEXT, \"pthread_create\"), thread, with, start, argument);
}
#endif
";
    let calls = "void calls(void (*call)(void)) { call(); }\n";
    for (name, program, waits) in [("replay-looks", ON_A_WORKER, "main"), ("replay-looks-in-c", IN_C, "waits")] {
        let Some(dir) = built_with_c(name, calls, program, &["--debug"]) else { return };
        std::fs::write(dir.join("holds.c"), HOLDS).unwrap();
        let mut compile = common::command("cc");
        compile.args(["-shared", "-fPIC", "holds.c", "-o", "holds.so", "-ldl"]).current_dir(&dir);
        let compiled = compile.output().unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
        let preload = if cfg!(target_os = "macos") { "DYLD_INSERT_LIBRARIES" } else { "LD_PRELOAD" };
        let (held, took) = recorded_and_replayed(&dir, &[(preload, &dir.join("holds.so"))]);
        let stderr = String::from_utf8_lossy(&held.stderr);
        assert!(stderr.contains("panic[P0013]"), "{name}: {stderr}");
        assert!(stderr.contains(&format!("\n  {waits}  ")), "{name}: {stderr}");
        // Which it says only once the held thread has begun.
        assert!(took >= Duration::from_millis(350), "{name}: no thread was held: {took:?}");
    }
}

/// A thread of C that calls the program back late, when its only task has
/// waited for longer than several looks for a deadlock take: no look says
/// one, neither in the run nor in its replay, whose thread of C is another
/// and calls when it wants to.
#[test]
fn a_replay_waits_for_a_thread_of_c_that_calls_late() {
    const CODE: &str = "#include <pthread.h>
#include <unistd.h>

static void (*late)(void *);

static void *calls(void *context) {
    usleep(350000);
    late(context);
    return 0;
}

void call_late(void (*call)(void *), void *context) {
    pthread_t thread;
    late = call;
    pthread_create(&thread, 0, calls, context);
    pthread_detach(thread);
}
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync

extern fn call_late(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    match context {
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
}

fn main() {
    let meeting = sync.Barrier(2)
    unsafe {
        call_late(called, ffi.context(meeting))
        _ = meeting.wait()
    }
    console.println(\"it called\")
}
";
    let Some(dir) = built_with_c("replay-late-call", CODE, PROGRAM, &["--debug"]) else { return };
    let (run, _) = recorded_and_replayed(&dir, &[]);
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "it called\n");
}

/// What a thread of C that calls the program late is in C, and the program
/// that waits for it with nothing else to do: `before` in C, and `first`
/// before main waits.
fn waited_for(name: &str, before: &str, first: &str) -> Option<PathBuf> {
    let code = format!(
        "#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

static void (*late)(void *);

static void *calls(void *context) {{
    usleep(700000);
    if (getenv(\"NEVER\")) sleep(40);
    late(context);
    usleep(1000);
    late(context);
    return 0;
}}

void call_late(void (*call)(void *), void *context) {{
    pthread_t thread;
    late = call;
    pthread_create(&thread, 0, calls, context);
    pthread_detach(thread);
}}

{before}
"
    );
    let program = format!(
        "import std.console
import std.ffi
import std.sync
import std.time

extern fn call_late(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)
extern fn usleep(micros: ffi.CUInt): ffi.CInt
extern fn shape(): ffi.CInt

unsafe fn called(context: Pointer[ffi.Void]?) {{
    match context {{
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {{}}
    }}
}}

fn main() {{
    let meeting = sync.Barrier(2)
    unsafe {{ call_late(called, ffi.context(meeting)) }}
{first}
    _ = meeting.wait()
    _ = meeting.wait()
    console.println(\"it called, {{unsafe {{ shape() }}}}\")
}}
"
    );
    built_with_c(name, &code, &program, &["--debug"])
}

/// `app` of `dir`, on one worker, waits for the thread of C that calls it,
/// where a look for a deadlock took that thread for none.
fn waits_for_c(dir: &Path, with: &[(&str, &str)]) {
    let child = common::command(dir.join("app"))
        .env("TONDO_WORKERS", "1")
        .env("TONDO_DUMP", "off")
        .envs(with.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ran = common::ended(child, &dir.display().to_string());
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{with:?}: {stderr}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "it called, 1\n", "{with:?}: {stderr}");
}

/// A worker added for a call of C retires as main waits for a thread of C,
/// and ends between the look's list of the runtime's threads and the
/// system's: the thread of C is seen all the same. The worker is held at its
/// end until the program opens the system's list, which then waits for it to
/// be gone.
#[test]
#[cfg(target_os = "linux")]
fn a_worker_that_ends_during_a_look_hides_no_thread_of_c() {
    const OPENS: &str = "static int raced;

static int opened(const char *path, int flags, int mode) {
    char held[4096];
    const char *notes = getenv(\"TONDO_RT_STALLS_NOTE\");
    if (notes && !strcmp(path, \"/proc/self/task\")) {
        strcat(strcpy(held, notes), \"/end\");
        if (!unlink(held)) {
            raced = 1;
            usleep(100000);
        }
    }
    return syscall(SYS_openat, AT_FDCWD, path, flags, mode);
}

int open(const char *path, int flags, ...) {
    va_list rest;
    va_start(rest, flags);
    int mode = flags & O_CREAT ? va_arg(rest, int) : 0;
    va_end(rest);
    return opened(path, flags, mode);
}

int open64(const char *path, int flags, ...) {
    va_list rest;
    va_start(rest, flags);
    int mode = flags & O_CREAT ? va_arg(rest, int) : 0;
    va_end(rest);
    return opened(path, flags, mode);
}

int shape(void) { return raced; }
";
    // Main goes on while the call holds its worker: another runs it, which
    // retires once the call is back.
    const FIRST: &str = "    let holding = spawn (() => unsafe { usleep(100000) })()
    time.sleep(time.milliseconds(20))
    _ = holding.wait()";
    let Some(dir) = waited_for("a-worker-ends", OPENS, FIRST) else { return };
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    waits_for_c(
        &dir,
        &[
            ("TONDO_CHECK_SCHEDULER", "1"),
            ("TONDO_RT_STALLS_NOTE", notes.to_str().unwrap()),
            ("TONDO_RT_STALLS_HOLD", "end 1"),
        ],
    );
}

/// A thread a library of C started before the program, and that ended
/// since, hides no other.
#[test]
fn a_thread_from_before_the_program_that_ended_hides_none() {
    const BEFORE: &str = "static void *briefly(void *given) {
    usleep(300000);
    return given;
}

__attribute__((constructor)) static void begins(void) {
    pthread_t thread;
    pthread_create(&thread, 0, briefly, 0);
}

int shape(void) { return 1; }
";
    if let Some(dir) = waited_for("a-thread-from-before", BEFORE, "") {
        waits_for_c(&dir, &[]);
    }
}

/// A thread a library of C started before the program is one of C's, which
/// may call it later as any other.
#[test]
fn a_thread_from_before_the_program_is_waited_for() {
    const CODE: &str = "#include <pthread.h>
#include <stdlib.h>
#include <unistd.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t asked = PTHREAD_COND_INITIALIZER;
static void (*late)(void *);
static void *given;

static void *serves(void *nothing) {
    pthread_mutex_lock(&lock);
    while (!late) pthread_cond_wait(&asked, &lock);
    pthread_mutex_unlock(&lock);
    usleep(700000);
    late(given);
    return nothing;
}

__attribute__((constructor)) static void begins(void) {
    pthread_t thread;
    pthread_create(&thread, 0, serves, 0);
    pthread_detach(thread);
}

void ask(void (*call)(void *), void *context) {
    pthread_mutex_lock(&lock);
    given = context;
    late = call;
    pthread_cond_signal(&asked);
    pthread_mutex_unlock(&lock);
}
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync

extern fn ask(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    match context {
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
}

fn main() {
    let meeting = sync.Barrier(2)
    unsafe { ask(called, ffi.context(meeting)) }
    _ = meeting.wait()
    console.println(\"it called, 1\")
}
";
    // Under an emulator, which answers for the second link alone, such a
    // thread is taken for one of its own.
    if std::fs::read_link("/proc/thread-self/exe").ok() != std::fs::read_link("/proc/self/exe").ok() {
        return;
    }
    if let Some(dir) = built_with_c("a-thread-that-serves", CODE, PROGRAM, &["--debug"]) {
        waits_for_c(&dir, &[]);
    }
}

/// With no descriptor left the system lists no thread, which is not to say
/// that there is none: the program waits for the thread of C, and where it
/// never calls, says after a while what it waits for.
#[test]
#[cfg(target_os = "linux")]
fn a_program_with_no_descriptor_left_waits_for_a_thread_of_c() {
    const NONE_LEFT: &str = "int shape(void) {
    struct rlimit none = {3, 3};
    return setrlimit(RLIMIT_NOFILE, &none) == 0;
}
";
    let Some(dir) = waited_for("no-descriptor-left", NONE_LEFT, "    _ = unsafe { shape() }") else { return };
    waits_for_c(&dir, &[]);
    let mut child = common::command(dir.join("app"))
        .env("NEVER", "1")
        .env("TONDO_DUMP", "off")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stderr.take().unwrap()), &mut said).unwrap();
    let going = child.try_wait().unwrap().is_none();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(said.starts_with("tondo: every task has waited for 5 seconds"), "{said}");
    // By its number, as musl words the error in another way.
    assert!(said.contains("(os error 24)") && going, "{said}");
}

/// A function C calls by its symbol needs no call of C first: a program that
/// exports one, with no descriptor left and C never called, waits for the
/// thread of C that calls it.
#[test]
#[cfg(target_os = "linux")]
fn a_program_that_exports_a_function_waits_for_c_with_no_call_first() {
    const CODE: &str = "#include <pthread.h>
#include <sys/resource.h>
#include <unistd.h>

extern void called(void);

static void *serves(void *nothing) {
    usleep(700000);
    called();
    return nothing;
}

__attribute__((constructor)) static void begins(void) {
    struct rlimit none = {3, 3};
    pthread_t thread;
    pthread_create(&thread, 0, serves, 0);
    pthread_detach(thread);
    setrlimit(RLIMIT_NOFILE, &none);
}

int shape(void) { return 1; }
";
    // `shape` is never called: it keeps the library's part in the program.
    const PROGRAM: &str = "import std.console
import std.env
import std.ffi
import std.process
import std.sync

extern fn shape(): ffi.CInt

pub extern fn called() {
    console.println(\"it called, 1\")
    process.exit(0)
}

fn main() {
    if env.get(\"SHAPE\").isSome() {
        _ = unsafe { shape() }
    }
    _ = sync.Barrier(2).wait()
}
";
    let Some(dir) = built_with_c("exports-with-no-descriptor", CODE, PROGRAM, &["--debug"]) else { return };
    waits_for_c(&dir, &[]);
}

/// A thread of C whose first call main ended, and that has not run since to
/// make its second, is waited for under any order: main waits again at once,
/// before the thread is back from its wait.
#[test]
fn a_thread_of_c_that_calls_twice_is_waited_for_in_any_order() {
    const FIRST: &str = "    time.sleep(time.milliseconds(900))";
    let Some(dir) = waited_for("calls-twice", "int shape(void) { return 1; }\n", FIRST) else { return };
    std::thread::scope(|scope| {
        for first in 0..4 {
            let dir = &dir;
            scope.spawn(move || {
                (0..5).for_each(|n| {
                    waits_for_c(dir, &[("TONDO_RT_SCHEDULE", &format!("{:x}", 7919 * (4 * n + first + 1)))])
                })
            });
        }
    });
}

/// C that waits in the system and then for a thread of its own, which calls the program: a
/// recorded run lets that thread in, as any run does, and the replay goes the same way.
#[test]
fn a_recorded_run_lets_in_the_thread_that_c_waits_for() {
    const CODE: &str = r#"#include <poll.h>
#include <pthread.h>
#include <time.h>
#include <unistd.h>

static void (*back)(void);
static int ends[2], own[2];

static void *calls(void *nothing) {
    char byte;
    read(ends[0], &byte, 1);
    back();
    return 0;
}

void joins(int how, void (*call)(void)) {
    pthread_t thread;
    char byte = 'a';
    struct timespec least = {0, 1};
    back = call;
    pipe(ends);
    pipe(own);
    pthread_create(&thread, 0, calls, 0);
    if (how == 0) nanosleep(&least, 0);
    if (how == 1) write(own[1], &byte, 1), read(own[0], &byte, 1);
    if (how == 2) poll(0, 0, 1);
    // The thread calls only now: nobody else has a reason to wait.
    write(ends[1], &byte, 1);
    pthread_join(thread, 0);
}
"#;
    const PROGRAM: &str = "import std.console
import std.ffi

extern fn joins(how: ffi.CInt, call: extern fn())

fn called() {
    console.println(\"called\")
}

fn main() {
    for how in 0i32..3i32 {
        unsafe { joins(how, called) }
        console.println(\"after {how}\")
    }
}
";
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let Some(dir) = built_with_c("replay-joins", CODE, PROGRAM, &["--debug"]) else { return };
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[]);
    assert_eq!(run, (Some(0), "called\nafter 0\ncalled\nafter 1\ncalled\nafter 2\n".into(), String::new()));
    assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[]), run);
}

/// `app` of `dir` ends in the deadlock its tasks are in, where a look took
/// one of its threads for one of C's that may call.
fn says_a_deadlock(dir: &Path, with: &[(&str, &str)]) {
    said_a_deadlock(common::command(dir.join("app")), dir, with);
}

/// `says_a_deadlock` of `program`, which runs `app`.
fn said_a_deadlock(mut program: std::process::Command, dir: &Path, with: &[(&str, &str)]) {
    let child = program
        .env("TONDO_DUMP", "off")
        .envs(with.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ran = common::ended(child, &dir.display().to_string());
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.contains("panic[P0013]"), "{with:?}: {stderr}");
}

/// In a PID namespace of its own under its parent's `/proc`, the system
/// lists the threads by other numbers than they ask for, and a deadlock is
/// said all the same. A `syscall` of the program's gives the threads such
/// numbers, as a test may make no namespace everywhere.
#[test]
#[cfg(target_os = "linux")]
fn a_deadlock_is_said_in_a_namespace_of_other_numbers() {
    const NUMBERED: &str = "#include <errno.h>
#include <sys/syscall.h>

long syscall(long number, long a, long b, long c, long d, long e, long f) {
#if defined(__x86_64__)
    long given;
    register long fourth __asm__(\"r10\") = d;
    register long fifth __asm__(\"r8\") = e;
    register long sixth __asm__(\"r9\") = f;
    __asm__ volatile(\"syscall\" : \"=a\"(given)
                     : \"a\"(number), \"D\"(a), \"S\"(b), \"d\"(c), \"r\"(fourth), \"r\"(fifth), \"r\"(sixth)
                     : \"rcx\", \"r11\", \"memory\");
#else
    register long asked __asm__(\"x8\") = number;
    register long given __asm__(\"x0\") = a;
    register long second __asm__(\"x1\") = b;
    register long third __asm__(\"x2\") = c;
    register long fourth __asm__(\"x3\") = d;
    register long fifth __asm__(\"x4\") = e;
    register long sixth __asm__(\"x5\") = f;
    __asm__ volatile(\"svc 0\" : \"+r\"(given)
                     : \"r\"(asked), \"r\"(second), \"r\"(third), \"r\"(fourth), \"r\"(fifth), \"r\"(sixth)
                     : \"memory\");
#endif
    if (given < 0 && given > -4096) {
        errno = -given;
        return -1;
    }
    return number == SYS_gettid ? given + 100000000 : given;
}

int shape(void) { return 1; }
";
    const PROGRAM: &str = "import std.ffi
import std.sync

extern fn shape(): ffi.CInt

fn main() {
    _ = unsafe { shape() }
    _ = sync.Barrier(2).wait()
}
";
    if let Some(dir) = built_with_c("other-numbers", NUMBERED, PROGRAM, &[]) {
        says_a_deadlock(&dir, &[]);
    }
}

/// In a drawn order the thread of C whose call waits runs the program's
/// tasks, and one of them calls C, is called back and waits there, on that
/// thread, as its own call ends: it cannot call back all the same, and the
/// deadlock the tasks are left in is said. Recorded on one core, two workers
/// may find it at once, and the run ends all the same.
#[test]
fn a_thread_of_c_held_by_another_task_as_its_call_ends_hides_no_deadlock() {
    const CODE: &str = "#include <pthread.h>

static void (*late)(void *);
static void *first, *second;

static void *calls(void *given) {
    late(first);
    late(second);
    return given;
}

void start(void (*call)(void *), void *begun, void *ended) {
    pthread_t thread;
    late = call;
    first = begun;
    second = ended;
    pthread_create(&thread, 0, calls, 0);
    pthread_detach(thread);
}

void through(void (*call)(void *), void *context) { call(context); }
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync
import std.time

extern fn start(call: extern fn(Pointer[ffi.Void]?), begun: Pointer[ffi.Void]?, ended: Pointer[ffi.Void]?)
extern fn through(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    match context {
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
}

fn waits_in_c(never: sync.Barrier) {
    unsafe { through(called, ffi.context(never)) }
}

fn main() {
    let begun = sync.Barrier(2)
    let ended = sync.Barrier(2)
    let never = sync.Barrier(100)
    unsafe { start(called, ffi.context(begun), ffi.context(ended)) }
    _ = begun.wait()
    let one = spawn waits_in_c(never)
    let two = spawn waits_in_c(never)
    let three = spawn waits_in_c(never)
    time.sleep(time.milliseconds(50))
    _ = ended.wait()
    console.println(\"the call of C ended\")
    _ = never.wait()
    _ = one.wait()
    _ = two.wait()
    _ = three.wait()
}
";
    let Some(dir) = built_with_c("held-by-another", CODE, PROGRAM, &["--debug"]) else { return };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for n in 0..20 {
                #[allow(unused_mut)]
                let mut app = common::command(dir.join("app"));
                #[cfg(target_os = "linux")]
                on_one_core(&mut app);
                let recording = dir.join(format!("run{n}"));
                said_a_deadlock(app, &dir, &[("TONDO_RT_RECORD", recording.to_str().unwrap())]);
            }
        });
        for first in 0..4 {
            let dir = &dir;
            scope.spawn(move || {
                (0..5).for_each(|n| {
                    says_a_deadlock(dir, &[("TONDO_RT_SCHEDULE", &format!("{:x}", 7919 * (4 * n + first + 1)))])
                })
            });
        }
    });
}

/// Asks each server that `program` says it listens at, by a line of its
/// output, for `request`, and gives how it ended.
fn asked_as_it_stops(mut program: std::process::Command, dir: &Path, request: &'static str) -> std::process::Output {
    let mut child = program.current_dir(dir).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let lines = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
    let asks = std::thread::spawn(move || {
        let mut last = None;
        for address in lines.map_while(Result::ok) {
            // The one before goes once the server that had it is gone.
            let mut asked = std::net::TcpStream::connect(address).unwrap();
            std::io::Write::write_all(&mut asked, request.as_bytes()).unwrap();
            last = Some(asked);
        }
        drop(last);
    });
    let ran = common::ended(child, &dir.display().to_string());
    asks.join().unwrap();
    ran
}

/// A server that stops closes its connections once its grace has passed,
/// and that cancels the handlers left: main, which waits for what one says
/// as it is cancelled, is in no deadlock meanwhile, though nothing counts
/// what the host does then. Of what ran with the host's threads known to a
/// look for a deadlock, HTTP's died in every run on one core, and gRPC's in
/// 19 of 20 on one worker; recorded, where the host has no threads, gRPC's
/// died in every run before a look asked whether it had anything left.
#[test]
fn a_server_that_stops_is_no_deadlock() {
    const HTTP: &str = "import std.console
import std.http
import std.sync
import std.time

fn handles(began: Sender[Unit], cleaned: Sender[Unit], never: sync.Barrier): http.Reply {
    defer { cleaned.send(()) }
    began.send(())
    _ = never.wait()
    http.Reply.text(\"no\")
}

fn main(): !http.HttpError {
    let never = sync.Barrier(1000000)
    let (began, begun) = channel[Unit](1000)
    let (cleaned, clean) = channel[Unit](1000)
    var app = http.App()
    app.get(\"/\", _ => handles(began.copy(), cleaned.copy(), never))
    for _ in 1..=100 {
        let server = app.start()?
        console.println(server.address())
        _ = begun.receive()
        server.stop(grace: time.milliseconds(2))
        _ = clean.receive()
    }
}
";
    const GRPC: &str = "import std.console
import std.grpc
import std.http
import std.protobuf
import std.sync
import std.time

pub type Asked = {
    @protobuf.Field(1)
    name: String = \"\"
}

fn hello(asked: Asked, began: Sender[Unit], cleaned: Sender[Unit], never: sync.Barrier): Asked ! grpc.Status {
    defer { cleaned.send(()) }
    began.send(())
    _ = never.wait()
    asked
}

fn main(): !http.HttpError {
    let never = sync.Barrier(1000000)
    let (began, begun) = channel[Unit](1000)
    let (cleaned, clean) = channel[Unit](1000)
    let service = grpc.Service {
        name: \"a.Greeter\"
        methods: [
            grpc.Method {
                name: \"Hello\"
                handler: (exchange: grpc.ServerCall): !grpc.Status {
                    let (one, two) = (began.copy(), cleaned.copy())
                    grpc.unary(exchange, (asked: Asked): Asked ! grpc.Status {
                        hello(asked, one.copy(), two.copy(), never)?
                    })?
                }
            },
        ]
        files: []
    }
    var app = http.App()
    app.grpc(service)
    let server = app.start()?
    console.println(server.address())
    _ = begun.receive()
    server.stop(grace: time.milliseconds(2))
    _ = clean.receive()
}
";
    const GET: &str = "GET / HTTP/1.1\r\nHost: a\r\n\r\n";
    const CALL: &str =
        "POST /a.Greeter/Hello HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("server-that-stops");
    let _ = std::fs::remove_dir_all(&root);
    let well = |what: &str, ran: std::process::Output| {
        assert!(ran.status.success(), "{what}: {}", String::from_utf8_lossy(&ran.stderr));
    };
    std::thread::scope(|scope| {
        for (name, program, request, runs) in [("http", HTTP, GET, 3), ("grpc", GRPC, CALL, 10)] {
            let dir = root.join(name);
            scope.spawn(move || {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("serves.to"), program).unwrap();
                let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
                let built = build.args(["build", "serves.to", "--output", "app"]).current_dir(&dir).output().unwrap();
                assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
                for _ in 0..runs {
                    let mut app = common::command(dir.join("app"));
                    app.env("TONDO_WORKERS", "1").env("TONDO_DUMP", "off");
                    #[cfg(target_os = "linux")]
                    on_one_core(&mut app);
                    well(name, asked_as_it_stops(app, &dir, request));
                }
                let mut recorded = common::command(env!("CARGO_BIN_EXE_tondo"));
                recorded.args(["run", "--record", "run", "serves.to"]).env("TONDO_DUMP", "off");
                well(&format!("{name}, recorded"), asked_as_it_stops(recorded, &dir, request));
            });
        }
    });
}

/// `program` runs on one core of those this process has.
#[cfg(target_os = "linux")]
fn on_one_core(program: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        program.pre_exec(|| {
            let core = libc::sched_getcpu();
            let mut one: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(core as usize, &mut one);
            match libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &one) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        });
    }
}

/// A replay whose program writes fewer bytes than the recording says the
/// call wrote ends there, saying so, where the program cut its buffer at
/// the recorded count and panicked inside the standard library; the end,
/// inside a write to standard output, panics no more on its way out. The
/// recording's one write of `hello\n` is made to say it wrote 600.
#[test]
fn a_replay_of_a_shorter_write_ends_there() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-shorter-write");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.to"), "import std.console\n\nfn main() {\n    console.println(\"hello\")\n}\n")
        .unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "hello.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let (magic, mut calls) = common::recorded_calls(&dir.join("run/calls"));
    let write = common::recorded_id("write");
    let result = |at: usize| i64::from_le_bytes(calls[at + 12..at + 20].try_into().unwrap());
    let found = common::each_call(&calls).into_iter().find(|&(at, id)| id == write && result(at) == 6);
    let (at, _) = found.expect("no write of 6 bytes in the recording");
    calls[at + 12..at + 20].copy_from_slice(&600i64.to_le_bytes());
    let mut doctored = magic;
    doctored.extend_from_slice(&(calls.len() as u32).to_le_bytes());
    doctored.extend_from_slice(&(calls.len() as u32).to_le_bytes());
    doctored.extend_from_slice(&calls);
    std::fs::write(dir.join("run/calls"), doctored).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\n").unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(said.contains("the replay ends here: the program writes 6 bytes where the recording wrote 600"), "{said}");
    assert!(!said.contains("panicked"), "{said}");
}

/// What `tondo` prints and what it says in its error output, started in
/// `dir` with its dumps in `place` and told to go on from each stop.
fn with_dumps_in(dir: &Path, place: Option<&str>, args: &[&str]) -> (String, String) {
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(args).current_dir(dir).env_remove("TONDO_DUMP").envs(place.map(|place| ("TONDO_DUMP", place)));
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    // A program that ended reads none of it.
    let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"continue\ncontinue\ncontinue\n");
    let output = child.wait_with_output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr))
}

/// Builds `source` as `name` in `dir`, and records and replays it with its
/// dumps off and in a directory, which has the tools watch it, in each of
/// the two: every replay goes to the end, where the program prints `last`,
/// and writes all that the run wrote, having made as many hash maps on the
/// program's thread. What the order of locks shows is of the one that looks
/// at it.
fn replays_watched_or_not(dir: &Path, name: &str, source: &str, last: &str) {
    std::fs::write(dir.join(format!("{name}.to")), source).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "--debug", &format!("{name}.to"), "-o", name]).current_dir(dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let calls = dir.join(format!("{name}.calls"));
    let run = |mode: &str, place: &str| {
        let mut program = common::command(dir.join(name));
        program.current_dir(dir).env("TONDO_RT_SCHEDULE", "1f").env("TONDO_DUMP", place).env(mode, &calls);
        // Its report of leaks says too when a tool made such a map.
        program.env("TONDO_RT_CHECK_LEAKS", "1");
        if place != "off" {
            program.env("TONDO_WAKES", "1");
        }
        let output = program.output().unwrap();
        let said = [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat();
        said.lines().filter(|line| !line.contains("locks taken in orders")).map(|line| format!("{line}\n")).collect()
    };
    for recorded in ["off", "dumps"] {
        let said: String = run("TONDO_RT_RECORD", recorded);
        assert!(said.contains(last), "{name}, recorded with {recorded}:\n{said}");
        for replayed in ["off", "dumps"] {
            let again = run("TONDO_RT_REPLAY", replayed);
            assert_eq!(again, said, "{name}, recorded with {recorded}, replayed with {replayed}");
        }
    }
}

/// A program that its tools watch reads the clock for them: for its last
/// events, for the requests in flight and their steps, and to begin to
/// sample its memory. Whether they watch is of each run, by its
/// environment, so no recording holds those readings.
#[test]
fn a_replay_is_whole_whether_the_tools_watch_or_not() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-tools");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let events = "import std.console\n\nfn double(value: Int): Int {\n    value * 2\n}\n\nfn main() {\n    \
                  let doubled = spawn double(2)\n    console.println(\"the double is {doubled.wait()}\")\n}\n";
    replays_watched_or_not(&dir, "events", events, "the double is 4");
    let served = "import std.console\nimport std.http\nimport std.time\n\nfn main(): !http.HttpError {\n    \
                  var app = http.App()\n    app.get(\n        \"/slow\",\n        (_) {\n            \
                  time.sleep(time.milliseconds(5))\n            http.Reply.text(\"served\")\n        },\n    )\n    \
                  let server = app.start()?\n    console.println(http.get(\"{server.url()}/slow\")?.text()?)\n    \
                  server.stop()\n}\n";
    replays_watched_or_not(&dir, "served", served, "served");
    let sampled = "import std.console\nimport std.profile\n\nfn main() {\n    profile.startMemory(every: 1)\n    \
                   let (send, kept) = channel[String](1)\n    send.send(\"kept \".repeat(100))\n    \
                   console.println(\"none sampled: {profile.memory().folded().isEmpty()}\")\n    \
                   _ = kept.receive()\n}\n";
    replays_watched_or_not(&dir, "sampled", sampled, "none sampled: false");
}

/// A debugger looks at the order in which a program takes its locks, and
/// so do the dumps, and a run without them does not: what it says of an
/// order that can deadlock is of each run, and no recording holds it.
#[test]
fn a_replay_is_whole_whether_the_order_of_locks_is_watched_or_not() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-locks");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let locks = "import std.console\nimport std.sync\n\nfn main() {\n    let a = sync.Mutex(0)\n    \
                 let b = sync.Mutex(0)\n    a.update((x) {\n        b.update((y) { y += 1 })\n        x += 1\n    })\n    \
                 b.update((x) {\n        a.update((y) { y += 1 })\n        x += 1\n    })\n    \
                 var total = 0\n    total += 1\n    total += 2\n    \
                 console.println(\"both orders {total}\")\n}\n";
    replays_watched_or_not(&dir, "locks", locks, "both orders 3");
    // As a user records it, with no dump asked for, and debugs it.
    let (out, err) = with_dumps_in(&dir, None, &["run", "--record", "run", "locks.to"]);
    assert!(out.contains("both orders") && !err.contains("can deadlock"), "{out}{err}");
    let (out, err) = with_dumps_in(&dir, None, &["debug", "--replay", "run"]);
    let shown = format!("{out}{err}");
    assert!(shown.contains("both orders") && shown.contains("locks taken in orders that can deadlock"), "{shown}");
    assert!(!shown.contains("the replay ends here"), "{shown}");
    // Going back runs the program again up to there, and shows nothing twice.
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let back = b"break locks.to:18\ncontinue\nback\nback\nback\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), back).unwrap();
    let output = common::ended(debugger, "a debugger that goes back");
    let shown = [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes).into_owned()).concat();
    assert!(shown.contains("locks.to:16"), "{shown}");
    assert_eq!(shown.matches("locks taken in orders that can deadlock").count(), 1, "{shown}");
}

/// A watch reads the files that changed in the order of their paths. In that
/// of a hash map of Rust's it moves with how many the thread made before, and
/// a dump, or a look at the order of locks, makes some in the run or in its
/// replay alone: each file then got what the recording read of another.
#[test]
fn a_replay_reads_the_files_of_a_watch_in_the_same_order() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-watch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let imports = "import std.console\nimport std.fs\nimport std.sync\nimport std.time\n\n";
    let watches = "fn watches() {\n    _ = fs.remove(\"watched\", recursive: true)\n    \
                   _ = fs.createDirectory(\"watched\")\n    for i in 0..8 {\n        \
                   _ = fs.writeText(\"watched/old{i}\", \"x\")\n    }\n    \
                   match fs.watch([\"watched\"], time.milliseconds(200)) {\n        ok(changes) => {\n            \
                   for i in 0..8 {\n                _ = fs.remove(\"watched/old{i}\")\n                \
                   _ = fs.writeText(\"watched/new{i}\", \"y\")\n            }\n            \
                   for change in changes.receive() ?? [] {\n                console.println(\"{change}\")\n            \
                   }\n        }\n        err(error) => console.println(\"{error}\")\n    }\n    \
                   console.println(\"watched\")\n}\n\n";
    let locks = format!(
        "{imports}{watches}fn main() {{\n    let a = sync.Mutex(0)\n    let b = sync.Mutex(0)\n    \
         a.update((_) {{ b.update((y) {{ y += 1 }}) }})\n    watches()\n}}\n"
    );
    replays_watched_or_not(&dir, "locks", &locks, "watched\n");
    let dumps = format!(
        "{imports}{watches}fn main() {{\n    defer {{\n        _ = within time.seconds(60) {{ watches() }}\n    }}\n    \
         panic(\"the panic\")\n}}\n"
    );
    replays_watched_or_not(&dir, "dumps", &dumps, "watched\n");
}

/// Tokio takes from the keys of the thread's hash maps which branch of a
/// `select!` goes first, and each map moves them: one that a tool made in the
/// run or in the replay alone, as the order of locks and a crash's dump did,
/// moved the calls of a server that started after it.
#[test]
fn a_replay_of_a_server_is_whole_after_the_tools_looked() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-served");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let serves = "import std.console\nimport std.http\nimport std.sync\nimport std.time\n\n\
                  fn fetched(url: String): String {\n    match http.get(url) {\n        \
                  ok(response) => response.text() ?? \"no text\"\n        err(error) => \"{error}\"\n    }\n}\n\n\
                  fn serves(): !http.HttpError {\n    var app = http.App()\n    app.get(\n        \"/slow\",\n        \
                  (_) {\n            time.sleep(time.milliseconds(2))\n            http.Reply.text(\"served\")\n        \
                  },\n    )\n    let server = app.start()?\n    for round in 0..4 {\n        \
                  var jobs: Array[Join[String]] = []\n        for _ in 0..4 {\n            \
                  jobs.push(spawn fetched(\"{server.url()}/slow\"))\n        }\n        for job in jobs {\n            \
                  console.println(\"{round} {job.wait()}\")\n        }\n    }\n    server.stop()\n    \
                  console.println(\"stopped\")\n}\n\n";
    let locks = format!(
        "{serves}fn main(): !http.HttpError {{\n    let a = sync.Mutex(0)\n    let b = sync.Mutex(0)\n    \
         a.update((_) {{ b.update((y) {{ y += 1 }}) }})\n    serves()?\n}}\n"
    );
    replays_watched_or_not(&dir, "locks", &locks, "stopped\n");
    let dumps = format!(
        "{serves}fn main() {{\n    defer {{\n        _ = within time.seconds(60) {{ serves() }}\n    }}\n    \
         panic(\"the panic\")\n}}\n"
    );
    replays_watched_or_not(&dir, "dumps", &dumps, "stopped\n");
}

/// `tondo trace` reads the clock for its own events, among them how long a
/// call of C took: whether it looks is of each run, and no recording holds it.
#[test]
fn a_replay_of_a_traced_run_is_whole() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-traced");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\nimport std.ffi\nimport std.time\n\n\
                  extern fn usleep(micros: ffi.CUInt): ffi.CInt\n\nfn step(i: Int): Int {\n    i + 1\n}\n\n\
                  fn main() {\n    var total = 0\n    for i in 0..5 {\n        \
                  _ = unsafe { usleep(2000) }\n        let job = spawn step(i)\n        total += job.wait()\n        \
                  time.sleep(time.milliseconds(1))\n        console.println(\"step {i} {total}\")\n    }\n}\n";
    std::fs::write(dir.join("steps.to"), source).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let args = ["build", "--debug", "steps.to", "-o", "steps"];
    let built = common::command(tondo).args(args).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let traced = common::command(tondo)
        .args(["trace", "--output", "steps.trace.json", "--", "./steps"])
        .current_dir(&dir)
        .env("TONDO_RT_RECORD", dir.join("calls"))
        .output()
        .unwrap();
    let replayed =
        common::command(dir.join("steps")).current_dir(&dir).env("TONDO_RT_REPLAY", dir.join("calls")).output();
    let replayed = replayed.unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let trace = std::fs::read_to_string(dir.join("steps.trace.json")).unwrap();
    assert!(trace.contains("call of C"), "the trace has no call of C: {}{trace}", text(&traced.stderr));
    let steps = "step 0 1\nstep 1 3\nstep 2 6\nstep 3 10\nstep 4 15\n";
    assert_eq!(text(&replayed.stdout), steps, "{}", text(&replayed.stderr));
    assert!(replayed.status.success(), "{}", text(&replayed.stderr));
}

/// The dump of a panic nothing recovers, or of a deadlock, is another in
/// each run, and how long it is too: a replay goes on past it to the end of
/// the program, says what the run said of the dump and leaves none, whatever
/// `TONDO_DUMP` says where it is recorded and where it is replayed.
#[test]
fn a_replay_goes_on_past_the_dump_of_a_crash() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-dumps");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let panics = "import std.console\n\nfn double(value: Int): Int {\n    value * 2\n}\n\nfn main() {\n    \
                  defer {\n        console.println(\"cleaned\")\n    }\n    let doubled = spawn double(2)\n    \
                  panic(\"the double is {doubled.wait()}\")\n}\n";
    std::fs::write(dir.join("panics.to"), panics).unwrap();
    let waits = "fn main() {\n    let (kept, never) = channel[Int](1)\n    _ = never.receive()\n    kept.send(1)\n}\n";
    std::fs::write(dir.join("waits.to"), waits).unwrap();
    // The cache, a directory, the error output and none.
    let places = [None, Some("dumps"), Some("stderr"), Some("off")];
    for (program, last) in [("panics", "the double is 4"), ("waits", "panic[P0013]: deadlock")] {
        for recorded in places {
            let name = format!("{program}-{}", recorded.unwrap_or("cache"));
            let (_, said) = with_dumps_in(&dir, recorded, &["run", "--record", &name, &format!("{program}.to")]);
            assert!(said.contains(last), "{name}: {said}");
            let of_dump: Vec<&str> = said.lines().filter(|line| line.contains("a dump of the program")).collect();
            assert_eq!(of_dump.len(), usize::from(recorded != Some("off")), "{name}: {said}");
            let file = of_dump.iter().find_map(|line| Some(dir.join(line.split_once(" is in ")?.1)));
            assert_eq!(file.is_some(), matches!(recorded, None | Some("dumps")), "{name}: {said}");
            if let Some(file) = &file {
                std::fs::remove_file(file).unwrap();
            }
            for replayed in places {
                let (out, err) = with_dumps_in(&dir, replayed, &["debug", "--replay", &name]);
                let shown = format!("{name}, replayed with {replayed:?}:\n{out}{err}");
                assert!(!shown.contains("the replay ends here"), "{shown}");
                assert!(shown.contains(last), "{shown}");
                assert!(program != "panics" || shown.contains("cleaned"), "{shown}");
                let again: Vec<&str> = shown.lines().filter(|line| line.contains("a dump of the program")).collect();
                assert_eq!(again, of_dump, "{shown}");
                assert!(file.as_ref().is_none_or(|file| !file.exists()), "{shown}");
                let left = std::fs::read_dir(dir.join("dumps")).map_or(0, |entries| entries.count());
                assert_eq!(left, 0, "{shown}");
            }
        }
    }
}

/// The threads of C get to the program at other times in a replay than in its
/// run, so its worker may look for a deadlock where the run did not, as its
/// thread of C came first: the replay gives that thread its turn, which needs
/// the scheduler's lock that a look has, and goes on. A recording of such a
/// run is one whose looks before the call from C are taken out, with the
/// clock's readings of their waits.
#[test]
fn a_look_for_a_deadlock_leaves_the_turn_to_c_in_a_replay() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <pthread.h>
#include <unistd.h>

static void (*late)(void *);
static void *context;

static void *calls(void *given) {
    usleep(300000);
    late(context);
    return given;
}

void start(void (*call)(void *), void *given) {
    pthread_t thread;
    late = call;
    context = given;
    pthread_create(&thread, 0, calls, 0);
    pthread_detach(thread);
}
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync

extern fn start(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    match context {
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
}

fn main() {
    let met = sync.Barrier(2)
    unsafe { start(called, ffi.context(met)) }
    _ = met.wait()
    console.println(\"C called\")
}
";
    let Some(dir) = built_with_c("looks-and-c", CODE, PROGRAM, &["--debug"]) else { return };
    let run = |mode: &str, calls: &str| {
        let mut program = common::command(dir.join("app"));
        program.env(mode, dir.join(calls)).env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(program.spawn().unwrap(), &format!("{mode} {calls}"));
        let said = String::from_utf8_lossy(&ran.stderr);
        assert_eq!((ran.status.code(), &ran.stdout[..]), (Some(0), &b"C called\n"[..]), "{mode} {calls}: {said}");
    };
    run("TONDO_RT_RECORD", "calls");
    let (magic, calls) = common::recorded_calls(&dir.join("calls"));
    let each = common::each_call(&calls);
    const HAND: u32 = 0x4841_4e44;
    let hand = each.iter().position(|&(_, id)| id == HAND).expect("C had no turn in the recording");
    let waits = [common::recorded_id("kept"), common::recorded_id("clock_gettime")];
    let slept = each[..hand].iter().rposition(|(_, id)| !waits.contains(id)).unwrap() + 1;
    // The wait at the barrier reads the clock before the first look.
    let look = each[slept..hand].iter().position(|&(_, id)| id == waits[0]);
    let first = slept + look.expect("the run looked for no deadlock while C slept");
    let left = [&calls[..each[first].0], &calls[each[hand].0..]].concat();
    let length = (left.len() as u32).to_le_bytes();
    std::fs::write(dir.join("fewer"), [&magic[..], &length, &length, &left].concat()).unwrap();
    run("TONDO_RT_REPLAY", "calls");
    run("TONDO_RT_REPLAY", "fewer");
}

/// A thread of C that waits in its call turns the worker's loop beside the
/// program's own thread, and the two give each other the turn. One may run a
/// task that passes no probe and gives the turn after it, not before: the
/// replay gives it at that same turn. About a third of these recordings of
/// 3,000 calls had such a place.
#[test]
fn threads_of_c_have_their_turns_where_the_run_had_them() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <pthread.h>
#include <unistd.h>

static void (*late)(void *);
static void *context;

static void *calls(void *given) {
    for (int i = 0; i < 3000; i++) {
        late(context);
        usleep(i % 3 * 20);
    }
    return given;
}

void start(void (*call)(void *), void *given) {
    pthread_t thread;
    late = call;
    context = given;
    pthread_create(&thread, 0, calls, 0);
    pthread_detach(thread);
}
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync

extern fn start(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    match context {
        some(data) => _ = ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
}

fn main() {
    let met = sync.Barrier(2)
    unsafe { start(called, ffi.context(met)) }
    for round in 0..3000 {
        _ = met.wait()
        if round % 100 == 0 { console.println(\"met {round}\") }
    }
}
";
    let Some(dir) = built_with_c("turns-of-c", CODE, PROGRAM, &["--debug"]) else { return };
    for seed in 1..=12 {
        let run = |mode: &str| {
            let mut program = common::command(dir.join("app"));
            program.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", format!("{seed:x}")).env("TONDO_DUMP", "off");
            let ran = program.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            let ran = common::ended(ran, &format!("{mode} {seed}"));
            assert_eq!(ran.status.code(), Some(0), "{mode} {seed}: {}", String::from_utf8_lossy(&ran.stderr));
            ran.stdout
        };
        let _ = std::fs::remove_file(dir.join("calls"));
        let ran = run("TONDO_RT_RECORD");
        assert!(ran.ends_with(b"met 2900\n"));
        assert_eq!(run("TONDO_RT_REPLAY"), ran, "seed {seed}");
    }
}

/// A replay whose program reads into less room than the recording says the
/// call filled ends there, saying so, before it copies the recorded bytes
/// past the program's buffer: a recording may come from another program,
/// or be altered. The recording's read of a file of six bytes is made to
/// say it read 100,000.
#[test]
fn a_replay_of_a_longer_read_ends_there() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-longer-read");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("six.txt"), "hello\n").unwrap();
    std::fs::write(
        dir.join("read.to"),
        "import std.console\nimport std.fs\n\nfn main(): !fs.FsError {\n    console.print(fs.readText(\"six.txt\")?)\n}\n",
    )
    .unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "read.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let (magic, calls) = common::recorded_calls(&dir.join("run/calls"));
    let read = common::recorded_id("read");
    let result = |at: usize| i64::from_le_bytes(calls[at + 12..at + 20].try_into().unwrap());
    let found = common::each_call(&calls).into_iter().find(|&(at, id)| id == read && result(at) == 6);
    let (at, _) = found.expect("no read of 6 bytes in the recording");
    // The call's head with its new result, and its one output, of 100,000
    // bytes, in place of the six it held.
    let longer = 100_000usize;
    let mut changed = calls[..at + 25].to_vec();
    changed[at + 12..at + 20].copy_from_slice(&(longer as i64).to_le_bytes());
    changed.extend_from_slice(&(longer as u32).to_le_bytes());
    changed.extend(std::iter::repeat_n(b'x', longer));
    changed.extend_from_slice(&calls[at + 25 + 4 + 6..]);
    let mut doctored = magic;
    doctored.extend_from_slice(&(changed.len() as u32).to_le_bytes());
    doctored.extend_from_slice(&(changed.len() as u32).to_le_bytes());
    doctored.extend_from_slice(&changed);
    std::fs::write(dir.join("run/calls"), doctored).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\n").unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(said.contains("the replay ends here: the program has room for"), "{said}");
    assert!(said.contains("bytes where the recording gave 100000"), "{said}");
    assert!(!said.contains("panicked"), "{said}");
}

/// Records `source` in a new directory `name`, which `made` fills first, and
/// gives the directory and what the run printed.
fn mapped_run(name: &str, source: &str, made: impl FnOnce(&Path)) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    made(&dir);
    std::fs::write(dir.join("maps.to"), source).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "maps.rec", "maps.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    (dir, String::from_utf8(recorded.stdout).unwrap())
}

/// A replay gives a program the files it mapped as they were then, though they
/// are gone, and writes none: a map that is written to and shared, one from a
/// later page to past the end of the file, whose page ends in zeros, and one
/// made once the first had written. A recording of an older format is refused.
#[test]
fn a_replay_has_the_files_its_run_mapped() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let source = r#"import std.console
import std.os
import std.os.unix

fn maps(): !os.Errno {
    let file = unix.open("mapped", unix.O_RDWR)?
    let write = unix.PROT_READ | unix.PROT_WRITE
    let all = unsafe { unix.Mapping.of(ref file, 65546, write, unix.MAP_SHARED)? }
    let later =
        unsafe { unix.Mapping.of(ref file, 100, unix.PROT_READ, unix.MAP_PRIVATE, offset: 65536)? }
    unsafe {
        let (start, last) = (all.pointer(), later.pointer())
        console.println(
            "{start.read()} {last.read()} {last.offset(9).read()} {last.offset(10).read()}",
        )
        start.write(7)
        console.println("{start.read()}")
    }
    let again = unsafe { unix.Mapping.of(ref file, 1, unix.PROT_READ, unix.MAP_PRIVATE)? }
    console.println("{unsafe { again.pointer().read() }}")
}

fn main() {
    match maps() {
        ok(_) => {}
        err(error) => console.println("failed: {error}")
    }
}
"#;
    let (dir, printed) = mapped_run("replay-maps", source, |dir| {
        let mut bytes = vec![b'a'; 65536];
        bytes.extend(b"bcccccccce");
        std::fs::write(dir.join("mapped"), bytes).unwrap();
    });
    assert_eq!(printed, "97 98 101 0\n7\n7\n");
    std::fs::write(dir.join("mapped"), "another").unwrap();
    assert_eq!(replayed_alone(&dir, "maps"), (Some(0), printed, String::new()));
    assert_eq!(std::fs::read(dir.join("mapped")).unwrap(), b"another");
    std::fs::remove_file(dir.join("mapped")).unwrap();
    assert_eq!(replayed_alone(&dir, "maps").0, Some(0));
    // One of a runtime that kept neither the maps nor the locks' answers.
    let calls = dir.join("maps.rec/calls");
    let mut older = std::fs::read(&calls).unwrap();
    older[..8].copy_from_slice(b"TONDORR3");
    std::fs::write(&calls, older).unwrap();
    let (status, _, said) = replayed_alone(&dir, "maps");
    assert_ne!(status, Some(0));
    assert!(said.contains("the file is not a recording of this tondo"), "{said}");
}

/// SQLite asks who has a lock before it opens the index of a WAL, and maps
/// that index: a replay has the answer, and the file, though neither is there.
#[test]
fn a_replay_of_a_database_with_a_wal_is_whole() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let source = r#"import std.console
import std.sql

fn main(): !sql.SqlError {
    let db = sql.open("sqlite:kept.db", connections: 2)?
    _ = db.execute("PRAGMA journal_mode = WAL")?
    _ = db.execute("CREATE TABLE seen (n INTEGER)")?
    for n in 0..20 {
        _ = db.execute("INSERT INTO seen VALUES ({n})")?
    }
    console.println("{db.queryOne[Int]("SELECT sum(n) FROM seen")?}")
    db.close()
}
"#;
    let (dir, printed) = mapped_run("replay-wal", source, |_| {});
    assert_eq!(printed, "190\n");
    std::fs::remove_file(dir.join("kept.db")).unwrap();
    assert_eq!(replayed_alone(&dir, "maps"), (Some(0), printed, String::new()));
    assert!(!dir.join("kept.db").exists());
}

/// What a recording does not keep of a map ends its replay there, saying what:
/// a device, and more of a file than `MAP_KEPT`; a little of that file is kept.
#[test]
fn a_replay_ends_at_a_map_that_its_recording_does_not_keep() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let source = r#"import std.console
import std.os
import std.os.unix

fn maps(): !os.Errno {
    let file = unix.open("PATH", unix.O_RDONLY)?
    let mapping = unsafe { unix.Mapping.of(ref file, LENGTH, unix.PROT_READ, unix.MAP_PRIVATE)? }
    console.println("read {unsafe { mapping.pointer().read() }}")
}

fn main() {
    match maps() {
        ok(_) => {}
        err(error) => console.println("failed: {error}")
    }
}
"#;
    let large = (256u64 << 20) + 1;
    let device = "the program maps a device or shared memory, whose bytes a recording does not keep";
    let bound = "the program maps 268435457 bytes of a file of 268435457, and a recording keeps the bytes of a map of \
                 up to 268435456";
    for (name, path, length, ends) in [
        ("replay-map-device", "/dev/zero", 10, Some(device)),
        ("replay-map-large", "large", large, Some(bound)),
        ("replay-map-little", "large", 10, None),
    ] {
        let (dir, printed) =
            mapped_run(name, &source.replace("PATH", path).replace("LENGTH", &length.to_string()), |dir| {
                // With no block of its own on the disk.
                std::fs::File::create(dir.join("large")).unwrap().set_len(large).unwrap();
            });
        assert_eq!(printed, "read 0\n", "{name}");
        let (status, shown, said) = replayed_alone(&dir, "maps");
        match ends {
            Some(why) => {
                assert!(said.contains(&format!("the replay ends here: {why}")), "{name}: {said}");
                assert_eq!((status, &*shown), (Some(70), ""), "{name}");
            }
            None => assert_eq!((status, shown, said), (Some(0), printed, String::new()), "{name}"),
        }
    }
}

/// Records the program of C and Tondo of `dir`, whose run ends well, in `maps.rec`,
/// and gives what it printed.
fn recorded_with_c(dir: &Path) -> String {
    let mut record = common::command(env!("CARGO_BIN_EXE_tondo"));
    let recorded = record.args(["run", "--record", "maps.rec", "."]).current_dir(dir).output().unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    String::from_utf8(recorded.stdout).unwrap()
}

/// What C does with maps that a program of Tondo does not: a file placed over memory
/// it reserved, which is elsewhere in the replay, `madvise` that lets go of the pages of
/// a map, and memory that processes share.
const MAPS_OF_C: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/mman.h>
#ifdef __linux__
#include <sys/syscall.h>
#endif
#include <unistd.h>

#define PAGE 16384
static int file(void) { return open("mapped", O_RDWR); }

long placed(void) {
    unsigned char *all = mmap(0, 3 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    all[0] = 1;
    all[2 * PAGE] = 2;
    unsigned char *one = mmap(all + PAGE, PAGE, PROT_READ, MAP_PRIVATE | MAP_FIXED, file(), 0);
    return (one == all + PAGE) * 1000000 + all[0] * 100000 + all[2 * PAGE] * 10000 + all[PAGE];
}

long dropped(void) {
    unsigned char *all = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, file(), 0);
    all[1] = 7;
    long gone = madvise(all, PAGE, MADV_DONTNEED);
    // Memory of its own in the same place has zeros after it.
    unsigned char *own = mmap(all, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
    long had = 0;
#ifdef __linux__
    own[0] = 9;
    madvise(own, PAGE, MADV_DONTNEED);
    had = own[0];
    all = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, file(), 0);
    madvise(all, PAGE, MADV_DONTNEED);
    if (madvise(all, PAGE, MADV_FREE) == 0 || errno != EINVAL) return -1;
#else
    all = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, file(), 0);
#endif
    return gone * 1000000 + had * 100000 + all[1] * 1000 + all[0];
}

long private_one(void) {
    unsigned char *all = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, file(), 0);
    all[0] = 1;
    madvise(all, PAGE, MADV_DONTNEED);
    return all[0];
}

// Pages larger than any machine has are refused, in the replay as in the run.
long refused(void) {
#ifdef __linux__
    int huge = MAP_HUGETLB | (int)(40u << 26);
    if (mmap(0, PAGE, PROT_READ, MAP_SHARED | MAP_ANON | huge, -1, 0) != MAP_FAILED) return 0;
#endif
    return 1;
}

// What is where a map was, by a way that no wrapper sees, as the C library's own.
long gone(void) {
#ifdef __linux__
    unsigned char *all = mmap(0, PAGE, PROT_READ, MAP_SHARED, file(), 0);
    munmap(all, PAGE);
    int flags = MAP_PRIVATE | MAP_ANON | MAP_FIXED;
    all = (unsigned char *)syscall(SYS_mmap, all, PAGE, PROT_READ | PROT_WRITE, flags, -1, 0);
    all[0] = 9;
    madvise(all, PAGE, MADV_DONTNEED);
    return all[0];
#else
    return 0;
#endif
}

static unsigned char *shared, *early;

long shares(void) {
    if (!shared) shared = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANON, -1, 0);
    return ++shared[0];
}

__attribute__((constructor)) static void before(void) {
    if (getenv("MAPS_EARLY")) early = mmap(0, PAGE, PROT_READ, MAP_SHARED, file(), 0);
}
"#;

/// A replay has a file where the program placed it, over memory of its own, and what a
/// shared map had though `madvise` let go of its pages, but not what is there after it;
/// it ends at a private map that has its pages gone, whose bytes it would not have.
#[test]
fn a_replay_places_and_keeps_the_maps_of_c() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = r#"import std.console

extern fn placed(): Int64
extern fn dropped(): Int64
extern fn refused(): Int64
extern fn gone(): Int64
extern fn private_one(): Int64
extern fn shares(): Int64

fn main() {
    unsafe {
        console.println("{placed()} {dropped()} {refused()} {gone()} {shares()} {shares()}")
        console.println("{private_one()}")
    }
}
"#;
    let Some(dir) = built_with_c("replay-maps-c", MAPS_OF_C, program, &[]) else { return };
    std::fs::write(dir.join("mapped"), "xy").unwrap();
    let printed = recorded_with_c(&dir);
    let first = "1120120 7120 1 0 1 2\n";
    std::fs::write(dir.join("mapped"), "another").unwrap();
    let (status, shown, said) = replayed_alone(&dir, "maps");
    if cfg!(target_os = "linux") {
        assert_eq!(printed, format!("{first}120\n"));
        assert_eq!((status, &*shown), (Some(70), first), "{said}");
        let why = "the replay ends here: the program lets go with `madvise` of pages that it mapped";
        assert!(said.contains(why), "{said}");
    } else {
        assert!(printed.starts_with(first), "{printed}");
        assert_eq!((status, shown, said), (Some(0), printed, String::new()));
    }
    assert_eq!(std::fs::read(dir.join("mapped")).unwrap(), b"another");
}

/// A run takes no copies for `--last` once it has memory that a copy would share: some
/// that C asks for with no file, and a file that C mapped before `main`.
#[test]
fn a_run_that_shares_memory_takes_no_copies() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console\nimport std.env\nimport std.time\n\nextern fn shares(): Int64\n\nfn main() {\n    \
                   if env.get(\"MAPS_EARLY\") == none {\n        _ = unsafe { shares() }\n    }\n    let started = \
                   time.now()\n    var round = 0\n    for started.elapsed() < time.seconds(1) {\n        round = round + \
                   1\n        if round % 2000 == 0 {\n            time.sleep(time.milliseconds(1))\n        }\n    }\n    \
                   console.println(\"done\")\n}\n";
    let Some(dir) = built_with_c("replay-shares-c", MAPS_OF_C, program, &[]) else { return };
    std::fs::write(dir.join("mapped"), "xy").unwrap();
    for early in [false, true] {
        let mut record = common::command(env!("CARGO_BIN_EXE_tondo"));
        if early {
            record.env("MAPS_EARLY", "1");
        }
        // Time is what is under test: ten times what it keeps, and no copy.
        let run = ["run", "--record", "maps.rec", "--last", "100ms", "."];
        let recorded = record.args(run).current_dir(&dir).output().unwrap();
        let said = String::from_utf8_lossy(&recorded.stderr);
        assert!(recorded.status.success(), "{said}");
        assert!(said.contains("the run is recorded in maps.rec"), "early {early}: {said}");
        assert!(!dir.join("maps.rec/held").exists(), "early {early}");
    }
}

/// A child that C forks and that ends as a program does leaves the recording to its
/// parent, whose replay is whole, and what the run took of the processor.
#[test]
fn a_child_of_c_that_exits_leaves_the_recording_alone() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let code = r#"#include <signal.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

long forks(void) {
    int status;
    pid_t child = fork();
    if (child == 0) exit(7);
    waitpid(child, &status, 0);
    if (getenv("KILLED")) kill(getpid(), SIGKILL);
    return WEXITSTATUS(status);
}
"#;
    let program = r#"import std.console

extern fn forks(): Int64

fn main() {
    console.println("before")
    console.println("{unsafe { forks() }}")
}
"#;
    let Some(dir) = built_with_c("replay-child-exits", code, program, &[]) else { return };
    let printed = recorded_with_c(&dir);
    assert_eq!(printed, "before\n7\n");
    assert_eq!(replayed_alone(&dir, "maps"), (Some(0), printed, String::new()));
    // Nor does it write the end of a run that is killed, which has none.
    let mut killed = common::command(env!("CARGO_BIN_EXE_tondo"));
    let run = ["run", "--record", "killed", "--last", "1h", "."];
    let killed = killed.args(run).env("KILLED", "1").current_dir(&dir).output().unwrap();
    assert_eq!(killed.status.code(), Some(137), "{}", String::from_utf8_lossy(&killed.stderr));
    assert_eq!(std::fs::read(dir.join("killed/busy")).unwrap(), b"");
}

/// Two threads of C that call the program in whichever order they get to
/// it, with what each sees of the other in what it prints.
const RACING: &str = r#"import std.console
import std.ffi
import std.sync

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

extern fn pthread_join(thread: UInt64, result: Pointer[Pointer[ffi.Void]?]?): ffi.CInt

unsafe fn worker(argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    let order = ffi.fromContext[sync.Mutex[Array[Int]]](argument?)
    for _ in 0..50 {
        let next = order.update((seen) {
            seen.push(seen.length())
            seen.length()
        })
        _ = next
    }
    none
}

fn main() {
    let order = sync.Mutex(Array[Int]())
    unsafe {
        let context = ffi.context(order)
        let first = ffi.allocate[UInt64]()
        let second = ffi.allocate[UInt64]()
        _ = pthread_create(first, none, worker, context)
        _ = pthread_create(second, none, worker, context)
        _ = pthread_join(first.read(), none)
        _ = pthread_join(second.read(), none)
        ffi.freeContext[sync.Mutex[Array[Int]]](context)
        ffi.free(first)
        ffi.free(second)
    }
    console.println("{order.get().length()}")
}
"#;

/// A replay runs the threads of C again and holds their calls to the
/// order the recording has, and `back` goes on working there.
#[test]
fn a_replay_holds_the_threads_of_c_to_their_order() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-racing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("racing.to"), RACING).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "racing.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&recorded.stdout).into_owned();
    assert!(recorded.status.success(), "{stdout}{}", String::from_utf8_lossy(&recorded.stderr));
    assert_eq!(stdout, "100\n");
    let run: Value = serde_json::from_slice(&std::fs::read(dir.join("run/run.json")).unwrap()).unwrap();
    for _ in 0..3 {
        // A replay that hung would hold the tests for hours.
        let replayed = common::command(dir.join("run/program"))
            .env("TONDO_RT_REPLAY", dir.join("run/calls"))
            .env("TONDO_RT_SCHEDULE", run["seed"].as_str().unwrap())
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let replayed = common::ended(replayed, "the replay");
        let said = String::from_utf8_lossy(&replayed.stderr).into_owned();
        assert_eq!(String::from_utf8_lossy(&replayed.stdout), stdout, "{said}");
        assert!(replayed.status.success(), "{said}");
    }
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // A search to the end goes past the tasks of those calls, whose stacks go
    // with them.
    let script = "break racing.to:21\ncontinue\ncontinue\nprint next\nback\nprint next\nfirst next > 40\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    assert!(output.contains("racing.to:21"), "{output}");
    assert!(output.contains("next: Int = 2"), "{output}");
    assert!(output.contains("(1 line back)"), "{output}");
    assert!(output.matches("stopped at").count() >= 3, "{output}");
    assert!(output.contains("the first time `next > 40` holds"), "{output}");
}

/// Two recorded runs of a program, one that went wrong: where they part,
/// each task by itself, what differs there, and where that came from.
#[test]
fn debugger_compares_two_recorded_runs() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-compare");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A clock differs in every run, and decides nothing.
    let program = "import std.console\nimport std.random\nimport std.time\n\nfn total(): Int {\n    var dice = random.Random()\n    \
                   let rate = dice.int(1..=4)\n    rate * 6\n}\n\nfn main() {\n    let began = time.utcNow()\n    let sum = total()\n    if sum > 12 {\n        \
                   panic(\"over budget\")\n    }\n    console.println(\"fine {began}\")\n}\n";
    std::fs::write(dir.join("flaky.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    // A run of each kind: one in two is, and the seed of each run differs.
    let (mut good, mut bad) = (None, None);
    for run in 0..200 {
        let name = format!("run{run}");
        let ran =
            common::command(tondo).args(["run", "--record", &name, "flaky.to"]).current_dir(&dir).output().unwrap();
        match ran.status.success() {
            true => good = good.or(Some(name)),
            false => bad = bad.or(Some(name)),
        }
        if good.is_some() && bad.is_some() {
            break;
        }
    }
    let (good, bad) = (good.unwrap(), bad.unwrap());
    let compared = |first: &str, second: &str| {
        let args = ["debug", "--compare", first, second, "--json"];
        let output = common::command(tondo).args(args).current_dir(&dir).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let parted = compared(&good, &bad);
    if parted["parted"] != true {
        // What each replay does, when they seem the same.
        for run in [&good, &bad] {
            let mut debugger = common::command(tondo)
                .args(["debug", "--replay", run])
                .current_dir(&dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let commands = "continue\nstack\nquit\n";
            std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
            eprintln!("{run}: {:?}", debugger.wait_with_output().unwrap());
        }
    }
    assert_eq!(parted["parted"], true, "{parted}");
    assert_eq!(parted["after"], "flaky.to:14 in main", "{parted}");
    assert_eq!(parted["first"]["at"], "flaky.to:17 in main", "{parted}");
    assert_eq!(parted["second"]["at"], "flaky.to:15 in main", "{parted}");
    let read: Vec<&Value> = parted["bindings"].as_array().unwrap().iter().filter(|b| b["read"] == true).collect();
    assert_eq!(read.len(), 1, "{parted}");
    assert_eq!(read[0]["name"], "sum", "{parted}");
    assert!(parted["bindings"].to_string().contains("began"), "{parted}");
    // Of what made it, only what differs: the die, and what threw it.
    assert_eq!(parted["origins"].as_array().unwrap().len(), 1, "{parted}");
    assert_eq!(parted["origins"][0]["causes"][0]["name"], "rate", "{parted}");
    assert_eq!(parted["origins"][0]["causes"][0]["at"], "flaky.to:7 in total", "{parted}");
    // The recordings keep what it reads, wherever it runs.
    let elsewhere = common::command(tondo)
        .args(["debug", "--compare", &good, &bad].map(|arg| match arg.starts_with('-') || arg == "debug" {
            true => arg.to_string(),
            false => dir.join(arg).display().to_string(),
        }))
        .args(["--json"])
        .current_dir("/")
        .output()
        .unwrap();
    let elsewhere: Value = serde_json::from_slice(&elsewhere.stdout).unwrap();
    assert_eq!(elsewhere["origins"][0]["causes"][0]["name"], "rate", "{elsewhere}");
    assert_eq!(compared(&good, &good)["parted"], false);
    // Another build's lines are not these.
    let mut other = std::fs::read(dir.join(&good).join("program")).unwrap();
    other.push(0);
    std::fs::create_dir_all(dir.join("other")).unwrap();
    std::fs::write(dir.join("other/program"), other).unwrap();
    let refused =
        common::command(tondo).args(["debug", "--compare", &good, "other"]).current_dir(&dir).output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains("different builds"));
}

/// A recording of a crash is what a search is for: the replay crashes where
/// the run did, and says what it followed all the same.
#[test]
fn a_replay_searches_the_recording_of_a_crash() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-crash");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Far past an allocation, memory may be mapped.
    let program = "fn main() {\n    // Address 8 is in the first page, which no process maps.\n    let nowhere: UInt64 = 8\n    \
                   var total = 0\n    for i in 0..5 {\n        total += i\n    }\n    unsafe {\n        \
                   nowhere.toPointer[Int]().write(total)\n    }\n}\n";
    std::fs::write(dir.join("crash.to"), program).unwrap();
    let run = |command: &str| common::command("sh").args(["-c", command]).current_dir(&dir).output().unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let recorded = run(&format!("{tondo} run --record rec crash.to"));
    assert!(!recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let replayed = run(&format!(
        "printf 'break crash.to:6\\ncontinue\\nfirst total > 3\\nlast total > 3\\n' | {tondo} debug --replay rec"
    ));
    let output = String::from_utf8_lossy(&replayed.stdout).into_owned();
    assert!(output.contains("the first time `total > 3` holds"), "{output}");
    assert!(output.contains("the last time `total > 3` holds"), "{output}");
}

/// lldb stops a debug build at a line of its DWARF, on Linux and macOS,
/// and the `tondo` command that `tondo dump plugin lldb` writes shows the
/// bindings of the frame it shows.
#[test]
fn lldb_stops_at_a_line_and_shows_the_bindings() {
    if common::command("lldb").arg("--version").output().is_err() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-lldb");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn square(n: Int): Int {\n    let result = n * n\n    result\n}\n\nfn main() {\n    \
                   _ = square(3)\n    _ = square(4)\n}\n";
    std::fs::write(dir.join("app.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let status =
        common::command(tondo).args(["build", "app.to", "--debug", "--output", "app"]).current_dir(&dir).status();
    assert!(status.unwrap().success());
    let plugin = common::command(tondo).args(["dump", "plugin", "lldb"]).env("XDG_CACHE_HOME", &dir).output().unwrap();
    let load = String::from_utf8_lossy(&plugin.stdout).trim().to_string();
    // Nothing of the program's values stays in the temporary directory.
    let temporary = dir.join("temporary");
    std::fs::create_dir(&temporary).unwrap();
    let ran = common::command("lldb")
        .env("TMPDIR", &temporary)
        .args(["--batch", "-o", &load, "-o", "breakpoint set --file app.to --line 2", "-o", "run", "-o", "bt"])
        .args(["-o", "tondo locals", "-o", "up", "-o", "tondo print 3 * 2", "-o", "tondo task 1", "--", "./app"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&ran.stdout).into_owned() + &String::from_utf8_lossy(&ran.stderr);
    // macOS lets no session without a person debug, as one over SSH.
    if shown.contains("cannot get permission to debug") {
        return;
    }
    // Nor does an emulator let lldb trace a process.
    if shown.trim().is_empty() {
        return;
    }
    assert!(shown.contains("square at app.to:2"), "{shown}");
    assert!(shown.contains("main at app.to:7"), "{shown}");
    assert!(shown.contains("n: Int = 3"), "{shown}");
    assert!(shown.contains("3 * 2 = 6"), "{shown}");
    // The frame above is at its call, and not at the line after it.
    assert!(shown.contains("task 1 (main) runs at app.to:7 in main"), "{shown}");
    let left = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let left: Vec<_> = left.filter(|name| name.contains("lldb-")).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A program that watches files and profiles itself, whose watch and
/// samples come from threads and signals of the runtime.
const OBSERVED: &str = r#"import std.console
import std.fs
import std.path
import std.profile
import std.time

fn spin(): Int {
    var total = 0
    for i in 0..3000000 {
        total += i % 7
    }
    total
}

fn main() {
    profile.startMemory(every: 1)
    let dir = fs.realPath(fs.createTemporaryDirectory()?)?
    let changes = fs.watch([dir], settle: time.milliseconds(100))?
    fs.writeText(path.join(dir, "a.txt"), "a")?
    for change in changes.receive(timeout: time.seconds(10)) ?? [] {
        console.println("{change.path.removePrefix(dir)} {change.kind}")
    }
    let cpu = profile.startCpu()
    let total = spin()
    let taken = cpu.stop()
    console.println("{total} {taken.folded().contains("spin")} {taken.folded().split("\n").length()}")
    console.println(profile.memory().folded())
}
"#;

/// A replay gives the program what a watch and the profiler gave it in
/// the recorded run, without watching or sampling: the memory profile too,
/// whose allocations and addresses were the recorded run's.
#[test]
fn a_replay_gives_watches_and_profiles_back() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-watched");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("watched.to"), OBSERVED).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "watched.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&recorded.stdout).into_owned();
    assert!(recorded.status.success(), "{stdout}{}", String::from_utf8_lossy(&recorded.stderr));
    assert!(stdout.contains("/a.txt Created") && stdout.contains(" true "), "{stdout}");
    let run: Value = serde_json::from_slice(&std::fs::read(dir.join("run/run.json")).unwrap()).unwrap();
    let replayed = common::command(dir.join("run/program"))
        .env("TONDO_RT_REPLAY", dir.join("run/calls"))
        .env("TONDO_RT_SCHEDULE", run["seed"].as_str().unwrap())
        .current_dir(&dir)
        .output()
        .unwrap();
    let again = String::from_utf8_lossy(&replayed.stdout).into_owned();
    assert_eq!(again, stdout, "{}", String::from_utf8_lossy(&replayed.stderr));
}

/// A child of a recorded run that is a debug build of Tondo records its
/// own run, which a replay of its parent names, to replay it too.
#[test]
fn a_replay_names_the_recordings_of_children() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-children");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let child =
        "import std.console\nimport std.env\n\nfn main() {\n    console.println(\"child got {env.args()}\")\n}\n";
    std::fs::write(dir.join("child.to"), child).unwrap();
    let parent = "import std.console\nimport std.process\n\nfn main() {\n    let out = process.command(\"./child\", \"hi\").output()?\n    console.println(\"parent read {out.text()?}\")\n}\n";
    std::fs::write(dir.join("parent.to"), parent).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "child.to", "--output", "child", "--debug"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "parent.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&recorded.stdout).into_owned();
    assert!(stdout.contains("parent read child got [hi]"), "{stdout}");
    let mut replay = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(replay.stdin.as_mut().unwrap(), b"follow\ncontinue\n").unwrap();
    drop(replay.stdin.take());
    let output = String::from_utf8_lossy(&replay.wait_with_output().unwrap().stdout).into_owned();
    let recording = output.split("`tondo debug --replay ").nth(1).and_then(|r| r.split('`').next());
    let recording = recording.unwrap_or_else(|| panic!("{output}"));
    assert!(Path::new(recording).join("sources").is_dir(), "{recording}");
    // Each holds its run's environment, which only the user reads.
    for made in [&dir.join("run"), Path::new(recording)] {
        let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(made).unwrap());
        assert_eq!(mode & 0o777, 0o700, "{}: {mode:o}", made.display());
    }
    let mut replay = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", recording])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(replay.stdin.as_mut().unwrap(), b"break child.to:5\ncontinue\nlocals\ncontinue\n")
        .unwrap();
    drop(replay.stdin.take());
    let output = String::from_utf8_lossy(&replay.wait_with_output().unwrap().stdout).into_owned();
    assert!(output.contains("child.to:5") && output.contains("child got [hi]"), "{output}");
}

/// A program that `tondo` built may take over ten seconds to start, as one on
/// a busy machine does, here in a constructor of C's: the debugger waits for
/// it.
#[test]
fn a_debugger_waits_for_a_program_slow_to_start() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    // Time is what is under test: more than the ten seconds that a program
    // that may not be Tondo's has.
    let code = "#include <unistd.h>\n\n__attribute__((constructor)) static void starts(void) {\n    \
        sleep(12);\n}\n\nlong one(void) {\n    return 1;\n}\n";
    let program = "import std.console\n\nextern fn one(): Int\n\nfn main() {\n    \
        console.println(\"{unsafe { one() }}\")\n}\n";
    let Some(dir) = built_with_c("slow-start", code, program, &["--debug"]) else { return };
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"));
    debugger.args(["debug", "."]).current_dir(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut debugger = debugger.spawn().unwrap();
    debugger.stdin.take().unwrap().write_all(b"continue\n").unwrap();
    let said = common::ended(debugger, "tondo debug");
    let (shown, errors) = (String::from_utf8_lossy(&said.stdout), String::from_utf8_lossy(&said.stderr));
    assert!(said.status.success() && shown.contains("the program ended"), "{}: {shown}{errors}", said.status);
}

/// Records `source` with `tondo run --record`, as `name` in `dir`, and gives
/// the recording, its `tondo` and the pid of the program, which said that it is
/// where `act` finds it: a line of its error output, `ready`.
fn recording_ready(
    dir: &Path,
    name: &str,
    source: &str,
    dumps: &str,
) -> (Started, BufReader<std::process::ChildStderr>, i32) {
    std::fs::write(dir.join(format!("{name}.to")), source).unwrap();
    recording_of(dir, name, &format!("{name}.to"), dumps, Stdio::piped())
}

/// `recording_ready` of the program or the package at `path`, which prints to
/// `printed`.
fn recording_of(
    dir: &Path,
    name: &str,
    path: &str,
    dumps: &str,
    printed: Stdio,
) -> (Started, BufReader<std::process::ChildStderr>, i32) {
    let mut tondo = Started::new(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", "--record", &format!("{name}.rec"), path])
            .current_dir(dir)
            .env("TONDO_DUMP", dumps)
            .stdin(Stdio::piped())
            .stdout(printed)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut errors = BufReader::new(tondo.stderr.take().unwrap());
    let mut said = String::new();
    while said != "ready\n" {
        said.clear();
        assert!(errors.read_line(&mut said).unwrap() > 0, "{name} ended before it was ready");
    }
    let program = children(tondo.id());
    assert_eq!(program.len(), 1, "{name}: {program:?}");
    (tondo, errors, program[0])
}

/// The recording of `name` run again with no debugger: its status and what it
/// prints. One that would go on for good fails here.
fn replayed_alone(dir: &Path, name: &str) -> (Option<i32>, String, String) {
    let recording = dir.join(format!("{name}.rec"));
    let run: Value = serde_json::from_slice(&std::fs::read(recording.join("run.json")).unwrap()).unwrap();
    let replay = common::command(recording.join("program"))
        .env("TONDO_RT_REPLAY", recording.join("calls"))
        .env("TONDO_RT_SCHEDULE", run["seed"].as_str().unwrap())
        .env("TONDO_DUMP", "off")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ended = common::ended(replay, &format!("the replay of {name}"));
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (ended.status.code(), text(&ended.stdout), text(&ended.stderr))
}

/// A recorded run ends on a signal wherever its one thread is, which takes
/// the signals at its turns: at once on a second one (language 20.10), and on
/// a first one that no turn takes, or whose cleanups do not end, once these had
/// their time. Its replay, which no signal reaches, ends there too, with the
/// same status and output, though the program asks for nothing there.
#[test]
fn a_recorded_run_that_a_signal_ends_replays_to_that_end() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-signals");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let start = "    console.println(\"printed\")\n    console.eprintln(\"ready\")\n";
    let computes = "    var turns = 0\n    for {\n        turns = (turns + 1) % 1000003\n    }\n";
    let main = |body: &str| format!("import std.console\n\nfn main() {{\n{body}}}\n");
    let programs = [
        // Held in a read, and in a task that computes.
        (
            "reads",
            main(&format!("{start}    let line = console.readLine() ?? \"nothing\"\n    console.println(line)\n")),
            2,
        ),
        ("computes", main(&format!("{start}{computes}")), 2),
        // A channel nobody can read any more takes no signal.
        (
            "unheard",
            main(&format!("    listens()\n{start}{computes}"))
                + "\nfn listens() {\n    let signals = process.signals(process.Signal.Interrupt)\n    _ = signals\n}\n",
            2,
        ),
        // One signal: not taken, in a computation and in a query of SQLite,
        // where the program passes no line; and taken, by a cleanup that
        // never ends. The query is a cleanup too: elsewhere a signal that
        // comes before it ends the program there, and its replay by itself.
        ("untaken", main(&format!("{start}{computes}")), 1),
        (
            "queries",
            main(&format!(
                "    let db = sql.open(\"sqlite::memory:\")?\n    defer {{\n        _ = db.queryOne[Int](\n            \
                 \"WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM seq) SELECT count(*) FROM seq\",\n        \
                 )\n    }}\n{start}"
            )),
            1,
        ),
        (
            "cleans",
            main(&format!(
                "    defer {{\n    {}    }}\n{start}    time.sleep(time.hours(1))\n",
                computes.replace("\n    ", "\n        ")
            )),
            1,
        ),
    ];
    for (name, source, signals) in &programs {
        let imports = [("process.", "std.process"), ("sql.", "std.sql"), ("time.", "std.time")];
        let used = imports.iter().filter(|(of, _)| source.contains(of)).map(|(_, module)| format!("import {module}\n"));
        let source =
            source.replace("import std.console\n", &format!("import std.console\n{}", used.collect::<String>()));
        let (tondo, mut errors, program) = recording_ready(&dir, name, &source, "off");
        let (signal, status) = if *signals == 2 { (libc::SIGINT, 130) } else { (libc::SIGTERM, 143) };
        match signals {
            2 => interrupts_twice(program),
            _ => assert_eq!(unsafe { libc::kill(program, signal) }, 0),
        }
        let ran = common::ended(tondo.take(), &format!("tondo run --record of {name}"));
        let mut told = String::new();
        errors.read_to_string(&mut told).unwrap();
        let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
        assert_eq!(ran.status.code(), Some(status), "{name}: {printed}{told}");
        // A second signal ends it as it is, and what it kept to print is lost
        // in the run and in its replay.
        assert!(*signals == 2 || printed == "printed\n", "{name}: {printed}{told}");
        let (again, shown, said) = replayed_alone(&dir, name);
        assert_eq!((again, &shown), (Some(status), &printed), "the replay of {name}: {said}");
        assert!(!said.contains("the replay ends here"), "{name}: {said}");
    }
    // A debugger stops there, and says how it ended.
    let (shown, said) = with_dumps_in(&dir, Some("off"), &["debug", "--replay", "computes.rec"]);
    assert!(format!("{shown}{said}").contains("ended the recorded run here, with exit status 130"), "{shown}{said}");
    // In a query it has no place in the program to stop at, and it says so.
    let (shown, said) = with_dumps_in(&dir, Some("off"), &["debug", "--replay", "queries.rec"]);
    assert!(format!("{shown}{said}").contains("ended the recorded run here, with exit status 143"), "{shown}{said}");
}

/// A recording of a program that `exec` made another has its calls until then,
/// and its replay ends there and starts nothing: neither that one, nor one that
/// was not there in the run and is now. A run killed after an `exec` that failed
/// did not become another.
#[test]
fn a_replay_ends_where_the_program_became_another() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-exec");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = |line: &str, last: &str| {
        format!(
            "import std.console\nimport std.process\n\nfn main() {{\n    let line = {line}\n    \
             match process.command(\"./later\").exec() {{\n        err(error) => console.println(\"{{line}}: \
             {{error}}\")\n    }}\n{last}}}\n"
        )
    };
    let becomes = "    _ = process.command(\"sh\", \"-c\", \"echo the other; exit 3\").exec()\n";
    std::fs::write(dir.join("becomes.to"), program("console.readLine() ?? \"none\"", becomes)).unwrap();
    let mut run = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "becomes.rec", "becomes.to"])
        .current_dir(&dir)
        .env("TONDO_DUMP", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut run.stdin.take().unwrap(), b"ada\n").unwrap();
    let run = run.wait_with_output().unwrap();
    let printed = String::from_utf8(run.stdout).unwrap();
    assert_eq!(run.status.code(), Some(3));
    let own = printed.strip_suffix("the other\n").expect(&printed);
    assert!(own.starts_with("ada: "), "{printed}");

    let waits = "    console.eprintln(\"ready\")\n    _ = console.readLine()\n";
    let (mut tondo, _errors, program) = recording_ready(&dir, "killed", &program("\"eve\"", waits), "off");
    unsafe { libc::kill(program, libc::SIGKILL) };
    tondo.wait().unwrap();

    // Now it is there, and a replay that made the call would become it.
    std::fs::write(dir.join("later"), "#!/bin/sh\necho later >> ran\n").unwrap();
    std::fs::set_permissions(dir.join("later"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(replayed_alone(&dir, "becomes"), (Some(0), own.to_string(), String::new()));
    let debugged = |name: &str| {
        let (shown, said) = with_dumps_in(&dir, Some("off"), &["debug", "--replay", name]);
        format!("{shown}{said}")
    };
    let told = debugged("becomes.rec");
    assert!(told.contains("the recorded program became another here, with `exec`") && told.contains(own), "{told}");
    let told = debugged("killed.rec");
    assert!(told.contains("the replay ends here: ") && !told.contains("became another"), "{told}");

    // Back before the one that failed, a copy of the replay goes on from there.
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"));
    debugger.args(["debug", "--replay", "becomes.rec"]).current_dir(&dir).env("TONDO_DUMP", "off");
    let mut debugger = debugger.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let asked = b"break becomes.to:9\ncontinue\nback 2\ncontinue\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), asked).unwrap();
    let told = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(told.matches("stopped at becomes.to:9 in main (breakpoint 1)").count(), 2, "{told}");
    assert!(!dir.join("ran").exists(), "a replay started the program: {told}");
}

/// A static C library's own calls go to the wrappers too: its `execvp` calls `execve`,
/// and so does the child of its `posix_spawn`, which has the program's memory.
#[test]
fn a_static_program_records_its_children_and_its_exec() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-static");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console
import std.process

fn main() {
    for name in [\"/bin/echo\", \"./none\", \"echo\"] {
        match process.command(name, \"a child\").output() {
            ok(_) => console.println(\"{name} ran\")
            err(_) => console.println(\"{name} did not\")
        }
    }
    _ = process.command(\"./none\").exec()
    _ = process.command(\"/bin/echo\", \"the other\").exec()
}
";
    std::fs::write(dir.join("solid.to"), program).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "--static", "--debug", "solid.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = |mode: &str| {
        let mut solid = common::command(dir.join("solid"));
        solid.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off").current_dir(&dir);
        let solid = solid.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let ended = common::ended(solid, mode);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ended.status.code(), text(&ended.stdout), text(&ended.stderr))
    };
    let own = "/bin/echo ran\n./none did not\necho ran\n".to_string();
    assert_eq!(ran("TONDO_RT_RECORD"), (Some(0), format!("{own}the other\n"), String::new()));
    assert_eq!(ran("TONDO_RT_REPLAY"), (Some(0), own, String::new()));
}

/// C of the program that starts another with `vfork`, whose child has the program's
/// memory and calls `close`, `dup2`, `write` and `execvp` there: the recording has
/// none of them, no lock of its stays taken, and the replay starts nobody. A child of
/// `clone` with that memory, as a static C library's `posix_spawn` makes, leaves the lock
/// alone too. An `execv` and an `execve` that failed fail in the replay, where they
/// would not, and one that did not ends it, with none of C's handlers for the end.
/// The C is compiled as Ubuntu's compiler does by itself, where its `read` is glibc's
/// `__read_chk`.
#[test]
fn a_replay_starts_no_child_of_vfork() {
    const CODE: &str = "#undef _FORTIFY_SOURCE
#define _FORTIFY_SOURCE 2
#define _GNU_SOURCE
#include <fcntl.h>
#ifdef __linux__
#include <sched.h>
#endif
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static char *environment[] = {0};

static void bye(void) { write(1, \"bye\\n\", 4); }

static int spawned(void *none) {
    char *arguments[] = {\"sh\", \"-c\", \"exit 5\", 0};
    execve(\"/bin/sh\", arguments, environment);
    return 98;
}

static int shares_memory(void) {
#ifdef __linux__
    static _Alignas(16) char stack[65536];
    int status = 0;
    pid_t child = clone(spawned, stack + sizeof stack, CLONE_VM | CLONE_VFORK | SIGCHLD, 0);
    waitpid(child, &status, 0);
    return WEXITSTATUS(status) == 5;
#else
    return 1;
#endif
}

// `sh`, as an `echo` that is one program with others looks at the name it was started
// by, which a descriptor does not give.
void becomes(void) {
    char *arguments[] = {\"sh\", \"-c\", \"echo the other\", 0};
#ifdef __linux__
    fexecve(open(\"/bin/sh\", O_RDONLY), arguments, environment);
#else
    execve(\"/bin/sh\", arguments, environment);
#endif
}

long runs(void) {
    atexit(bye);
    char *later[] = {\"later\", 0};
    if (execv(\"./later\", later) != -1 || execve(\"./later\", later, environment) != -1) return -2;
    if (!shares_memory()) return -3;
    char *arguments[] = {\"sh\", \"-c\", \"echo started >> started; echo from sh; exit 7\", 0};
    int out[2];
    if (pipe(out)) return -1;
    pid_t child = vfork();
    if (child == 0) {
        dup2(out[1], 1);
        close(out[0]);
        close(out[1]);
        write(1, \"from C, \", 8);
        execvp(\"sh\", arguments);
        _exit(99);
    }
    close(out[1]);
    char said[64] = {0};
    size_t length = 0;
    ssize_t came;
    while ((came = read(out[0], said + length, sizeof said - 1 - length)) > 0) length += came;
    int status = 0;
    waitpid(child, &status, 0);
    return WEXITSTATUS(status) * 100 + (strcmp(said, \"from C, from sh\\n\") ? 1 : 0);
}
";
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console

extern fn runs(): Int
extern fn becomes()

fn main() {
    let gave = unsafe { runs() }
    console.println(\"gave {gave}\")
    unsafe { becomes() }
}
";
    let Some(dir) = built_with_c("replay-vfork", CODE, program, &["--debug"]) else { return };
    let ran = |mode: &str| {
        let mut app = common::command(dir.join("app"));
        app.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off").current_dir(&dir);
        let app = app.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let ended = common::ended(app, mode);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ended.status.code(), text(&ended.stdout), text(&ended.stderr))
    };
    assert_eq!(ran("TONDO_RT_RECORD"), (Some(0), "gave 700\nthe other\n".into(), String::new()));
    std::fs::write(dir.join("later"), "#!/bin/sh\necho later\n").unwrap();
    std::fs::set_permissions(dir.join("later"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(ran("TONDO_RT_REPLAY"), (Some(0), "gave 700\n".into(), String::new()));
    assert_eq!(std::fs::read_to_string(dir.join("started")).unwrap(), "started\n");
}

/// Each call of C that a recording takes and glibc has by a second name, which its
/// headers give it with `_FORTIFY_SOURCE` to check the room of its buffer: the replay,
/// in a directory with none of the files, gives what the run gave. One that asks for
/// more than its buffer has ends the program as glibc does, in both. With them, the
/// names that a file's offset of 64 bits gives a call in glibc.
#[test]
fn a_replay_gives_what_the_checked_calls_of_c_gave() {
    use std::os::unix::process::ExitStatusExt;
    const CODE: &str = r#"#undef _FORTIFY_SOURCE
#define _FORTIFY_SOURCE 2
#define _GNU_SOURCE
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/statvfs.h>
#include <sys/uio.h>
#include <unistd.h>

static char text[4 * PATH_MAX];
static size_t length;

static void says(const char *name, long gave, const char *bytes, size_t count) {
    length += snprintf(text + length, sizeof text - length, "%s %ld %.*s\n", name, gave, (int)count, bytes);
}

static void said(const char *name, long gave, const char *bytes) { says(name, gave, bytes, gave > 0 ? gave : 0); }

// Whether this is the call to pass its buffer, which the compiler does not know.
__attribute__((noinline)) static int over(const char *name) {
    const char *asked = getenv("OVER");
    return asked && !strcmp(asked, name);
}

static int flags(const char *name) { return over(name) ? O_RDWR | O_CREAT : O_RDONLY; }

void calls(void) {
    char buffer[6], path[PATH_MAX], small[8];
    int file = open("kept", flags("open"));
    said("read", read(file, buffer, sizeof buffer + over("read")), buffer);
    said("pread", pread(file, buffer, sizeof buffer + over("pread"), 6), buffer);
    int at = openat(AT_FDCWD, "kept", flags("openat"));
    says("open", file >= 0 && at >= 0, "", 0);
#ifdef __GLIBC__
    said("pread64", pread64(file, buffer, sizeof buffer + over("pread64"), 12), buffer);
    int wide = open64("kept", flags("open64")), wide_at = openat64(AT_FDCWD, "kept", flags("openat64"));
    says("open64", wide >= 0 && wide_at >= 0, "", 0);
    struct iovec part = {buffer, 5};
    said("preadv64", preadv64(file, &part, 1, 0), buffer);
    says("pwritev64", pwritev64(open64("made", O_RDWR | O_CREAT, 0600), &part, 1, 0), "", 0);
    struct statvfs64 system = {0};
    int asked = statvfs64("kept", &system);
    says("statvfs64", asked, system.f_bsize > 0 ? "has blocks" : "", 10);
#endif
    int pair[2] = {-1, -1};
    says("socketpair", socketpair(AF_UNIX, SOCK_STREAM, 0, pair), "", 0);
    write(pair[1], "onetwo", 6);
    struct pollfd waits[1] = {{pair[0], POLLIN, 0}};
    int ready = poll(waits, 1 + over("poll"), 0);
    says("poll", ready, waits[0].revents & POLLIN ? "in" : "none", 4);
    said("recv", recv(pair[0], buffer, 3 + 4 * over("recv"), 0), buffer);
    said("recvfrom", recvfrom(pair[0], buffer, 3 + 4 * over("recvfrom"), 0, 0, 0), buffer);
    said("readlink", readlink("link", path, sizeof path + over("readlink")), path);
    said("readlinkat", readlinkat(AT_FDCWD, "link", path, sizeof path + over("readlinkat")), path);
    says("getcwd", getcwd(path, sizeof path + over("getcwd")) != 0, path, sizeof path);
    says("realpath", (over("realpath") ? realpath("link", small) : realpath("link", path)) != 0, path, sizeof path);
    path[0] = 0;
    says("gethostname", gethostname(path, 256 + PATH_MAX * over("gethostname")), path, sizeof path);
    write(1, text, length);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn calls()\n\nfn main() {\n    unsafe { calls() }\n}\n";
    let Some(dir) = built_with_c("replay-checked", CODE, program, &["--debug"]) else { return };
    let glibc = cfg!(all(target_os = "linux", target_env = "gnu"));
    let part = std::fs::read(dir.join("part.o")).unwrap();
    let names = [
        "read",
        "pread",
        "pread64",
        "recv",
        "recvfrom",
        "poll",
        "readlink",
        "readlinkat",
        "getcwd",
        "realpath",
        "gethostname",
    ];
    let opens = ["open", "open64", "openat", "openat64"];
    if glibc {
        let checked = names.iter().map(|name| format!("\0__{name}_chk\0"));
        for name in checked.chain(opens.iter().map(|name| format!("\0__{name}_2\0"))) {
            let called = part.windows(name.len()).any(|at| at == name.as_bytes());
            assert!(called, "the C does not call {}", name.trim_matches('\0'));
        }
    }
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(dir.join("kept"), "first second third").unwrap();
    std::os::unix::fs::symlink("kept", dir.join("link")).unwrap();
    let ran = |mode: &str, from: &Path, over: &str| {
        let mut app = common::command(dir.join("app"));
        app.env(mode, dir.join("calls")).env("OVER", over).env("TONDO_DUMP", "off").current_dir(from);
        let app = app.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let ended = common::ended(app, mode);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ended.status, text(&ended.stdout), text(&ended.stderr))
    };
    let run = ran("TONDO_RT_RECORD", &dir, "");
    assert!(run.0.success(), "{run:?}");
    let lines = [
        "read 6 first ",
        "pread 6 second",
        "open 1 ",
        "poll 1 in",
        "recv 3 one",
        "recvfrom 3 two",
        "readlink 4 kept",
        "readlinkat 4 kept",
        "getcwd 1 /",
        "realpath 1 /",
        "gethostname 0 ",
    ];
    let only_glibc = ["pread64 6  third", "open64 1 ", "preadv64 5 first", "pwritev64 5 ", "statvfs64 0 has blocks"];
    for line in lines.iter().chain(only_glibc.iter().filter(|_| glibc)) {
        assert!(run.1.lines().any(|said| said.starts_with(line)), "{line}: {run:?}");
    }
    assert_eq!(ran("TONDO_RT_REPLAY", &elsewhere, ""), run);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "the replay wrote a file");
    if !glibc {
        return;
    }
    for name in names.iter().chain(&opens) {
        let why = match opens.contains(name) {
            true => format!("invalid {name} call: O_CREAT or O_TMPFILE without mode"),
            false => "buffer overflow detected".into(),
        };
        for (mode, from) in [("TONDO_RT_RECORD", &dir), ("TONDO_RT_REPLAY", &elsewhere)] {
            let (status, stdout, stderr) = ran(mode, from, name);
            assert_eq!(status.signal(), Some(libc::SIGABRT), "{name}, {mode}: {stdout}{stderr}");
            assert!(stderr.contains(&why), "{name}, {mode}: {stderr}");
        }
    }
}

/// The program `built_with_c` made in `dir`, recorded or replayed by `mode` in the
/// directory `at`: its status, output and error output.
fn ran_in(dir: &Path, mode: &str, at: &Path, variables: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut app = common::command(dir.join("app"));
    app.env(mode, dir.join("calls")).env("TONDO_DUMP", "off").envs(variables.iter().copied()).current_dir(at);
    let app = app.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let ended = common::ended(app, &format!("{mode} with {variables:?}"));
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (ended.status.code(), text(&ended.stdout), text(&ended.stderr))
}

/// Whether a replay ended at C's call of `name`, which it names as the program
/// does where the C compiler writes the one that checks what it is given, or by the one of
/// files with 64-bit offsets.
fn ends_at_a_call(said: &str, name: &str, from: &str) -> bool {
    [name.to_string(), format!("{name}64")].iter().any(|name| {
        said.contains(&format!(
            "the replay ends here: the program calls `{name}`, which a recording does not have{from}"
        ))
    })
}

/// A replay acts on nothing: neither on the files the program's C makes, cuts, moves or
/// removes, whatever it calls to do so, nor with the programs it starts. It runs beside
/// files of the same names here, which stay as they are, and gives what the run gave.
/// A call that no recording has ends the replay before it is made, and says which it is,
/// however many arguments it takes; and the run makes it with all of them.
#[test]
fn a_replay_acts_on_nothing_outside() {
    const CODE: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#ifdef __linux__
#include <sched.h>
#endif
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>
#include <utime.h>

extern char **environ;
static char text[4096];
static size_t length;

static void says(const char *name, long gave) {
    length += snprintf(text + length, sizeof text - length, "%s %ld\n", name, gave);
}

static void named(const char *name, int made, const char *path) {
    struct stat found;
    int there = strstr(path, "XXXXXX") == 0 && stat(path, &found) == 0;
    says(name, made && there);
}

static long started(char *command) {
    char *arguments[] = {"sh", "-c", command, 0};
    pid_t child = -1;
    return posix_spawn(&child, "/bin/sh", 0, 0, arguments, environ) == 0 && child > 0;
}

void acts(void) {
    struct timeval times[2] = {{1, 0}, {1, 0}};
    struct utimbuf time = {1, 1};
    struct stat found;
    says("truncate", truncate("kept", 3));
    says("link", link("kept", "linked"));
    says("remove", remove("removed"));
    says("creat", creat("made", 0600) >= 0);
    says("mknod", mknod("fifo", S_IFIFO | 0600, 0));
    says("fchmodat", fchmodat(AT_FDCWD, "kept", 0600, 0));
    says("fchownat", fchownat(AT_FDCWD, "kept", getuid(), getgid(), 0));
    says("utime", utime("kept", &time));
    says("lutimes", lutimes("linked", times));
    int file = open("kept", O_RDWR);
    says("futimes", futimes(file, times));
    says("lockf", lockf(file, F_LOCK, 0));
    char one[] = "one-XXXXXX", two[] = "two-XXXXXX.c", three[] = "three-XXXXXX", four[] = "four-XXXXXX.c";
    char five[] = "five-XXXXXX";
    named("mkstemp", mkstemp(one) >= 0, one);
    named("mkstemps", mkstemps(two, 2) >= 0, two);
    named("mkostemp", mkostemp(three, O_CLOEXEC) >= 0, three);
    named("mkostemps", mkostemps(four, 2, O_CLOEXEC) >= 0, four);
    named("mkdtemp", mkdtemp(five) == five, five);
#ifdef __linux__
    says("mknodat", mknodat(AT_FDCWD, "fifo-at", S_IFIFO | 0600, 0));
    says("mkfifoat", mkfifoat(AT_FDCWD, "fifo-too", 0600));
    says("futimesat", futimesat(AT_FDCWD, "kept", times));
    says("posix_fallocate", posix_fallocate(file, 0, 9));
    says("renameat2", renameat2(AT_FDCWD, "moved", AT_FDCWD, "there", RENAME_NOREPLACE));
    says("dup3", dup3(file, 77, O_CLOEXEC));
#endif
#ifdef __GLIBC__
    says("truncate64", truncate64("kept", 5));
    says("creat64", creat64("made64", 0600) >= 0);
    char six[] = "six-XXXXXX";
    named("mkstemp64", mkstemp64(six) >= 0, six);
#endif
    says("stat", stat("kept", &found) == 0 ? found.st_size : -1);
    int status = 0;
    struct rusage used;
    status = system("echo system >> ran; exit 3");
    says("system", WEXITSTATUS(status));
    says("posix_spawn", started("echo spawned >> ran; exit 4"));
    says("wait", wait(&status) > 0 ? WEXITSTATUS(status) : -1);
    says("posix_spawn", started("exit 5"));
    says("wait3", wait3(&status, 0, &used) > 0 ? WEXITSTATUS(status) : -1);
    says("posix_spawn", started("exit 6"));
    says("wait4", wait4(-1, &status, 0, &used) > 0 ? WEXITSTATUS(status) : -1);
    says("no child", wait(&status) == -1 && errno == ECHILD);
    write(1, text, length);
}

// With more arguments than registers, of both kinds.
static void prints(int fd, const char *name, ...) {
    va_list rest;
    va_start(rest, name);
    vdprintf(fd, "%s %d\n", rest);
    va_end(rest);
}

static int visits(const char *path, const struct stat *found, int kind, struct FTW *at) { return 0; }

void leaves(void) {
    const char *asked = getenv("LEAVES");
    int file = open("kept", O_RDWR | O_APPEND);
    if (!strcmp(asked, "freopen")) freopen("made", "a", stderr);
    if (!strcmp(asked, "vdprintf")) prints(file, "", "six", 6);
    if (!strcmp(asked, "dprintf"))
        dprintf(file, "%d %d %d %d %d %d %d %d %.1f %.1f\n", 1, 2, 3, 4, 5, 6, 7, 8, 9.5, 10.5);
    if (!strcmp(asked, "execl"))
        execl("/bin/sh", "sh", "-c", "echo $0 $1 $2 $3 $4 $5 >> ran", "0", "1", "2", "3", "4", "5", (char *)0);
    dprintf(1, "%s went on\n", asked);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.env

extern fn acts()
extern fn leaves()

fn main() {
    match env.get(\"LEAVES\") {
        some(_) => unsafe { leaves() }
        none => unsafe { acts() }
    }
}
";
    let Some(dir) = built_with_c("replay-acts", CODE, program, &["--debug"]) else { return };
    let placed = |name: &str| {
        let at = dir.join(name);
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir(&at).unwrap();
        for file in ["kept", "removed", "moved"] {
            std::fs::write(at.join(file), "of the user\n").unwrap();
        }
        at
    };
    // Each file of a directory: its name, when it was changed and what it has.
    let there = |at: &Path| {
        let mut files: Vec<_> = std::fs::read_dir(at)
            .unwrap()
            .map(|file| {
                let file = file.unwrap();
                let found = std::fs::symlink_metadata(file.path()).unwrap();
                let text = if found.is_file() { std::fs::read(file.path()).unwrap() } else { Vec::new() };
                (file.file_name(), found.modified().unwrap(), found.permissions(), text)
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    };
    let ran = |mode: &str, at: &Path, leaves: Option<&str>| {
        ran_in(&dir, mode, at, &leaves.map_or(Vec::new(), |leaves| vec![("LEAVES", leaves)]))
    };
    let real = placed("real");
    let run = ran("TONDO_RT_RECORD", &real, None);
    assert_eq!(run.0, Some(0), "{run:?}");
    let lines = [
        "truncate 0",
        "link 0",
        "remove 0",
        "creat 1",
        "mknod 0",
        "fchmodat 0",
        "fchownat 0",
        "utime 0",
        "lutimes 0",
        "futimes 0",
        "lockf 0",
        "mkstemp 1",
        "mkstemps 1",
        "mkostemp 1",
        "mkostemps 1",
        "mkdtemp 1",
        "system 3",
        "posix_spawn 1",
        "wait 4",
        "wait3 5",
        "wait4 6",
        "no child 1",
    ];
    let only_linux = ["mknodat 0", "mkfifoat 0", "futimesat 0", "posix_fallocate 0", "renameat2 0", "dup3 77"]
        .map(|line| (line, cfg!(target_os = "linux")));
    for (line, _) in lines.map(|line| (line, true)).into_iter().chain(only_linux).filter(|(_, here)| *here) {
        assert!(run.1.lines().any(|said| said == line), "{line}: {run:?}");
    }
    assert_eq!(std::fs::read_to_string(real.join("ran")).unwrap(), "system\nspawned\n");
    let beside = placed("beside");
    let before = there(&beside);
    assert_eq!(ran("TONDO_RT_REPLAY", &beside, None), run);
    assert_eq!(there(&beside), before, "the replay changed a file");
    let left = [
        ("freopen", "made", ""),
        ("vdprintf", "kept", "of the user\nsix 6\n"),
        ("dprintf", "kept", "of the user\n1 2 3 4 5 6 7 8 9.5 10.5\n"),
        ("execl", "ran", "0 1 2 3 4 5\n"),
    ];
    for (name, file, text) in left {
        let real = placed("real");
        let run = ran("TONDO_RT_RECORD", &real, Some(name));
        let said = if name == "execl" { String::new() } else { format!("{name} went on\n") };
        assert_eq!(run, (Some(0), said, String::new()), "{name}");
        assert_eq!(std::fs::read_to_string(real.join(file)).unwrap(), text, "{name}");
        let (status, stdout, stderr) = ran("TONDO_RT_REPLAY", &beside, Some(name));
        assert!(ends_at_a_call(&stderr, name, ""), "{name}: {stdout}{stderr}");
        assert_eq!((status, stdout.as_str()), (Some(70), ""), "{name}: {stderr}");
        assert_eq!(there(&beside), before, "{name}");
    }
}

/// C runs again in a replay where no recording has its calls: before the program starts, on
/// threads of its own and after the program ends. There it goes on while it computes,
/// prints, reads, or writes to what nobody else sees, as the memory of a file is in a
/// replay, and the replay is as the run; and any call that is not known to touch nothing
/// ends the replay before it is made, which names it, or gives its number. So does
/// each other name that glibc has for a call, and one on another process; one on the
/// program itself is on it in the replay too, whose number is another.
#[test]
fn a_replay_ends_where_c_acts_apart_from_the_program() {
    use std::os::unix::process::ExitStatusExt;
    const CODE: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#ifdef __linux__
#include <sys/syscall.h>
#endif
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>
#ifdef __GLIBC__
#include <mntent.h>
#include <wordexp.h>
extern int __open(const char *, int, ...);
extern FILE *_IO_popen(const char *, const char *);
#endif

static void says(const char *name, long gave) {
    char line[99];
    write(1, line, snprintf(line, sizeof line, "%s %ld\n", name, gave));
}

static void does(void) {
    const char *what = getenv("DOES");
    if (!strcmp(what, "open")) close(open("made", O_CREAT | O_WRONLY, 0600));
    if (!strcmp(what, "empty")) close(open("kept", O_TRUNC | O_WRONLY));
    if (!strcmp(what, "write")) write(open("kept", O_WRONLY), "x", 1);
    if (!strcmp(what, "fopen")) fclose(fopen("made", "w"));
    if (!strcmp(what, "unlink")) unlink("removed");
    if (!strcmp(what, "system")) system("echo system >> ran");
    if (!strcmp(what, "pipe")) write(open("pipe", O_RDWR), "x", 1);
    if (!strcmp(what, "lock")) flock(open("kept", O_RDONLY), LOCK_EX);
    if (!strcmp(what, "over")) {
        dup2(open("kept", O_WRONLY | O_APPEND), 1);
        printf("over");
        fflush(stdout);
    }
    if (!strcmp(what, "low")) {
        close(0);
        write(open("kept", O_RDWR), "low", 3);
    }
    if (!strcmp(what, "least")) {
        int file = open("kept", O_RDWR);
        close(0);
        write(fcntl(file, F_DUPFD, 0), "low", 3);
    }
    if (!strcmp(what, "stream") || !strcmp(what, "under")) {
        FILE *nowhere = fopen("/dev/null", "w");
        int its = fileno(nowhere), file = -1;
        if (what[0] == 'u') close(its);
        file = open("kept", O_WRONLY | O_APPEND);
        if (what[0] == 's') dup2(file, its);
        fputs("stream", nowhere);
        fclose(nowhere);
    }
    if (!strcmp(what, "ioctl")) ioctl(1, 0x7f7f, 0);
#ifdef __linux__
    long how[3] = {O_CREAT | O_WRONLY, 0600, 0};
    pid_t other = atoi(getenv("OTHER"));
    if (!strcmp(what, "openat2")) syscall(SYS_openat2, AT_FDCWD, "made", how, sizeof how);
    if (!strcmp(what, "unknown")) syscall(9999);
    if (!strcmp(what, "tkill")) syscall(SYS_tkill, other, SIGTERM);
    if (!strcmp(what, "numbers")) {
        unsigned long cpus[128] = {0};
        long size = syscall(SYS_sched_getaffinity, 0, sizeof cpus, cpus);
        says("affinity", syscall(SYS_sched_setaffinity, getpid(), size, cpus));
        says("signal", syscall(SYS_tkill, syscall(SYS_gettid), 0));
        says("socket", syscall(SYS_socket, 1, 1, 0) > 0);
        says("mask", syscall(SYS_umask, 022) >= 0);
    }
#endif
    if (!strcmp(what, "goes")) {
        char text[4] = {0};
        int ends[2], file = open("kept", O_RDWR);
        says("read", read(file, text, 3));
        char *seen = mmap(0, 4, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
        seen[0] = 'O';
        says("stored", seen[0] == 'O' && seen[1] == 'f');
        close(file);
        pipe(ends);
        says("write", write(ends[1], "abc", 3));
        says("read", read(ends[0], text, 3));
        FILE *nowhere = fopen("/dev/null", "w");
        fputs("nothing", nowhere);
        fclose(nowhere);
        FILE *caught = tmpfile();
        int shown = dup(1);
        fflush(stdout);
        dup2(fileno(caught), 1);
        printf("caught");
        fflush(stdout);
        dup2(shown, 1);
        close(shown);
        says("caught", fseek(caught, 0, SEEK_END) == 0 && ftell(caught) == 6);
        fclose(caught);
        says("signal", kill(getpid(), 0));
        printf("printed %s\n", text);
        fflush(stdout);
    }
}

static int at(const char *place) {
    const char *asked = getenv("AT");
    return asked && !strcmp(asked, place);
}

static void handles(void) {
    if (at("handler")) does();
}

static pthread_t early;

// The runtime takes this out of the environment as it reads the recording. A compiler may
// take `getenv` for one that only reads memory, as clang does, and ask once for a loop that
// does nothing else: the other call may write it.
static void *waits(void *nothing) {
    while (getenv("TONDO_RT_REPLAY")) sched_yield();
    does();
    return 0;
}

__attribute__((constructor)) static void starts(void) {
    atexit(handles);
    if (at("early")) pthread_create(&early, 0, waits, 0);
    if (at("constructor")) does();
}

__attribute__((destructor)) static void ends(void) {
    if (at("destructor")) does();
}

static void *runs(void *nothing) {
    does();
    return 0;
}

void calls(void) {
    if (at("early")) pthread_join(early, 0);
    if (at("thread")) {
        pthread_t thread;
        pthread_create(&thread, 0, runs, 0);
        pthread_join(thread, 0);
    }
    if (at("program")) {
        const char *what = getenv("DOES");
        pid_t other = atoi(getenv("OTHER"));
        if (!strcmp(what, "/dev/null")) says("fclose", fclose(fopen("/dev/null", "w")));
        if (!strcmp(what, "setpriority"))
            says(what, setpriority(PRIO_PROCESS, getpid(), getpriority(PRIO_PROCESS, 0)));
#ifdef __linux__
        if (!strcmp(what, "attributes")) {
            char value[9] = {0};
            says("setxattr", setxattr("kept", "user.of", "abc", 3, 0));
            says("getxattr", getxattr("kept", "user.of", value, 9));
            says("getxattr", getxattr("kept", "user.of", 0, 0));
            says(value, listxattr("kept", value, 9));
            says(value, removexattr("kept", "user.of"));
        }
#endif
#ifdef __GLIBC__
        if (!strcmp(what, "_Fork")) {
            extern pid_t _Fork(void);
            char *command[] = {"sh", "-c", "echo child >> ran; exit 3", 0};
            pid_t child = _Fork();
            if (child == 0) {
                execv("/bin/sh", command);
                _exit(9);
            }
            int status = 0;
            waitpid(child, &status, 0);
            says(what, WEXITSTATUS(status));
        }
        struct rlimit limit;
        cpu_set_t cpus;
        struct sched_param none = {0};
        sched_getaffinity(0, sizeof cpus, &cpus);
        getrlimit(RLIMIT_NOFILE, &limit);
        if (!strcmp(what, "itself")) {
            says("tgkill", tgkill(getpid(), gettid(), 0));
            says("prlimit", prlimit(getpid(), RLIMIT_NOFILE, &limit, 0));
            says("sched_setaffinity", sched_setaffinity(getpid(), sizeof cpus, &cpus));
            says("sched_setscheduler", sched_setscheduler(0, SCHED_OTHER, &none));
        }
        if (!strcmp(what, "tgkill")) tgkill(other, other, SIGTERM);
        if (!strcmp(what, "prlimit")) prlimit(other, RLIMIT_NOFILE, &limit, 0);
        if (!strcmp(what, "sched_setaffinity")) sched_setaffinity(other, sizeof cpus, &cpus);
        if (!strcmp(what, "wordexp")) {
            wordexp_t words;
            wordexp("$(echo wordexp >> ran)", &words, 0);
        }
        if (!strcmp(what, "setmntent")) endmntent(setmntent("made", "w"));
        if (!strcmp(what, "__open")) close(__open("made", O_CREAT | O_WRONLY, 0600));
        if (!strcmp(what, "_IO_popen")) pclose(_IO_popen("echo popen >> ran", "r"));
#endif
    }
    says("called", 1);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn calls()\n\nfn main() {\n    unsafe { calls() }\n}\n";
    let Some(dir) = built_with_c("replay-apart", CODE, program, &["--debug"]) else { return };
    let placed = |name: &str| {
        let at = dir.join(name);
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir(&at).unwrap();
        for file in ["kept", "removed"] {
            std::fs::write(at.join(file), "of the user\n").unwrap();
        }
        let pipe = std::ffi::CString::new(at.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        at
    };
    let there = |at: &Path| {
        let files = std::fs::read_dir(at).unwrap().map(|file| file.unwrap().path()).filter(|file| file.is_file());
        files.map(|file| (std::fs::read(&file).unwrap(), file)).collect::<std::collections::BTreeSet<_>>()
    };
    // The run and its replay, beside other files and on another process, which stay.
    let both = |at: &str, does: &str| {
        let ran = |mode: &str, beside: &str| {
            let beside = placed(beside);
            let before = there(&beside);
            let mut other = common::command("cat").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
            let pid = other.id().to_string();
            let ran = ran_in(&dir, mode, &beside, &[("AT", at), ("DOES", does), ("OTHER", &pid)]);
            let _ = other.kill();
            // Of the first that came.
            let ended = other.wait().unwrap().signal() == Some(libc::SIGTERM);
            (ran, there(&beside) != before || ended)
        };
        (ran("TONDO_RT_RECORD", "real"), ran("TONDO_RT_REPLAY", "beside"))
    };
    let goes_on = |at: &str, does: &str| {
        let (run, replay) = both(at, does);
        assert_eq!(run.0.0, Some(0), "{at} {does}: {run:?}");
        assert_eq!(replay.0, run.0, "{at} {does}");
        assert!(!replay.1, "{at} {does}: the replay acted");
        run.0.1
    };
    let ends = |at: &str, does: &str, calls: &str, from: &str| {
        let (run, replay) = both(at, does);
        assert_eq!(run.0.0, Some(0), "{at} {does}: {run:?}");
        let is_not_seen = ["prlimit", "sched_setaffinity", "pipe", "lock", "ioctl", "unknown"].contains(&does);
        assert!(run.1 || is_not_seen, "{at} {does}: the run did not act: {run:?}");
        let ((status, _, stderr), acted) = replay;
        assert!(ends_at_a_call(&stderr, calls, &format!("{from}\n")), "{at} {does}: {stderr}");
        assert_eq!((status, acted), (Some(70), false), "{at} {does}: {stderr}");
    };
    let places = [
        ("constructor", " from before the program starts"),
        ("thread", " from a thread of C's"),
        ("handler", " from after the program ended"),
        ("destructor", " from after the program ended"),
    ];
    for (at, from) in places {
        let said = goes_on(at, "goes");
        assert!(said.contains("read 3\nstored 1\nwrite 3\nread 3\ncaught 1\nsignal 0\nprinted abc\n"), "{at}: {said}");
        ends(at, "open", "open", from);
        ends(at, "empty", "open", from);
        ends(at, "write", "write", from);
        ends(at, "fopen", "fopen", from);
        ends(at, "unlink", "unlink", from);
        ends(at, "system", "system", from);
        ends(at, "pipe", "open", from);
        ends(at, "lock", "flock", from);
        ends(at, "over", "dup2", from);
        ends(at, "low", "open", from);
        ends(at, "least", "fcntl", from);
        ends(at, "stream", "dup2", from);
        ends(at, "ioctl", "ioctl", from);
        // Nothing sees that the stream has another file: it cannot write to it.
        let (run, replay) = both(at, "under");
        assert_eq!((run.1, replay.1), (true, false), "{at}: {run:?} {replay:?}");
    }
    // A constructor's thread, once the runtime reads the recording and before it is read.
    let (run, ((status, _, stderr), acted)) = both("early", "open");
    assert_eq!((run.0.0, run.1), (Some(0), true), "{run:?}");
    assert!(ends_at_a_call(&stderr, "open", " from "), "{stderr}");
    assert_eq!((status, acted), (Some(70), false), "{stderr}");
    assert_eq!(goes_on("program", "/dev/null"), "fclose 0\ncalled 1\n");
    assert_eq!(goes_on("program", "setpriority"), "setpriority 0\ncalled 1\n");
    if cfg!(target_os = "linux") {
        goes_on("program", "attributes");
        assert_eq!(goes_on("thread", "numbers"), "affinity 0\nsignal 0\nsocket 1\nmask 1\ncalled 1\n");
        for (does, calls) in [("openat2", "openat2"), ("tkill", "tkill"), ("unknown", "syscall(9999)")] {
            ends("thread", does, calls, " from a thread of C's");
        }
    }
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        let itself = "tgkill 0\nprlimit 0\nsched_setaffinity 0\nsched_setscheduler 0\ncalled 1\n";
        assert_eq!(goes_on("program", "itself"), itself);
        for name in ["tgkill", "prlimit", "sched_setaffinity", "wordexp", "setmntent"] {
            ends("program", name, name, "");
        }
        // Recorded, by their plain names.
        goes_on("program", "__open");
        assert_eq!(goes_on("program", "_Fork"), "_Fork 3\ncalled 1\n");
        goes_on("program", "_IO_popen");
    }
}

/// A signal that C sends to its own program for a handler of C's: the handler runs before
/// the call is over, in the run and in the replay, which has what it read. One that others
/// get too, or that the thread holds back, may run anywhere: the replay ends there.
#[test]
fn a_replay_runs_the_handler_of_a_signal_that_c_sends_itself() {
    const CODE: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int ends[2];
static volatile char came = '-';
static volatile int value, from_here, in_place;

static void takes(int number, siginfo_t *info, void *context) {
    int error = errno;
    char byte = '?';
    if (read(ends[0], &byte, 1) == 1) came = byte;
    // Its own is in place meanwhile.
    struct sigaction now;
    sigaction(number, 0, &now);
    in_place = now.sa_sigaction == takes;
    from_here = info->si_pid == getpid();
#ifdef __linux__
    value = info->si_value.sival_int;
#endif
    errno = error;
}

static void says(const char *what, int gave) {
    char line[80];
    int length = snprintf(line, sizeof line, "%s %d %c %d %d %d\n", what, gave, came, in_place, from_here, value);
    write(1, line, length);
    came = '-';
    in_place = from_here = value = 0;
}

void sends(void) {
    struct sigaction action = {0};
    action.sa_sigaction = takes;
    action.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &action, 0);
    pipe(ends);
    char here[64] = {0};
    ssize_t length = read(0, here, sizeof here - 1);
    write(ends[1], here, length);
    const char *asked = getenv("SENDS");
    if (asked && !strcmp(asked, "held")) {
        sigset_t held;
        sigemptyset(&held);
        sigaddset(&held, SIGUSR1);
        pthread_sigmask(SIG_BLOCK, &held, 0);
        says("held", kill(getpid(), SIGUSR1));
        return;
    }
    if (asked) {
        setpgid(0, 0);
        says("group", killpg(getpgrp(), SIGUSR1));
        return;
    }
    says("kill", kill(getpid(), SIGUSR1));
    int raised = raise(SIGUSR1);
    // The replay raises it again, by its own number.
    from_here = 0;
    says("raise", raised);
#ifdef __linux__
    union sigval sent = {.sival_int = 42};
    says("sigqueue", sigqueue(getpid(), SIGUSR1, sent));
#endif
#ifdef __APPLE__
    // One for a single signal, which macOS leaves in place for this one, of which it names
    // no sender.
    action.sa_flags |= SA_RESETHAND;
    sigaction(SIGILL, &action, 0);
    says("illegal", kill(getpid(), SIGILL));
    says("illegal", kill(getpid(), SIGILL));
#endif
    // Nobody takes it, or it is only asked for.
    says("window", kill(getpid(), SIGWINCH));
    says("there", kill(getpid(), 0));
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn sends()\n\nfn main() {\n    unsafe { sends() }\n}\n";
    let Some(dir) = built_with_c("replay-own-signals", CODE, program, &["--debug"]) else { return };
    let ran = |mode: &str, input: &str, sends: Option<&str>| {
        let mut app = common::command(dir.join("app"));
        app.env(mode, dir.join("calls")).env("TONDO_DUMP", "off").envs(sends.map(|sends| ("SENDS", sends)));
        let mut app = app.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        app.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let ended = common::ended(app, mode);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ended.status.code(), text(&ended.stdout), text(&ended.stderr))
    };
    let run = ran("TONDO_RT_RECORD", "abcdef", None);
    let own =
        if cfg!(target_os = "linux") { "sigqueue 0 c 1 1 42\n" } else { "illegal 0 c 1 0 0\nillegal 0 d 1 0 0\n" };
    let said = format!("kill 0 a 1 1 0\nraise 0 b 1 0 0\n{own}window 0 - 0 0 0\nthere 0 - 0 0 0\n");
    assert_eq!(run, (Some(0), said, String::new()));
    assert_eq!(ran("TONDO_RT_REPLAY", "", None), run);
    for (sends, name) in [("held", "kill"), ("group", "killpg")] {
        let run = ran("TONDO_RT_RECORD", "abcdef", Some(sends));
        assert_eq!(run.0, Some(0), "{run:?}");
        assert!(run.1.starts_with(&format!("{sends} 0 ")), "{run:?}");
        let (status, stdout, stderr) = ran("TONDO_RT_REPLAY", "", Some(sends));
        let why = format!("the program sends itself a signal by `{name}`, whose handler may run on any thread");
        assert!(stderr.contains(&why), "{stdout}{stderr}");
        assert_eq!((status, stdout.as_str()), (Some(70), ""), "{stderr}");
    }
}

/// What C waits for with `select` and its like, reads with `preadv2`, or asks of the
/// system, the replay gives as the run got it, though nothing is there now and the clocks
/// and the random bytes would be others. A call that gives what it found in memory of the
/// C library's, or calls the program back, is made again.
#[test]
fn a_replay_gives_what_c_waited_for_and_asked() {
    const CODE: &str = r#"#define _GNU_SOURCE
#include <fcntl.h>
#include <ftw.h>
#include <glob.h>
#include <grp.h>
#include <net/if.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <pwd.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __linux__
#include <sys/epoll.h>
#endif
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#include <sys/random.h>
#endif

static char text[4096];
static size_t length;

static void says(const char *name, long gave, long more) {
    length += snprintf(text + length, sizeof text - length, "%s %ld %ld\n", name, gave, more);
}

void asks(void) {
    int ends[2], came = 0;
    pipe(ends);
    write(ends[1], "z", 1);
    fd_set reads, writes;
    FD_ZERO(&reads);
    FD_ZERO(&writes);
    FD_SET(ends[0], &reads);
    FD_SET(ends[1], &writes);
    struct timeval second = {1, 0};
    int ready = select(ends[1] + 1, &reads, &writes, 0, &second);
    says("select", ready, FD_ISSET(ends[0], &reads) && FD_ISSET(ends[1], &writes));
    struct timespec wait = {0, 0};
    ready = pselect(ends[1] + 1, &reads, 0, 0, &wait, 0);
    says("pselect", ready, FD_ISSET(ends[0], &reads) != 0);
#ifdef __linux__
    struct pollfd polled = {ends[0], POLLIN, 0};
    ready = ppoll(&polled, 1, &wait, 0);
    says("ppoll", ready, polled.revents);
    int file = open("kept", O_RDWR);
    char first[4] = {0}, second_part[4] = {0};
    struct iovec parts[2] = {{first, 3}, {second_part, 3}};
    long count = preadv2(file, parts, 2, 1, 0);
    says("preadv2", count, first[0] * 256 + second_part[0]);
    says("pwritev2", pwritev2(file, parts, 2, 0, 0), 0);
    count = pwritev2(1, &(struct iovec){"as writev\n", 10}, 1, -1, 0);
    says("to the output", count, 0);
    int epoll = epoll_create1(0);
    struct epoll_event event = {.events = EPOLLIN, .data.ptr = &came}, given = {0};
    epoll_ctl(epoll, EPOLL_CTL_ADD, ends[0], &event);
    ready = epoll_pwait(epoll, &given, 1, 0, 0);
    says("epoll_pwait", ready, given.data.ptr == &came);
#endif
    sigset_t only;
    sigemptyset(&only);
    sigaddset(&only, SIGUSR2);
    pthread_sigmask(SIG_BLOCK, &only, 0);
    raise(SIGUSR2);
    int waited = sigwait(&only, &came);
    says("sigwait", waited, came == SIGUSR2);
    gid_t groups[256];
    int all = getgroups(256, groups);
    says("getgroups", all, all > 0 ? groups[all - 1] : 0);
    says("getegid", getegid(), getpgrp() == getpgid(0));
    unsigned long random = 0;
    int got = getentropy(&random, sizeof random);
    says("getentropy", got, random >> 1);
    struct timespec now;
    int base = timespec_get(&now, TIME_UTC);
    says("timespec_get", base, now.tv_nsec);
    struct tms used;
    long passed = times(&used);
    says("times", passed, used.tms_utime);
    says("clock", clock(), 0);
    struct sockaddr_in here = {.sin_family = AF_INET, .sin_port = htons(80)};
    here.sin_addr.s_addr = htonl(0x7f000001);
    char host[40] = "", port[40] = "";
    int named = getnameinfo((void *)&here, sizeof here, host, 40, port, 40, NI_NUMERICHOST | NI_NUMERICSERV);
    says(strcat(host, port), named, 0);
    char login[256] = "", link_name[IF_NAMESIZE] = "", pattern[] = "none-XXXXXX";
    says("getlogin_r", getlogin_r(login, sizeof login), login[0]);
    says("if_indextoname", if_indextoname(1, link_name) == link_name, link_name[0]);
    says(mktemp(pattern), 0, 0);
    struct statvfs system;
    int asked = fstatvfs(ends[0], &system);
    says("fstatvfs", asked, system.f_bsize);
    write(1, text, length);
}

static int visits(const char *path, const struct stat *found, int kind, struct FTW *at) {
    length++;
    return 0;
}

void leaves(void) {
    const char *asked = getenv("LEAVES");
    glob_t found;
    if (!strcmp(asked, "glob")) length = glob("k*", 0, 0, &found) == 0 ? found.gl_pathc : 0;
    if (!strcmp(asked, "nftw")) nftw(".", visits, 4, 0);
    if (!strcmp(asked, "getpwuid")) length = getpwuid(getuid()) != 0;
    if (!strcmp(asked, "getgrgid")) length = getgrgid(getgid()) != 0;
    dprintf(1, "%s %zu\n", asked, length);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.env

extern fn asks()
extern fn leaves()

fn main() {
    match env.get(\"LEAVES\") {
        some(_) => unsafe { leaves() }
        none => unsafe { asks() }
    }
}
";
    let Some(dir) = built_with_c("replay-asks", CODE, program, &["--debug"]) else { return };
    let (real, elsewhere) = (dir.join("real"), dir.join("elsewhere"));
    std::fs::create_dir(&real).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(real.join("kept"), "0123456789").unwrap();
    let run = ran_in(&dir, "TONDO_RT_RECORD", &real, &[]);
    assert_eq!(run.0, Some(0), "{run:?}");
    let linux = ["ppoll 1 1", "preadv2 6 12596", "pwritev2 6 0", "as writev", "to the output 10 0", "epoll_pwait 1 1"];
    let lines = ["select 2 1", "pselect 1 1", "sigwait 0 1", "127.0.0.180 0 0"];
    for line in lines.iter().chain(linux.iter().filter(|_| cfg!(target_os = "linux"))) {
        assert!(run.1.lines().any(|said| said == *line), "{line}: {run:?}");
    }
    assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &elsewhere, &[]), run);
    for (name, count) in [("glob", 1), ("nftw", 2), ("getpwuid", 1), ("getgrgid", 1)] {
        let run = ran_in(&dir, "TONDO_RT_RECORD", &real, &[("LEAVES", name)]);
        // A machine may have no name for who runs this.
        let said = |count: i32| (Some(0), format!("{name} {count}\n"), String::new());
        assert!(run == said(count) || name.starts_with("get") && run == said(0), "{name}: {run:?}");
        assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &real, &[("LEAVES", name)]), run);
    }
}

/// A wait of C's that a signal ends, or that is for time alone, goes in the replay as in
/// the run: the signal is taken, or its handler runs, and a loop until a thread of C's is
/// done may take another number of turns. A signal that nothing brings again ends the
/// replay, which says at which wait.
#[test]
fn a_replay_ends_the_waits_of_c_that_a_signal_ends() {
    const CODE: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __linux__
#include <sys/epoll.h>
#endif
#include <sys/select.h>
#include <sys/time.h>
#include <unistd.h>

static volatile sig_atomic_t came;
static _Atomic int done;
static int ends[2];

static void takes(int number) { came++; }

static void *works(void *none) {
    volatile long turns = 0;
    while (turns < 30000000) turns++;
    done = 1;
    return 0;
}

static void ticks(void) {
    struct itimerval every = {{0, 5000}, {0, 5000}};
    setitimer(ITIMER_REAL, &every, 0);
}

void waits(void) {
    const char *way = getenv("WAITS");
    int gave = 0, error = 0, signal_came = 0;
    sigset_t held, none;
    sigemptyset(&none);
    sigemptyset(&held);
    sigaddset(&held, SIGUSR1);
    sigaddset(&held, SIGALRM);
    pipe(ends);
    fd_set reads;
    FD_ZERO(&reads);
    FD_SET(ends[0], &reads);
    struct timespec long_time = {60, 0};
    pthread_t thread;
    int is_taken = !strncmp(way, "sig", 3);
    if (!is_taken) {
        signal(SIGUSR1, takes);
        signal(SIGALRM, takes);
    }
    if (is_taken || !strncmp(way, "mask", 4)) {
        pthread_sigmask(SIG_BLOCK, &held, 0);
        if (strstr(way, "timer")) ticks();
        else raise(SIGUSR1);
    }
    errno = 0;
    if (!strcmp(way, "sigwait") || !strcmp(way, "sigwait-timer")) gave = sigwait(&held, &signal_came);
    if (!strcmp(way, "mask-pselect")) gave = pselect(0, 0, 0, 0, &long_time, &none);
    if (!strcmp(way, "mask-pselect-on")) gave = pselect(ends[0] + 1, &reads, 0, 0, &long_time, &none);
    if (!strcmp(way, "mask-timer")) while (!came) pselect(0, 0, 0, 0, 0, &none);
#ifdef __linux__
    struct pollfd polled = {ends[0], POLLIN, 0};
    siginfo_t info = {0};
    struct epoll_event event;
    if (!strcmp(way, "sigtimedwait")) signal_came = sigtimedwait(&held, &info, &long_time);
    if (!strcmp(way, "sigwaitinfo")) signal_came = sigwaitinfo(&held, &info);
    if (is_taken && info.si_signo) gave = info.si_signo == signal_came && info.si_pid != 0;
    if (!strcmp(way, "mask-ppoll")) gave = ppoll(0, 0, &long_time, &none);
    if (!strcmp(way, "mask-ppoll-on")) gave = ppoll(&polled, 1, &long_time, &none);
    if (!strcmp(way, "mask-epoll")) gave = epoll_pwait(epoll_create1(0), &event, 1, 60000, &none);
#endif
    error = errno;
    if (is_taken) {
        struct itimerval off = {0};
        setitimer(ITIMER_REAL, &off, 0);
        sigset_t left;
        // The timer may have come again.
        while (sigpending(&left) == 0 && sigismember(&left, SIGALRM)) sigwait(&held, &gave), gave = 0;
        pthread_sigmask(SIG_UNBLOCK, &held, 0);
    }
    if (!strncmp(way, "ticks", 5)) {
        ticks();
        while (came < 3) {
            if (!strcmp(way, "ticks-usleep")) usleep(1000);
            else if (!strcmp(way, "ticks-select")) select(0, 0, 0, 0, 0);
            else if (!strcmp(way, "ticks-pselect-on")) pselect(ends[0] + 1, &reads, 0, 0, 0, &none);
            else select(ends[0] + 1, &reads, 0, 0, 0);
        }
        came = 1;
    }
    if (!strncmp(way, "thread", 6)) {
        pthread_create(&thread, 0, works, 0);
        while (!done) {
            struct timeval little = {0, 1000};
            if (!strcmp(way, "thread-usleep")) usleep(1000);
            else select(0, 0, 0, 0, &little);
        }
        pthread_join(thread, 0);
    }
    int once = came > 0;
    signal(SIGALRM, SIG_IGN);
    printf("%s %d %d %d %d\n", way, gave, error == EINTR, once, signal_came == SIGUSR1 || signal_came == SIGALRM);
    fflush(stdout);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn waits()\n\nfn main() {\n    unsafe { waits() }\n}\n";
    let Some(dir) = built_with_c("replay-waits", CODE, program, &["--debug"]) else { return };
    let mut ways = vec![
        ("sigwait", "0 0 0 1"),
        ("sigwait-timer", "0 0 0 1"),
        ("mask-pselect", "-1 1 1 0"),
        ("mask-pselect-on", "-1 1 1 0"),
        ("mask-timer", "0 1 1 0"),
        ("ticks-usleep", "0 0 1 0"),
        ("ticks-select", "0 0 1 0"),
        ("thread-usleep", "0 0 0 0"),
        ("thread-select", "0 0 0 0"),
    ];
    if cfg!(target_os = "linux") {
        ways.extend([
            ("sigtimedwait", "1 0 0 1"),
            ("sigwaitinfo", "1 0 0 1"),
            ("mask-ppoll", "-1 1 1 0"),
            ("mask-ppoll-on", "-1 1 1 0"),
            ("mask-epoll", "-1 1 1 0"),
        ]);
    }
    for (way, said) in ways {
        let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[("WAITS", way)]);
        assert_eq!(run, (Some(0), format!("{way} {said}\n"), String::new()));
        assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[("WAITS", way)]), run);
    }
    // A tick that comes as the replay asks is not the run's.
    for (way, name) in [("ticks-on", "select"), ("ticks-pselect-on", "pselect")] {
        let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[("WAITS", way)]);
        assert_eq!(run, (Some(0), format!("{way} 0 0 1 0\n"), String::new()));
        let (status, stdout, stderr) = ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[("WAITS", way)]);
        let why = format!("the replay ends here: a signal ended a wait of the program's by `{name}`");
        assert!(stderr.contains(&why), "{stdout}{stderr}");
        assert_eq!((status, stdout.as_str()), (Some(70), ""), "{stderr}");
    }
}

/// A loop of C's until a signal from outside has no end in a replay, which starts no child:
/// it says what it may wait for, and goes on, so that a signal sent to it still ends the loop.
#[test]
fn a_replay_says_that_c_waits_for_a_signal() {
    const CODE: &str = r#"#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t ended;
static void ends(int number) { (void)number; ended = 1; }

void waits(void) {
    int status = 0;
    signal(SIGCHLD, ends);
    pid_t child = fork();
    if (!child) _exit(3);
    while (!ended) usleep(1000);
    waitpid(child, &status, 0);
    printf("ended %d\n", WEXITSTATUS(status));
    fflush(stdout);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn waits()\n\nfn main() {\n    unsafe { waits() }\n}\n";
    let Some(dir) = built_with_c("replay-waits-signal", CODE, program, &["--debug"]) else { return };
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[]);
    assert_eq!(run, (Some(0), "ended 3\n".into(), String::new()));
    let said = dir.join("said");
    let mut app = common::command(dir.join("app"));
    app.env("TONDO_RT_REPLAY", dir.join("calls")).env("TONDO_DUMP", "off").current_dir(&dir);
    app.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(std::fs::File::create(&said).unwrap());
    let app = common::Started::new(app.spawn().unwrap());
    let line = "tondo: the replay has waited over 30 s in `usleep` with nothing of the recording used: a signal \
                that came to the run from outside, as `SIGCHLD` as a child ends, does not come in a replay\n";
    // Time is what is under test: the replay says it after 30 seconds.
    common::until("the replay to say what it waits for", || {
        std::fs::read_to_string(&said).unwrap().ends_with('\n').then_some(())
    });
    assert_eq!(unsafe { libc::kill(app.id() as i32, libc::SIGCHLD) }, 0);
    let ended = common::ended(app.take(), "the replay");
    assert_eq!((ended.status.code(), ended.stdout.as_slice()), (Some(0), &b"ended 3\n"[..]));
    assert_eq!(std::fs::read_to_string(&said).unwrap(), line);
}

/// What C reads and writes by its own streams is in the recording, whatever it reads by, as
/// `fscanf` or `getline`: the replay gives it where the files are others, writes none, and
/// takes nothing from the program's files as it ends. In the run each stream does what the
/// C library's does, which a run that nobody records has.
#[test]
fn a_replay_gives_what_c_read_by_its_streams() {
    const CODE: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static char text[16384];
static size_t length;

static void says(const char *form, ...) {
    va_list rest;
    va_start(rest, form);
    length += vsnprintf(text + length, sizeof text - length, form, rest);
    va_end(rest);
    text[length++] = '\n';
}

static void reads(void) {
    char line[32] = {0}, word[8] = {0};
    int number = 0;
    FILE *file = fopen("kept", "r");
    int got = fgets(line, sizeof line, file) == line;
    says("fgets %d %s", got, line);
    got = fscanf(file, "%7s %d", word, &number);
    says("fscanf %d %s %d", got, word, number);
    int next = getc(file);
    says("ungetc %d %d", next, ungetc(next, file) == next && getc(file) == next);
    says("ftell %ld", ftell(file));
    got = fseek(file, 2, SEEK_SET);
    says("fseek %d %c", got, getc(file));
    rewind(file);
    got = fread(line, 1, 5, file);
    says("fread %d %.5s", got, line);
    char *whole = 0;
    size_t room = 0;
    got = getline(&whole, &room, file);
    says("getline %d %s", got, whole);
    free(whole);
    long left = 0;
    while (getc(file) != EOF) left++;
    says("end %ld %d %d", left, feof(file) != 0, ferror(file));
    struct stat found;
    got = fstat(fileno(file), &found);
    says("fileno %d %ld", got, (long)found.st_size);
    got = fputs("no", file) == EOF || fflush(file) == EOF;
    says("no writing %d %d", got, ferror(file) != 0);
    says("fclose %d", fclose(file));
    errno = 0;
    file = fopen("missing", "r");
    says("missing %d %d", file == 0, errno == ENOENT);
    errno = 0;
    file = fopen("kept", "?");
    says("no mode %d %d", file == 0, errno == EINVAL);
    file = fopen("long", "rb");
    static char most[70000];
    size_t all = fread(most, 1, sizeof most, file), sum = 0;
    for (size_t at = 0; at < all; at++) sum += (unsigned char)most[at] * (at % 7 + 1);
    says("long %zu %zu %d", all, sum, fclose(file));
}

static void shows(const char *name) {
    char all[200] = {0};
    int file = open(name, O_RDONLY);
    ssize_t count = read(file, all, sizeof all - 1);
    close(file);
    says("%s has %ld: %s", name, (long)count, all);
}

static void writes(void) {
    char line[32] = {0};
    FILE *file = fopen("made", "w+");
    int put = fprintf(file, "%s %d\n", "one", 1);
    says("fprintf %d %d", put, fflush(file));
    rewind(file);
    fgets(line, sizeof line, file);
    says("read again %s", line);
    fseek(file, 0, SEEK_END);
    fputs("two\n", file);
    long at = ftell(file);
    says("fputs %ld %d", at, fclose(file));
    file = fopen("made", "a");
    long before = ftell(file);
    fputs("three\n", file);
    at = ftell(file);
    says("appended %ld %ld %d", before, at, fclose(file));
    file = fopen("made", "r+");
    fseek(file, 4, SEEK_SET);
    fputc('9', file);
    fseek(file, 0, SEEK_CUR);
    put = getc(file);
    says("updated %d %d", put, fclose(file));
    shows("made");
    errno = 0;
    file = fopen("made", "wx");
    says("there %d %d", file == 0, errno == EEXIST);
    file = fopen("line", "w");
    setvbuf(file, 0, _IOLBF, 0);
    fputs("at once\nlater", file);
    shows("line");
    says("then %d", fclose(file));
    shows("line");
    file = fopen("/dev/null", "r");
    put = getc(file);
    says("nothing to read %d %d", put == EOF, feof(file) != 0);
    fclose(file);
}

static void opens_again(void) {
    char line[32] = {0};
    FILE *file = fopen("kept", "r");
    int fd = fileno(file);
    fgets(line, sizeof line, file);
    FILE *same = freopen("made", "r", file);
    fgets(line, sizeof line, file);
    says("freopen %d %d %s", same == file, fileno(file) == fd, line);
    same = freopen("again", "w", file);
    says("to write %d %d", same == file, fputs("again\n", file) >= 0);
    same = freopen("again", "r", file);
    fgets(line, sizeof line, file);
    says("to read %d %s", same == file, line);
    errno = 0;
    same = freopen("missing", "r", file);
    says("to none %d %d", same == 0, errno == ENOENT);
    int ends[2];
    pipe(ends);
    FILE *in = fdopen(ends[0], "r"), *out = fdopen(ends[1], "w");
    fprintf(out, "through %d\n", 7);
    fflush(out);
    says("pipe %s", fgets(line, sizeof line, in));
    says("not a file %d", fseek(in, 0, SEEK_SET) == -1);
    fclose(out);
    int next = getc(in);
    says("closed %d %d", next == EOF, fclose(in));
    errno = 0;
    file = fdopen(-1, "r");
    says("no descriptor %d %d", file == 0, errno == EBADF);
    file = tmpfile();
    fputs("a while", file);
    rewind(file);
    fgets(line, sizeof line, file);
    says("tmpfile %s %d", line, fclose(file));
    file = fopen("/dev/stdout", "w");
    fputs("by its name\n", file);
    says("printed %d", fclose(file));
}

static void commands(void) {
    char line[32] = {0};
    FILE *file = popen("echo from a command; exit 3", "r");
    fgets(line, sizeof line, file);
    says("popen %d %s", fcntl(fileno(file), F_GETFD), line);
    int status = pclose(file);
    says("pclose %d", WEXITSTATUS(status));
    // Each command sees the end of its own, whatever else is open.
    file = popen("cat > taken; exit 4", "w");
    // macOS's takes no `e`.
#ifdef __APPLE__
    says("closed in others %d", popen("true", "we") == 0);
    FILE *other = popen("cat > other", "w");
#else
    FILE *other = popen("cat > other", "we");
#endif
    says("to commands %d", fcntl(fileno(other), F_GETFD));
    fputs("taken\n", file);
    fputs("other\n", other);
    status = pclose(file);
    says("each %d", WEXITSTATUS(status));
    says("ends %d", pclose(other));
    errno = 0;
    file = popen("true", "x");
    says("no such way %d %d", file == 0, errno == EINVAL);
    says("fclose %d", fclose(popen("exit 5", "r")));
}

void streams(void) {
    reads();
    writes();
    opens_again();
    commands();
    // Written as the program ends.
    fputs("late", fopen("late", "w"));
    write(1, text, length);
    fputs("the last\n", fdopen(1, "w"));
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn streams()\n\nfn main() {\n    unsafe { streams() }\n}\n";
    let Some(dir) = built_with_c("replay-streams", CODE, program, &["--debug"]) else { return };
    let placed = |name: &str, kept: &str| {
        let at = dir.join(name);
        std::fs::create_dir(&at).unwrap();
        std::fs::write(at.join("kept"), kept).unwrap();
        std::fs::write(at.join("long"), "x".repeat(65_000)).unwrap();
        at
    };
    let kept = "first line\nword 12\nand the rest\n";
    let alone = ran_in(&dir, "NOT_RECORDED", &placed("alone", kept), &[]);
    let real = placed("real", kept);
    let run = ran_in(&dir, "TONDO_RT_RECORD", &real, &[]);
    assert_eq!(run, alone);
    assert_eq!(run.0, Some(0), "{run:?}");
    for line in ["fscanf 2 word 12", "to write 1 1", "closed 1 0", "pclose 3", "each 4", "the last"] {
        assert!(run.1.lines().any(|said| said == line), "{line}: {run:?}");
    }
    let made = [
        ("made", "one 9\ntwo\nthree\n"),
        ("line", "at once\nlater"),
        ("again", "again\n"),
        ("taken", "taken\n"),
        ("other", "other\n"),
        ("late", "late"),
    ];
    for (name, text) in made {
        assert_eq!(std::fs::read_to_string(real.join(name)).unwrap(), text, "{name}");
        assert_eq!(std::fs::read_to_string(dir.join("alone").join(name)).unwrap(), text, "{name}");
    }
    let beside = placed("beside", "another\n");
    assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &beside, &[]), run);
    assert_eq!(std::fs::read_to_string(beside.join("kept")).unwrap(), "another\n");
    assert_eq!(std::fs::read_dir(&beside).unwrap().count(), 2, "the replay wrote a file");
}

/// glibc reads as wide characters only a stream of its own making: the streams of a
/// program that names what does so are glibc's in a recorded run too, which goes on as any
/// other. Its replay reads the file again, and ends where a stream writes one. Where they
/// may be the program's own, they are.
#[test]
fn a_recorded_run_reads_wide_characters() {
    const CODE: &str = r#"#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

long wide(void) {
    FILE *file = fopen("kept", "r");
    long sum = 0;
    for (wint_t next; (next = fgetwc(file)) != WEOF;) sum = sum * 256 + next;
    fclose(file);
    if (getenv("WRITES")) fclose(fopen("made", "w"));
    return sum;
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console

extern fn wide(): Int

fn main() {
    let sum = unsafe { wide() }
    console.println(\"{sum}\")
}
";
    let Some(dir) = built_with_c("replay-wide", CODE, program, &["--debug"]) else { return };
    std::fs::write(dir.join("kept"), "ab").unwrap();
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[]);
    assert_eq!(run, (Some(0), "24930\n".into(), String::new()));
    let gnu = cfg!(all(target_os = "linux", target_env = "gnu"));
    std::fs::write(dir.join("kept"), "cd").unwrap();
    let replay = ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[]);
    assert_eq!(replay, (Some(0), if gnu { "25444\n".into() } else { run.1 }, String::new()));
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[("WRITES", "1")]);
    assert_eq!(run, (Some(0), "25444\n".into(), String::new()));
    std::fs::remove_file(dir.join("made")).unwrap();
    let (status, stdout, stderr) = ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[("WRITES", "1")]);
    assert!(!dir.join("made").exists(), "the replay wrote a file");
    if gnu {
        let why = "the replay ends here: the program calls `fopen`, which a recording does not have";
        assert!(stderr.contains(why), "{stdout}{stderr}");
        assert_eq!((status, stdout.as_str()), (Some(70), ""), "{stderr}");
    } else {
        assert_eq!((status, stdout, stderr), run);
    }
}

/// The ways to build a program whose streams are another library's: glibc's or macOS's, and
/// musl's in a static one.
fn libraries() -> &'static [&'static [&'static str]] {
    if cfg!(target_os = "linux") { &[&["--debug"], &["--debug", "--static"]] } else { &[&["--debug"]] }
}

/// A stream that is opened again in any mode after any other, by a path or by none, and one
/// of a descriptor, does in a recorded run what the C library's does, to the byte, as do
/// hundreds of runs of calls taken at random; and the replay says the same and writes
/// nothing.
#[test]
fn a_recorded_stream_opens_again_as_the_library_does() {
    const CODE: &str = r#"#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char text[262144];
static size_t length;

static void says(const char *form, ...) {
    va_list rest;
    va_start(rest, form);
    length += vsnprintf(text + length, sizeof text - length, form, rest);
    va_end(rest);
}

static void place(const char *name) {
    int file = open(name, O_CREAT | O_TRUNC | O_WRONLY, 0600);
    write(file, "0123456789", 10);
    close(file);
}

static void shows(const char *name) {
    char all[64] = {0};
    int file = open(name, O_RDONLY);
    long count = read(file, all, sizeof all - 1);
    close(file);
    says(" %s=%ld:%s", name, count, all);
}

static void uses(FILE *file, const char *mode) {
    int writes = mode[0] != 'r' || mode[1] == '+', reads = mode[0] == 'r' || mode[1] == '+', did;
    says(" at %ld", ftell(file));
    if (writes) did = fputs("XY", file) >= 0, says(" put %d at %ld", did, ftell(file));
    says(" seek %d", fseek(file, 2, SEEK_SET));
    if (writes) did = fputc('Z', file), says(" put %d at %ld", did, ftell(file));
    if (reads) {
        says(" seek %d", fseek(file, 0, SEEK_CUR));
        int got = getc(file);
        says(" got %d at %ld", got, ftell(file));
    } else {
        says(" got %d", getc(file));
    }
    did = ferror(file) != 0;
    says(" error %d closed %d", did, fclose(file));
}

static const char *modes[] = {"r", "r+", "w", "w+", "a", "a+"};
static unsigned state;

static unsigned any(unsigned below) {
    state = state * 1103515245 + 12345;
    return (state >> 16) % below;
}

/// Calls at random, but for a seek between a read and a write, as C asks.
static void at_random(unsigned seed) {
    static char most[5000];
    memset(most, 'M', sizeof most);
    state = seed;
    place("one");
    place("two");
    int mode = any(6), did = 0;
    FILE *file = fopen("one", modes[mode]);
    says("%u %s:", seed, modes[mode]);
    for (int turn = 0; turn < 16 && file; turn++) {
        int call = any(8), kind = call < 2 ? 1 : call < 4 ? 2 : 0;
        if (kind && did && kind != did) call = 4, kind = 0;
        long gave = 0;
        unsigned char some[40];
        if (call == 0) gave = getc(file);
        if (call == 1) {
            size_t count = fread(some, 1, any(40), file);
            for (size_t at = 0; at < count; at++) gave = gave * 31 % 65537 + some[at];
        }
        if (call == 2) gave = fputc('a' + any(26), file);
        if (call == 3) gave = fwrite(most, 1, any(4) ? any(40) : 4200, file);
        if (call == 4) gave = fseek(file, (long)any(9) - 4, SEEK_CUR);
        if (call == 5) gave = fseek(file, any(40), any(2) ? SEEK_SET : SEEK_END);
        if (call == 6) gave = ftell(file);
        if (call == 7) {
            const char *other = any(3) ? any(2) ? "one" : "two" : 0;
            mode = any(6);
            file = freopen(other, modes[mode], file);
            says(" %s-%s", other ? other : "same", modes[mode]);
            gave = file != 0;
        }
        if (call != 6) did = kind;
        says(" %d=%ld", call, gave);
    }
    if (file) says(" closed %d", fclose(file));
    const char *names[] = {"one", "two"};
    for (int each = 0; each < 2; each++) {
        long sum = 0, size = 0;
        FILE *made = fopen(names[each], "r");
        for (int next; (next = getc(made)) != EOF; size++) sum = (sum * 31 + next) % 65537;
        fclose(made);
        says(" %ld:%ld", size, sum);
    }
    says("\n");
}

void opens(void) {
    for (unsigned seed = 0; seed < 300; seed++) at_random(seed);
    for (int from = 0; from < 6; from++)
        for (int to = 0; to < 6; to++)
            for (int how = 0; how < 4; how++) {
                place("one");
                place("two");
                says("%s %s %d:", modes[from], modes[to], how);
                FILE *file = how == 3 ? fdopen(open("one", O_RDWR), modes[from]) : fopen("one", modes[from]);
                if (how == 1) setvbuf(file, 0, _IONBF, 0);
                says(" from %ld", ftell(file));
                if (from == 0) getc(file);
                else fputs("abc", file);
                says(" to %ld", ftell(file));
                file = freopen(how == 2 ? 0 : "two", modes[to], file);
                if (!file) {
                    says(" none\n");
                    continue;
                }
                if (how == 1 && to > 1) {
                    fputs("late", file);
                    shows("two");
                }
                uses(file, modes[to]);
                shows("one");
                shows("two");
                says("\n");
            }
    size_t at = 0;
    while (at < length) at += write(1, text + at, length - at);
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn opens()\n\nfn main() {\n    unsafe { opens() }\n}\n";
    for options in libraries() {
        let name = format!("replay-opens-again-{}", options.len());
        let Some(dir) = built_with_c(&name, CODE, program, options) else { return };
        let empty = |name: &str| {
            std::fs::create_dir(dir.join(name)).unwrap();
            dir.join(name)
        };
        let alone = ran_in(&dir, "NOT_RECORDED", &empty("alone"), &[]);
        assert_eq!((alone.0, alone.1.lines().count()), (Some(0), 444), "{alone:?}");
        let run = ran_in(&dir, "TONDO_RT_RECORD", &empty("real"), &[]);
        let differ = |other: &(Option<i32>, String, String)| {
            let lines = alone.1.lines().zip(other.1.lines()).filter(|(a, b)| a != b);
            lines.map(|(a, b)| format!("library: {a}\nhere:    {b}\n")).collect::<String>()
        };
        assert!(run == alone, "{options:?}, recorded:\n{}{}", differ(&run), run.2);
        let beside = empty("beside");
        let replay = ran_in(&dir, "TONDO_RT_REPLAY", &beside, &[]);
        assert!(replay == alone, "{options:?}, replayed:\n{}{}", differ(&replay), replay.2);
        assert_eq!(std::fs::read_dir(&beside).unwrap().count(), 0, "the replay wrote a file");
    }
}

/// The standard streams are the library's, and so is their `freopen`, in a static program
/// too: a recorded run reads and writes by them what a plain one does. The replay reads
/// again, and ends where one is to write a file.
#[test]
fn a_recorded_run_opens_the_standard_streams_again() {
    const CODE: &str = r#"#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

void opens(void) {
    char word[8] = {0}, line[40];
    printf("before\n");
    fflush(stdout);
    int same = freopen("/dev/null", "w", stderr) == stderr;
    fprintf(stderr, "to nobody\n");
    same += freopen("kept", "r", stdin) == stdin;
    int got = fgets(word, sizeof word, stdin) == word;
    snprintf(line, sizeof line, "%d %d %s\n", same, got, word);
    write(1, line, strlen(line));
    if (!getenv("LOGS")) return;
    freopen("log", "w", stdout);
    printf("in the log\n");
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn opens()\n\nfn main() {\n    unsafe { opens() }\n}\n";
    for options in libraries() {
        let name = format!("replay-standard-{}", options.len());
        let Some(dir) = built_with_c(&name, CODE, program, options) else { return };
        std::fs::write(dir.join("kept"), "a word").unwrap();
        let alone = ran_in(&dir, "NOT_RECORDED", &dir, &[]);
        assert_eq!(alone, (Some(0), "before\n2 1 a word\n".into(), String::new()), "{options:?}");
        assert_eq!(ran_in(&dir, "TONDO_RT_RECORD", &dir, &[]), alone, "{options:?}");
        assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[]), alone, "{options:?}");
        assert_eq!(ran_in(&dir, "TONDO_RT_RECORD", &dir, &[("LOGS", "1")]), alone, "{options:?}");
        assert_eq!(std::fs::read_to_string(dir.join("log")).unwrap(), "in the log\n", "{options:?}");
        std::fs::remove_file(dir.join("log")).unwrap();
        let (status, stdout, _) = ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[("LOGS", "1")]);
        // The standard error is nobody's by then.
        assert_eq!((status, stdout), (Some(70), alone.1), "{options:?}");
        assert!(!dir.join("log").exists(), "{options:?}: the replay wrote a file");
    }
}

/// A thread of C's that reads a stream of the program's: the replay reads the file again
/// there, from where the stream was, and ends if the stream is of no file.
#[test]
fn a_thread_of_c_reads_a_stream_of_the_program() {
    const CODE: &str = r#"#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char line[40];

static void *reads(void *file) {
    if (!fgets(line, sizeof line, file)) strcpy(line, "nothing\n");
    return 0;
}

static void read_there(FILE *file) {
    pthread_t thread;
    pthread_create(&thread, 0, reads, file);
    pthread_join(thread, 0);
    write(1, line, strlen(line));
}

void shares(void) {
    char word[8];
    FILE *file = fopen("kept", "r");
    read_there(file);
    fclose(file);
    // The program reads the first of it, and has its rest from where the thread was.
    file = fopen("kept", "r");
    setvbuf(file, 0, _IONBF, 0);
    fgets(word, 7, file);
    read_there(file);
    fgets(line, sizeof line, file);
    write(1, line, strlen(line));
    fclose(file);
    if (!getenv("PIPES")) return;
    int ends[2];
    pipe(ends);
    write(ends[1], "through\n", 8);
    read_there(fdopen(ends[0], "r"));
}
"#;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "extern fn shares()\n\nfn main() {\n    unsafe { shares() }\n}\n";
    let Some(dir) = built_with_c("replay-shared-stream", CODE, program, &["--debug"]) else { return };
    std::fs::write(dir.join("kept"), "first line\nsecond line\n").unwrap();
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[]);
    assert_eq!(run, (Some(0), "first line\nline\nsecond line\n".into(), String::new()));
    assert_eq!(ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[]), run);
    let run = ran_in(&dir, "TONDO_RT_RECORD", &dir, &[("PIPES", "1")]);
    assert_eq!(run, (Some(0), "first line\nline\nsecond line\nthrough\n".into(), String::new()));
    let (status, stdout, stderr) = ran_in(&dir, "TONDO_RT_REPLAY", &dir, &[("PIPES", "1")]);
    let why = "the replay ends here: the program reads a stream that it opened, which a recording does not have from \
               a thread of C's";
    assert!(stderr.contains(why), "{stdout}{stderr}");
    assert_eq!((status, stdout.as_str()), (Some(70), "first line\nline\nsecond line\n"), "{stderr}");
}

/// What `diagnostics.metrics()` gives is of the process, with the memory and
/// the descriptors of the runtime, which records in the run and reads in the
/// replay: the replay gives the program what the run had.
#[test]
fn a_replay_gives_the_metrics_of_its_run() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-metrics");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\nimport std.diagnostics\n\nfn main() {\n    console.eprintln(\"ready\")\n    \
        var kept: Array[String] = []\n    for round in 0..3 {\n        for n in 0..1000 {\n            \
        kept.push(\"text number {n}\")\n        }\n        for metric in diagnostics.metrics() {\n            \
        console.println(\"{round} {metric}\")\n        }\n    }\n    console.println(\"{kept.length()}\")\n    _ = console.readLine()\n}\n";
    let (tondo, mut errors, _) = recording_ready(&dir, "metrics", source, "off");
    let ran = common::ended(tondo.take(), "tondo run --record");
    let mut told = String::new();
    errors.read_to_string(&mut told).unwrap();
    let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(
        printed.contains("0 Metric { name: memory.held, value: ") && printed.ends_with("3000\n"),
        "{printed}{told}"
    );
    let (again, shown, said) = replayed_alone(&dir, "metrics");
    assert_eq!((again, &shown), (Some(0), &printed), "{said}");
}

/// Signals that a recorded program asked for do not end it, held in a task
/// that computes or not, however many come.
#[test]
fn a_recorded_run_that_listens_for_signals_goes_on() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-listens");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\nimport std.process\n\nfn main() {\n    \
        let signals = process.signals(process.Signal.Interrupt)\n    console.eprintln(\"ready\")\n    \
        var turns = 0\n    for n in 0..2000000 {\n        turns = (turns + n) % 1000003\n    }\n    \
        _ = signals.receive()\n    console.println(\"heard after {turns}\")\n    process.exit(7)\n}\n";
    let (tondo, mut errors, program) = recording_ready(&dir, "listens", source, "off");
    soon("the end of listens", || ended(program) || unsafe { libc::kill(program, libc::SIGINT) } != 0);
    let ran = common::ended(tondo.take(), "tondo run --record");
    let mut told = String::new();
    errors.read_to_string(&mut told).unwrap();
    let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert_eq!(ran.status.code(), Some(7), "{printed}{told}");
    assert!(printed.starts_with("heard after "), "{printed}{told}");
    let (again, shown, said) = replayed_alone(&dir, "listens");
    assert_eq!((again, &shown), (Some(7), &printed), "{said}");
}

/// `kill -QUIT` of a recorded run does what it does in any run: with
/// `TONDO_DUMP`, a dump, and the program goes on and replays whole, as the dump
/// is no part of its recording; without, it says where the tasks are and ends
/// the program, and the recording has all until there.
#[test]
fn a_recorded_run_answers_a_quit() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-quit");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    let source = "import std.console\nimport std.time\n\nfn ticks(): Int {\n    var turns = 0\n    \
        for n in 0..300000 {\n        turns = (turns + n) % 1000003\n        if n % 100000 == 0 {\n            \
        time.sleep(time.milliseconds(1))\n        }\n    }\n    turns\n}\n\nfn main() {\n    \
        console.println(\"printed\")\n    console.eprintln(\"ready\")\n    let job = spawn ticks()\n    \
        let counted = ticks() + job.wait()\n    console.println(\"counted {counted}\")\n    \
        let line = console.readLine() ?? \"nothing\"\n    console.println(\"read {line}\")\n}\n";
    let dumps = dir.join("dumps");
    let (mut tondo, mut errors, program) = recording_ready(&dir, "dumped", source, dumps.to_str().unwrap());
    for _ in 0..3 {
        assert_eq!(unsafe { libc::kill(program, libc::SIGQUIT) }, 0);
        let mut said = String::new();
        while !said.contains("a dump of the program is in ") {
            assert!(errors.read_line(&mut said).unwrap() > 0, "no dump: {said}");
        }
    }
    let _ = std::io::Write::write_all(&mut tondo.stdin.take().unwrap(), b"on\n");
    let ran = common::ended(tondo.take(), "tondo run --record");
    let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert_eq!(ran.status.code(), Some(0), "{printed}");
    assert!(printed.ends_with("read on\n"), "{printed}");
    assert_eq!(std::fs::read_dir(&dumps).unwrap().count(), 3);
    let (again, shown, said) = replayed_alone(&dir, "dumped");
    assert_eq!((again, &shown), (Some(0), &printed), "{said}");
    let (tondo, mut errors, program) = recording_ready(&dir, "asked", source, "off");
    assert_eq!(unsafe { libc::kill(program, libc::SIGQUIT) }, 0);
    // Before `ended`, which closes its input: at that end it would finish.
    let mut told = String::new();
    errors.read_to_string(&mut told).unwrap();
    let ran = common::ended(tondo.take(), "tondo run --record");
    let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert_eq!(ran.status.code(), Some(131), "{printed}{told}");
    assert!(told.contains("SIGQUIT: where the tasks are") && printed.starts_with("printed\n"), "{printed}{told}");
    let (again, shown, said) = replayed_alone(&dir, "asked");
    assert_eq!((again, &shown), (Some(131), &printed), "{said}");
}

/// What a recording holds of its run, its environment and what the program
/// read, is its user's alone also in a directory that others read, and where
/// an older recording was.
#[test]
fn a_recording_is_its_users_in_any_directory() {
    use std::os::unix::fs::PermissionsExt;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-open");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("open.rec")).unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let everyones = |path: &Path, mode| std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    everyones(&dir.join("open.rec"), 0o755);
    for file in ["run.json", "calls"] {
        std::fs::write(dir.join("open.rec").join(file), "older").unwrap();
        everyones(&dir.join("open.rec").join(file), 0o644);
    }
    let source = "import std.console\n\nfn main() {\n    console.eprintln(\"ready\")\n    _ = console.readLine()\n}\n";
    let (tondo, _errors, _) = recording_ready(&dir, "open", source, "off");
    assert!(common::ended(tondo.take(), "tondo run --record").status.success());
    assert_eq!(mode(&dir.join("open.rec")), 0o755);
    for file in ["run.json", "calls"] {
        assert_eq!(mode(&dir.join("open.rec").join(file)), 0o600, "{file}");
    }
    assert_eq!(replayed_alone(&dir, "open").0, Some(0));
}

/// `kill -QUIT` ends a program whose output nobody reads, recorded or not:
/// what it left to print is waited for no longer than its report is.
#[test]
fn a_quit_ends_a_program_whose_output_nobody_reads() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("quit-unread");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\n\nfn main() {\n    console.eprintln(\"ready\")\n    var n = 0\n    for {\n        \
        n += 1\n        console.println(\"line {n}\")\n    }\n}\n";
    std::fs::write(dir.join("unread.to"), source).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "unread.to", "--debug", "--output", "unread"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for recorded in [false, true] {
        let (reader, writer) = std::io::pipe().unwrap();
        let mut command = common::command(dir.join("unread"));
        command.env("TONDO_DUMP", "off").stdout(writer).stderr(Stdio::piped());
        if recorded {
            command.env("TONDO_RT_RECORD", dir.join("calls")).env("TONDO_RT_SCHEDULE", "7");
        }
        let program = Started::new(command.spawn().unwrap());
        // It holds the pipe's other end until here.
        drop(command);
        // Full: no write of a line is taken any more.
        soon("a full output", || {
            let mut held = 0;
            unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&reader), libc::FIONREAD, &mut held) };
            let before = held;
            // Time is what is under test: nothing more goes in meanwhile.
            std::thread::sleep(Duration::from_millis(50));
            unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&reader), libc::FIONREAD, &mut held) };
            held > 0 && held == before
        });
        assert_eq!(unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) }, 0);
        let ran = common::ended(program.take(), &format!("the program, recorded: {recorded}"));
        let said = String::from_utf8_lossy(&ran.stderr);
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(ran.status.signal(), Some(libc::SIGQUIT), "{said}");
        assert!(said.contains("SIGQUIT: where the tasks are"), "recorded: {recorded}: {said}");
        drop(reader);
    }
}

const QUITS: &str = r#"import std.console
import std.env

fn computes() {
    var n = 0
    for n >= 0 {
        n = (n + 1) % 1_000_003
    }
}

fn calls() {
    for true {
        console.eprintln("called")
    }
}

fn main() {
    console.eprintln("ready")
    if env.args()[0] == "calls" {
        calls()
    }
    for _ in 0..300 {
        spawn detached computes()
    }
    console.eprintln("spawned")
    computes()
}
"#;

/// `kill -QUIT` says where every task is, also in a release build: one that
/// computes, which the signal finds at any instruction and not at a call, and
/// one that has not run yet were left out.
#[test]
fn a_quit_says_where_every_task_is() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("quit-every");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("quits.to"), QUITS).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "quits.to", "--output", "quits"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let quits = |how: &str, last: &str| {
        let mut command = common::command(dir.join("quits"));
        command.arg(how).env("TONDO_DUMP", "off").env("TONDO_WORKERS", "1").stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut errors = BufReader::new(child.stderr.take().unwrap());
        let program = Started::new(child);
        let mut said = String::new();
        while said != last {
            said.clear();
            assert!(errors.read_line(&mut said).unwrap() > 0, "{how}: it ended");
        }
        if how == "calls" {
            // Until it waits in the call for whoever reads.
            let mut before = -1;
            until("the pipe full", || {
                let mut held = 0;
                let pipe = std::os::fd::AsRawFd::as_raw_fd(errors.get_ref());
                unsafe { libc::ioctl(pipe, libc::FIONREAD, &mut held) };
                (held > 0 && std::mem::replace(&mut before, held) == held).then_some(())
            });
        }
        assert_eq!(unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) }, 0);
        said.clear();
        errors.read_to_string(&mut said).unwrap();
        common::ended(program.take(), "a program asked where it is");
        said.replace("called\n", "")
    };
    let main_at = |said: &str| {
        let at = said.lines().skip_while(|line| !line.starts_with("task 1 (main) ")).nth(1).unwrap_or_default();
        at.trim().to_string()
    };
    let said = quits("calls", "ready\n");
    assert!(main_at(&said).starts_with("calls  quits.to:1"), "{said}");
    let said = quits("computes", "spawned\n");
    assert!(main_at(&said).contains("  quits.to:"), "{said}");
    assert_eq!(said.lines().filter(|line| line.starts_with("task ")).count(), 301, "{said}");
    assert!(said.contains(" ready, at no place of the program\n"), "{said}");
}

/// A reader that is slow but reads has all that the program left to print as
/// `kill -QUIT` ends it: only one that takes nothing is not waited for.
#[test]
fn a_quit_gives_a_slow_reader_what_was_left_to_print() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("quit-slow");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // It says that it printed them by closing its input, a call that does not
    // wait: a worker with nothing else to do delivers what is printed itself.
    let source = "import std.console\nimport std.ffi\n\nextern fn close(file: ffi.CInt): ffi.CInt\n\nfn main() {\n    \
        for n in 0..5900 {\n        console.println(\"line {n}\")\n    }\n    _ = unsafe { close(0) }\n    var x = 1\n    \
        for {\n        x = (x * 31 + 7) % 1000003\n        if x == -1 {\n            break\n        }\n    }\n}\n";
    std::fs::write(dir.join("left.to"), source).unwrap();
    // In a release build the lines wait in the program's buffer.
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "left.to", "--output", "left"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let (mut reader, mut writer) = std::io::pipe().unwrap();
    // The pipe is full: all that is left waits for the reader.
    let pipe = std::os::fd::AsRawFd::as_raw_fd(&writer);
    assert_eq!(unsafe { libc::fcntl(pipe, libc::F_SETFL, libc::O_NONBLOCK) }, 0);
    while writer.write(&[b'x'; 1024]).is_ok() {}
    assert_eq!(unsafe { libc::fcntl(pipe, libc::F_SETFL, 0) }, 0);
    let mut command = common::command(dir.join("left"));
    command.env("TONDO_DUMP", "off").stdin(Stdio::piped()).stdout(writer).stderr(Stdio::piped());
    let mut program = Started::new(command.spawn().unwrap());
    drop(command);
    let mut input = program.stdin.take().unwrap();
    common::until("the end of its input", || input.write_all(b".").is_err().then_some(()));
    let program = program.take();
    assert_eq!(unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) }, 0);
    let (mut printed, mut part) = (Vec::new(), [0; 4096]);
    loop {
        match reader.read(&mut part).unwrap() {
            0 => break,
            count => printed.extend_from_slice(&part[..count]),
        }
        // Time is what is under test: over two seconds in all, and far less
        // than one between two reads.
        std::thread::sleep(Duration::from_millis(150));
    }
    common::ended(program, "the program");
    let lines: String = (0..5900).map(|n| format!("line {n}\n")).collect();
    let printed = String::from_utf8(printed).unwrap();
    assert!(printed.trim_start_matches('x') == lines, "it ends at {:?}", printed.lines().last());
}

/// Threads of C that print and a program that prints too do not wait for each
/// other in a recorded run, one with the output and the other with the turn,
/// and its replay prints the same until `main` ends: from there the threads go
/// on for as long as the process takes to end.
#[test]
fn threads_of_c_that_print_record_and_replay_whole() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <pthread.h>
#include <unistd.h>

static void (*called)(void *);
static void *context;

static void *calls(void *given) {
    for (int turn = 0;; turn++) {
        usleep(50 * (1 + ((long)given + turn) % 5));
        called(context);
    }
}

void start(void (*call)(void *), void *argument) {
    called = call;
    context = argument;
    for (long each = 0; each < 4; each++) {
        pthread_t thread;
        pthread_create(&thread, 0, calls, (void *)each);
        pthread_detach(thread);
    }
}
";
    const PROGRAM: &str = "import std.console
import std.ffi
import std.sync
import std.time

extern fn start(call: extern fn(Pointer[ffi.Void]?), context: Pointer[ffi.Void]?)

unsafe fn called(context: Pointer[ffi.Void]?) {
    console.println(\"called\")
    match context {
        some(data) => ffi.fromContext[sync.Atomic[Bool]](data).store(true)
        none => {}
    }
}

fn main() {
    let printed = sync.Atomic(false)
    unsafe { start(called, ffi.context(printed)) }
    // On until a thread of C has printed, which a busy machine starts late.
    var turn = 0
    for turn < 200 or not printed.load() {
        console.println(\"main {turn}\")
        time.sleep(time.microseconds(100))
        turn += 1
    }
    console.println(\"ends\")
}
";
    let Some(dir) = built_with_c("threads-print", CODE, PROGRAM, &["--debug"]) else { return };
    let run = |mode: &str, round: usize| {
        let mut program = common::command(dir.join("app"));
        program.env(mode, dir.join(format!("calls{round}"))).env("TONDO_RT_SCHEDULE", format!("{:x}", 7919 * round));
        program.env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(program.spawn().unwrap(), &format!("{mode} {round}"));
        let said = String::from_utf8_lossy(&ran.stderr);
        assert_eq!(ran.status.code(), Some(0), "{mode} {round}: {said}");
        let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
        printed.split_once("ends\n").unwrap_or_else(|| panic!("{mode} {round}: {printed}{said}")).0.to_string()
    };
    for round in 1..=8 {
        let printed = run("TONDO_RT_RECORD", round);
        assert!(printed.contains("called\n"), "no thread of C printed: {printed}");
        assert_eq!(run("TONDO_RT_REPLAY", round), printed, "round {round}");
    }
}

/// A thread of C that calls the program as it ends, once its recording is
/// written, prints in the replay as in the run, which both end by themselves,
/// as does what a handler of C's does then.
/// The handlers of the program's exit say when: the one of `start` runs before
/// the runtime's, which writes the recording, and that of the constructor
/// after it.
#[test]
fn a_thread_of_c_past_the_end_of_a_recording_goes_on() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <pthread.h>
#include <stdlib.h>
#include <time.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t moved = PTHREAD_COND_INITIALIZER;
static int step;
static void (*called)(void *);

static void at(int now) {
    pthread_mutex_lock(&lock);
    step = now;
    pthread_cond_broadcast(&moved);
    pthread_mutex_unlock(&lock);
}

static void until(int then) {
    pthread_mutex_lock(&lock);
    while (step < then) {
        pthread_cond_wait(&moved, &lock);
    }
    pthread_mutex_unlock(&lock);
}

static void *calls(void *given) {
    until(1);
    called(0);
    at(4);
    return given;
}

/* The program is in its call, before the recording is written. */
static void before(void) {
    at(1);
    until(2);
}

void inside(void) {
    at(2);
    until(3);
}

/* It reads the clock too, as the program would. */
static void after(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    at(3);
    until(4);
}

__attribute__((constructor)) static void first(void) {
    atexit(after);
}

void start(void (*call)(void *)) {
    pthread_t thread;
    called = call;
    atexit(before);
    pthread_create(&thread, 0, calls, 0);
    pthread_detach(thread);
}
";
    const PROGRAM: &str = "import std.console
import std.ffi

extern fn start(call: extern fn(Pointer[ffi.Void]?))
extern fn inside()

unsafe fn called(_: Pointer[ffi.Void]?) {
    unsafe { inside() }
    console.println(\"called\")
}

fn main() {
    unsafe { start(called) }
    console.println(\"ends\")
}
";
    let Some(dir) = built_with_c("threads-end", CODE, PROGRAM, &["--debug"]) else { return };
    for mode in ["TONDO_RT_RECORD", "TONDO_RT_REPLAY"] {
        let mut program = common::command(dir.join("app"));
        program.env(mode, dir.join("calls")).env("TONDO_DUMP", "off").stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(program.spawn().unwrap(), mode);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let (printed, said) = (text(&ran.stdout), text(&ran.stderr));
        assert_eq!((ran.status.code(), printed.as_str(), said.as_str()), (Some(0), "ends\ncalled\n", ""), "{mode}");
    }
}

/// A second signal that comes as the program ends by itself ends the run, and
/// its replay, which would end by itself too, ends with the status of the run.
/// The recording is one whose program ended, with the end that such a signal
/// adds.
#[test]
fn a_replay_that_ends_by_itself_ends_as_a_run_cut_there() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-cut-late");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ends = [("returns", "", 0), ("panics", "    panic(\"ends\")\n", 101)];
    for (name, end, status) in ends {
        let source = format!(
            "import std.console\n\nfn main() {{\n    console.eprintln(\"ready\")\n    \
             _ = console.readLine()\n    console.println(\"printed\")\n{end}}}\n"
        );
        let (tondo, _errors, _) = recording_ready(&dir, name, &source, "off");
        let ran = common::ended(tondo.take(), "tondo run --record");
        assert_eq!((ran.status.code(), &ran.stdout[..]), (Some(status), &b"printed\n"[..]), "{name}");
        assert_eq!(replayed_alone(&dir, name).0, Some(status), "{name}");
        let calls = dir.join(format!("{name}.rec/calls"));
        const END: u32 = 0x454e_4421;
        let mut end = [&END.to_le_bytes()[..], &(u64::MAX / 2).to_le_bytes(), &143i64.to_le_bytes()].concat();
        end.extend([0; 5]);
        let length = (end.len() as u32).to_le_bytes();
        let whole = [&std::fs::read(&calls).unwrap()[..], &length, &length, &end].concat();
        std::fs::write(&calls, whole).unwrap();
        let (again, shown, said) = replayed_alone(&dir, name);
        assert_eq!((again, &shown[..]), (Some(143), "printed\n"), "{name}: {said}");
    }
}

/// A handler of C's that does not return as the program exits holds the end of
/// a recorded run past the time its cleanups had, and a second signal ends it
/// then too, as it does before and in a run that is not recorded.
#[test]
fn a_second_signal_ends_a_recorded_run_that_cannot_exit() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let code = "#include <stdlib.h>\n#include <unistd.h>\n\nstatic void stays(void) {\n    for (;;) {\n        \
        pause();\n    }\n}\n\nvoid arm(void) {\n    atexit(stays);\n}\n";
    let program = "import std.console\n\nextern fn arm()\n\nfn main() {\n    unsafe { arm() }\n    \
        console.eprintln(\"ready\")\n}\n";
    let Some(dir) = built_with_c("cannot-exit", code, program, &["--debug"]) else { return };
    let calls = dir.join("calls");
    let mut app = common::command(dir.join("app"));
    app.env("TONDO_RT_RECORD", &calls).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off");
    let mut app = Started::new(app.stderr(Stdio::piped()).spawn().unwrap());
    let mut errors = BufReader::new(app.stderr.take().unwrap());
    let mut said = String::new();
    assert!(errors.read_line(&mut said).unwrap() > 0 && said == "ready\n", "{said}");
    let pid = app.id() as i32;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    // Once its time is over the recording has its end, the last of the file.
    let end = 0x454e_4421u32.to_le_bytes();
    soon("the end in the recording", || {
        let file = std::fs::read(&calls).unwrap();
        file.len() > 25 && file[file.len() - 25..].starts_with(&end)
    });
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let ran = common::ended(app.take(), "a run that cannot exit");
    assert_eq!(ran.status.code(), Some(130));
}

/// A run that a signal ends as it prints replays all that it printed, to its
/// last line: the recording has the write under way as the signal came.
#[test]
fn a_run_cut_as_it_prints_replays_its_last_line() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-prints");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\n\nfn main() {\n    console.eprintln(\"ready\")\n    var n = 0\n    for {\n        \
        n += 1\n        console.println(\"line {n}\")\n    }\n}\n";
    std::fs::write(dir.join("prints.to"), source).unwrap();
    for round in 0..8 {
        let (name, printed) = (format!("prints{round}"), dir.join(format!("printed{round}")));
        let output = std::fs::File::create(&printed).unwrap();
        let (tondo, _errors, program) = recording_of(&dir, &name, "prints.to", "off", output.into());
        // The first by its turn or not, and the second as it prints.
        interrupts_twice(program);
        assert_eq!(common::ended(tondo.take(), "tondo run --record").status.code(), Some(130), "{name}");
        let printed = std::fs::read_to_string(&printed).unwrap();
        let (again, shown, said) = replayed_alone(&dir, &name);
        assert_eq!(again, Some(130), "{name}: {said}");
        let last = |text: &str| text.lines().last().map(str::to_string);
        assert!(shown == printed, "{name}: the run ended at {:?}, its replay at {:?}", last(&printed), last(&shown));
    }
}

/// Stopping the world reads the clock for as long as another thread takes to
/// come to its safe point, which no recording holds as the program's: neither of
/// a profile of the tasks, whose own time is the one read, nor of a collection.
/// With one more or one less, a replay met another call than the next.
#[test]
fn a_recording_has_no_clock_of_a_stopped_world() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("record-stops");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console
import std.diagnostics
import std.profile
import std.sync

type Node = {
    next: sync.Mutex[Ref[Node]?]
}

fn main() {
    console.eprintln(\"a profile\")
    _ = profile.tasks()
    console.eprintln(\"collections\")
    for _ in 0..3000 {
        let node = Ref(Node { next: sync.Mutex(none) })
        node.value.next.update(
            (next) {
                next = node
            },
        )
    }
    console.eprintln(\"the collections end\")
    console.println(\"{diagnostics.metrics()}\")
}
";
    std::fs::write(dir.join("stops.to"), source).unwrap();
    let mut record = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = record.args(["run", "--record", "run", "stops.to"]).current_dir(&dir).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let said = String::from_utf8_lossy(&ran.stdout);
    let counted = said.split("collector.collections").nth(1).expect("the metric of the collections");
    let counted: String =
        counted.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    assert!(counted.parse::<u32>().unwrap() > 0, "no collection came: {said}");
    let (_, calls) = common::recorded_calls(&dir.join("run/calls"));
    let (write, clock) = (common::recorded_id("write"), common::recorded_id("clock_gettime"));
    let wrote = |at: usize| i64::from_le_bytes(calls[at + 12..at + 20].try_into().unwrap());
    let each = common::each_call(&calls);
    let place = |line: &str| {
        let line = line.len() as i64 + 1;
        each.iter().position(|&(at, id)| id == write && wrote(at) == line).expect("the write of a line")
    };
    let clocks = |from: &str, to: &str| each[place(from)..place(to)].iter().filter(|&&(_, id)| id == clock).count();
    assert_eq!(clocks("a profile", "collections"), 1, "of the profile");
    assert_eq!(clocks("collections", "the collections end"), 0, "of the collections");
}

/// How the debug build `app` in `dir` ended with `limit` kilobytes of address
/// space, recorded to `calls` or replayed from it, as `mode` says: its signal,
/// and what it wrote.
#[cfg(target_os = "linux")]
fn ran_with(dir: &Path, limit: &str, mode: &str, calls: &str) -> (Option<i32>, String, String) {
    use std::os::unix::process::ExitStatusExt;
    let mut app = common::command("sh");
    app.args(["-c", &format!("ulimit -c 0; ulimit -v {limit}; exec ./app")]).current_dir(dir);
    app.env(mode, dir.join(calls)).env("TONDO_RT_SCHEDULE", "1").env("TONDO_DUMP", "off");
    let app = app.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let ended = common::ended(app, mode);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (ended.status.signal(), text(&ended.stdout), text(&ended.stderr))
}

/// A recorded run that finds no memory collects its garbage and goes on, as any
/// other, and ends where none is left. Its replay does as the recording says at
/// the same allocations, with all the memory of its machine: it lets go of the
/// garbage there, and has no block where the run had none. The run ended at its
/// first shortage, with no memory left to start the collector's thread, and the
/// replay went on past the end of the recording.
#[cfg(target_os = "linux")]
#[test]
fn a_recorded_run_short_of_memory_replays_alike() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("record-short");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console
import std.sync

type Blob = {
    data: Array[Int]
    ends: Sender[Unit]
    next: sync.Mutex[Ref[Blob]?]
}

/// Makes 16 MB of garbage in a cycle, and gives what closes once it went.
fn waste(n: Int): Receiver[Unit] {
    let (ends, end) = channel[Unit](1)
    let blob = Ref(Blob { data: [n].repeat(2_000_000), ends, next: sync.Mutex(none) })
    blob.value.next.set(blob)
    end
}

fn main() {
    var left: Array[Receiver[Unit]] = []
    for n in 0..100 {
        left.push(waste(n))
        let went = left.count(end => end.isClosed())
        console.println(\"made {n}, {went} went\")
    }
    console.println(\"the garbage went\")
    var kept: Array[Array[Int]] = []
    for n in 0..100 {
        kept.push([n].repeat(2_000_000))
        console.println(\"kept {n}\")
    }
    console.println(\"{kept.length()}\")
}
";
    std::fs::write(dir.join("short.to"), source).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "--debug", "-o", "app", "short.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = |limit: &str, mode: &str, calls: &str| ran_with(&dir, limit, mode, calls);
    // A machine too busy to end a collection within its second ends the run at
    // the first shortage: then once more.
    let recorded = || ran("1500000", "TONDO_RT_RECORD", "calls");
    let went = |run: &(Option<i32>, String, String)| run.1.contains("the garbage went");
    let (ended, printed, said) = (0..20).map(|_| recorded()).find(went).unwrap_or_else(recorded);
    if ended.is_none() && printed.ends_with("kept 99\n100\n") {
        // An emulator, which keeps no limit of address space.
        return;
    }
    assert!(ended == Some(libc::SIGABRT) && printed.contains("the garbage went\nkept 0\n"), "{printed}{said}");
    assert!(said.contains("memory allocation of 16000032 bytes failed"), "{said}");
    assert!(!printed.contains("made 99, 0 went"), "no garbage went: {printed}");
    let (again, shown, said) = ran("unlimited", "TONDO_RT_REPLAY", "calls");
    assert_eq!((again, &shown), (ended, &printed), "{said}");
    // What came of the first shortage is what the recording says, also where a
    // collection would have ended in time.
    let (magic, mut calls) = common::recorded_calls(&dir.join("calls"));
    let short = common::recorded_id("memory");
    let first = common::each_call(&calls).into_iter().find(|&(_, id)| id == short).expect("a shortage").0;
    let refused = 16_000_032i64 << 2;
    assert_eq!(calls[first + 12..first + 20], (refused | 3).to_le_bytes(), "a collection ended, and the block came");
    calls[first + 12..first + 20].copy_from_slice(&refused.to_le_bytes());
    let length = (calls.len() as u32).to_le_bytes();
    std::fs::write(dir.join("refused"), [&magic[..], &length, &length, &calls].concat()).unwrap();
    // It says so where the run went on, which ends the replay.
    let (_, shown, said) = ran("unlimited", "TONDO_RT_REPLAY", "refused");
    assert!(said.starts_with("memory allocation") && said.contains("the replay ends here"), "{shown}{said}");
    assert!(printed.starts_with(&shown) && !shown.contains("the garbage went"), "{shown}");
}

/// Which of two allocations of one size in one statement found no memory is in
/// the recording, as the program may look between them at what the collection
/// let go of; and a replay that cannot tell which it was says so.
#[cfg(target_os = "linux")]
#[test]
fn a_replay_runs_short_at_the_allocation_its_run_did() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("record-short-which");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console
import std.sync

type Blob = {
    data: Array[Int]
    more: Array[Int]
    ends: Sender[Unit]
    next: sync.Mutex[Ref[Blob]?]
}

fn main() {
    // One block apart, so that the shortages come at the second of the two.
    let extra = [7].repeat(2_000_000)
    let (first, end) = channel[Unit](1)
    let old = Ref(Blob { data: [0], more: [0], ends: first, next: sync.Mutex(none) })
    old.value.next.set(old)
    var last = end
    for n in 0..60 {
        let (ends, coming) = channel[Unit](1)
        let made = ([n].repeat(2_000_000), last.isClosed(), [n].repeat(2_000_000))
        let after = last.isClosed()
        console.println(\"{n} between {made.1} after {after}\")
        let blob = Ref(Blob { data: made.0, more: made.2, ends, next: sync.Mutex(none) })
        blob.value.next.set(blob)
        last = coming
    }
    console.println(\"{extra.length()}\")
}
";
    std::fs::write(dir.join("which.to"), source).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "--debug", "-o", "app", "which.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // Until one ran short at the second: at which it does is of the machine.
    let second = |run: &(Option<i32>, String, String)| run.1.contains("between false after true");
    let recorded = |extra: usize| ran_with(&dir, &(1_500_000 + extra * 5_000).to_string(), "TONDO_RT_RECORD", "calls");
    let Some((ended, printed, _)) = (0..20).map(recorded).find(second) else {
        let (ended, printed, said) = recorded(0);
        // An emulator, which keeps no limit of address space.
        let (_, calls) = common::recorded_calls(&dir.join("calls"));
        let short = common::each_call(&calls).iter().any(|&(_, id)| id == common::recorded_id("memory"));
        assert!(!short && ended.is_none(), "never at the second: {printed}{said}");
        return;
    };
    let (again, shown, said) = ran_with(&dir, "unlimited", "TONDO_RT_REPLAY", "calls");
    assert_eq!((again, &shown), (ended, &printed), "{said}");
    let (magic, mut calls) = common::recorded_calls(&dir.join("calls"));
    let short = common::recorded_id("memory");
    let first = common::each_call(&calls).into_iter().find(|&(_, id)| id == short).expect("a shortage").0;
    calls[first + 20..first + 24].copy_from_slice(&0i32.to_le_bytes());
    let length = (calls.len() as u32).to_le_bytes();
    std::fs::write(dir.join("none"), [&magic[..], &length, &length, &calls].concat()).unwrap();
    let (_, shown, said) = ran_with(&dir, "unlimited", "TONDO_RT_REPLAY", "none");
    assert!(said.contains("cannot tell which of its allocations"), "{shown}{said}");
    assert!(printed.starts_with(&shown), "{shown}");
}

/// What the output took at once of a write is what its replay shows, as the
/// program goes on from there: C that writes the rest had it twice, and one
/// that failed showed all the same.
#[test]
fn a_replay_shows_what_a_write_wrote() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

static char *letters(void) {
    char *bytes = malloc(1 << 20);
    for (int at = 0; at < 1 << 20; at++) bytes[at] = 'a' + at % 23;
    return bytes;
}

// The pipe takes a part of the first, and nothing of the second.
void writes(void) {
    char *bytes = letters();
    ssize_t written = write(1, bytes, 1 << 20);
    if (written > 0) write(1, bytes + written, (1 << 20) - written);
}

void gathers(void) {
    char *bytes = letters();
    struct iovec parts[2] = {{bytes, 1000}, {bytes + 1000, (1 << 20) - 1000}};
    if (writev(1, parts, 2) > 0) writev(1, parts, 2);
}
";
    for (name, call) in [("replay-part", "writes"), ("replay-parts", "gathers")] {
        let program = format!("extern fn {call}()\n\nfn main() {{\n    unsafe {{ {call}() }}\n}}\n");
        let Some(dir) = built_with_c(name, CODE, &program, &["--debug"]) else { return };
        let command = |mode: &str| {
            let mut program = common::command(dir.join("app"));
            program.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off");
            program.stdin(Stdio::null()).stderr(Stdio::piped());
            program
        };
        let (mut reader, writer) = std::io::pipe().unwrap();
        let pipe = std::os::fd::AsRawFd::as_raw_fd(&writer);
        assert_eq!(unsafe { libc::fcntl(pipe, libc::F_SETFL, libc::O_NONBLOCK) }, 0);
        let mut run = command("TONDO_RT_RECORD");
        let started = run.stdout(writer).spawn().unwrap();
        drop(run);
        // Read once it ended, so that the pipe had room for the first alone.
        let ran = common::ended(started, name);
        assert!(ran.status.success(), "{name}: {}", String::from_utf8_lossy(&ran.stderr));
        let mut printed = Vec::new();
        reader.read_to_end(&mut printed).unwrap();
        assert!((1001..1 << 20).contains(&printed.len()), "{name}: the pipe took {} bytes", printed.len());
        let replayed = common::ended(command("TONDO_RT_REPLAY").stdout(Stdio::piped()).spawn().unwrap(), name);
        assert!(replayed.status.success(), "{name}: {}", String::from_utf8_lossy(&replayed.stderr));
        assert!(
            replayed.stdout == printed,
            "{name}: {} bytes in the run, {} in its replay",
            printed.len(),
            replayed.stdout.len()
        );
    }
}

/// A replayed write leaves `errno` as the run's did, though the replay's own
/// output, which does not wait, was full as it was shown.
#[test]
fn a_replayed_write_keeps_errno() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

void writes(void) {
    char *bytes = calloc(200000, 1);
    errno = 0;
    ssize_t written = write(1, bytes, 200000);
    int error = errno;
    dprintf(2, \"wrote %zd, errno %d\\n\", written, error);
}
";
    let program = "extern fn writes()\n\nfn main() {\n    unsafe { writes() }\n}\n";
    let Some(dir) = built_with_c("replay-errno", CODE, program, &["--debug"]) else { return };
    let command = |mode: &str, output: Stdio| {
        let mut program = common::command(dir.join("app"));
        program.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off");
        program.stdin(Stdio::null()).stdout(output).stderr(Stdio::piped());
        program.spawn().unwrap()
    };
    let said = |ran: std::process::Output| String::from_utf8_lossy(&ran.stderr).into_owned();
    let run = common::ended(command("TONDO_RT_RECORD", Stdio::piped()), "the run");
    assert_eq!((run.stdout.len(), said(run).as_str()), (200000, "wrote 200000, errno 0\n"));
    let (mut reader, writer) = std::io::pipe().unwrap();
    let pipe = std::os::fd::AsRawFd::as_raw_fd(&writer);
    assert_eq!(unsafe { libc::fcntl(pipe, libc::F_SETFL, libc::O_NONBLOCK) }, 0);
    let mut replay = Started::new(command("TONDO_RT_REPLAY", writer.try_clone().unwrap().into()));
    // Read a little each time that it is full, so that the replay finds it so.
    let mut takes = libc::pollfd { fd: pipe, events: libc::POLLOUT, revents: 0 };
    for _ in 0..4 {
        until("a full pipe", || {
            assert!(replay.try_wait().unwrap().is_none(), "the replay ended with its output full");
            (unsafe { libc::poll(&mut takes, 1, 0) } == 0).then_some(())
        });
        reader.read_exact(&mut [0; 8192]).unwrap();
    }
    drop(writer);
    let mut left = Vec::new();
    reader.read_to_end(&mut left).unwrap();
    assert_eq!(left.len(), 200000 - 4 * 8192);
    assert_eq!(said(common::ended(replay.take(), "the replay")), "wrote 200000, errno 0\n");
}

/// Holds the write of the line "held", `after` it is made or `before`, or the
/// recorder's own as it stores the run, for a while (`stores`) or for longer than
/// its end waits (`forever`); and says which first.
const HOLDS: &str = "#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

typedef ssize_t writes(int, const void *, size_t);

static void waits(int seconds) {
    // The signal comes meanwhile, and ends each sleep.
    struct timespec left = {seconds, 0};
    while (nanosleep(&left, &left)) {}
}

static ssize_t held(writes *real, int file, const void *bytes, size_t count) {
    static int stored;
    const char *when = getenv(\"HOLDS\");
    int stores = when && (*when == 's' || *when == 'f' || *when == 'p');
    if (when && *when == 'l' && file > 2 && count == 4 && !stored++) {
        ssize_t written = real(file, bytes, count);
        waits(1);
        return written;
    }
    if (stores && file > 2 && count == 4 && !stored++) {
        ssize_t written = real(file, bytes, count);
        real(2, \"stores\\n\", 7);
        waits(*when == 's' ? 8 : 300);
        return written;
    }
    if (!when || file != 1 || count != 5 || memcmp(bytes, \"held\\n\", 5)) return real(file, bytes, count);
    ssize_t written = *when == 'b' ? 0 : real(file, bytes, count);
    real(2, \"holds\\n\", 6);
    if (!stores || *when == 'p') waits(*when == 'l' || *when == 'p' ? 8 : 3);
    return *when == 'b' ? real(file, bytes, count) : written;
}

#if defined(__APPLE__)
static ssize_t late(int file, const void *bytes, size_t count) { return held(write, file, bytes, count); }
__attribute__((used, section(\"__DATA,__interpose\"))) static const void *const instead[2] = {
    (const void *)late, (const void *)write};
#else
ssize_t write(int file, const void *bytes, size_t count) {
    return held((writes *)dlsym(RTLD_NEXT, \"write\"), file, bytes, count);
}
#endif
";

/// Prints that line and computes for good.
const HELD_LINE: &str = "import std.console

fn main() {
    console.println(\"held\")
    var x = 1
    for {
        x = (x * 31 + 7) % 1000003
        if x == -1 {
            break
        }
    }
}
";

/// `HELD_LINE` in a directory of its own, beside the library that holds its writes.
fn held_writer(name: &str) -> Option<PathBuf> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return None;
    }
    let dir = built_with_c(name, "int nothing;\n", HELD_LINE, &["--debug"])?;
    std::fs::write(dir.join("holds.c"), HOLDS).unwrap();
    let mut compile = common::command("cc");
    compile.args(["-shared", "-fPIC", "holds.c", "-o", "holds.so", "-ldl"]).current_dir(&dir);
    let compiled = compile.output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    Some(dir)
}

/// That program recorded or replayed, as `mode` says, once it printed the line,
/// with what it writes to its standard error from then on.
fn starts_held(dir: &Path, mode: &str, holds: &str, calls: &str) -> (Started, BufReader<std::process::ChildStderr>) {
    let preload = if cfg!(target_os = "macos") { "DYLD_INSERT_LIBRARIES" } else { "LD_PRELOAD" };
    let mut program = common::command(dir.join("app"));
    program.env(mode, dir.join(calls)).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off");
    program.env(preload, dir.join("holds.so")).env("HOLDS", holds);
    let mut program = Started::new(program.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
    let mut says = BufReader::new(program.stderr.take().unwrap());
    let mut said = String::new();
    says.read_line(&mut said).unwrap();
    assert_eq!(said, "holds\n", "{mode}: no write was held");
    (program, says)
}

/// How a program of `starts_held` ended, and what it printed.
fn held_ended(program: Started, mode: &str) -> (Option<i32>, String) {
    let ran = common::ended(program.take(), mode);
    (ran.status.code(), String::from_utf8_lossy(&ran.stdout).into_owned())
}

/// The write under way as a signal ends a run is in its recording however late
/// the thread that made it comes back, as on a machine that runs none of its
/// threads for a while, and its replay shows it however late it makes it.
#[test]
fn a_late_write_is_in_the_recording_and_in_the_replay() {
    // Time is what is under test: the write is held for more than the second
    // that the end of a run, or of a replay, gives one that waits for a reader.
    let Some(dir) = held_writer("late-write") else { return };
    let printed = "held\n".to_string();
    let (run, _says) = starts_held(&dir, "TONDO_RT_RECORD", "after", "calls");
    let ended = two_signals(run);
    assert!(ENDS.contains(&ended.0) && ended.1 == printed, "the run: {ended:?}");
    let (replay, _says) = starts_held(&dir, "TONDO_RT_REPLAY", "before", "calls");
    assert_eq!(held_ended(replay, "the replay"), ended, "the replay");
}

/// Ends a recorded run as one who presses Ctrl-C and then again does. The first cancels
/// the program and the second ends it, and writes its recording: one more after that would
/// give up a disk that is slow to take it, and leave the recording without its calls.
fn interrupts_twice(program: i32) {
    assert_eq!(unsafe { libc::kill(program, libc::SIGINT) }, 0);
    // Time is what is under test: two that come together are one.
    std::thread::sleep(Duration::from_millis(300));
    unsafe { libc::kill(program, libc::SIGINT) };
}

/// The statuses of a run that `two_signals` ended.
const ENDS: [Option<i32>; 2] = [Some(128 + libc::SIGINT), Some(128 + libc::SIGTERM)];

/// Ends a recorded run: the first signal waits for a turn that never comes, and
/// the second ends it. Two that are not the same, as one that comes before the
/// other of its kind is taken is lost.
fn two_signals(run: Started) -> (Option<i32>, String) {
    asks(&run, libc::SIGINT);
    asks(&run, libc::SIGTERM);
    held_ended(run, "the run")
}

fn asks(run: &Started, signal: i32) {
    assert_eq!(unsafe { libc::kill(run.id() as i32, signal) }, 0);
}

/// Waits until a run of `starts_held` stores its recording.
fn stores(says: &mut BufReader<std::process::ChildStderr>) {
    let mut said = String::new();
    says.read_line(&mut said).unwrap();
    assert_eq!(said, "stores\n");
}

/// A recording that is being written is not cut by another thread that ends the
/// run, though a slow disk or a busy machine holds that write: as a second signal
/// has it written, the end of the time of the cleanups comes.
#[test]
fn the_end_of_the_cleanups_waits_for_the_recording_to_be_written() {
    // Time is what is under test: the write is held for longer than the five
    // seconds of the cleanups and the second that the end waited then.
    let Some(dir) = held_writer("late-store") else { return };
    let (run, _says) = starts_held(&dir, "TONDO_RT_RECORD", "stores", "calls");
    let ended = two_signals(run);
    assert!(ENDS.contains(&ended.0) && ended.1 == "held\n", "the run: {ended:?}");
    let (replay, _says) = starts_held(&dir, "TONDO_RT_REPLAY", "stores", "calls");
    assert_eq!(held_ended(replay, "the replay"), ended, "the replay");
}

/// And the other way round: as the end of that time has it written, a second
/// signal comes.
#[test]
fn a_second_signal_waits_for_the_recording_to_be_written() {
    // Time is what is under test, as above.
    let Some(dir) = held_writer("late-store-signal") else { return };
    let (run, mut says) = starts_held(&dir, "TONDO_RT_RECORD", "stores", "calls");
    asks(&run, libc::SIGINT);
    stores(&mut says);
    asks(&run, libc::SIGTERM);
    let ended = held_ended(run, "the run");
    assert_eq!(ended, (ENDS[0], "held\n".to_string()), "the run");
    let (replay, _says) = starts_held(&dir, "TONDO_RT_REPLAY", "stores", "calls");
    assert_eq!(held_ended(replay, "the replay"), ended, "the replay");
}

/// `kill -QUIT` says where the tasks are and ends the program though its last write
/// takes longer than the cleanups have, whose end does not come first.
#[test]
fn a_quit_says_where_the_tasks_are_after_a_late_write() {
    let Some(dir) = held_writer("late-quit") else { return };
    // Time is what is under test: the write is held for longer than those five
    // seconds. Which of the two threads went first was chance.
    std::thread::scope(|scope| {
        for name in ["1", "2", "3", "4"] {
            let dir = &dir;
            scope.spawn(move || {
                let (run, mut says) = starts_held(dir, "TONDO_RT_RECORD", "long", name);
                asks(&run, libc::SIGQUIT);
                let mut said = String::new();
                says.read_to_string(&mut said).unwrap();
                let ended = common::ended(run.take(), name).status;
                assert_eq!(std::os::unix::process::ExitStatusExt::signal(&ended), Some(libc::SIGQUIT), "{said}");
                assert!(said.contains("where the tasks are"), "{said}");
            });
        }
    });
}

/// One more signal, while the end of a run waits for its last print, asks nothing of
/// the recording: nobody writes it then, and it is whole though its own write takes a
/// second later on.
#[test]
fn a_signal_more_loses_no_recording_that_nobody_writes() {
    let Some(dir) = held_writer("late-more") else { return };
    std::thread::scope(|scope| {
        for (name, first) in [("two", &[libc::SIGINT, libc::SIGTERM][..]), ("quit", &[libc::SIGQUIT])] {
            let dir = &dir;
            scope.spawn(move || {
                let (run, mut says) = starts_held(dir, "TONDO_RT_RECORD", "long", name);
                for &signal in first {
                    asks(&run, signal);
                }
                // Time is what is under test: one more comes later than together with
                // the others, and the write is held for longer than the cleanups have.
                std::thread::sleep(Duration::from_secs(2));
                asks(&run, libc::SIGINT);
                let mut said = String::new();
                says.read_to_string(&mut said).unwrap();
                assert!(!said.contains("before its recording was written"), "{name}: {said}");
                assert_eq!(said.contains("where the tasks are"), name == "quit", "{name}: {said}");
                assert_eq!(held_ended(run, name).1, "held\n", "{name}");
                let (replay, _says) = starts_held(dir, "TONDO_RT_REPLAY", "after", name);
                assert_eq!(held_ended(replay, name).1, "held\n", "the replay of {name}");
            });
        }
    });
}

/// One more signal ends a run whose recording waits for a disk that takes no more,
/// whether a signal or the end of the time of the cleanups has it written, and
/// whether it comes before that end or after. The run says that its recording is not
/// whole, or, with nobody to read it, only ends.
#[test]
fn a_signal_more_ends_a_run_whose_recording_waits() {
    let Some(dir) = held_writer("held-store") else { return };
    let two = &[libc::SIGINT, libc::SIGTERM][..];
    let runs = [
        ("two", two, true, false),
        ("one", &[libc::SIGINT], true, false),
        ("quit", &[libc::SIGQUIT], true, false),
        ("early", two, false, false),
        ("unread", two, true, true),
        // Both threads that end the run wait for the print when the write begins.
        ("print", two, true, false),
    ];
    std::thread::scope(|scope| {
        for (name, first, goes_on, unread) in runs {
            let dir = &dir;
            scope.spawn(move || {
                let holds = if name == "print" { "print, then forever" } else { "forever" };
                let (mut run, mut says) = starts_held(dir, "TONDO_RT_RECORD", holds, name);
                for &signal in first {
                    asks(&run, signal);
                }
                stores(&mut says);
                let mut says = (!unread).then_some(says);
                let from = Instant::now();
                if !goes_on {
                    // Time is what is under test: later than one that comes with the
                    // second, and before the five seconds of the cleanups.
                    std::thread::sleep(Duration::from_secs(1));
                    asks(&run, libc::SIGINT);
                }
                let ended = until("the end", || {
                    if goes_on {
                        unsafe { libc::kill(run.id() as i32, libc::SIGINT) };
                    }
                    run.try_wait().unwrap()
                });
                // Time is what is under test: nobody waits here for the 30 seconds.
                assert!(from.elapsed() < Duration::from_secs(25), "{name}: {:?}", from.elapsed());
                assert!(ended.code().is_some_and(|code| code > 128), "{name}: {ended:?}");
                let Some(says) = says.as_mut() else { return };
                let mut said = String::new();
                says.read_to_string(&mut said).unwrap();
                let cut = "tondo: the run ended before its recording was written, and a replay of it ends sooner\n";
                assert_eq!(said, cut, "{name}");
            });
        }
    });
}

/// A signal ends a recorded run soon though a write of C's own is under way
/// that its recording may never have: one made, whose thread waits for the turn
/// that another keeps for good, and one that waits for a reader while another
/// thread writes where nothing waits. And its replay ends.
#[test]
fn a_write_of_c_that_is_never_recorded_holds_no_end() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    const CODE: &str = "#include <pthread.h>
#include <signal.h>
#include <stdlib.h>
#include <unistd.h>

static void (*called)(void *);

static void *calls(void *given) {
    called(0);
    return given;
}

void start(void (*call)(void *)) {
    called = call;
    pthread_t thread;
    pthread_create(&thread, 0, calls, 0);
}

void chatters(void) {
    while (write(1, \"from C\\n\", 7) > 0) {}
}

// A signal that this thread took would end its write.
void floods(void) {
    sigset_t all;
    sigfillset(&all);
    pthread_sigmask(SIG_BLOCK, &all, 0);
    char *bytes = calloc(1 << 20, 1);
    while (write(1, bytes, 1 << 20) > 0) {}
}
";
    let program = |module: &str, called: &str, calls: &str| {
        format!(
            "import std.console\nimport std.ffi\nimport std.{module}\n\n\
             extern fn start(call: extern fn(Pointer[ffi.Void]?))\n\
             extern fn {calls}()\n\n\
             unsafe fn called(_: Pointer[ffi.Void]?) {{\n{called}}}\n\n\
             fn main() {{\n    unsafe {{\n        start(called)\n        {calls}()\n    }}\n}}\n"
        )
    };
    let computes = "    console.eprintln(\"ready\")\n    var x = 1\n    for {\n        x = (x * 31 + 7) % 1000003\n        \
                    if x == -1 {\n            break\n        }\n    }\n";
    let prints = "    for {\n        console.eprintln(\"on\")\n        time.sleep(time.milliseconds(1))\n    }\n";
    // In SQLite no probe passes: a thread ends the replay.
    let queries = "    console.eprintln(\"ready\")\n    match sql.open(\"sqlite::memory:\") {\n        \
                   ok(db) => _ = db.queryOne[Int](\"WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM seq) \
                   SELECT count(*) FROM seq\")\n        err(_) => {}\n    }\n";
    let kinds = [
        ("c-write-made", "time", computes, "chatters"),
        ("c-write-waits", "time", prints, "floods"),
        ("c-write-query", "sql", queries, "chatters"),
    ];
    for (name, module, called, calls) in kinds {
        let Some(dir) = built_with_c(name, CODE, &program(module, called, calls), &["--debug"]) else { return };
        let started = |mode: &str, output: Stdio, said: &str| {
            let mut run = common::command(dir.join("app"));
            run.env(mode, dir.join("calls")).env("TONDO_RT_SCHEDULE", "7").env("TONDO_DUMP", "off");
            run.stdout(output).stderr(std::fs::File::create(dir.join(said)).unwrap());
            Started::new(run.spawn().unwrap())
        };
        // Time is what is under test: a second for the run, and not the 30 that
        // a write has which will be recorded, and an end for the replay.
        let ends = |mut program: Started, what: &str, from: Instant, most: Duration| {
            until("the end", || {
                assert!(from.elapsed() < most, "{name}: {what} had no end in {most:?}");
                program.try_wait().unwrap()
            });
            assert_eq!(common::ended(program.take(), name).status.code(), Some(130), "{name}: {what}");
        };
        let (reader, writer) = std::io::pipe().unwrap();
        let printed: Stdio = match calls {
            "floods" => writer.into(),
            _ => std::fs::File::create(dir.join("printed")).unwrap().into(),
        };
        let program = started("TONDO_RT_RECORD", printed, "said");
        let said = || std::fs::metadata(dir.join("said")).unwrap().len();
        soon("the other thread's output", || said() > 0);
        if calls == "floods" {
            let fd = std::os::fd::AsRawFd::as_raw_fd(&reader);
            let mut come = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            until("C's output", || (unsafe { libc::poll(&mut come, 1, 0) } == 1).then_some(()));
            let before = said();
            soon("the other thread's next output", || said() > before);
        }
        let from = Instant::now();
        // C that waits for its reader holds nothing of the program's, whose only task that
        // goes on the first cancels.
        match calls {
            "floods" => assert_eq!(unsafe { libc::kill(program.id() as i32, libc::SIGINT) }, 0),
            _ => interrupts_twice(program.id() as i32),
        }
        ends(program, "the run", from, Duration::from_secs(15));
        drop(reader);
        let shown = std::fs::File::create(dir.join("shown")).unwrap();
        let replay = started("TONDO_RT_REPLAY", shown.into(), "said-again");
        ends(replay, "the replay", Instant::now(), Duration::from_secs(60));
    }
}

/// Under a debugger the replay of a run that a signal ended in a call of C
/// stops there, with the program where it called, whether that C makes calls
/// that the recording has or none.
#[test]
fn a_debugger_stops_where_a_run_ended_in_c() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console\n\nextern fn spins(): Int\n\nfn main() {\n    console.eprintln(\"ready\")\n    \
        let n = unsafe { spins() }\n    console.println(\"{n}\")\n}\n";
    for (name, call) in [("silent", ""), ("calls", "clock_gettime(CLOCK_MONOTONIC, &now);")] {
        let code = format!(
            "#include <time.h>\n\nlong spins(void) {{\n    volatile long turns = 0;\n    struct timespec now;\n    \
             for (;;) {{\n        turns++;\n        if (turns % 100000 == 0) {{ {call} }}\n    }}\n    return turns;\n}}\n"
        );
        let Some(dir) = built_with_c(&format!("replay-ends-in-c-{name}"), &code, program, &["--debug"]) else { return };
        let (tondo, _errors, pid) = recording_of(&dir, "spins", ".", "off", Stdio::piped());
        interrupts_twice(pid);
        assert_eq!(common::ended(tondo.take(), "tondo run --record").status.code(), Some(130));
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"));
        debugger.args(["debug", "--replay", "spins.rec"]).current_dir(&dir).env("TONDO_DUMP", "off");
        let mut debugger =
            debugger.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), b"continue\nstack\n").unwrap();
        let ran = common::ended(debugger, "tondo debug --replay");
        let shown = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
        assert!(shown.contains("ended the recorded run here, with exit status 130"), "{name}: {shown}");
        assert!(shown.contains("src/main.to:7"), "{name}: {shown}");
    }
}

/// The C where such a run ended may come back while the debugger shows the
/// program there: the program then stands at its next line, and the debugger
/// shows it there too, rather than lose it. The C waits for a byte of a file, which
/// a thread of its own reads, started before the program so that it is in no recording,
/// and which prints that the C came back.
#[test]
fn a_debugger_keeps_a_replay_whose_c_comes_back() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let code = "#include <fcntl.h>\n#include <pthread.h>\n#include <unistd.h>\n\nstatic volatile int told, back;\n\n\
        static void *tells(void *nothing) {\n    char byte = 0;\n    int file = open(\"told\", O_RDONLY);\n    \
        while (pread(file, &byte, 1, 0) == 1 && byte == 0) usleep(1000);\n    told = 1;\n    \
        while (!back) usleep(1000);\n    write(1, \"it came back\\n\", 13);\n    return 0;\n}\n\n\
        __attribute__((constructor)) static void starts(void) {\n    pthread_t thread;\n    \
        pthread_create(&thread, 0, tells, 0);\n}\n\nlong waits(void) {\n    while (!told) {\n    }\n    \
        back = 1;\n    return 1;\n}\n";
    let program = "import std.console\n\nextern fn waits(): Int\n\nfn main() {\n    console.eprintln(\"ready\")\n    \
        let n = unsafe { waits() }\n    console.println(\"{n}\")\n}\n";
    let Some(dir) = built_with_c("replay-comes-back", code, program, &["--debug"]) else { return };
    std::fs::write(dir.join("told"), [0]).unwrap();
    let (tondo, _errors, pid) = recording_of(&dir, "waits", ".", "off", Stdio::piped());
    interrupts_twice(pid);
    assert_eq!(common::ended(tondo.take(), "tondo run --record").status.code(), Some(130));
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"));
    debugger.args(["debug", "--replay", "waits.rec"]).current_dir(&dir).env("TONDO_DUMP", "off");
    let errors = common::Errors::of("tondo debug");
    let mut debugger =
        Started::new(debugger.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(errors.file()).spawn().unwrap());
    let (mut asks, mut shows) = (debugger.stdin.take().unwrap(), BufReader::new(debugger.stdout.take().unwrap()));
    let mut shown = String::new();
    let mut until = |wanted: &str| {
        while !shown.contains(wanted) {
            assert!(shows.read_line(&mut shown).unwrap() > 0, "no `{wanted}`: {shown}");
        }
        shown.clear();
    };
    asks.write_all(b"continue\n").unwrap();
    until("stopped at src/main.to:7");
    // In place: the thread has the file open, and would end at one that is empty.
    let file = std::fs::OpenOptions::new().write(true).open(dir.join("told")).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, &[1], 0).unwrap();
    until("it came back");
    asks.write_all(b"continue\n").unwrap();
    until("stopped at src/main.to:8");
    asks.write_all(b"print n\ncontinue\n").unwrap();
    drop(asks);
    let mut rest = String::new();
    shows.read_to_string(&mut rest).unwrap();
    let status = common::ended(debugger.take(), "tondo debug --replay").status;
    assert!(status.code() == Some(130) && rest.contains("n: Int = 1"), "{status}: {rest}");
}

/// A project whose program says that it started, in the file `started`, and
/// gets no further for ten minutes, past any wait of the tests.
fn built_to_never_start(name: &str) -> Option<PathBuf> {
    let code = "#include <stdio.h>\n#include <unistd.h>\n\n__attribute__((constructor)) static void starts(void) {\n    \
        fclose(fopen(\"started\", \"w\"));\n    alarm(600);\n    pause();\n}\n\nlong one(void) {\n    return 1;\n}\n";
    let program = "import std.console\n\nextern fn one(): Int\n\nfn main() {\n    \
        console.println(\"{unsafe { one() }}\")\n}\n";
    built_with_c(name, code, program, &["--debug"])
}

/// Where no socket can be made, a program goes on without one: the tools that
/// started it say so at once and end it, rather than wait and leave it there.
/// A Ctrl-C as they wait for it ends it too. The program has their output,
/// which comes to its end once both are gone.
#[test]
fn a_program_that_the_tools_do_not_reach_ends_with_them() {
    use std::os::unix::process::ExitStatusExt;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let Some(dir) = built_to_never_start("never-reached") else { return };
    let long = dir.join("long".repeat(30));
    std::fs::create_dir_all(&long).unwrap();
    let begun = dir.join("started");
    for tool in [&["debug", "."][..], &["trace", "--", "."]] {
        let starts = |tmp: &Path| {
            let mut started = common::command(env!("CARGO_BIN_EXE_tondo"));
            started.args(tool).current_dir(&dir).env("TMPDIR", tmp).stdin(Stdio::piped());
            Started::new(started.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
        };
        let ran = common::ended(starts(&long).take(), "a tool with no socket to make");
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(!ran.status.success() && said.contains("has too long a path"), "{tool:?}: {said}");
        let _ = std::fs::remove_file(&begun);
        let waits = starts(&std::env::temp_dir());
        until("the program's start", || begun.exists().then_some(()));
        unsafe { libc::kill(waits.id() as i32, libc::SIGINT) };
        let ran = common::ended(waits.take(), "a tool interrupted as it waits");
        assert_eq!(ran.status.signal(), Some(libc::SIGINT), "{tool:?}: {}", String::from_utf8_lossy(&ran.stderr));
        std::fs::remove_file(&begun).unwrap();
    }
}

/// A program that a trace started ends with it: where it does not answer in
/// time, as one on a busy machine, and at a Ctrl-C as it takes long to end after
/// its trace, which is written all the same. The program has the tool's output,
/// which comes to its end once both are gone.
#[test]
fn a_program_that_a_trace_started_ends_with_it() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    // Given a directory in `SILENT`, it listens there for the tools and never
    // answers; otherwise it stays in its exit, once it said so in a file.
    let code = "#include <stdio.h>\n#include <stdlib.h>\n#include <sys/socket.h>\n#include <sys/un.h>\n\
        #include <unistd.h>\n\n__attribute__((constructor)) static void starts(void) {\n    \
        const char *directory = getenv(\"SILENT\");\n    if (!directory) return;\n    \
        struct sockaddr_un at = { .sun_family = AF_UNIX };\n    \
        snprintf(at.sun_path, sizeof at.sun_path, \"%s/%d\", directory, (int)getpid());\n    \
        int tools = socket(AF_UNIX, SOCK_STREAM, 0);\n    \
        if (bind(tools, (struct sockaddr *)&at, sizeof at) || listen(tools, 8)) abort();\n    \
        alarm(900);\n    pause();\n}\n\n__attribute__((destructor)) static void ends(void) {\n    \
        fclose(fopen(\"ending\", \"w\"));\n    alarm(900);\n    pause();\n}\n\nlong one(void) {\n    return 1;\n}\n";
    let program = "import std.console\n\nextern fn one(): Int\n\nfn main() {\n    \
        console.println(\"{unsafe { one() }}\")\n}\n";
    let Some(dir) = built_with_c("trace-ends", code, program, &[]) else { return };
    let trace = |command: &mut std::process::Command| {
        let command = command.args(["trace", "--output", "whole", "--", "."]).current_dir(&dir).stdin(Stdio::null());
        Started::new(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
    };

    let silent = std::env::temp_dir().join(format!("tondo-silent-{}", std::process::id()));
    let sockets = silent.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    // The user's alone, as the tools and the runtime make it.
    let mut made = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700).recursive(true).create(&sockets).unwrap();
    let mut asked = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = trace(asked.env("TMPDIR", &silent).env("SILENT", &sockets));
    let ran = common::ended(ran.take(), "a trace of a program that does not answer");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(!ran.status.success() && said.contains("did not answer `info` in time"), "{said}");
    std::fs::remove_dir_all(&silent).unwrap();

    let traced = trace(&mut common::command(env!("CARGO_BIN_EXE_tondo")));
    until("the end of the program's main", || dir.join("ending").exists().then_some(()));
    unsafe { libc::kill(traced.id() as i32, libc::SIGINT) };
    let ran = common::ended(traced.take(), "a trace interrupted as its program ends");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success() && said.contains("whole.json"), "{}: {said}", ran.status);
    assert!(dir.join("whole.json").exists() && dir.join("whole.folded").exists(), "{said}");
}

/// A Ctrl-C that comes once the program was asked to begin, and may run, but
/// before its answer is read, stops the trace, which is written, as it is for a
/// profile. The program here is C that answers in its place: it interrupts the
/// tool between the two.
#[test]
fn a_ctrl_c_before_a_program_answers_that_its_trace_began_keeps_it() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let code = r#"
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

__attribute__((constructor)) static void starts(void) {
    struct sockaddr_un at = { .sun_family = AF_UNIX };
    snprintf(at.sun_path, sizeof at.sun_path, "%s/%d", getenv("SOCKETS"), (int)getpid());
    int tools = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(tools, (struct sockaddr *)&at, sizeof at) || listen(tools, 8)) abort();
    alarm(900);
    int tool = accept(tools, 0, 0);
    FILE *asked = fdopen(tool, "r");
    char line[256];
    while (fgets(line, sizeof line, asked)) {
        const char *answer = "{\"program\":\"app\"}";
        if (strncmp(line, "trace", 5) == 0) {
            kill(getppid(), SIGINT);
            answer = "{\"tracing\":true,\"clock\":1}";
        } else if (strncmp(line, "stop", 4) == 0) {
            answer = "{\"end\":\"stop\"}";
        }
        dprintf(tool, "%s\n", answer);
    }
    pause();
}

long one(void) { return 1; }
"#;
    let program = "extern fn one(): Int\n\nfn main() {\n    _ = unsafe { one() }\n}\n";
    let Some(dir) = built_with_c("trace-begins", code, program, &[]) else { return };
    let base = std::env::temp_dir().join(format!("tondo-begins-{}", std::process::id()));
    let sockets = base.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    let mut made = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700).recursive(true).create(&sockets).unwrap();
    for (tool, output, written) in [("trace", "whole", "whole.json"), ("profile", "whole.pprof", "whole.pprof")] {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args([tool, "--output", output, "--", "."]).current_dir(&dir).stdin(Stdio::null());
        command.env("TMPDIR", &base).env("SOCKETS", &sockets).stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(command.spawn().unwrap(), "a trace interrupted as it begins");
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success() && dir.join(written).exists(), "{tool}: {}: {said}", ran.status);
    }
    std::fs::remove_dir_all(&base).unwrap();
}

/// A Ctrl-C that comes as the trace is written does not lose it; and where the
/// program stands and does not answer the first, the tool says so, and one more
/// ends the program and the wait, with what came until then.
#[test]
fn a_trace_takes_a_ctrl_c_as_it_writes_and_for_a_program_that_stands() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("late-interrupts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("short.to"), "import std.console\n\nfn main() {\n    console.println(\"done\")\n}\n")
        .unwrap();
    std::fs::write(dir.join("endless.to"), ENDLESS).unwrap();
    let trace = |output: &str, program: &str| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["trace", "--output", output, "--", program]).current_dir(&dir).stdin(Stdio::null());
        Started::new(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
    };
    let interrupt = |tool: &Started| unsafe { libc::kill(tool.id() as i32, libc::SIGINT) };

    // The profile, which comes after the timeline, goes to a pipe that nobody
    // reads yet: the tool writes until then.
    let pipe = std::ffi::CString::new(dir.join("late.folded").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let tool = trace("late", "short.to");
    until("the trace's timeline", || dir.join("late.json").exists().then_some(()));
    interrupt(&tool);
    let ending = std::thread::spawn(move || common::ended(tool.take(), "a trace interrupted as it is written"));
    // Its writer may be gone, without the mend: this end alone does not wait.
    let profile =
        std::os::unix::fs::OpenOptionsExt::custom_flags(std::fs::OpenOptions::new().read(true), libc::O_NONBLOCK)
            .open(dir.join("late.folded"))
            .unwrap();
    let ran = ending.join().unwrap();
    drop(profile);
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success() && said.contains("late.folded"), "{}: {said}", ran.status);

    let mut tool = trace("stands", "endless.to").take();
    let mut output = BufReader::new(tool.stdout.take().unwrap()).lines();
    assert_eq!(output.next().unwrap().unwrap(), "round 1");
    let program = children(tool.id())[0];
    unsafe {
        libc::kill(program, libc::SIGSTOP);
        libc::kill(tool.id() as i32, libc::SIGINT);
    }
    let errors = BufReader::new(tool.stderr.take().unwrap()).lines();
    let (tells, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || errors.map_while(Result::ok).try_for_each(|line| tells.send(line)));
    if !told.recv_timeout(common::CAP).is_ok_and(|line| line.contains("the program has not answered yet")) {
        unsafe {
            libc::kill(program, libc::SIGKILL);
            libc::kill(tool.id() as i32, libc::SIGKILL);
        }
        panic!("the tool did not say that the program has not answered");
    }
    unsafe { libc::kill(tool.id() as i32, libc::SIGINT) };
    let ran = common::ended(tool, "a trace of a program that stands");
    let said: Vec<String> = told.iter().collect();
    assert!(ran.status.success() && said.iter().any(|line| line.contains("stands.json")), "{}: {said:?}", ran.status);
    soon("the end of the program that stood", || ended(program));
}

/// `program`, given to a command of `tondo` in a directory of its own: the
/// tool, what it writes for the program, whose first line came, that line and
/// the program's process.
fn begun(name: &str, command: &[&str], program: &str) -> (std::process::Child, impl BufRead + use<>, String, i32) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    let mut tool = common::command(env!("CARGO_BIN_EXE_tondo"));
    tool.args(command).args(["--output", "of", "--", "main.to"]).current_dir(&dir).stdin(Stdio::null());
    let mut tool = tool.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(tool.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let started = children(tool.id())[0];
    (tool, output, line.trim().to_string(), started)
}

fn signal(process: i32, signal: i32) {
    unsafe { libc::kill(process, signal) };
}

/// A profile of memory asks the program for it before it stops it. Of one that
/// stands, it says that it did not answer, and not that it ended.
#[test]
fn a_profile_of_memory_says_that_a_program_that_stands_did_not_answer() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let (mut tool, _output, _, program) = begun("memory-stands", &["profile", "--memory"], ENDLESS);
    signal(program, libc::SIGSTOP);
    signal(tool.id() as i32, libc::SIGINT);
    let mut errors = BufReader::new(tool.stderr.take().unwrap());
    let mut said = String::new();
    while !said.contains("the program has not answered yet") {
        assert!(errors.read_line(&mut said).unwrap() > 0, "{said}");
    }
    signal(tool.id() as i32, libc::SIGINT);
    errors.read_to_string(&mut said).unwrap();
    assert!(!common::ended(tool, "a profile of a program that stands").status.success(), "{said}");
    assert!(said.contains("the program did not answer when it was asked for its memory"), "{said}");
    soon("the end of the program that stood", || ended(program));
}

/// A program that let the trace go, as when nobody read it for a while, ends
/// the connection or answers the stop with an error, by itself or stuck to a
/// piece cut short: the tool ends there, with what came until then, and says
/// that it is cut.
#[test]
fn a_trace_that_the_program_let_go_ends() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trace-let-go");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let error = r#"{"error":"this tool does not trace the program"}"#;
    let piece = r#"{"events":[["run",1,1,1]],"samples":[[1,1,[],0,1000000]]}"#;
    let memory = r#"{"memory":{"rate":1,"dropped":0,"unstacked":0,"samples":[{"size":8,"stack":[]}],"allocated":[],"region_allocated":[]},"frames":{}}"#;
    let end = r#"{"end":"stop","memory":null,"sampled":null,"frames":{}}"#;
    let (whole, stuck) = (format!("echo '{error}'"), format!(r#"echo '{{"events":[["run",2{error}'"#));
    // It answers as a program would, through the command that reaches it, which
    // runs once for each connection.
    let ran = |name: &str, first: &str, then: &str, stop: &str, command: &[&str]| {
        let answers = format!(
            r#"{first}
echo '{{"relay":7}}'
while read -r asked; do
    case $asked in
    info) echo '{{"pid":7,"program":"/far","arguments":[]}}' ;;
    trace) echo '{{"tracing":true,"clock":0}}'; {then} ;;
    stop) {stop} ;;
    memory) echo '{memory}' ;;
    esac
done
"#
        );
        let script = format!("{name}.sh");
        std::fs::write(dir.join(&script), answers).unwrap();
        let mut tool = common::command(env!("CARGO_BIN_EXE_tondo"));
        tool.args(command).args(["--via", &format!("sh {script}"), "--duration", "1", "--output", name]);
        let tool = tool.current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(tool.spawn().unwrap(), "a trace that the program let go");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ran.status.success(), text(&ran.stdout), text(&ran.stderr))
    };
    let far = |name: &str, then: &str, stop: &str, command: &[&str]| {
        let (well, told, said) = ran(name, ":", then, stop, command);
        assert!(well, "{name}: {told}{said}");
        (told, said)
    };
    let (goes_on, gone) = (format!("echo '{piece}'"), format!("echo '{piece}'; exit"));
    let trace = ["trace", "7"];
    // One reached by a command let the trace go where it says so. Where only the
    // connection ended, the command may have.
    let runs_on = "the program's connection ended, and the program runs on";
    for (name, then, stop, why) in [
        ("whole", &goes_on, &whole[..], "the program let the trace go"),
        ("stuck", &goes_on, &stuck, runs_on),
        ("gone", &gone, ":", runs_on),
    ] {
        let (_, said) = far(name, then, stop, &trace);
        assert!(said.contains("1 events and 1 samples"), "{name}: {said}");
        assert!(said.contains(&format!("this trace is cut short: {why}")), "{name}: {said}");
    }
    // Beside the JSON too, and of a profile; and not of one that ended well.
    let profile = ["profile", "7", "--cpu", "--json"];
    let (told, said) = far("json", &gone, ":", &profile);
    assert!(told.contains(r#""samples":1"#) && said.contains("this profile is cut short"), "{told}{said}");
    // One with no sample yet says that, and not that the program took no time.
    let (told, _) = far("empty", "exit", ":", &profile);
    assert!(told.contains(&format!("{runs_on}, and none had come")), "{told}");
    let (_, said) = far("ended", &goes_on, &format!("echo '{end}'"), &trace);
    assert!(said.contains("1 events and 1 samples") && !said.contains("cut"), "{said}");
    // One of memory needs its answer, and not its trace: it is asked when the
    // trace was to end, and there is none only where it ended first.
    let profile = ["profile", "7", "--memory", "--json"];
    let (told, said) = far("memory", &gone, ":", &profile);
    let told: Value = serde_json::from_str(&told).unwrap();
    assert!(told["samples"] == 1 && told["duration_ms"].as_u64() >= Some(1000), "{told} {said}");
    assert!(!said.contains("cut"), "{said}");
    // It reads nothing any more when it is asked whether the program runs.
    let ends = r#"if [ -e ended ]; then exec <&-; echo '{"relay":7}'; exit; fi; : > ended"#;
    let (well, told, said) = ran("ends", ends, &gone, ":", &profile);
    // That its command reaches it no more is not said to be the program's end.
    let why = "it has not answered since, and gave no answer about its memory, so there is no profile";
    let all = told + &said;
    assert!(!well && all.contains(why), "{all}");
}

/// Of a program that a signal ends in the middle of its trace, it says that it
/// ended, and how, and not that it let the trace go.
#[test]
fn a_trace_of_a_program_that_is_killed_says_so() {
    let (tool, _output, _, program) = begun("trace-killed", &["trace"], ENDLESS);
    signal(program, libc::SIGKILL);
    let ran = common::ended(tool, "a trace of a program that is killed");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(said.contains("this trace is cut short: the program ended before it said all of it"), "{said}");
    assert!(said.contains("the program ended by signal 9 (SIGKILL)") && !said.contains("let the trace go"), "{said}");
}

/// The connection of a trace that `tondo trace` began of a process, which the
/// test answers in its place.
struct Begun {
    stream: std::os::unix::net::UnixStream,
    listener: std::os::unix::net::UnixListener,
    socket: PathBuf,
    process: i32,
    tool: u32,
    errors: BufReader<std::process::ChildStderr>,
    said: String,
}

impl Begun {
    /// Ends the trace's connection, and takes the one that the tool makes then.
    fn again(&mut self) -> std::os::unix::net::UnixStream {
        self.stream.shutdown(std::net::Shutdown::Both).unwrap();
        self.listener.accept().unwrap().0
    }

    /// Until the tool says that it waits for an answer, or ends.
    fn waited_for(&mut self) {
        while !self.said.contains("the program has not answered yet") {
            if self.errors.read_line(&mut self.said).unwrap() == 0 {
                return;
            }
        }
    }
}

/// A temporary directory of a test's own, whose path is short, as that to a
/// socket has to be, and where a tool that has it looks for the programs there.
/// In the user's, any `tondo ps` takes a connection that the test answers.
fn sockets_of(test: &str) -> (PathBuf, PathBuf) {
    let temporary = std::env::temp_dir().join(format!("tondo-{test}-{}", std::process::id()));
    let served = temporary.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    let mut made = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700).recursive(true).create(&served).unwrap();
    (temporary, served)
}

/// Answers what a tool asks on `stream`, if it asks anything.
fn answers(stream: &std::os::unix::net::UnixStream, answer: &str) {
    if BufReader::new(stream).read_line(&mut String::new()).is_ok_and(|read| read > 0) {
        let _ = writeln!(&mut &*stream, "{answer}");
    }
}

const STANDS: &str = r#"{"pid":7,"program":"/stands","arguments":[]}"#;

/// Whether a program whose trace ended with no word of its end runs on is what
/// it answers then: one that is ending may take a connection still, and one
/// that runs may take long to answer. With no answer, only the end of that
/// connection is the program's.
#[test]
fn a_trace_that_ends_with_no_word_asks_whether_the_program_runs() {
    let (temporary, served) = sockets_of("no-word");
    let start = |program: &Path| common::command(program).arg("1000").spawn().unwrap();
    // What it says of `process`, which ends with it at the latest.
    let said_of = |mut process: std::process::Child, name: &str, arguments: &[&str], then: &dyn Fn(&mut Begun)| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("trace-no-word-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = served.join(process.id().to_string());
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut tool = common::command(env!("CARGO_BIN_EXE_tondo"));
        tool.args(["trace", &process.id().to_string(), "--output", "of"]).args(arguments).current_dir(&dir);
        tool.env("TMPDIR", &temporary);
        let mut tool = tool.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let errors = BufReader::new(tool.stderr.take().unwrap());
        let (stream, _) = listener.accept().unwrap();
        answers(&stream, STANDS);
        answers(&stream, r#"{"tracing":true,"clock":0}"#);
        let mut begun = Begun {
            stream,
            listener,
            socket,
            process: process.id() as i32,
            tool: tool.id(),
            errors,
            said: String::new(),
        };
        then(&mut begun);
        let ran = common::ended(tool, "a trace that ended with no word");
        begun.errors.read_to_string(&mut begun.said).unwrap();
        let _ = std::fs::remove_file(&begun.socket);
        process.kill().unwrap();
        process.wait().unwrap();
        assert!(ran.status.success(), "{name}: {}", begun.said);
        begun.said
    };
    let said = |name: &str, arguments: &[&str], then: &dyn Fn(&mut Begun)| {
        said_of(start(Path::new("sleep")), name, arguments, then)
    };
    let (over, runs) =
        ("cut short: the program ended before it said all of it", "cut short: the program let the trace go");
    let unknown = "cut short: the program's connection ended, and it has not answered since";
    let ending = said("ending", &[], &|begun| drop(begun.again()));
    assert!(ending.contains(over), "{ending}");
    // One that is killed and had forked: the other process holds the sockets,
    // as the test does here, and answers nothing.
    let forked = said("forked", &[], &|begun| {
        let _stream = begun.again();
        signal(begun.process, libc::SIGKILL);
        begun.errors.read_to_string(&mut begun.said).unwrap();
    });
    assert!(forked.contains(over), "{forked}");
    let held = said("held", &[], &|begun| signal(begun.process, libc::SIGKILL));
    assert!(held.contains(over), "{held}");
    let late = said("late", &[], &|begun| {
        let stream = begun.again();
        begun.waited_for();
        answers(&stream, STANDS);
    });
    assert!(late.contains(runs), "{late}");
    // Neither, of one that does not answer when a Ctrl-C or the trace's time
    // ends the wait, or whose socket was removed.
    let left = said("left", &[], &|begun| {
        let _stream = begun.again();
        begun.waited_for();
        signal(begun.tool as i32, libc::SIGINT);
        begun.errors.read_to_string(&mut begun.said).unwrap();
    });
    assert!(left.contains(unknown), "{left}");
    let timed = said("timed", &["--duration", "1"], &|begun| {
        let _stream = begun.again();
        begun.errors.read_to_string(&mut begun.said).unwrap();
    });
    assert!(timed.contains("has not answered yet") && timed.contains(unknown), "{timed}");
    let removed = said("removed", &[], &|begun| {
        std::fs::remove_file(&begun.socket).unwrap();
        begun.stream.shutdown(std::net::Shutdown::Both).unwrap();
    });
    assert!(removed.contains(unknown), "{removed}");
    // One of another namespace of processes, whose number is nobody's here.
    let silent = |begun: &mut Begun| {
        // Time is what is under test: the trace goes on in a silence.
        std::thread::sleep(Duration::from_secs(1));
        writeln!(&begun.stream, r#"{{"end":"exit","memory":null,"sampled":null,"frames":{{}}}}"#).unwrap();
    };
    let mut process = start(Path::new("sleep"));
    process.kill().unwrap();
    soon("the end of the process", || ended(process.id() as i32));
    let nobody = said_of(process, "nobody", &[], &silent);
    assert!(!nobody.contains("cut"), "{nobody}");
    // One whose first thread ended runs, though Linux gives it the state of one
    // that ended.
    let code = "#include <pthread.h>\n#include <unistd.h>\n\nstatic void *stands(void *p) { sleep(1000); return p; }\n\nint main(void) { pthread_t t; pthread_create(&t, 0, stands, 0); pthread_exit(0); }\n";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(dir.join("first-thread.c"), code).unwrap();
    let compiled =
        common::command("cc").args(["-pthread", "first-thread.c", "-o", "first-thread"]).current_dir(dir).output();
    if cfg!(target_os = "linux") && compiled.is_ok_and(|compiled| compiled.status.success()) {
        let first = said_of(start(&dir.join("first-thread")), "first-thread", &[], &|begun| {
            soon("the end of its first thread", || ended(begun.process));
            silent(begun);
        });
        assert!(!first.contains("cut"), "{first}");
    }
    std::fs::remove_dir_all(&temporary).unwrap();
}

/// `tondo ps` removes a socket only where nobody listens and no process has its
/// number: one that does not answer may be of another container, whose number is
/// nobody's here, and is told as such, there and where a program is named.
#[test]
fn a_program_that_does_not_answer_keeps_its_socket() {
    use std::os::unix::fs::DirBuilderExt;
    // A directory of its own, short, as a path to a socket is.
    let temporary = std::env::temp_dir().join(format!("tondo-ps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temporary);
    let served = temporary.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&served).unwrap();
    let ran = |arguments: &[&str]| {
        let mut tool = common::command(env!("CARGO_BIN_EXE_tondo"));
        let tool = tool.args(arguments).env("TMPDIR", &temporary).stdout(Stdio::piped()).stderr(Stdio::piped());
        let ran = common::ended(tool.spawn().unwrap(), "a list of programs");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ran.status.success(), text(&ran.stdout), text(&ran.stderr))
    };
    // One that ended and is not collected yet, so that no other has its number.
    let mut process = common::command("sleep").arg("1000").spawn().unwrap();
    process.kill().unwrap();
    soon("the end of the process", || ended(process.id() as i32));
    let socket = served.join(process.id().to_string());
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let unanswered = format!("the program {} did not answer in time", process.id());
    for arguments in [&["ps"][..], &["ps", "--json"]] {
        let (well, told, said) = ran(arguments);
        assert!(well && said.contains(&unanswered) && !told.contains("no Tondo program"), "{told}{said}");
        assert!(socket.exists(), "the socket of a program that listens was removed");
    }
    let (well, _, said) = ran(&["counters", "worker", "--count", "1"]);
    assert!(!well && said.contains(&format!("give its process ID, of {}", process.id())), "{said}");
    // Nor does one hold them up whose queue of connections has no room, as of a
    // stopped program that was looked at many times: those before left theirs there.
    if cfg!(target_os = "linux") {
        assert_eq!(unsafe { libc::listen(std::os::fd::AsRawFd::as_raw_fd(&listener), 0) }, 0);
        let (well, _, said) = ran(&["ps"]);
        assert!(well && said.contains(&unanswered), "{said}");
        let (well, _, said) = ran(&["counters", &process.id().to_string(), "--count", "1"]);
        assert!(!well && said.contains(&unanswered), "{said}");
    }
    // Where one that answers has the name, it is told that the other may too.
    let mut starts = common::command("sleep").arg("1000").spawn().unwrap();
    let well = served.join(starts.id().to_string());
    let answering = std::os::unix::net::UnixListener::bind(&well).unwrap();
    let info = format!(r#"{{"pid":{},"program":"/worker","arguments":[]}}"#, starts.id());
    std::thread::spawn(move || {
        for stream in answering.incoming().map_while(Result::ok) {
            answers(&stream, &info);
        }
    });
    let too =
        format!("`worker` is the program {}; one that did not answer in time may have that name too", starts.id());
    until("the word of the other", || ran(&["counters", "worker", "--count", "1"]).2.contains(&too).then_some(()));
    std::fs::remove_file(&well).unwrap();
    // One that starts has made its socket, and does not listen yet.
    drop(listener);
    let starting = served.join(starts.id().to_string());
    drop(std::os::unix::net::UnixListener::bind(&starting).unwrap());
    let (well, told, said) = ran(&["ps"]);
    let kept = (socket.exists(), starting.exists());
    starts.kill().unwrap();
    starts.wait().unwrap();
    process.wait().unwrap();
    std::fs::remove_dir_all(&temporary).unwrap();
    assert!(well && !said.contains("did not answer"), "{told}{said}");
    assert_eq!(kept, (false, true), "only the socket that nobody listens at, of no process, is removed");
}

/// A program that a trace started and that let the trace go runs on, and ends
/// when the trace was to: `--duration` still bounds it.
#[test]
fn a_program_that_let_its_trace_go_ends_when_it_was_to() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trace-let-go-started");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The program puts what the test listens on where the tool looks for it, by
    // its own process.
    let (temporary, served) = sockets_of("let-go");
    let socket = temporary.join("listens");
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let program = dir.join("stands");
    let script =
        format!("#!/bin/sh\necho $$ > process\nmv '{}' '{}'/$$\nexec sleep 1000\n", socket.display(), served.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let answering = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut asked = BufReader::new(&stream).lines();
        assert_eq!(asked.next().unwrap().unwrap(), "info");
        writeln!(&stream, r#"{{"pid":7,"program":"/stands","arguments":[]}}"#).unwrap();
        assert_eq!(asked.next().unwrap().unwrap(), "trace");
        writeln!(&stream, r#"{{"tracing":true,"clock":0}}"#).unwrap();
        stream.shutdown(std::net::Shutdown::Both).unwrap();
        answers(&listener.accept().unwrap().0, STANDS);
    });
    let mut tool = common::command(env!("CARGO_BIN_EXE_tondo"));
    tool.args(["trace", "--duration", "1", "--output", "of", "--", "./stands"]).current_dir(&dir);
    tool.env("TMPDIR", &temporary);
    let tool = tool.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let ran = common::ended(tool, "a trace whose program runs on");
    let said = String::from_utf8_lossy(&ran.stderr);
    let why = "this trace is cut short: the program let the trace go";
    assert!(ran.status.success() && said.contains(why), "{}: {said}", ran.status);
    answering.join().unwrap();
    let process = std::fs::read_to_string(dir.join("process")).unwrap().trim().parse().unwrap();
    soon("the end of the program", || ended(process));
    std::fs::remove_dir_all(&temporary).unwrap();
}

/// What a trace says where nobody reads it does not end it: it would leave the
/// program that it started, which here goes on at the hangup that the system
/// sends to one that is stopped as its tool ends.
#[test]
fn a_trace_that_nobody_reads_ends_its_program() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let listens = "import std.console\nimport std.process\n\nfn main() {\n    \
        let hangups = process.signals(process.Signal.Hangup)\n    console.println(\"listens\")\n    \
        for _ in hangups {}\n}\n";
    let (mut tool, _output, _, program) = begun("trace-unread", &["trace"], listens);
    drop(tool.stderr.take());
    signal(program, libc::SIGSTOP);
    // Nobody hears when it says that one more ends it, two seconds after the
    // first: one comes every three until it ends.
    let sent = std::cell::Cell::new(None::<Instant>);
    soon("the end of the tool", || {
        if sent.get().is_none_or(|sent| sent.elapsed() > Duration::from_secs(3)) {
            signal(tool.id() as i32, libc::SIGINT);
            sent.set(Some(Instant::now()));
        }
        ended(tool.id() as i32)
    });
    let left = !ended(program);
    signal(program, libc::SIGKILL);
    let _ = tool.wait();
    assert!(!left, "the program was left");
}

/// A Ctrl-C to a trace ends what its program started, too.
#[test]
fn a_trace_that_is_stopped_ends_what_its_program_started() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let parent = "import std.console\nimport std.process\n\nfn main(): !process.ProcessError {\n    \
        let child = process.command(\"sleep\", \"900\").start()?\n    console.println(\"{child.id()}\")\n    \
        _ = child.wait()?\n}\n";
    let (tool, _output, child, _) = begun("trace-parent", &["trace"], parent);
    signal(tool.id() as i32, libc::SIGINT);
    let ran = common::ended(tool, "a trace of a program with a child");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let child = child.parse().unwrap();
    soon("the end of the program's child", || ended(child));
}

/// An editor that leaves as the adapter waits for a program to start has its
/// answer then, and the program ends.
#[test]
fn an_adapter_that_waits_for_a_start_hears_the_editor_leave() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let Some(dir) = built_to_never_start("left-early") else { return };
    let begun = dir.join("started");
    for disconnects in [true, false] {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.send("launch", json!({ "program": "app", "cwd": dir }));
        until("the program's start", || begun.exists().then_some(()));
        let program = children(adapter.id())[0];
        match disconnects {
            true => adapter.send("disconnect", json!({})),
            false => drop(adapter.input.take()),
        }
        let refused = adapter.response("launch");
        let why = refused["message"].as_str().unwrap_or_default();
        assert!(why.contains("the editor left before"), "disconnects: {disconnects}: {refused}");
        if disconnects {
            assert_eq!(adapter.response("disconnect")["success"], true);
        }
        soon("the end of the program", || ended(program));
        std::fs::remove_file(&begun).unwrap();
    }
}

/// A stop in the middle of a line the program prints takes nothing from its
/// recording nor from its replay (decision 464): a run stopped there while
/// it was recorded replays to its end, and so does one stopped there as it
/// is replayed, back over the line and on again, with each part shown once.
#[test]
fn a_stop_in_the_middle_of_a_line_replays_whole() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-line");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    console.eprintln(\"ready\")\n    \
        var n = console.readLine().map(line => line.length()) ?? 0\n    console.print(\"half {n}\")\n    n += 1\n    \
        console.println(\", rest {n}\")\n    console.println(\"end {n + 1}\")\n}\n";
    std::fs::write(dir.join("line.to"), program).unwrap();
    let printed = "half 2, rest 3\nend 4\n";
    for stopped in [false, true] {
        let mut recorder = Started::new(
            common::command(env!("CARGO_BIN_EXE_tondo"))
                .args(["run", "--record", "run", "line.to"])
                .current_dir(&dir)
                .env("TONDO_DIAGNOSTICS", "1")
                .stdin(Stdio::piped())
                .stdout(std::fs::File::create(dir.join("printed")).unwrap())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut errors = BufReader::new(recorder.stderr.take().unwrap());
        let mut said = String::new();
        while !said.ends_with("ready\n") {
            assert!(errors.read_line(&mut said).unwrap() > 0, "{said}");
        }
        let adapter = stopped.then(|| {
            let program = *children(recorder.id()).first().expect("the recorded program");
            let mut adapter = Adapter::start();
            adapter.ask("initialize", json!({ "adapterID": "tondo" }));
            adapter.ask("attach", json!({ "processId": program, "cwd": dir }));
            let source = json!({ "path": dir.join("line.to") });
            adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [{ "line": 7 }] }));
            adapter.ask("configurationDone", json!({}));
            adapter
        });
        recorder.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
        if let Some(mut adapter) = adapter {
            let stop = adapter.until("stopped");
            assert_eq!(stop["reason"], "breakpoint", "{stop}");
            adapter.ask("continue", json!({ "threadId": stop["threadId"] }));
            adapter.until("terminated");
        }
        assert!(recorder.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(dir.join("printed")).unwrap(), printed);
        for script in ["continue\n", "break line.to:7\ncontinue\nback 1\nnext\nnext\ncontinue\n"] {
            let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
                .args(["debug", "--replay", "run"])
                .current_dir(&dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            debugger.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
            let said = common::ended(debugger, "the replay's debugger");
            let said = String::from_utf8_lossy(&said.stdout) + String::from_utf8_lossy(&said.stderr);
            assert!(!said.contains("the replay ends here"), "stopped {stopped}, {script:?}: {said}");
            for part in ["half 2", ", rest 3\n", "end 4\n"] {
                assert_eq!(said.matches(part).count(), 1, "stopped {stopped}, {script:?}, {part:?}: {said}");
            }
        }
    }
}

/// In a replay, `reverse`, `back` and `why` go back by running the
/// recording again, from a checkpoint where the program stopped before, to
/// the program as it was there, every value of it.
#[test]
fn debugger_goes_back_in_a_replay() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-back");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("rolled.to"), ROLLED).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "rolled.to"])
        .current_dir(&dir)
        .output();
    let recorded = String::from_utf8_lossy(&recorded.unwrap().stdout).into_owned();
    let rolls: Vec<i64> = recorded.lines().take(6).map(|l| l.split(": ").nth(1).unwrap().parse().unwrap()).collect();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    let mut ask = |line: &str, key: &str| {
        if !line.is_empty() {
            std::io::Write::write_all(&mut input, format!("{line}\n").as_bytes()).unwrap();
        }
        loop {
            let mut read = String::new();
            assert!(output.read_line(&mut read).unwrap() > 0, "the debugger ended: {text}");
            text.push_str(&read);
            let value: Value = serde_json::from_str(&read).unwrap_or_default();
            assert!(value.get("error").is_none(), "{text}");
            if value.get(key).is_some() {
                return value;
            }
        }
    };
    ask("", "stopped");
    ask("break rolled.to:10", "breakpoint");
    for _ in 0..4 {
        ask("continue", "stopped");
    }
    let value = |ask: &mut dyn FnMut(&str, &str) -> Value, name: &str| -> i64 {
        ask(&format!("print {name}"), "value")["value"].as_str().unwrap().parse().unwrap()
    };
    assert_eq!(value(&mut ask, "i"), 3);
    // The breakpoint's stop before this one.
    let stop = ask("reverse", "stopped");
    assert_eq!(stop["stopped"]["why"], "reverse", "{stop}");
    assert_eq!(value(&mut ask, "i"), 2);
    // The line that gave `total` its value: the `+=` of this iteration.
    let total = value(&mut ask, "total");
    let stop = ask("why total", "stopped");
    assert_eq!(stop["stopped"]["at"], "rolled.to:9 in main", "{stop}");
    // What that line reads, and where it got it.
    let causes = stop["stopped"]["causes"].as_array().unwrap();
    let roll = causes.iter().find(|c| c["name"] == "roll").unwrap_or_else(|| panic!("{stop}"));
    assert_eq!(
        (roll["value"].as_str().unwrap(), &roll["at"]),
        (rolls[2].to_string().as_str(), &json!("rolled.to:8 in main"))
    );
    assert_eq!(value(&mut ask, "total"), total - rolls[2]);
    assert_eq!(value(&mut ask, "i"), 2);
    // Two lines of the task back: the start of the iteration's `let`.
    let stop = ask("back 1", "stopped");
    assert_eq!(stop["stopped"]["at"], "rolled.to:8 in main", "{stop}");
    // And on again, the same.
    ask("next", "stopped");
    ask("next", "stopped");
    assert_eq!(value(&mut ask, "total"), total);
    // Each value `total` had, from the line that gave it, over the run.
    let timeline = ask("timeline total", "timeline");
    let values: Vec<i64> = timeline["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["value"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(values, [0, rolls[0], rolls[0] + rolls[1], rolls[0] + rolls[1] + rolls[2]], "{timeline}");
    let ran = ask("ran rolled.to:9 roll", "ran");
    assert_eq!(ran["times"], 3, "{ran}");
    // Where `total` came from, back to the dice it rolled.
    let origins = ask("origins total", "origins");
    let tree = origins["origins"].to_string();
    assert_eq!(origins["origins"]["at"], "rolled.to:9 in main", "{origins}");
    assert!(tree.contains(r#""name":"roll""#) && tree.contains(r#""name":"dice""#), "{origins}");
    assert!(tree.contains("rolled.to:5 in main"), "{origins}");
    // The line after which a condition first held over the run, and the
    // last time another did.
    let stop = ask(&format!("first total > {}", rolls[0]), "stopped");
    assert_eq!(stop["stopped"]["at"], "rolled.to:9 in main", "{stop}");
    assert_eq!((value(&mut ask, "i"), value(&mut ask, "total")), (1, rolls[0]));
    let stop = ask(&format!("last total == {}", rolls[0]), "stopped");
    assert_eq!(stop["stopped"]["at"], "rolled.to:9 in main", "{stop}");
    assert_eq!((value(&mut ask, "i"), value(&mut ask, "total")), (0, 0));
    // And back to where the second came from.
    let tick = timeline["timeline"][2]["tick"].as_u64().unwrap();
    ask(&format!("seek {tick}"), "stopped");
    assert_eq!((value(&mut ask, "i"), value(&mut ask, "total")), (1, rolls[0]));
    drop(input);
    child.wait().unwrap();
    // The editor's step back and reverse continue.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "run", "cwd": dir }));
    let path = dir.join("rolled.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 10 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let evaluated = |adapter: &mut Adapter, expression: &str| {
        let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
        let frame = trace["stackFrames"][0]["id"].clone();
        let line = trace["stackFrames"][0]["line"].clone();
        let value = adapter.ask("evaluate", json!({ "expression": expression, "frameId": frame }));
        (value["result"].as_str().unwrap().to_string(), line)
    };
    for _ in 0..2 {
        adapter.ask("continue", json!({ "threadId": 1 }));
        adapter.until("stopped");
    }
    assert_eq!(evaluated(&mut adapter, "i").0, "2");
    adapter.ask("reverseContinue", json!({ "threadId": 1 }));
    adapter.until("stopped");
    assert_eq!(evaluated(&mut adapter, "i"), ("1".to_string(), json!(10)));
    adapter.ask("stepBack", json!({ "threadId": 1 }));
    adapter.until("stopped");
    assert_eq!(evaluated(&mut adapter, "i"), ("1".to_string(), json!(9)));
    let origins = adapter.ask("origins", json!({ "expression": "total" }));
    assert!(origins["origins"]["causes"].as_array().is_some_and(|c| !c.is_empty()), "{origins}");
    // To the line after which `total` last had the first roll.
    let condition = format!("total == {}", rolls[0]);
    let found = adapter.ask("when", json!({ "condition": condition, "which": "last" }));
    assert!(found["why"].as_str().unwrap().starts_with("the last time `total =="), "{found}");
    adapter.until("stopped");
    assert_eq!(evaluated(&mut adapter, "total"), ("0".to_string(), json!(9)));
    let diff = adapter.ask("diff", json!({ "from": 1 }));
    assert!(diff["diff"]["bindings"].as_array().is_some_and(|b| !b.is_empty()), "{diff}");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const CHANGED_ELSEWHERE: &str = r#"import std.console
import std.sync

type Counter = { hits: Int }

fn Counter.bump(mut self) {
    self.hits += 10
}

fn add(items: var Array[Int]) {
    items.push(7)
}

fn record(stats: sync.Mutex[Counter]) {
    stats.update((s) { s.hits += 1 })
}

fn main() {
    var counter = Counter { hits: 0 }
    counter.bump()
    var items = [1, 2]
    add(var items)
    let stats = sync.Mutex(Counter { hits: 0 })
    var group = Group[Unit]()
    for _ in 0..3 {
        group.add(spawn record(stats))
    }
    group.wait()
    console.println("{counter.hits} {items} {stats.get().hits}")
}
"#;

/// A tool that comes and goes at a copy of a replay, before the debugger the
/// copy was forked for, leaves it where it was taken. As the copy kept the
/// number of the descriptor of its parent's debugger, it took that tool for
/// it, and ran on.
#[test]
fn a_replays_copy_stays_as_other_tools_come_and_go() {
    use std::os::unix::net::UnixStream;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-copy");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("changed.to"), CHANGED_ELSEWHERE).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let recorded =
        common::command(tondo).args(["run", "--record", "run", "changed.to"]).current_dir(&dir).output().unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    // Its own directory of sockets, whose path has to be short.
    let sockets = std::env::temp_dir().join(format!("tondo-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sockets);
    std::fs::create_dir_all(&sockets).unwrap();
    let mut child = common::command(tondo)
        .args(["debug", "--json", "--replay", "run"])
        .current_dir(&dir)
        .env("TMPDIR", &sockets)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut heard = |key: &str| loop {
        let line = output.next().expect("the debugger ended").unwrap();
        let value: Value = serde_json::from_str(&line).unwrap_or_default();
        assert!(value.get("error").is_none(), "{line}");
        if value.get(key).is_some() {
            break value;
        }
    };
    // The debugger keeps a copy where the program stops.
    heard("stopped");
    std::io::Write::write_all(&mut input, b"break changed.to:23\ncontinue\n").unwrap();
    heard("breakpoint");
    heard("stopped");
    let user = sockets.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    let copy = common::until("the copy of the replay", || {
        let mut found = std::fs::read_dir(&user).ok()?.flatten().map(|entry| entry.path());
        UnixStream::connect(found.find(|path| path.extension().is_some_and(|e| e == "checkpoint"))?).ok()
    });
    // What it answers, or why it does not.
    let ask = |mut stream: &UnixStream, line: &str| {
        let mut answer = String::new();
        let sent = std::io::Write::write_all(&mut stream, format!("{line}\n").as_bytes());
        let read = sent.and_then(|()| BufReader::new(stream).read_line(&mut answer));
        read.map_or_else(|e| e.to_string(), |_| answer)
    };
    let forked = ask(&copy, &format!("resume {} {}", u64::MAX, std::process::id()));
    let (pid, tick) = forked.trim().split_once(' ').unwrap();
    let replay = user.join(pid);
    let first = common::until("the replay the copy forked", || UnixStream::connect(&replay).ok());
    let mut tools = vec![first];
    tools.extend((0..3).map(|_| UnixStream::connect(&replay).unwrap()));
    tools.iter().for_each(|tool| assert!(ask(tool, "info").contains("\"pid\""), "info"));
    drop(tools);
    // It hears that they left before it answers one that came later.
    let debugger = UnixStream::connect(&replay);
    let asked = |line| debugger.as_ref().map_or_else(|e| e.to_string(), |debugger| ask(debugger, line));
    let answers = ["debug", "tick", "snapshot"].map(asked);
    unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    drop(input);
    child.wait().unwrap();
    let _ = std::fs::remove_dir_all(&sockets);
    assert!(answers[0].contains("\"debugging\":true"), "{answers:?}");
    assert_eq!(answers[1].trim(), format!("{{\"tick\":{tick}}}"), "{answers:?}");
    assert!(answers[2].contains("\"snapshot\""), "{answers:?}");
}

const ASKED_AT_THE_START: &str = r#"import std.console
import std.env

fn twice(n: Int): Int {
    n * 2
}

fn main() {
    let task = spawn twice(4)
    console.println("{task.wait()} {env.workers()}")
}
"#;

/// Whatever a tool asks at the start of a replay, the run goes on as it was
/// recorded. What the runtime reads once of the machine, the domains of its
/// processors and how many there are, the answer read first, and the program
/// then did not, as it had in its recording: the replay ended there.
#[test]
fn what_a_tool_asks_at_the_start_of_a_replay_does_not_end_it() {
    use std::os::unix::net::UnixStream;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-asked-at-the-start");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("starts.to"), ASKED_AT_THE_START).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let recorded =
        common::command(tondo).args(["run", "--record", "run", "starts.to"]).current_dir(&dir).output().unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let printed = String::from_utf8(recorded.stdout).unwrap();
    assert!(printed.starts_with("8 "), "{printed}");
    // Its own directory of sockets, whose path has to be short.
    let sockets = std::env::temp_dir().join(format!("tondo-start-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sockets);
    std::fs::create_dir_all(&sockets).unwrap();
    let user = sockets.join(format!("tondo-{}", unsafe { libc::geteuid() }));
    let run = |command: Option<&str>, request: Option<&str>| {
        let mut child = common::command(tondo)
            .args(["debug", "--json", "--replay", "run"])
            .current_dir(&dir)
            .env("TMPDIR", &sockets)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut said = String::new();
        while !said.contains("\"stopped\"") {
            assert!(output.read_line(&mut said).unwrap() > 0, "{said}");
        }
        if let Some(request) = request {
            let mut tool = common::until("the replay's socket", || {
                let mut found = std::fs::read_dir(&user).ok()?.flatten().map(|entry| entry.path());
                found.find_map(|path| UnixStream::connect(path).ok())
            });
            std::io::Write::write_all(&mut tool, format!("{request}\n").as_bytes()).unwrap();
            let mut answer = String::new();
            BufReader::new(tool).read_line(&mut answer).unwrap();
            assert!(serde_json::from_str::<Value>(&answer).is_ok(), "{request}: {answer}");
        }
        let script = command.map_or(String::new(), |command| format!("{command}\n")) + "continue\n";
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), script.as_bytes()).unwrap();
        std::io::Read::read_to_string(&mut output, &mut said).unwrap();
        child.wait().unwrap();
        let what = command.or(request);
        assert!(said.lines().any(|line| line == printed.trim()), "{what:?}: {said}");
        assert!(!said.contains("the replay ends here"), "{what:?}: {said}");
    };
    for command in ["tasks", "snapshot", "blocked", "stack", "locals", "memory"] {
        run(Some(command), None);
    }
    for request in ["dump", "counters", "info", "requests"] {
        run(None, Some(request));
    }
    let _ = std::fs::remove_dir_all(&sockets);
}

/// The recording of a run killed as it started, with no call in it: its
/// debugger is there as the replay ends, and says why.
#[test]
fn a_recording_with_no_call_ends_with_its_debugger_there() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-no-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.to"), "import std.console\n\nfn main() {\n    console.println(\"hello\")\n}\n")
        .unwrap();
    let tondo = |args: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(args).current_dir(&dir).env("TONDO_DUMP", "off").stdin(Stdio::null());
        let ran = common::ended(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap(), args[0]);
        String::from_utf8_lossy(&[ran.stdout, ran.stderr].concat()).into_owned()
    };
    tondo(&["run", "--record", "run", "hello.to"]);
    let calls = std::fs::read(dir.join("run/calls")).unwrap();
    // Its name alone, and with a part of its first block.
    for length in [8, 60] {
        std::fs::write(dir.join("run/calls"), &calls[..length]).unwrap();
        let said = tondo(&["debug", "--replay", "run"]);
        assert!(said.contains("the program waits before main"), "{length}: {said}");
        assert!(said.contains("the replay ends here: the recording ends before"), "{length}: {said}");
        assert!(!said.contains("before it could be traced"), "{length}: {said}");
    }
}

#[test]
fn debugger_finds_who_changed_a_value_in_a_replay() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-changed");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("changed.to"), CHANGED_ELSEWHERE).unwrap();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "run", "changed.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&recorded.stdout).lines().next(), Some("10 [1, 2, 7] 3"));
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    let mut ask = |line: &str, key: &str| {
        if !line.is_empty() {
            std::io::Write::write_all(&mut input, format!("{line}\n").as_bytes()).unwrap();
        }
        loop {
            let mut read = String::new();
            assert!(output.read_line(&mut read).unwrap() > 0, "the debugger ended: {text}");
            text.push_str(&read);
            let value: Value = serde_json::from_str(&read).unwrap_or_default();
            assert!(value.get("error").is_none(), "{text}");
            if value.get(key).is_some() {
                return value;
            }
        }
    };
    ask("", "stopped");
    ask("break changed.to:29", "breakpoint");
    ask("continue", "stopped");
    // Each change of the shared value, made by the other tasks.
    let timeline = ask("timeline stats", "timeline");
    let changes = timeline["timeline"].as_array().unwrap();
    let at: Vec<&str> = changes.iter().map(|c| c["at"].as_str().unwrap()).collect();
    assert_eq!(
        at,
        [
            "changed.to:23 in main",
            "changed.to:15 in closure in record",
            "changed.to:15 in closure in record",
            "changed.to:15 in closure in record"
        ],
        "{timeline}"
    );
    // The line of the function that changed the value, wherever it is.
    for (expression, line) in [
        ("counter.hits", "changed.to:7 in Counter.bump"),
        ("items", "changed.to:11 in add"),
        ("stats", "changed.to:15 in closure in record"),
    ] {
        let stop = ask(&format!("why {expression}"), "stopped");
        assert_eq!(stop["stopped"]["at"], line, "{stop}");
        ask("continue", "stopped");
    }
    drop(input);
    child.wait().unwrap();
    // The editor's `why`, of a variable's menu: the program as it was.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "run", "cwd": dir }));
    let path = dir.join("changed.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 29 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    // The tasks, and a value over the run, whose changes it goes to.
    let tasks = adapter.ask("tasks", json!({}));
    assert!(tasks["tasks"].as_array().unwrap().iter().any(|t| t["task"] == 1), "{tasks}");
    let timeline = adapter.ask("timeline", json!({ "expression": "counter.hits", "frameId": frame }));
    let last = timeline["changes"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&last["value"], &last["at"]), (&json!("10"), &json!("changed.to:7 in Counter.bump")), "{timeline}");
    adapter.ask("seek", json!({ "tick": last["tick"] }));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 7, "{trace}");
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    let why = adapter.ask("why", json!({ "expression": "items", "frameId": frame }));
    assert_eq!(why["at"], "changed.to:11 in add", "{why}");
    let causes = why["causes"].as_array().unwrap();
    assert!(causes.iter().any(|c| c["name"] == "items" && c["at"] == "changed.to:22 in main"), "{why}");
    let stop = adapter.until("stopped");
    assert_eq!(stop["threadId"], 1, "{stop}");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 11, "{trace}");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

/// With `followChildren`, a child the program starts is debugged too: the
/// adapter asks the editor for a session of its own, which attaches to the
/// child, a debug build of Tondo that waited for it.
#[test]
fn debug_adapter_follows_children() {
    if !cfg!(unix) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-children");
    std::fs::create_dir_all(&dir).unwrap();
    let child = "import std.console\n\nfn main() {\n    let greeting = \"hi\"\n    console.println(greeting)\n}\n";
    std::fs::write(dir.join("child.to"), child).unwrap();
    let parent =
        "import std.process\n\nfn main(): !process.ProcessError {\n    process.command(\"./child\").run()?\n}\n";
    std::fs::write(dir.join("parent.to"), parent).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "child.to", "--debug", "--output", "child"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(built.success());
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": dir.join("parent.to"), "cwd": dir, "followChildren": true }));
    adapter.ask("configurationDone", json!({}));
    let asked = adapter.asked("startDebugging");
    assert_eq!(asked["request"], "attach", "{asked}");
    let pid = asked["configuration"]["processId"].clone();
    assert!(asked["configuration"]["name"].as_str().unwrap().starts_with("child ("), "{asked}");
    let mut followed = Adapter::start();
    followed.ask("initialize", json!({ "adapterID": "tondo" }));
    followed.ask("attach", json!({ "processId": pid, "cwd": dir }));
    let path = dir.join("child.to");
    followed.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 5 }] }));
    followed.ask("configurationDone", json!({}));
    followed.until("stopped");
    let trace = followed.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 5, "{trace}");
    followed.ask("continue", json!({ "threadId": 1 }));
    followed.until("terminated");
    followed.stop();
    adapter.until("terminated");
    adapter.stop();
}

/// The editor is asked for the session of a child once the child listens: its
/// socket is there a moment before, and a session that came then was refused. The
/// child here is a script, and the test makes its socket, in the two steps.
#[test]
fn a_followed_child_is_attached_to_once_it_listens() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    if !cfg!(unix) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-child-listens");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    common::script(&dir.join("child"), "#!/bin/sh\necho $$ > its\nmv its pid\nread go < hold\n");
    let hold = std::ffi::CString::new(dir.join("hold").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(hold.as_ptr(), 0o600) }, 0);
    let parent =
        "import std.process\n\nfn main(): !process.ProcessError {\n    process.command(\"./child\").run()?\n}\n";
    std::fs::write(dir.join("parent.to"), parent).unwrap();
    let (temporary, served) = sockets_of("child");
    let mut adapter = Adapter::with(&[("TMPDIR", temporary.as_os_str())]);
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": dir.join("parent.to"), "cwd": dir, "followChildren": true }));
    adapter.ask("configurationDone", json!({}));
    let pid = until("the child", || std::fs::read_to_string(dir.join("pid")).ok());
    let path = served.join(pid.trim());
    // SAFETY: the socket is this test's own, and the address lives through the call.
    let socket = unsafe {
        let socket = OwnedFd::from_raw_fd(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0));
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in address.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
            *to = *from as libc::c_char;
        }
        let size = size_of_val(&address) as libc::socklen_t;
        assert_eq!(libc::bind(socket.as_raw_fd(), (&raw const address).cast(), size), 0);
        socket
    };
    // Time is what is under test: nobody is asked meanwhile. What was asked
    // comes before the answer to the next request.
    std::thread::sleep(Duration::from_millis(500));
    adapter.ask("threads", json!({}));
    let asked: Vec<&Value> = adapter.events.iter().filter(|e| e["type"] == "request").collect();
    assert!(asked.is_empty(), "asked before the child listened: {asked:?}");
    assert_eq!(unsafe { libc::listen(socket.as_raw_fd(), 8) }, 0);
    let asked = adapter.asked("startDebugging");
    assert_eq!(asked["configuration"]["processId"].to_string(), pid.trim(), "{asked}");
    std::fs::write(dir.join("hold"), "go\n").unwrap();
    adapter.until("terminated");
    adapter.stop();
    std::fs::remove_dir_all(&temporary).unwrap();
}

/// In a replay the editor opens the recording of a child in a session of
/// its own, which replays it.
#[test]
fn debug_adapter_opens_the_recordings_of_children() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-recorded-children");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let child = "import std.console\n\nfn main() {\n    let greeting = \"hi\"\n    console.println(greeting)\n}\n";
    std::fs::write(dir.join("child.to"), child).unwrap();
    let parent =
        "import std.process\n\nfn main(): !process.ProcessError {\n    process.command(\"./child\").run()?\n}\n";
    std::fs::write(dir.join("parent.to"), parent).unwrap();
    for args in [&["build", "child.to", "--debug", "--output", "child"][..], &["run", "--record", "run", "parent.to"]] {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    }
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "run", "cwd": dir, "followChildren": true }));
    adapter.ask("configurationDone", json!({}));
    let asked = adapter.asked("startDebugging");
    assert_eq!(asked["request"], "launch", "{asked}");
    assert!(asked["configuration"]["name"].as_str().unwrap().starts_with("child ("), "{asked}");
    let mut followed = Adapter::start();
    followed.ask("initialize", json!({ "adapterID": "tondo" }));
    followed.ask("launch", json!({ "replay": asked["configuration"]["replay"], "cwd": dir }));
    let path = dir.join("child.to");
    followed.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 5 }] }));
    followed.ask("configurationDone", json!({}));
    followed.until("stopped");
    let trace = followed.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(trace["stackFrames"][0]["line"], 5, "{trace}");
    followed.ask("continue", json!({ "threadId": 1 }));
    followed.until("terminated");
    followed.stop();
    adapter.until("terminated");
    adapter.stop();
}

#[test]
fn a_dump_keeps_the_bindings_of_its_frames() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-bindings");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "type User = {\n    name: String\n    tags: Array[String]\n}\n\nfn check(user: User, limit: Int) {\n    let over = user.tags.length() - limit\n    if over > 0 {\n        panic(\"too many by {over}\")\n    }\n}\n\nfn main() {\n    let list = [User { name: \"ana\", tags: [\"a\", \"b\", \"c\"] }]\n    var checked = 0\n    for user in list {\n        check(user, 1)\n        checked = checked + 1\n    }\n}\n";
    std::fs::write(dir.join("told.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo)
        .args(["build", "told.to", "--debug", "--output", "told"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("told")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let dump = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.to_string_lossy().ends_with(".dump.json"))
        .unwrap();
    let read = |view: &[&str]| {
        let args = [&["dump", "read", dump.to_str().unwrap()], view].concat();
        let output = common::command(tondo).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let locals = read(&["locals"]);
    assert!(locals.starts_with("told.to:9 in check"), "{locals}");
    assert!(locals.contains("over: Int = 2"), "{locals}");
    assert!(locals.contains("limit: Int = 1"), "{locals}");
    assert_eq!(read(&["print", "user.name"]).trim(), "\"ana\"");
    assert_eq!(read(&["print", "user.tags[2]"]).trim(), "\"c\"");
    // The frame below it, by its task.
    let below = read(&["locals", "1", "1"]);
    assert!(below.contains("checked: Int = 0"), "{below}");
    assert_eq!(read(&["print", "list[0].tags[1]", "1", "1"]).trim(), "\"b\"");
    // In the editor, as it opens the dump.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": dump, "cwd": dir }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let frames = trace["stackFrames"].as_array().unwrap();
    let frame = frames.iter().find(|f| f["name"] == "check").unwrap_or_else(|| panic!("{trace}"))["id"].clone();
    let scopes = adapter.ask("scopes", json!({ "frameId": frame }));
    assert_eq!(scopes["scopes"][0]["name"], "Bindings", "{scopes}");
    let reference = scopes["scopes"][0]["variablesReference"].clone();
    let variables = adapter.ask("variables", json!({ "variablesReference": reference }));
    let user = variables["variables"].as_array().unwrap().iter().find(|v| v["name"] == "user").unwrap().clone();
    let parts = adapter.ask("variables", json!({ "variablesReference": user["variablesReference"] }));
    assert!(parts.to_string().contains("\\\"ana\\\""), "{parts}");
    let value = adapter.ask("evaluate", json!({ "expression": "user.tags[0]", "frameId": frame }));
    assert_eq!(value["result"], "\"a\"", "{value}");
    adapter.stop();
}

/// The values of a dump are read in a copy of the process, on the one thread
/// that it has, and a view that calls C comes back there to a program that one
/// thread at a time runs: it asks for no turn, which nobody there would give.
/// The dump waited for the copy until it gave up, and had no value.
#[test]
fn a_dump_of_a_run_in_an_order_shows_a_view_that_calls_c() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-view-c");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = r#"import std.console
import std.debug
import std.ffi
import std.time

extern fn labs(n: ffi.CLong): ffi.CLong

type Shown = { n: Int }

impl debug.View[Array[Int]] for Shown {
    fn view(self): Array[Int] {
        [self.n, unsafe { labs(-77) }]
    }
}

fn main() {
    let shown = Shown { n: 3 }
    console.println("started")
    time.sleep(time.hours(1))
    console.println("{shown.n}")
}
"#;
    std::fs::write(dir.join("app.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "app.to", "--output", "app"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for (name, recorded) in [("an order", false), ("a recording", true)] {
        let mut command = common::command(dir.join("app"));
        command.env("TONDO_DIAGNOSTICS", "1").env("TONDO_RT_SCHEDULE", "1").stdout(Stdio::piped());
        if recorded {
            command.env("TONDO_RT_RECORD", dir.join("calls"));
        }
        let mut child = Started::new(command.spawn().unwrap());
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "started\n", "{name}");
        let file = dir.join(format!("{recorded}.dump.json"));
        until_waiting(child.id(), 1, &file);
        let locals = tondo(&["dump", "read", file.to_str().unwrap(), "locals", "--json"]).to_string();
        assert!(locals.contains("[3, 77]"), "{name}: {locals}");
    }
}

#[test]
fn a_dump_of_a_build_without_probes_has_its_bindings() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-release");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Small functions, which the optimizer inlines: each frame has its own.
    let panics = "import std.console\n\nfn work(rows: Array[Int], scale: Int): Int {\n    var sum = 0\n    for row in rows {\n        sum = sum + row * scale\n    }\n    deep(sum, rows.length())\n}\n\nfn deep(value: Int, count: Int): Int {\n    let limit = 100\n    if value > limit {\n        panic(\"value {value} over {limit} with {count} rows\")\n    }\n    value\n}\n\nfn main() {\n    let rows = [1, 2, 3, 40]\n    let factor = 7\n    let done = work(rows, factor)\n    console.println(\"{done} {rows.length()} {factor}\")\n}\n";
    std::fs::write(dir.join("panics.to"), panics).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "panics.to", "--output", "panics"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("panics")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let dump = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.to_string_lossy().ends_with(".dump.json"))
        .unwrap();
    let read = |view: &[&str]| {
        let args = [&["dump", "read", dump.to_str().unwrap()], view].concat();
        let output = common::command(tondo).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let deep = read(&["locals", "1", "0"]);
    assert!(deep.starts_with("panics.to:14 in deep"), "{deep}");
    assert!(deep.contains("value: Int = 322"), "{deep}");
    assert!(deep.contains("limit: Int = 100"), "{deep}");
    let work = read(&["locals", "1", "1"]);
    assert!(work.starts_with("panics.to:8 in work"), "{work}");
    assert!(work.contains("sum: Int = 322"), "{work}");
    assert_eq!(read(&["print", "factor", "1", "2"]).trim(), "7");
    // A fault in the program's code, which says its registers.
    let faults = "import std.ffi\n\nextern fn strlen(text: Pointer[UInt8]?): ffi.CSize\n\nfn measure(text: Pointer[UInt8]?, tries: Int): Int {\n    var total = tries\n    for i in 0..3 {\n        total = total + i\n    }\n    _ = unsafe { strlen(text) }\n    total\n}\n\nfn main() {\n    let text: Pointer[UInt8]? = none\n    let first = 40\n    let got = measure(text, first)\n    panic(\"{got} {first}\")\n}\n";
    std::fs::write(dir.join("faults.to"), faults).unwrap();
    let built =
        common::command(tondo).args(["build", "faults.to", "--output", "faults"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::remove_file(&dump).unwrap();
    let ran = common::command(dir.join("faults")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let dump = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.to_string_lossy().ends_with(".dump.json"))
        .unwrap();
    let args = ["dump", "read", dump.to_str().unwrap(), "tasks"];
    let tasks = common::command(tondo).args(args).output().unwrap();
    assert!(String::from_utf8_lossy(&tasks.stdout).contains("in measure"), "{tasks:?}");
    // A dump of such a build whose task kept no value where it stopped, as
    // at a check that fails: why there are none. Nor does it say why it
    // left them out, as the faults program's does on macOS, whose fault is
    // outside the program's own code.
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
    for task in kept["tasks"].as_array_mut().unwrap() {
        task["frames"] = json!([]);
    }
    kept["values"] = json!([]);
    let fields = kept.as_object_mut().unwrap();
    fields.remove("values_cut");
    fields.remove("values_left_out");
    assert_eq!(kept["info"]["probes"], false);
    std::fs::write(dir.join("none.dump.json"), kept.to_string()).unwrap();
    let locals = common::command(tondo).args(["dump", "read", "none.dump.json", "locals"]).current_dir(&dir).output();
    let said = String::from_utf8_lossy(&locals.unwrap().stderr).into_owned();
    assert!(said.contains("a build with `--debug` keeps them all"), "{said}");
}

/// The dump of a fault shows the results of the tasks that ended with an error
/// nobody read, which the copy that shows the values shows first, as here the
/// frames take all its time; and it takes them for no value.
#[test]
fn a_faults_dump_shows_the_errors_nobody_read() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fault-unread");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.fs\nimport std.time\n\nfn deep(n: Int): Int {\n    1 + deep(n + 1) * 3\n}\n\n\
        fn main() {\n    let first = spawn fs.readText(\"/nonexistent/first\")\n    \
        let second = spawn fs.readText(\"/nonexistent/second\")\n    \
        time.sleep(time.milliseconds(200))\n    let got = deep(1)\n    \
        _ = (first.wait(), second.wait())\n    panic(\"{got}\")\n}\n";
    std::fs::write(dir.join("deep.to"), program).unwrap();
    for build in [&["build", "deep.to", "--output", "deep"][..], &["build", "--debug", "deep.to", "--output", "deep"]] {
        let built = common::command(env!("CARGO_BIN_EXE_tondo")).args(build).current_dir(&dir).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let ran = common::command(dir.join("deep")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
        assert!(String::from_utf8_lossy(&ran.stderr).contains("stack overflow"), "{ran:?}");
        let file = dumps_in(&dir).pop().expect("a dump");
        let dump: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap_or_else(|e| panic!("{e}: {ran:?}"));
        std::fs::remove_file(&file).unwrap();
        let results: Vec<&Value> = dump["unread"].as_array().unwrap().iter().map(|unread| &unread["result"]).collect();
        // A debug build's overflow may be in the runtime, which each line
        // calls: macOS leaves the values of such a fault out, and says so.
        let why = dump["values_left_out"].as_str().unwrap_or_default();
        if cfg!(target_os = "macos") && build[1] == "--debug" && why.contains("outside the program's own code") {
            assert_eq!(results, [&Value::Null; 2], "{}", dump["unread"]);
            continue;
        }
        assert_eq!(results, ["err(fs.FsError.NotFound)"; 2], "{build:?}: {}, {why}", dump["unread"]);
        let values = dump["values"].as_array().unwrap();
        assert!(values.iter().all(|value| value["name"].is_string()), "{build:?}: {values:?}");
        assert!(dump["unread_missing"].is_null() && dump["counters_missing"].is_null(), "{build:?}");
    }
}

/// A signal that ends a program as it writes an error, here one that waits
/// for its reader, loses neither its dump nor the line that says where it is.
#[test]
fn a_crash_as_an_error_is_written_says_where_its_dump_is() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("crash-writing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console\n\nfn main() {\n    for true {\n        console.eprintln(\"x\")\n    }\n}\n";
    std::fs::write(dir.join("writes.to"), source).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "writes.to", "--output", "writes"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for to in [dir.to_str().unwrap(), "stderr"] {
        let mut command = common::command(dir.join("writes"));
        let program = Started::new(command.env("TONDO_DUMP", to).stderr(Stdio::piped()).spawn().unwrap());
        let held = || {
            let mut held = 0;
            let pipe = program.stderr.as_ref().unwrap();
            unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(pipe), libc::FIONREAD, &mut held) };
            held
        };
        soon("a full pipe", || {
            let before = held();
            // Time is what is under test: nothing more goes in meanwhile.
            std::thread::sleep(Duration::from_millis(50));
            before > 0 && held() == before
        });
        assert_eq!(unsafe { libc::kill(program.id() as i32, libc::SIGABRT) }, 0);
        let ran = common::ended(program.take(), &format!("the program, its dump to {to}"));
        let said = String::from_utf8_lossy(&ran.stderr);
        let end = said.trim_start_matches("x\n");
        assert!(end.contains("fatal: SIGABRT") && !end.contains("already borrowed"), "{to}: {end}");
        let dump = match to {
            "stderr" => {
                std::fs::write(dir.join("log"), &ran.stderr).unwrap();
                dir.join("log")
            }
            _ => {
                let dump = dumps_in(&dir).pop().expect("a dump");
                assert!(end.contains(&format!("a dump of the program is in {}", dump.display())), "{end}");
                dump
            }
        };
        let tasks = tondo(&["dump", "read", dump.to_str().unwrap(), "tasks", "--json"]);
        assert!(tasks["tasks"].as_array().is_some_and(|tasks| !tasks.is_empty()), "{to}: {tasks}");
    }
}

/// A Release dump at a check that fails shows the values its code still
/// held, where the code left them, which keeping costs it nothing.
#[test]
fn a_release_dump_keeps_what_a_failed_check_held() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("release-check");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn total(values: Array[Int], picks: Array[Int]): Int {\n    var sum = 0\n    var scale = 3\n    \
        for pick in picks {\n        sum += values[pick] * scale\n        scale += 1\n    }\n    sum\n}\n\n\
        fn main() {\n    let values = [4, 8, 15, 16, 23, 42]\n    let picks = [0, 2, 5, 9, 1]\n    \
        _ = total(values, picks)\n}\n";
    std::fs::write(dir.join("picks.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "picks.to", "--output", "picks"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("picks")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let dump = dumps_in(&dir).pop().expect("a dump");
    let locals = tondo(&["dump", "read", dump.to_str().unwrap(), "locals", "--json"]);
    let bindings = locals["locals"]["bindings"].as_array().cloned().unwrap_or_default();
    let value = |name: &str| bindings.iter().find(|b| b["name"] == name).map(|b| b["value"].clone());
    assert_eq!((value("sum"), value("pick")), (Some(json!("282")), Some(json!("9"))), "{locals}");
}

/// Runs git in `dir`, which must work.
fn git(dir: &Path, args: &[&str]) {
    let output = common::command("git")
        .args(["-c", "user.email=a@example.com", "-c", "user.name=a", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn a_server_that_goes_wrong_dumps_itself_and_a_dump_can_be_shared() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-stall");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    let port = free_port();
    let program = format!(
        "import std.http\nimport std.time\n\nfn slow(id: Int): String {{\n    let secret = \"hidden{{id}}\"\n    \
         time.sleep(time.seconds(60))\n    secret\n}}\n\nfn main(): !http.HttpError {{\n    \
         var app = http.App()\n    app.get(\"/slow/:id\", slow)\n    app.listen({port})?\n}}\n"
    );
    std::fs::write(dir.join("hangs.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "hangs.to", "--output", "hangs"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut server = Started::new(
        common::command(dir.join("hangs"))
            .env("TONDO_DUMP", dir.join("dumps"))
            .env("TONDO_DUMP_WHEN", "request=1s,stall=2s,keep=10")
            .spawn()
            .unwrap(),
    );
    let mut client = until("the server's port", || std::net::TcpStream::connect(("127.0.0.1", port)).ok());
    std::io::Write::write_all(&mut client, b"GET /slow/7 HTTP/1.1\r\nHost: here\r\n\r\n").unwrap();
    // A request past its limit, then nothing moving, each with its dump.
    let messages = until("the dumps of a slow request and of a stall", || {
        let mut messages: Vec<String> = Vec::new();
        for file in dumps_in(&dir.join("dumps")) {
            let read = common::command(tondo_bin).args(["dump", "read"]).arg(file).arg("--json").output().unwrap();
            messages.push(String::from_utf8_lossy(&read.stdout).into_owned());
        }
        let seen = |text: &str| messages.iter().any(|message| message.contains(text));
        (seen("GET /slow/7 took") && seen("nothing moved for")).then_some(messages)
    });
    let _ = server.kill();
    let _ = server.wait();
    assert!(messages.iter().any(|m| m.contains("GET /slow/7 took")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("nothing moved for")), "{messages:?}");
    // What can be shared has where it was, and nothing it held.
    let dump = dumps_in(&dir.join("dumps")).remove(0);
    let shared = dir.join("shared.dump.json");
    let redacted = common::command(tondo_bin).args(["dump", "redact"]).arg(&dump).arg(&shared).output().unwrap();
    assert!(redacted.status.success(), "{redacted:?}");
    let text = std::fs::read_to_string(&shared).unwrap();
    assert!(!text.contains("hidden7") && !text.contains("/slow/7"), "{text}");
    let tasks = common::command(tondo_bin).args(["dump", "read"]).arg(&shared).arg("tasks").output().unwrap();
    assert!(String::from_utf8_lossy(&tasks.stdout).contains("hangs.to:6 in slow"), "{tasks:?}");
}

#[test]
fn locks_taken_in_both_orders_are_found_before_they_deadlock() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lock-order");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    // One after the other, so it never deadlocks: only the orders tell.
    let program = "import std.sync\n\npub fn one(a: sync.Mutex[Int], b: sync.Mutex[Int]) {\n    a.update((x) {\n        \
        b.update((y) { y += 1 })\n        x += 1\n    })\n}\n\n\
        pub fn other(a: sync.Mutex[Int], b: sync.Mutex[Int]) {\n    b.update((y) {\n        \
        a.update((x) { x += 1 })\n        y += 1\n    })\n}\n\n\
        fn main() {\n    let a = sync.Mutex(0)\n    let b = sync.Mutex(0)\n    one(a, b)\n    other(a, b)\n    \
        panic(\"look\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"orders\"\nversion = \"0.1.0\"\n").unwrap();
    let test = "import std.sync\n\ntest both_orders {\n    let a = sync.Mutex(0)\n    let b = sync.Mutex(0)\n    \
        one(a, b)\n    other(a, b)\n}\n";
    std::fs::write(dir.join("src/main_test.to"), test).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    // Without asking, the test passes; asked, it fails, saying where.
    let plain = common::command(tondo_bin).arg("test").current_dir(&dir).output().unwrap();
    assert!(plain.status.success(), "{plain:?}");
    let asked = common::command(tondo_bin).args(["test", "--lock-order"]).current_dir(&dir).output().unwrap();
    let said = String::from_utf8_lossy(&asked.stdout);
    assert!(!asked.status.success() && said.contains("orders that can deadlock"), "{said}");
    assert!(said.contains("src/main.to:4") && said.contains("src/main.to:11"), "{said}");
    // A program that dumps keeps it, and `why` says it.
    let built =
        common::command(tondo_bin).args(["build", ".", "--output", "built"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(dir.join("built")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    let why = tondo(&["dump", "read", dump.to_str().unwrap(), "why", "--json"]);
    assert!(why["why"]["lock_order"][0].as_str().unwrap_or_default().contains("can deadlock"), "{why}");
}

#[test]
fn a_dump_says_what_keeps_memory_alive() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-retained");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("debug")).unwrap();
    std::fs::create_dir_all(dir.join("release")).unwrap();
    let program = "import std.console\n\nfn fill(count: Int): Array[String] {\n    var rows: Array[String] = []\n    \
        for i in 0..count {\n        rows.push(\"row {i} with text that takes some room in memory, more than a little\")\n    \
        }\n    rows\n}\n\nfn main() {\n    let rows = fill(3000)\n    console.println(\"{rows.length()}\")\n    \
        panic(\"look\")\n}\n";
    std::fs::write(dir.join("keeps.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    for (name, flags) in [("debug", &["--debug"][..]), ("release", &[][..])] {
        let output = format!("keeps-{name}");
        let built = common::command(tondo_bin)
            .args(["build", "keeps.to", "--output", &output])
            .args(flags)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let ran = common::command(dir.join(&output))
            .env("TONDO_DUMP", dir.join(name))
            .env("TONDO_HEAP_RATE", "4096")
            .output()
            .unwrap();
        assert!(!ran.status.success());
    }
    // The array keeps its strings, which each take much less.
    let dump = std::fs::read_dir(dir.join("debug")).unwrap().next().unwrap().unwrap().path();
    let objects = tondo(&["dump", "read", dump.to_str().unwrap(), "objects", "--json"]);
    let largest = &objects["objects"]["largest"][0];
    assert!(largest["type"].as_str().unwrap().starts_with("Array"), "{largest}");
    assert!(largest["retained"].as_u64().unwrap() > 3000 * 60, "{largest}");
    assert!(largest["retained"].as_u64() > largest["size"].as_u64(), "{largest}");
    // In a build without objects, the samples say the same by type, and
    // more of them say it closer.
    let dump = std::fs::read_dir(dir.join("release")).unwrap().next().unwrap().unwrap().path();
    let heap = tondo(&["dump", "read", dump.to_str().unwrap(), "heap", "--json"]);
    // The strings an interpolation makes go in the region of `main`, which
    // the samples count beside the heap.
    let kinds =
        heap["heap"]["kinds"].as_array().unwrap().iter().chain(heap["heap"]["regions"]["kinds"].as_array().unwrap());
    let strings = kinds.clone().find(|k| k["kind"] == "String").unwrap_or_else(|| panic!("{heap}"));
    assert!(strings["objects"].as_f64().unwrap() > 1500.0, "{strings}");
}

#[test]
fn the_debugger_stops_at_locks_and_recovered_panics_and_cancels_tasks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-locks-and-tasks");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.sync\nimport std.time\n\n\
        fn hold(lock: sync.Mutex[Int], ready: Sender[Bool], go: Receiver[Bool]) {\n    lock.update((value) {\n        \
        ready.send(true)\n        _ = go.receive()\n        time.sleep(time.seconds(1))\n        value = value + 1\n    })\n}\n\n\
        fn sleeper() {\n    time.sleep(time.seconds(60))\n}\n\n\
        fn main() {\n    let lock = sync.Mutex(0)\n    let (ready, started) = channel[Bool](1)\n    \
        let (go, going) = channel[Bool](1)\n    let holder = spawn hold(lock, ready, going)\n    \
        _ = started.receive()\n    go.send(true)\n    lock.update((value) { value = value + 1 })\n    \
        holder.wait()\n    let caught = recover { panic(\"caught here\") }\n    \
        console.println(\"{caught.isErr()}\")\n    let job = spawn sleeper()\n    time.sleep(time.milliseconds(1))\n    \
        let long = \"x\".repeat(10000)\n    console.println(\"{long.length()}\")\n    _ = job.wait()\n    \
        console.println(\"ended\")\n}\n";
    std::fs::write(dir.join("events.to"), program).unwrap();
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "events.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let line = program.lines().position(|l| l.contains("long.length()")).unwrap() + 1;
    let script = format!(
        "catch none\nbreak on lock\nbreak on recover\nbreak events.to:{line}\ncontinue\ncontinue\ncontinue\ncancel 3\ncontinue\n"
    );
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<&Value> = lines.iter().filter_map(|l| l.get("stopped")).collect();
    let why = |index: usize| stops[index]["why"].as_str().unwrap_or_default();
    assert!(why(1).starts_with("wants a std.sync lock task 2 holds, taken at"), "{stops:?}");
    assert!(why(2).contains("caught here"), "{stops:?}");
    assert_eq!(stops[3]["at"].as_str().unwrap(), format!("events.to:{line} in main"), "{stops:?}");
    // The task it cancelled does not sleep its minute.
    assert!(text.contains("ended"), "{text}");

    // In the editor: the lines that stop, the files, all of a value and
    // the task it cancels.
    let mut adapter = Adapter::start();
    let capabilities = adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    assert_eq!(capabilities["supportsTerminateThreadsRequest"], true);
    adapter.ask("launch", json!({ "program": "events.to", "cwd": dir }));
    adapter.until("initialized");
    let source = json!({ "name": "events.to", "path": dir.join("events.to") });
    adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [{ "line": line }] }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let located = adapter.ask("breakpointLocations", json!({ "source": source, "line": 1, "endLine": line }));
    let located: Vec<u64> =
        located["breakpoints"].as_array().unwrap().iter().map(|b| b["line"].as_u64().unwrap()).collect();
    assert!(located.contains(&(line as u64)) && !located.contains(&1), "{located:?}");
    let loaded = adapter.ask("loadedSources", json!({}));
    assert!(
        loaded["sources"].as_array().unwrap().iter().any(|s| s["path"].as_str().unwrap().ends_with("events.to")),
        "{loaded}"
    );
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let frame = &trace["stackFrames"][0]["id"];
    let whole = adapter.ask("evaluate", json!({ "expression": "long", "frameId": frame, "context": "clipboard" }));
    assert_eq!(whole["result"].as_str().unwrap().len(), 10002, "{whole}");
    let hex = adapter.ask("evaluate", json!({ "expression": "1 + 15", "frameId": frame, "format": { "hex": true } }));
    assert_eq!(hex["result"], "0x10", "{hex}");
    adapter.ask("terminateThreads", json!({ "threadIds": [3] }));
    adapter.ask("continue", json!({ "threadId": stopped["threadId"] }));
    adapter.until("terminated");
    adapter.stop();
}

/// What a request did goes with it, through the tasks it started: from the
/// command, the tools and the editor, in a build with or without probes.
#[test]
fn a_request_is_followed_through_its_tasks() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("followed-request");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let port = free_port();
    // Each other task waits 200 ms before it answers, so that the task of
    // the request blocks first and its waits show: on a loaded machine it
    // may not run again for tens of milliseconds after it starts one.
    let program = format!(
        "import std.http\nimport std.time\nimport std.sync\nfn fetch(id: Int): Int {{\n    time.sleep(time.milliseconds(200))\n    \
         id * 2\n}}\n\nfn main(): !http.HttpError {{\n    var app = http.App()\n    \
         app.get(\"/slow\", () {{\n        let job = spawn fetch(1)\n        let answer = job.wait()\n        \
         let lock = sync.Mutex(0)\n        let (holding, held) = channel[Int]()\n        \
         let holder = spawn hold(lock, holding)\n        _ = held.receive()\n        \
         lock.update((value) {{ value += 1 }})\n        let (feeder, fed) = channel[Int]()\n        \
         let feeding = spawn feed(feeder)\n        _ = fed.receive()\n        \
         let (room, full) = channel[Int](1)\n        room.send(0)\n        let draining = spawn drain(full)\n        \
         room.send(1)\n        holder.wait()\n        feeding.wait()\n        draining.wait()\n        \
         \"{{answer}}\"\n    }})\n    app.listen({port})?\n}}\n\n\
         fn hold(lock: sync.Mutex[Int], holding: Sender[Int]) {{\n    lock.update((value) {{\n        \
         holding.send(1)\n        time.sleep(time.milliseconds(200))\n        value += 1\n    }})\n}}\n\n\
         fn feed(out: Sender[Int]) {{\n    time.sleep(time.milliseconds(200))\n    out.send(1)\n}}\n\n\
         fn drain(inbox: Receiver[Int]) {{\n    time.sleep(time.milliseconds(200))\n    _ = inbox.receive()\n    \
         _ = inbox.receive()\n}}\n"
    );
    let source = dir.join("server.to");
    std::fs::write(&source, program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "server.to", "--output", "server"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let get = || {
        use std::io::{Read, Write};
        let mut client = until("the server's port", || std::net::TcpStream::connect(("127.0.0.1", port)).ok());
        client.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with('2'), "{answer}");
    };
    let mut server = Started::new(
        common::command(dir.join("server"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    get();
    let pid = server.id().to_string();
    let asked = common::command(tondo_bin).args(["requests", &pid, "--json"]).output().unwrap();
    let found: Value = serde_json::from_slice(&asked.stdout).unwrap();
    let served = &found["served"][0];
    assert_eq!((served["method"].as_str(), served["path"].as_str()), (Some("GET"), Some("/slow")), "{found}");
    let steps = served["steps"].as_array().unwrap();
    let step = |what: &str| steps.iter().find(|step| step["what"] == what).unwrap_or_else(|| panic!("{found}"));
    let (answers, started) = (&step("took")["task"], &step("spawned")["other"]);
    assert_eq!(&step("spawned")["task"], answers, "{found}");
    assert_eq!(step("spawned")["at"], "server.to:12 in closure in main", "{found}");
    let waits: Vec<&Value> = steps.iter().filter(|step| step["what"] == "waited").collect();
    let slept = waits.iter().find(|step| step["task"] == *started).unwrap_or_else(|| panic!("{found}"));
    assert_eq!(slept["at"], "server.to:5 in fetch", "{found}");
    // From when it blocked, which on a loaded machine is after the timer started.
    assert!(slept["took_ms"].as_u64().unwrap() >= 1, "{found}");
    // What the task that answers waited for, each named.
    let on: Vec<&str> =
        waits.iter().filter(|step| step["task"] == *answers).filter_map(|step| step["on"].as_str()).collect();
    for what in ["a task", "a lock", "a value of a channel", "room in a channel"] {
        assert!(on.contains(&what), "{what} in {found}");
    }
    assert!(steps.iter().any(|step| step["what"] == "ended" && step["task"] == *started), "{found}");
    let text = common::command(tondo_bin).args(["requests", &pid]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("no request in flight") && text.contains("GET /slow took"), "{text}");
    assert!(text.contains(&format!("task {answers} starts task {started}, at server.to:12")), "{text}");
    // A logpoint of a request counts only in its tasks.
    if cfg!(target_os = "linux") {
        let logged = |request: &str, seconds: &str| {
            let args =
                ["logpoint", &pid, "server.to:5", "--request", request, "--max", "1", "--for", seconds, "--json"];
            common::command(tondo_bin).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
        };
        let hits = |output: std::process::Output| {
            let found: Value = serde_json::from_slice(&output.stdout).unwrap();
            found["hits"].as_array().unwrap().len()
        };
        for (request, seconds, expected) in [("/other", "3", 0), ("/slow", "30", 1)] {
            let mut asked = logged(request, seconds);
            // It says when the logpoint is in place, before the request.
            let mut line = String::new();
            BufReader::new(asked.stderr.as_mut().unwrap()).read_line(&mut line).unwrap();
            assert!(line.starts_with("tondo: a logpoint on server.to:5"), "{line}");
            get();
            assert_eq!(hits(asked.wait_with_output().unwrap()), expected, "{request}");
        }
    }
    // A dump keeps them.
    let dump = dir.join("server.dump.json");
    let dumped = common::command(tondo_bin).args(["dump", &pid, "--output"]).arg(&dump).output().unwrap();
    assert!(dumped.status.success(), "{}", String::from_utf8_lossy(&dumped.stderr));
    let read = common::command(tondo_bin).args(["dump", "read"]).arg(&dump).arg("requests").output().unwrap();
    assert!(String::from_utf8_lossy(&read.stdout).contains("GET /slow took"), "{read:?}");
    // Two dumps say how long a request took in each.
    get();
    let later = dir.join("later.dump.json");
    let dumped = common::command(tondo_bin).args(["dump", &pid, "--output"]).arg(&later).output().unwrap();
    assert!(dumped.status.success());
    let differ =
        common::command(tondo_bin).args(["dump", "diff"]).arg(&dump).arg(&later).arg("--json").output().unwrap();
    let differ: Value = serde_json::from_slice(&differ.stdout).unwrap();
    assert_eq!(differ["in_flight"]["after"], 0, "{differ}");
    // A page of the directory says where requests wait.
    let page = dir.join("page.html");
    let served =
        common::command(tondo_bin).args(["dump", "serve"]).arg(&dir).arg("--output").arg(&page).output().unwrap();
    assert!(served.status.success(), "{}", String::from_utf8_lossy(&served.stderr));
    let page = std::fs::read_to_string(page).unwrap();
    assert!(page.contains("Where requests wait") && page.contains("server.to:5 in fetch"), "{page}");
    assert!(page.contains("The slowest requests") && page.contains("<svg"), "{page}");
    assert!(differ["served"].as_array().is_some(), "{differ}");
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": dump, "cwd": dir }));
    assert_eq!(adapter.ask("requests", json!({}))["served"][0]["path"], "/slow");
    adapter.stop();
    let _ = server.kill();
    let _ = server.wait();

    // A program the editor debugs, which it asks while it runs.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir }));
    adapter.ask("configurationDone", json!({}));
    get();
    // The answer leaves before the request is done with, and on one core the
    // question may come in between.
    let found = until("the request served", || {
        let found = adapter.ask("requests", json!({}));
        (found["served"][0]["path"] == "/slow").then_some(found)
    });
    assert!(found["served"][0]["picture"].as_str().unwrap().starts_with("<svg"), "{found}");
    assert!(found["served"][0]["steps"].as_array().unwrap().len() >= 3, "{found}");
    // A breakpoint of a request stops only in its tasks, which say what they
    // work for.
    let path = source.to_str().unwrap();
    let breakpoint = |adapter: &mut Adapter, condition: &str| {
        let breakpoints = json!([{ "line": 5, "condition": condition }]);
        let set = adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": breakpoints }));
        assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    };
    breakpoint(&mut adapter, "request /other");
    get();
    breakpoint(&mut adapter, "request /slow");
    std::thread::scope(|scope| {
        scope.spawn(get);
        let stopped = adapter.until("stopped");
        let threads = adapter.ask("threads", json!({}));
        let named = threads["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == stopped["threadId"] && t["name"].as_str().unwrap().contains("GET /slow"));
        assert!(named, "{threads}");
        adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
        adapter.ask("continue", json!({ "threadId": stopped["threadId"] }));
    });
    adapter.stop();
}

/// A breakpoint from the editor in a Release build that runs: its task stops
/// with its variables, and the rest of the program goes on.
#[test]
fn a_breakpoint_stops_one_task_of_a_release_build() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("release-breakpoint");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\n\
        type Order = { id: Int, total: Float, tags: Array[String] }\n\n\
        fn charge(order: Order): Float {\n    let paid = order.total + 1.0\n    paid\n}\n\n\
        fn ticks() {\n    for true {\n        console.println(\"tick\")\n        \
        let _ = console.flush()\n        time.sleep(time.milliseconds(2))\n    }\n}\n\n\
        fn main() {\n    spawn detached ticks()\n    var round = 0\n    var sum = 0.0\n    for round < 1000000 {\n        \
        let order = Order { id: round, total: 10.0, tags: [\"a\", \"b\"] }\n        \
        sum = sum + charge(order)\n        round += 1\n        time.sleep(time.milliseconds(2))\n    }\n}\n";
    let source = dir.join("orders.to");
    std::fs::write(&source, program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "orders.to", "--output", "orders"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let printed = dir.join("printed");
    let mut child = Started::new(
        common::command(dir.join("orders"))
            .env("TONDO_DIAGNOSTICS", "1")
            // The last waits and wakes of its tasks, for `standing`.
            .env("TONDO_WAKES", "1")
            .stdout(std::fs::File::create(&printed).unwrap())
            .stderr(std::fs::File::create(dir.join("errors")).unwrap())
            .spawn()
            .unwrap(),
    );
    let pid = child.id();
    // It serves the tools from before `main`, which prints as it starts.
    until("the program's first line", || (std::fs::metadata(&printed).unwrap().len() > 0).then_some(()));
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("attach", json!({ "processId": pid, "cwd": dir }));
    let path = source.to_str().unwrap();
    let set = adapter.ask(
        "setBreakpoints",
        json!({ "source": { "path": path }, "breakpoints": [
            { "line": 7, "condition": "order.id % 5 == 2" }, { "line": 4 }, { "line": 8, "logMessage": "order {order.id}" },
        ] }),
    );
    assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    assert_eq!(set["breakpoints"][1]["verified"], false, "{set}");
    assert!(set["breakpoints"][1]["message"].as_str().unwrap().contains("the nearest line"), "{set}");
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    assert_eq!((stopped["reason"].as_str(), &stopped["allThreadsStopped"]), (Some("breakpoint"), &json!(false)));
    let thread = stopped["threadId"].clone();

    let stack = adapter.ask("stackTrace", json!({ "threadId": thread }));
    let top = &stack["stackFrames"][0];
    assert_eq!((top["name"].as_str(), top["line"].as_u64()), (Some("charge"), Some(7)), "{stack}");
    assert_eq!(stack["stackFrames"][1]["line"], 25, "{stack}");
    assert!(top["source"]["path"].as_str().unwrap().ends_with("orders.to"), "{stack}");
    let frame = top["id"].clone();
    let variables = adapter.expand_scopes(&frame, &["Locals", "Context"]);
    assert_eq!(variables["Context"], json!([]), "{variables}");
    let order = &variables["Locals"][0];
    assert_eq!((order["name"].as_str(), order["type"].as_str()), (Some("order"), Some("Order")), "{variables}");
    let parts = adapter.ask("variables", json!({ "variablesReference": order["variablesReference"] }));
    let id = parts["variables"][0]["value"].as_str().unwrap().parse::<u64>().unwrap();
    assert_eq!((parts["variables"][0]["name"].as_str(), id % 5), (Some("id"), 2), "{parts}");
    let tags = &parts["variables"][2];
    assert_eq!(tags["indexedVariables"], 2, "{parts}");
    let items =
        adapter.ask("variables", json!({ "variablesReference": tags["variablesReference"], "start": 1, "count": 1 }));
    assert_eq!(items["variables"][0]["value"], "\"b\"", "{items}");
    let total = adapter.ask("evaluate", json!({ "expression": "order.total", "frameId": frame, "context": "watch" }));
    assert_eq!(total["result"], "10.0", "{total}");
    // The caller's frame, with what it holds in registers.
    let caller = stack["stackFrames"][1]["id"].clone();
    let shown = adapter.expand_scopes(&caller, &["Locals", "Context"]);
    assert_eq!(shown["Context"], json!([]), "{shown}");
    let round = adapter.ask("evaluate", json!({ "expression": "round", "frameId": caller, "context": "watch" }));
    assert_eq!(round["result"], id.to_string(), "{round}");
    let locals = shown["Locals"].as_array().unwrap();
    assert!(locals.iter().any(|v| v["name"] == "round" && v["value"] == round["result"]), "{shown}");

    // The rest of the program goes on.
    let length = || std::fs::metadata(&printed).unwrap().len();
    let before = length();
    until("the other task going on", || (length() > before).then_some(()));
    // Steps: to the next line, and out to the caller, with its variables.
    adapter.ask("next", json!({ "threadId": thread }));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "step", "{stopped}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["line"], 8, "{stack}");
    adapter.ask("stepOut", json!({ "threadId": thread }));
    let stopped = adapter.until("stopped");
    let stack = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["name"], "main", "{stack}");
    let frame = stack["stackFrames"][0]["id"].clone();
    let sum = adapter.ask("evaluate", json!({ "expression": "round", "frameId": frame, "context": "watch" }));
    assert_eq!(sum["result"], id.to_string(), "{sum}");
    // Into a call of the program: the next round's, from its loop.
    let into = (0..12).find(|_| {
        adapter.ask("stepIn", json!({ "threadId": thread }));
        let stopped = adapter.until("stopped");
        let stack = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
        stack["stackFrames"][0]["name"] == "charge"
    });
    assert!(into.is_some(), "no step went into `charge`");
    // What needs probes says so.
    let message = adapter.refused("setVariable", json!({ "variablesReference": 1, "name": "round", "value": "1" }));
    assert!(!message.is_empty());

    // On to the next time the condition holds, past the logpoint's output.
    adapter.ask("continue", json!({ "threadId": thread }));
    let stopped = adapter.until("stopped");
    let stack = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let next = adapter.ask("evaluate", json!({ "expression": "order.id", "frameId": stack["stackFrames"][0]["id"] }));
    assert_eq!(next["result"], (id + 5).to_string(), "{next}");
    let logged = adapter.until("output");
    assert!(logged["output"].as_str().unwrap().starts_with("order "), "{logged}");

    // The third time a line is reached, by a count kept where it is reached.
    // The task that stands stays, whatever happens to its breakpoint.
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    // Time is what is under test: a task let go with its breakpoint would
    // run on meanwhile, and the count below would come out past 3.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let breakpoints = json!([{ "line": 7, "hitCondition": "3" }]);
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": breakpoints }));
    let frame = stack["stackFrames"][0]["id"].clone();
    let before = adapter.ask("evaluate", json!({ "expression": "order.id", "frameId": frame, "context": "watch" }));
    let before: u64 = before["result"].as_str().unwrap().parse().unwrap();
    adapter.ask("continue", json!({ "threadId": thread }));
    let stopped = adapter.until("stopped");
    let frame = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }))["stackFrames"][0]["id"].clone();
    let after = adapter.ask("evaluate", json!({ "expression": "order.id", "frameId": frame, "context": "watch" }));
    assert_eq!(after["result"].as_str().unwrap().parse::<u64>().unwrap(), before + 3, "{after}");
    // Without its breakpoints the program runs as it did, and `pause` shows
    // a picture of it.
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": thread }));
    let paused = adapter.respond("pause", json!({ "threadId": thread }));
    let said = std::fs::read_to_string(dir.join("errors")).unwrap();
    assert_eq!(paused["success"], true, "{paused} {:?}: {said}", child.try_wait());
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "pause", "{stopped}");
    let threads = adapter.ask("threads", json!({}));
    assert!(threads["threads"].as_array().unwrap().len() >= 2, "{threads}");

    adapter.ask("disconnect", json!({}));
    let before = length();
    // Time is what is under test: a program that ended with the session
    // would have ended meanwhile.
    std::thread::sleep(std::time::Duration::from_millis(200));
    // How it ended, and what it said, when it did.
    if let Some(status) = child.try_wait().unwrap() {
        let said = std::fs::read_to_string(dir.join("errors")).unwrap_or_default();
        panic!("the program ended with the session, {status}: {said}");
    }
    // It goes on: its other task prints, whenever the machine runs it.
    until_showing("a line after the session", || (length() > before).then_some(()), || standing(pid));
    let _ = child.kill();
    let _ = child.wait();
}

/// A dump of a program stopped at a breakpoint has its task at that line,
/// where it stands, and not at no place or where it last switched out.
#[test]
fn a_dump_shows_a_task_where_a_breakpoint_holds_it() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stood-breakpoint");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.time\n\n\
        fn work(n: Int): Int {\n    let twice = n * 2\n    time.sleep(time.milliseconds(1))\n    \
        let more = twice + 1\n    more\n}\n\n\
        fn main() {\n    var sum = 0\n    for {\n        sum = work(sum) % 1000\n    }\n}\n";
    let source = dir.join("stood.to");
    std::fs::write(&source, program).unwrap();
    let tondo = |args: &[&str]| {
        let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    tondo(&["build", "stood.to", "--debug", "--output", "stood"]);
    let child = Started::new(
        common::command(dir.join("stood")).env("TONDO_DIAGNOSTICS", "1").current_dir(&dir).spawn().unwrap(),
    );
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    until("the program's answer", || listed(child.id()).then_some(()));
    adapter.ask("attach", json!({ "processId": child.id(), "cwd": dir }));
    let breakpoints = json!([{ "line": 6 }]);
    adapter
        .ask("setBreakpoints", json!({ "source": { "path": source.to_str().unwrap() }, "breakpoints": breakpoints }));
    adapter.ask("configurationDone", json!({}));
    let thread = adapter.until("stopped")["threadId"].clone();
    tondo(&["dump", &child.id().to_string(), "--output", "stood.json"]);
    let shown = tondo(&["dump", "read", "stood.json", "task", &thread.to_string()]);
    assert!(shown.contains(" at stood.to:6 in work"), "{shown}");
    adapter.ask("disconnect", json!({}));
}

/// An editor that attaches finds the program as it was once it said it set
/// its breakpoints: running, if nothing stopped it; and at the stop it was
/// told of meanwhile, a breakpoint's or its own `pause`, until it is asked to
/// go on. So does one of a build without probes, whose breakpoints stop only
/// their task, and tell of it once the editor is ready.
#[test]
fn configuration_done_leaves_a_program_it_attached_to_as_it_was() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("configured");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.time\n\nfn main() {\n    var round = 0\n    for {\n        round += 1\n        \
        time.sleep(time.milliseconds(1))\n    }\n}\n";
    let source = dir.join("rounds.to");
    std::fs::write(&source, program).unwrap();
    // Only Linux lets a program without probes change its code.
    let builds: &[&[&str]] = if cfg!(target_os = "linux") { &[&["--debug"], &[]] } else { &[&["--debug"]] };
    for options in builds {
        let probes = !options.is_empty();
        let built = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "rounds.to", "--output", "rounds"])
            .args(*options)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let child = Started::new(
            common::command(dir.join("rounds")).env("TONDO_DIAGNOSTICS", "1").current_dir(&dir).spawn().unwrap(),
        );
        until("the program's answer", || listed(child.id()).then_some(()));
        let attached = || {
            let mut adapter = Adapter::start();
            adapter.ask("initialize", json!({ "adapterID": "tondo" }));
            adapter.ask("attach", json!({ "processId": child.id(), "cwd": dir }));
            adapter
        };
        let breakpoint = |adapter: &mut Adapter| {
            let lines = json!([{ "line": 7 }]);
            let set = json!({ "source": { "path": source.to_str().unwrap() }, "breakpoints": lines });
            let set = adapter.ask("setBreakpoints", set);
            assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
        };
        let round = |adapter: &mut Adapter, thread: &Value| {
            let stack = adapter.ask("stackTrace", json!({ "threadId": thread }));
            let frame = stack["stackFrames"][0]["id"].clone();
            let round = adapter.ask("evaluate", json!({ "expression": "round", "frameId": frame }));
            round["result"].as_str().unwrap().parse::<u64>().unwrap()
        };

        // Nothing stopped it: it runs, to a breakpoint set later.
        let mut adapter = attached();
        adapter.ask("configurationDone", json!({}));
        breakpoint(&mut adapter);
        assert_eq!(adapter.until("stopped")["reason"], "breakpoint");
        adapter.ask("disconnect", json!({}));

        // A breakpoint did, before the editor was ready.
        let mut adapter = attached();
        breakpoint(&mut adapter);
        if probes {
            let thread = adapter.until("stopped")["threadId"].clone();
            let stopped = round(&mut adapter, &thread);
            adapter.ask("configurationDone", json!({}));
            assert_eq!(round(&mut adapter, &thread), stopped, "it went on from a stop the editor was told of");
            adapter.ask("continue", json!({ "threadId": thread }));
            adapter.until("stopped");
            assert_eq!(round(&mut adapter, &thread), stopped + 1);
        } else {
            adapter.ask("configurationDone", json!({}));
            let thread = adapter.until("stopped")["threadId"].clone();
            round(&mut adapter, &thread);
        }
        adapter.ask("disconnect", json!({}));

        // Its own `pause` did.
        let mut adapter = attached();
        adapter.ask("pause", json!({ "threadId": 1 }));
        let paused = adapter.until("stopped");
        assert_eq!(paused["reason"], "pause", "{paused}");
        let stack = json!({ "threadId": paused["threadId"] });
        let stood = adapter.ask("stackTrace", stack.clone());
        adapter.ask("configurationDone", json!({}));
        assert_eq!(adapter.ask("stackTrace", stack), stood, "probes: {probes}");
        breakpoint(&mut adapter);
        adapter.ask("continue", json!({ "threadId": paused["threadId"] }));
        assert_eq!(adapter.until("stopped")["reason"], "breakpoint");
        adapter.ask("disconnect", json!({}));
    }
}

/// `stopOnEntry` stops the program before `main`, and it stays there once the
/// editor said it set its breakpoints, until it is asked to go on: to its
/// first line, or to its end.
#[test]
fn stop_on_entry_holds_the_program_before_main() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("entry");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("entry.to");
    std::fs::write(&source, "import std.console\n\nfn main() {\n    console.println(\"ran\")\n}\n").unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir, "stopOnEntry": true }));
    let stop = adapter.until("stopped");
    assert_eq!(stop["reason"], "entry", "{stop}");
    adapter.ask("configurationDone", json!({}));
    // Only a program that still stands takes a step.
    adapter.ask("next", json!({ "threadId": stop["threadId"] }));
    let step = adapter.until("stopped");
    assert_eq!(step["reason"], "step", "{step}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": step["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["line"], 4, "{stack}");
    adapter.ask("continue", json!({ "threadId": step["threadId"] }));
    adapter.until("terminated");
}

/// A `pause` asked for while the program waits before `main` for the editor's
/// breakpoints is a stop at its entry: it stays there once they are set,
/// until it is asked to go on. One asked for once they are stops it where it is.
#[test]
fn a_pause_before_main_holds_the_program_at_its_entry() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("entry-pause");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("entry.to");
    // A program whose stop is lost ends, and the test with it.
    std::fs::write(&source, "import std.console\n\nfn main() {\n    console.println(\"ran\")\n}\n").unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir }));
    adapter.ask("pause", json!({ "threadId": 1 }));
    let stop = adapter.until("stopped");
    assert_eq!(stop["reason"], "entry", "{stop}");
    adapter.ask("configurationDone", json!({}));
    // Only a program that still stands takes a step.
    adapter.ask("next", json!({ "threadId": stop["threadId"] }));
    let step = adapter.until("stopped");
    assert_eq!(step["reason"], "step", "{step}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": step["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["line"], 4, "{stack}");
    adapter.ask("continue", json!({ "threadId": step["threadId"] }));
    adapter.until("terminated");
    let source = dir.join("turns.to");
    std::fs::write(
        &source,
        "fn main() {\n    var turns = 0\n    for true {\n        turns = (turns + 1) % 100\n    }\n}\n",
    )
    .unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir }));
    adapter.ask("configurationDone", json!({}));
    adapter.ask("pause", json!({ "threadId": 1 }));
    let paused = adapter.until("stopped");
    assert_eq!(paused["reason"], "pause", "{paused}");
    adapter.ask("disconnect", json!({ "terminateDebuggee": true }));
}

/// A step asked for before `configurationDone`, or a place of a recording to go
/// to, goes on from the entry, and the program stands at its stop:
/// `configurationDone` leaves it there, and a `pause` tells of no other entry.
/// After one that is refused it goes on from the entry.
#[test]
fn a_step_before_the_configuration_is_done_goes_on_from_the_entry() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("entry-step");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("steps.to");
    std::fs::write(&source, "fn main() {\n    var n = 1\n    n += 1\n    n += 2\n    _ = n\n}\n").unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir }));
    adapter.ask("next", json!({ "threadId": 1 }));
    let step = adapter.until("stopped");
    assert_eq!(step["reason"], "step", "{step}");
    adapter.ask("pause", json!({ "threadId": 1 }));
    adapter.ask("configurationDone", json!({}));
    let stack = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(stack["stackFrames"][0]["line"], 2, "{stack}");
    let entry = |event: &Value| event["event"] == "stopped" && event["body"]["reason"] == "entry";
    assert!(!adapter.events.iter().any(entry), "{:?}", adapter.events);
    adapter.ask("disconnect", json!({ "terminateDebuggee": true }));
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": source, "cwd": dir, "live": true }));
    // What is refused at the entry leaves the program there.
    adapter.refused("goto", json!({ "threadId": 1, "targetId": 4 }));
    adapter.refused("stepBack", json!({ "threadId": 1 }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("terminated");
    adapter.stop();
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "rec", "steps.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{recorded:?}");
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "rec", "cwd": dir }));
    adapter.ask("seek", json!({ "tick": 3 }));
    adapter.until("stopped");
    let there = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    adapter.ask("configurationDone", json!({}));
    let stack = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(stack["stackFrames"][0]["line"], there["stackFrames"][0]["line"], "{there} {stack}");
    adapter.ask("disconnect", json!({ "terminateDebuggee": true }));
}

/// A program that the editor launched and that did not wait before `main`, as
/// one the debugger came late to, runs: a `pause` before `configurationDone`
/// stops it where it is, and is told once it did.
#[test]
fn a_pause_of_a_launched_program_that_did_not_wait_stops_it() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("launched-late");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn main() {\n    var turns = 0\n    for true {\n        turns = (turns + 1) % 100\n    }\n}\n";
    std::fs::write(dir.join("turns.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "turns.to", "--debug", "--output", "turns"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // It starts the program as one that waits for nobody.
    let late = dir.join("late.sh");
    common::script(&late, "#!/bin/sh\nunset TONDO_DEBUG\nTONDO_DIAGNOSTICS=1 exec ./turns\n");
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": late, "cwd": dir }));
    adapter.ask("pause", json!({ "threadId": 1 }));
    let stop = adapter.until("stopped");
    assert_eq!(stop["reason"], "pause", "{stop}");
    // Which `configurationDone` leaves as it is.
    adapter.ask("configurationDone", json!({}));
    adapter.ask("next", json!({ "threadId": stop["threadId"] }));
    let step = adapter.until("stopped");
    assert_eq!(step["reason"], "step", "{step}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": step["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["name"], "main", "{stack}");
    adapter.ask("disconnect", json!({ "terminateDebuggee": true }));
}

/// A step asked for before the task that stopped waits to be told, held
/// there (`stalls::Point::Told`), finds it standing: the program does not
/// stop for the step while the task is held, which the editor is told with
/// the stop again, and once the hold ends another step goes, as does
/// `continue`.
#[test]
fn a_step_asked_for_as_a_stop_is_told_finds_its_task_standing() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("told-breakpoint");
    let _ = std::fs::remove_dir_all(&dir);
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let program = "import std.console\nimport std.time\n\n\
        fn charge(round: Int): Float {\n    let paid = Float(round) + 1.0\n    paid\n}\n\n\
        fn idle() {\n    for true {\n        time.sleep(time.milliseconds(2))\n    }\n}\n\n\
        fn main() {\n    spawn detached idle()\n    console.println(\"ready\")\n    let _ = console.flush()\n    var sum = 0.0\n    \
        for round in 0..1000000 {\n        sum = sum + charge(round)\n        \
        time.sleep(time.milliseconds(2))\n    }\n    console.println(\"{sum}\")\n}\n";
    let source = dir.join("told.to");
    std::fs::write(&source, program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "told.to", "--output", "told"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let printed = dir.join("printed");
    let child = Started::new(
        common::command(dir.join("told"))
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", "told 1")
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .stdout(std::fs::File::create(&printed).unwrap())
            .spawn()
            .unwrap(),
    );
    until("the program's first line", || (std::fs::metadata(&printed).unwrap().len() > 0).then_some(()));
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("attach", json!({ "processId": child.id(), "cwd": dir }));
    let set = adapter.ask(
        "setBreakpoints",
        json!({ "source": { "path": source.to_str().unwrap() }, "breakpoints": [{ "line": 5 }] }),
    );
    assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    adapter.ask("configurationDone", json!({}));
    let thread = adapter.until("stopped")["threadId"].clone();
    let hold = notes.join("told");
    until("the hold", || hold.exists().then_some(()));
    adapter.ask("next", json!({ "threadId": thread }));
    let refused = adapter.until("output");
    let why = refused["output"].as_str().unwrap();
    assert!(why.contains("the program did not stop for the step"), "{refused}");
    assert!(why.contains("a thread ran on without a safe point"), "{refused}");
    assert!(why.contains("`tasks.checkpoint()` in it is one"), "{refused}");
    // It stands where it stood, and the editor hears so.
    let stack = adapter.ask("stackTrace", json!({ "threadId": thread }));
    assert_eq!(stack["stackFrames"][0]["line"], 5, "{stack}");
    assert_eq!(adapter.until("stopped")["reason"], "breakpoint");
    std::fs::remove_file(&hold).unwrap();
    // A machine that takes over two seconds to stop refuses it again.
    let stepped = (0..30).any(|_| {
        adapter.ask("next", json!({ "threadId": thread }));
        adapter.until("stopped")["reason"] == "step"
    });
    assert!(stepped, "no step went after the hold");
    let stack = adapter.ask("stackTrace", json!({ "threadId": thread }));
    assert_eq!(stack["stackFrames"][0]["line"], 6, "{stack}");
    adapter.ask("continue", json!({ "threadId": thread }));
    assert_eq!(adapter.until("stopped")["reason"], "breakpoint");
    adapter.ask("disconnect", json!({}));
}

#[test]
fn a_release_loop_keeps_its_file_when_it_hoists_an_inlined_length() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("loop-places");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The first statement with a source site used to be the read of
    // padded's length, moved from prelude.trimmed to the loop preheader.
    // The reader ends the loop on request, after all the tools have seen it.
    // The helper in this file and the library calls each give the printers
    // a distinct place to name. repeat allocates and waitTasks can park.
    let program = r#"import std.console

fn loop(out: Sender[String], answers: Receiver[Bool]) {
    let padded = "   the quick brown fox jumps over the lazy dog\t\n"
    var total = 0
    for true {
        for i in 0..20000 {
            total += i
            total += width(padded)
        }
        out.send("round complete with total {total}".repeat(2))
        if (answers.receive() ?? false) {
            let empty: Int? = none
            total += empty.expect("done")
        }
    }
}

fn stop(signal: Sender[Int]) {
    _ = console.readLine()
    signal.close()
}

fn main() {
    let (signal, done) = channel[Int]()
    let reader = spawn stop(signal)
    let (out, messages) = channel[String]()
    let (reply, answers) = channel[Bool]()
    let job = spawn loop(out, answers)
    var first = true
    for message in messages {
        if first {
            console.println(message)
            _ = console.flush()
            first = false
        }
        if done.isClosed() {
            reply.send(true)
            break
        }
        _ = [spawn respond(reply.copy())].wait()
    }
    reader.wait()
    job.wait()
}

fn width(text: String): Int {
    text.trim().byteLength()
}

fn respond(reply: Sender[Bool]): Int {
    reply.send(false)
    1
}
"#;
    std::fs::write(dir.join("loop.to"), program).unwrap();
    let command = || {
        let mut cmd = common::command(env!("CARGO_BIN_EXE_tondo"));
        cmd.current_dir(&dir);
        cmd
    };
    let run = |args: &[&str]| {
        let output = command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let built =
        command().args(["build", "loop.to", "--output", "loop"]).env("TONDO_DUMP_MIR", "loop@hoist").output().unwrap();
    let mir = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success() && mir.contains("note hoist:"), "{mir}");
    let lengths: Vec<_> = mir.lines().filter(|line| line.contains(" = ByteLength(")).collect();
    assert!(!lengths.is_empty() && lengths.iter().all(|line| !line.contains("  @")), "{mir}");
    let mut child = Started::new(
        common::command(dir.join("loop"))
            .current_dir(&dir)
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_HEAP_RATE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let pid = child.id().to_string();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert!(ready.starts_with("round complete"), "{ready}");

    let hit = run(&["logpoint", &pid, "loop.to:8", "--max", "1"]);
    assert!(hit.contains("loop.to:8 in loop"), "{hit}");
    let at = include_str!("../std/prelude.to")
        .lines()
        .position(|line| line.contains("= whitespaceRange(text, ends)"))
        .unwrap()
        + 1;
    let here = format!("prelude.to:{at}");
    let library = format!("<std>/{here} in prelude.trimmed");
    let hit = run(&["logpoint", &pid, &here, "--dump", "loop.dump"]);
    assert!(hit.contains(&library), "{hit}");
    let dump = run(&["dump", "read", "loop.dump", "stacks", "--json"]);
    for frame in [&library, "loop.to:48 in width", "loop.to:9 in loop", "loop.to:29 in spawn loop"] {
        assert!(dump.contains(frame), "{frame} missing from {dump}");
    }
    for (where_, expected) in [("loop.to:8", "loop.to:8 in loop"), (here.as_str(), library.as_str())] {
        let mut stop = Started::new(
            command()
                .args(["logpoint", &pid, where_, "--stop", "60"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut output = BufReader::new(stop.stdout.take().unwrap());
        let mut shown = String::new();
        while !shown.contains("stands here") {
            assert!(output.read_line(&mut shown).unwrap() > 0, "{shown}");
        }
        assert!(shown.contains(expected), "{shown}");
        std::io::Write::write_all(stop.stdin.as_mut().unwrap(), b"\n").unwrap();
        assert!(stop.wait().unwrap().success());
    }

    // Check every sample of the loop, wherever the sampler caught it.
    // The allocation at the send also checks return-address records.
    for (kind, file) in [("--cpu", "cpu.pprof"), ("--memory", "heap.pprof")] {
        until("a sample of the loop", || {
            run(&["profile", &pid, kind, "--duration", "1", "--output", file]);
            let mut args = vec!["profile", "show", file, "--json", "--top", "500"];
            if kind == "--memory" {
                args.extend(["--sample", "alloc_objects"]);
            }
            let profile: Value = serde_json::from_str(&run(&args)).unwrap();
            let lines = profile["lines"].as_array().unwrap();
            let callee = if kind == "--cpu" { "prelude.trimmed" } else { "String.repeat" };
            let (mut own, mut library) = (false, false);
            for line in lines {
                if line["function"] == "loop" {
                    assert_eq!(line["file"], "loop.to", "{kind} {line}");
                    own |= kind == "--cpu" || line["line"] == 11;
                } else if line["function"] == callee {
                    assert_eq!(line["file"], "<std>/prelude.to", "{kind} {line}");
                    library = true;
                }
            }
            (own && library).then_some(())
        });
    }
    until("a wait in the loop and one in the library", || {
        run(&["trace", &pid, "--duration", "1", "--output", "rounds"]);
        let trace: Value = serde_json::from_slice(&std::fs::read(dir.join("rounds.json")).unwrap()).unwrap();
        let (mut own, mut library) = (false, false);
        for event in trace["traceEvents"].as_array().unwrap() {
            if let Some(place) = event["args"]["then"].as_str().and_then(|s| s.strip_prefix("waits at ")) {
                if event["name"] == "loop" {
                    assert!(place.starts_with("loop.to:"), "{event}");
                    own = true;
                } else if place.ends_with("in prelude.waitTasks[Int]") {
                    assert!(place.starts_with("<std>/prelude.to:"), "{event}");
                    library = true;
                }
            }
        }
        (own && library).then_some(())
    });
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"end\n").unwrap();
    let ended = common::ended(child.take(), "the loop");
    let panic = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(101), "{panic}");
    for (function, file) in
        [("Option.expect[Int]", "<std>/prelude.to:"), ("loop", "loop.to:14:"), ("main", "loop.to:29:")]
    {
        assert!(
            panic.lines().any(|line| {
                let mut fields = line.split_whitespace();
                fields.next() == Some(function) && fields.next().is_some_and(|at| at.starts_with(file))
            }),
            "{panic}"
        );
    }
}

#[test]
fn a_logpoint_reads_a_running_release_build() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logpoint");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\ntype Order = { id: Int, total: Float }\n\n\
        fn charge(order: Order, rate: Float): Float {\n    let fee = order.total * rate\n    \
        let paid = order.total + fee\n    paid\n}\n\nfn tight(rows: Array[Int]): Int {\n    var sum = 0\n    \
        var i = 0\n    for i < rows.length() {\n        sum = sum + rows[i]\n        i += 1\n    }\n    sum\n}\n\n\
        fn scaled(value: Float): Float {\n    let more = value * 2.0\n    more + 1.0\n}\n\n\
        fn price(round: Int): Float {\n    10.0 + Float(round)\n}\n\n\
        fn main() {\n    var round = 0\n    var sum = 0.0\n    console.println(\"ready\")\n    \
        let _ = console.flush()\n    let calls = [scaled]\n    let prices = [price]\n    for round < 3000 {\n        \
        let order = Order { id: round, total: prices[round % 1](round) }\n        sum = sum + charge(order, 0.25) + calls[round % 1](Float(round))\n        \
        round += tight([1])\n        time.sleep(time.milliseconds(5))\n    }\n    console.println(\"{sum}\")\n}\n";
    std::fs::write(dir.join("orders.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "orders.to", "--output", "orders"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child =
        common::command(dir.join("orders")).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let pid = child.id().to_string();
    let logpoint = |args: &[&str]| common::command(tondo_bin).arg("logpoint").arg(&pid).args(args).output().unwrap();
    // It serves the tools from before `main`, which printed its line.
    let found = logpoint(&["orders.to:8", "order {order.id} total {order.total}", "--max", "2", "--json"]);
    assert!(found.status.success(), "{found:?}");
    let found: Value = serde_json::from_slice(&found.stdout).unwrap();
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{found}");
    // What it read is what the program had there: the fields of a record
    // the code keeps in registers, one a call gave.
    let said = hits[0]["text"].as_str().unwrap();
    let id: u64 = said.split_whitespace().nth(1).unwrap().parse().unwrap_or_else(|_| panic!("{said}"));
    let total = said.rsplit(' ').next().unwrap();
    assert_eq!(total.parse::<f64>().ok(), Some(10.0 + id as f64), "{said}");
    // A line that goes on after a call inlined in it counts once each time
    // it runs, and reads its bindings each time.
    let line = program.lines().position(|l| l.contains("sum = sum + charge")).unwrap() + 1;
    let place = format!("orders.to:{line}");
    let rounds = logpoint(&[&place, "{round}", "--max", "3", "--json"]);
    let rounds: Value = serde_json::from_slice(&rounds.stdout).unwrap();
    let read: Vec<u64> =
        rounds["hits"].as_array().unwrap().iter().filter_map(|h| h["text"].as_str()?.parse().ok()).collect();
    assert!(read.len() == 3 && read[1] == read[0] + 1 && read[2] == read[1] + 1, "{rounds}");
    // A number in a register, which only a logpoint's call keeps.
    let line = program.lines().position(|l| l.contains("let more = value")).unwrap() + 1;
    let place = format!("orders.to:{line}");
    let numbers = logpoint(&[&place, "{value}", "--max", "3", "--json"]);
    let numbers: Value = serde_json::from_slice(&numbers.stdout).unwrap();
    let said: Vec<&str> = numbers["hits"].as_array().unwrap().iter().map(|h| h["text"].as_str().unwrap()).collect();
    let read: Vec<f64> = said.iter().map(|hit| hit.parse().unwrap_or_else(|_| panic!("{said:?}"))).collect();
    assert_eq!(read.len(), 3, "{numbers}");
    assert!(read[1] == read[0] + 1.0 && read[2] == read[1] + 1.0, "{said:?}");
    // Only the times that matter, which are all the limit counts.
    let matching = logpoint(&["orders.to:8", "{order.id}", "--if", "order.id % 7 == 3", "--max", "2", "--json"]);
    let matching: Value = serde_json::from_slice(&matching.stdout).unwrap();
    let ids: Vec<u64> =
        matching["hits"].as_array().unwrap().iter().map(|h| h["text"].as_str().unwrap().parse().unwrap()).collect();
    assert!(ids.len() == 2 && ids.iter().all(|id| id % 7 == 3), "{matching}");
    // The whole program, as it was the first time that held.
    let dump = dir.join("there.dump.json");
    let dumped = logpoint(&["orders.to:8", "--if", "order.id % 5 == 2", "--dump", dump.to_str().unwrap(), "--json"]);
    assert!(dumped.status.success(), "{dumped:?}");
    let dumped: Value = serde_json::from_slice(&dumped.stdout).unwrap();
    assert_eq!(dumped["hits"].as_array().unwrap().len(), 1, "{dumped}");
    assert_eq!(dumped["hits"][0]["dump"], dump.to_str().unwrap(), "{dumped}");
    let read = tondo(&["dump", "read", dump.to_str().unwrap(), "stacks", "--json"]).to_string();
    assert!(read.contains("orders.to:8 in charge"), "{read}");
    // A breakpoint of one task, in a build that has none: where it is, and it
    // waits for Enter while the program answers.
    let errors = common::Errors::of("tondo logpoint");
    let mut stopping = common::command(tondo_bin)
        .arg("logpoint")
        .arg(&pid)
        .args(["orders.to:8", "{order.id}", "--stop", "60"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(stopping.stdout.take().unwrap());
    let (mut shown, mut line) = (String::new(), String::new());
    while !line.contains("stands here") {
        line.clear();
        assert!(said.read_line(&mut line).unwrap() > 0, "{shown}");
        shown.push_str(&line);
    }
    assert!(shown.contains("orders.to:8 in charge") && shown.contains("in main"), "{shown}");
    tondo(&["blocked", &pid, "--json"]);
    let started = std::time::Instant::now();
    std::io::Write::write_all(stopping.stdin.as_mut().unwrap(), b"\n").unwrap();
    assert!(stopping.wait().unwrap().success());
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    let wrong = logpoint(&["orders.to:8", "--if", "order.id >", "--max", "1"]);
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("the condition"), "{wrong:?}");
    // A tight loop has no place, and it says which line has.
    let line = program.lines().position(|l| l.contains("sum = sum + rows[i]")).unwrap() + 1;
    let refused = logpoint(&[&format!("orders.to:{line}")]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && said.contains("tight loop") && said.contains("nearest"), "{said}");
    // Once it ended, a logpoint can come again: it took itself out.
    let again = logpoint(&["orders.to:8", "--max", "1", "--json"]);
    assert!(again.status.success(), "{again:?}");
    // One whose tool goes away goes too: this one sees nothing more.
    let gone = logpoint(&["orders.to:8", "--max", "1000000", "--for", "1", "--json"]);
    assert!(gone.status.success(), "{gone:?}");
    // And all that changes nothing of what the program does.
    let _ = common::command("kill").args(["-TERM", &pid]).status();
    let status = child.wait().unwrap();
    assert!(status.code() == Some(143) || status.success(), "{status:?}");
}

/// A way that calls is laid out after the rest of a Release function, so
/// that the way that does not falls through: a logpoint on its lines reads
/// the values there, where they are in that order.
#[test]
fn a_logpoint_reads_a_way_laid_out_apart() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logpoint-apart");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn total(picks: Array[Int], round: Int): Int {\n    \
        var sum = 0\n    var scale = 3\n    for pick in picks {\n        if pick < 5 {\n            scale += 1\n            \
        continue\n        }\n        console.println(\"far {pick} {round}\")\n        sum += 100 / (pick - 4) * scale\n        \
        scale += 1\n    }\n    sum\n}\n\nfn main() {\n    console.println(\"ready\")\n    let _ = console.flush()\n    \
        var round = 0\n    for round < 3000 {\n        _ = total([0, 2, 5, 9, 1], round)\n        round += 1\n        \
        time.sleep(time.milliseconds(5))\n    }\n}\n";
    std::fs::write(dir.join("apart.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "apart.to", "--output", "apart"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The way that calls comes after the function's return.
    let code = common::command(tondo_bin).args(["asm", "apart.to", "total"]).current_dir(&dir).output().unwrap();
    let code = String::from_utf8_lossy(&code.stdout).into_owned();
    let (returns, way) = (code.find(" ret\n"), code.find("apart.to:13 "));
    assert!(matches!((returns, way), (Some(returns), Some(way)) if returns < way), "{code}");
    let mut child =
        common::command(dir.join("apart")).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let pid = child.id().to_string();
    let found = common::command(tondo_bin)
        .args(["logpoint", &pid, "apart.to:13", "{sum} {scale} {pick}", "--max", "2", "--json"])
        .output()
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(found.status.success(), "{found:?}");
    let found: Value = serde_json::from_slice(&found.stdout).unwrap();
    let mut read: Vec<&str> = found["hits"].as_array().unwrap().iter().filter_map(|h| h["text"].as_str()).collect();
    read.sort();
    assert_eq!(read, ["0 5 5", "500 6 9"], "{found}");
}

/// A logpoint on a line after one that gives a binding a new value, which
/// the optimized code may make later: the binding reads `?` there, never
/// the value it had before. One on a line after the values are made, past
/// calls, fires and reads them. A build with --debug says what logs there,
/// and one with --no-logpoints how to build it to take one.
#[test]
fn a_logpoint_shows_no_value_from_before() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logpoint-fresh");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn main() {\n    var round = 0\n    var before = 0\n    \
        console.println(\"ready\")\n    let _ = console.flush()\n    for round < 1000000 {\n        before = round\n        \
        round += 1\n        let doubled = round * 2\n        console.println(\"at {round} {doubled} {before}\")\n        \
        let _ = console.flush()\n        time.sleep(time.milliseconds(5))\n    }\n}\n";
    std::fs::write(dir.join("counts.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    for (output, how) in [("counts", None), ("debugged", Some("--debug")), ("bare", Some("--no-logpoints"))] {
        let mut args = vec!["build", "counts.to", "--output", output];
        args.extend(how);
        let built = common::command(tondo_bin).args(&args).current_dir(&dir).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let mut child =
            common::command(dir.join(output)).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap();
        // It serves the tools from before `main`, which says it is ready;
        // what it prints after is read, so that it never waits to write.
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (ready, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut lines = stdout.lines();
            let _ = ready.send(lines.next());
            lines.for_each(drop);
        });
        said.recv().unwrap();
        let pid = child.id().to_string();
        let logpoint = |place: &str, text: &str, max: &str| {
            let args = ["logpoint", &pid, place, text, "--max", max, "--for", "60", "--json"];
            common::command(tondo_bin).args(args).current_dir(&dir).output().unwrap()
        };
        if how == Some("--debug") {
            let refused = logpoint("counts.to:12", "{round}", "1");
            let said = String::from_utf8_lossy(&refused.stdout);
            assert!(said.contains("a build with --debug has no places for a logpoint"), "{said}");
            assert!(said.contains("break counts.to:12 log"), "{said}");
        } else if how.is_some() {
            let refused = logpoint("counts.to:12", "{round}", "1");
            let said = String::from_utf8_lossy(&refused.stdout);
            assert!(said.contains("it was built with `--no-logpoints`"), "{said}");
        } else {
            // Right after `round += 1`: the value after it, or none.
            let hits = logpoint("counts.to:12", "{before} {round}", "5");
            let hits: Value = serde_json::from_slice(&hits.stdout).unwrap();
            let texts: Vec<&str> =
                hits["hits"].as_array().unwrap().iter().map(|h| h["text"].as_str().unwrap()).collect();
            assert_eq!(texts.len(), 5, "{hits}");
            for text in &texts {
                let (before, round) = text.split_once(' ').unwrap();
                if let (Ok(before), Ok(round)) = (before.parse::<u64>(), round.parse::<u64>()) {
                    assert_eq!(round, before + 1, "a value from before: {texts:?}");
                }
            }
            // What its site did not know yet comes from a later site of the
            // block, as the line leaves it, and says where.
            let later =
                hits["hits"].as_array().unwrap().iter().flat_map(|hit| hit["values"].as_array().unwrap().iter());
            let later: Vec<&Value> =
                later.filter(|value| value["name"] == "round" && value.get("from").is_some()).collect();
            assert!(!later.is_empty(), "{hits}");
            assert!(later.iter().all(|value| value["from"].as_str().unwrap().starts_with("counts.to:")), "{hits}");
            // For people: a part read as `?` says once why.
            let args = ["logpoint", &pid, "counts.to:12", "{before} {round}", "--max", "1", "--for", "60"];
            let said = common::command(tondo_bin).args(args).current_dir(&dir).output().unwrap();
            let (out, err) = (String::from_utf8_lossy(&said.stdout), String::from_utf8_lossy(&said.stderr));
            assert!(err.contains("it ends after 1 time\n"), "{err}");
            if out.contains('?') {
                assert!(err.contains("not known here, as the optimized code makes"), "{out}{err}");
            }
            if !out.ends_with(" ?\n") {
                assert!(out.ends_with(" (as line 12 leaves it)\n"), "{out}");
            }
            // Past the calls of the turn, where the value made last is.
            let hits = logpoint("counts.to:15", "{round}", "1");
            let hits: Value = serde_json::from_slice(&hits.stdout).unwrap();
            assert_eq!(hits["hits"].as_array().unwrap().len(), 1, "{hits}");
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn dumps_leave_by_a_command_and_group_by_their_failure() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-group");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::create_dir_all(dir.join("away")).unwrap();
    // The value in the message changes; the failure is the same. Another
    // argument fails elsewhere.
    let program = "import std.env\n\nfn first(which: String) {\n    _ = recover { panic(\"it went on\") }\n    \
        panic(\"it fell with {which}\")\n}\n\n\
        fn second(items: Array[Int]): Int {\n    items[items.length()]\n}\n\n\
        fn main() {\n    let which = env.args()[0]\n    if which == \"other\" {\n        \
        _ = second([1])\n    }\n    first(which)\n}\n";
    std::fs::write(dir.join("falls.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "falls.to", "--output", "falls"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for which in ["a", "b", "other"] {
        let ran = common::command(dir.join("falls"))
            .arg(which)
            .env("TONDO_DUMP", dir.join("dumps"))
            .env("TONDO_DUMP_COMMAND", "cp \"$TONDO_DUMP_FILE\" away/")
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(!ran.status.success());
    }
    // Each dump left before its program did.
    assert_eq!(std::fs::read_dir(dir.join("away")).unwrap().count(), 3);
    let groups = tondo(&["dump", "group", dir.join("away").to_str().unwrap(), "--json"]);
    let list = groups["groups"].as_array().unwrap();
    let counts: Vec<u64> = list.iter().map(|g| g["count"].as_u64().unwrap()).collect();
    assert_eq!(counts, [2, 1], "{groups}");
    // The page says the same, with what can be followed.
    let dump = list[0]["file"].as_str().unwrap();
    let page = dir.join("page.html");
    let report = common::command(tondo_bin).args(["dump", "report", dump, "--output"]).arg(&page).output().unwrap();
    assert!(report.status.success(), "{report:?}");
    let html = std::fs::read_to_string(&page).unwrap();
    assert!(html.contains("data-file=\"falls.to\" data-line=\"5\""), "{html}");
    // Its events have the panic that a `recover` stopped too.
    assert!(html.contains("it went on"), "{html}");
    assert!(html.contains("signature: "), "{html}");
    // What it is not told to run does not stop a dump, and a percentage is
    // a limit it can read.
    let bad = common::command(dir.join("falls"))
        .arg("a")
        .env("TONDO_DUMP", dir.join("dumps"))
        .env("TONDO_DUMP_WHEN", "memory=95%")
        .env("TONDO_DUMP_COMMAND", "exit 3")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&bad.stderr);
    assert!(said.contains("TONDO_DUMP_COMMAND ended with"), "{said}");
    assert!(!said.contains("TONDO_DUMP_WHEN"), "{said}");
}

#[test]
fn a_build_says_where_its_files_came_from_and_brings_them_back() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sources");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    // A library and a service in a directory of a repository, both pushed.
    for bare in ["lib.git", "app.git"] {
        git(&dir, &["init", "--quiet", "--bare", bare]);
    }
    git(&dir, &["clone", "--quiet", "lib.git", "lib"]);
    let lib = dir.join("lib");
    std::fs::create_dir_all(lib.join("src")).unwrap();
    std::fs::write(lib.join("tondo.toml"), "[package]\nname = \"greet\"\nversion = \"1.0.0\"\n").unwrap();
    let library = "pub fn hello(name: String): String {\n    panic(\"boom {name}\")\n}\n";
    std::fs::write(lib.join("src/greet.to"), library).unwrap();
    git(&lib, &["add", "-A"]);
    git(&lib, &["commit", "--quiet", "-m", "one"]);
    git(&lib, &["push", "--quiet", "origin", "HEAD"]);
    let head = common::command("git").args(["rev-parse", "HEAD"]).current_dir(&lib).output().unwrap();
    let commit = String::from_utf8_lossy(&head.stdout).trim().to_string();
    git(&dir, &["clone", "--quiet", "app.git", "app"]);
    let app = dir.join("app/services/api");
    std::fs::create_dir_all(app.join("src")).unwrap();
    let manifest = format!(
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\n\n[dependencies]\ngreet = {{ git = \"file://{}\", rev = \"{commit}\" }}\n",
        dir.join("lib.git").display()
    );
    std::fs::write(app.join("tondo.toml"), manifest).unwrap();
    let main = "import greet\n\nfn main() {\n    greet.hello(\"ada\")\n}\n";
    std::fs::write(app.join("src/main.to"), main).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let cache = dir.join("cache");
    let tondo_in = |args: &[&str]| {
        let mut command = common::command(tondo_bin);
        command.args(args).current_dir(&app).env("XDG_CACHE_HOME", &cache);
        command.output().unwrap()
    };
    assert!(tondo_in(&["check", "."]).status.success());
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "--quiet", "-m", "one"]);
    git(&app, &["push", "--quiet", "origin", "HEAD"]);
    let built = tondo_in(&["build", ".", "--output", "api"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(app.join("api")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    let dump = dump.to_str().unwrap();
    let summary = tondo_in(&["dump", "read", dump]);
    assert!(String::from_utf8_lossy(&summary.stdout).contains("built from "), "{summary:?}");
    // A failure says the commit it was first seen at.
    let grouped = tondo_in(&["dump", "group", dir.join("dumps").to_str().unwrap(), "--json"]);
    let grouped: Value = serde_json::from_slice(&grouped.stdout).unwrap();
    let commit = grouped["groups"][0]["first_commit"].as_str().unwrap();
    assert_eq!(commit.len(), 40, "{grouped}");
    // It came with that commit, so nothing is new after it.
    let newer = tondo_in(&["dump", "group", dir.join("dumps").to_str().unwrap(), "--since", commit, "--json"]);
    let newer: Value = serde_json::from_slice(&newer.stdout).unwrap();
    assert_eq!(newer["groups"], json!([]), "{newer}");
    // A file that changed since comes as it was, from its repository, and
    // one of a dependency that is not here too, from a cache that starts
    // with none of it.
    std::fs::write(app.join("src/main.to"), format!("// changed\n{main}")).unwrap();
    let cache_of_builds = cache.join("tondo/deps");
    let _ = std::fs::remove_dir_all(&cache_of_builds);
    for (file, text) in [("src/main.to", main), ("greet/src/greet.to", library)] {
        let found = tondo_in(&["source", file, "--from", dump, "--json"]);
        assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
        let found: Value = serde_json::from_slice(&found.stdout).unwrap();
        assert_eq!(found["state"], "fetched", "{found}");
        assert_eq!(std::fs::read_to_string(found["path"].as_str().unwrap()).unwrap(), text);
    }
    let found = tondo_in(&["source", "<std>/http/server.to", "--from", dump, "--json"]);
    assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
    // The executable says the same, and with `--no-source-links` nothing.
    let found = tondo_in(&["source", "greet/src/greet.to", "--from", "api", "--json"]);
    assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
    assert!(tondo_in(&["build", ".", "--no-source-links", "--output", "quiet"]).status.success());
    assert!(!tondo_in(&["source", "src/main.to", "--from", "quiet"]).status.success());
    let bytes = std::fs::read(app.join("quiet")).unwrap();
    assert!(!bytes.windows(7).any(|window| window == b"app.git"));

    // The editor opens what is not here as if it were, in a dump.
    let mut adapter = Adapter::start_in(&cache);
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": dump, "cwd": app }));
    adapter.until("initialized");
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let frames = trace["stackFrames"].as_array().unwrap();
    let hello = frames.iter().find(|f| f["source"]["name"] == "greet/src/greet.to");
    let source = &hello.unwrap_or_else(|| panic!("{trace}"))["source"];
    let reference = source["sourceReference"].as_u64().unwrap_or_else(|| panic!("{trace}"));
    let opened = adapter.ask("source", json!({ "source": source, "sourceReference": reference }));
    assert_eq!(opened["content"], library, "{opened}");
    // The standard library's come with `tondo`.
    let standard = frames.iter().find(|f| f["source"]["name"].as_str().is_some_and(|n| n.starts_with("<std>/")));
    if let Some(frame) = standard {
        let source = &frame["source"];
        let opened = adapter.ask("source", json!({ "source": source, "sourceReference": source["sourceReference"] }));
        assert!(opened["content"].as_str().unwrap().contains("fn "), "{opened}");
    }
    adapter.stop();

    // And a breakpoint stops in it, in a program that runs.
    std::fs::write(app.join("src/main.to"), main).unwrap();
    let mut adapter = Adapter::start_in(&cache);
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": ".", "cwd": app }));
    adapter.until("initialized");
    let source = json!({ "name": "greet/src/greet.to", "path": "greet/src/greet.to", "sourceReference": 1 });
    let set = adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [{ "line": 2 }] }));
    assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(trace["stackFrames"][0]["source"]["name"], "greet/src/greet.to", "{trace}");
    adapter.stop();

    named_from_anywhere(&dir, Path::new(dump), &app, &cache, commit);
}

/// What a dump's table and frames name, as one from anywhere may, reaches
/// no file but those a build gives below the places a tool keeps them
/// (`roots::clean`): a name of `NAMES` that a build would not give is
/// neither fetched nor shown, a table whose commit climbs out of the cache
/// is not followed, and a link put where the cache keeps a file is replaced
/// rather than written through. `dump` is of the program in `app`, whose
/// dependency is at `commit`, with the cache of `tondo` in `cache`.
fn named_from_anywhere(dir: &Path, dump: &Path, app: &Path, cache: &Path, commit: &str) {
    use common::confinement::{Layout, NAMES, Outside};
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let tondo_in = |args: &[&str]| {
        let mut command = common::command(tondo_bin);
        command.args(args).current_dir(app).env("XDG_CACHE_HOME", cache);
        command.output().unwrap()
    };
    let layout = Layout { root: app.to_path_buf(), outside: dir.join("outside") };
    std::fs::create_dir_all(layout.outside.join("lib/src")).unwrap();
    std::fs::write(layout.outside.join("lib/src/greet.to"), "the secret\n").unwrap();
    let before = Outside::take(&layout);
    let original: Value = serde_json::from_str(&std::fs::read_to_string(dump).unwrap()).unwrap();
    // The dump with `table` for its sources, and for its first task's stack
    // frames in the files `frames` names.
    let crafted = |name: &str, table: &str, frames: &[&str]| {
        let mut crafted = original.clone();
        crafted["sources"] = json!(format!("TONDOROOTS1\n{table}END\n"));
        if !frames.is_empty() {
            let addresses: Vec<String> = (0..frames.len()).map(|at| format!("{:#x}", 0xf000 + at)).collect();
            for (address, file) in addresses.iter().zip(frames) {
                crafted["frames"][address] = json!({ "function": "hello", "file": file, "line": 1 });
            }
            crafted["tasks"][0]["stack"] = json!(addresses);
        }
        let path = dir.join(format!("{name}.dump.json"));
        std::fs::write(&path, crafted.to_string()).unwrap();
        path
    };
    // A dependency fetched before, as its checkout in the cache.
    let checkout = cache.join(format!("tondo/deps/git-{commit}"));
    std::fs::create_dir_all(&checkout).unwrap();
    // A commit that climbs from the checkout and the cache's copies to a
    // directory beside the cache: the file there would be read and copied.
    let climbs = format!("R\t\thttps://example.invalid/app\t{commit}/../../../../outside\tlib\n");
    let dumped = crafted("climbs", &climbs, &[]);
    let found = tondo_in(&["source", "src/greet.to", "--from", dumped.to_str().unwrap()]);
    assert!(!found.status.success(), "{}", String::from_utf8_lossy(&found.stdout));
    // Each name a build would not give, in the table and as a frame.
    let program = format!("R\t\thttps://example.invalid/app\t{commit}\t\n");
    let mut frames = Vec::new();
    for case in NAMES.iter().filter(|case| !case.clean && !case.name.contains('\0')) {
        let dumped = crafted("named", &format!("{program}F\t{}\t1234\n", case.name), &[]);
        let found = tondo_in(&["source", case.name, "--from", dumped.to_str().unwrap()]);
        assert!(!found.status.success(), "`{}`: {}", case.name, case.why);
        frames.push(case.name);
    }
    assert_eq!(Outside::take(&layout), before, "a name led outside the cache");
    // What the cache keeps is under a hash, by the file's own name, and a
    // link put there is replaced.
    let fetched = |name: &str| {
        let found = tondo_in(&["source", name, "--from", dump.to_str().unwrap(), "--json"]);
        assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
        let found: Value = serde_json::from_slice(&found.stdout).unwrap();
        std::path::PathBuf::from(found["path"].as_str().unwrap())
    };
    let kept = fetched("greet/src/greet.to");
    let sources = cache.join("tondo/sources");
    let key = kept.parent().unwrap();
    assert_eq!((key.parent(), kept.file_name()), (Some(sources.as_path()), Some("greet.to".as_ref())), "{kept:?}");
    std::fs::remove_file(&kept).unwrap();
    std::os::unix::fs::symlink(layout.outside.join("planted.to"), &kept).unwrap();
    assert_eq!(fetched("greet/src/greet.to"), kept);
    assert!(std::fs::symlink_metadata(&kept).unwrap().is_file(), "the link was followed");
    assert!(std::fs::read_to_string(&kept).unwrap().contains("panic(\"boom {name}\")"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&sources).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(Outside::take(&layout), before, "the cache wrote through its link");
    // In the editor, a frame with such a name is its name alone.
    let dumped = crafted("frames", &program, &frames);
    let mut adapter = Adapter::start_in(cache);
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": dumped, "cwd": app }));
    adapter.until("initialized");
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let shown: Vec<&Value> = trace["stackFrames"].as_array().unwrap().iter().map(|frame| &frame["source"]).collect();
    assert_eq!(shown.len(), frames.len(), "{trace}");
    for source in shown {
        assert_eq!(source.as_object().unwrap().keys().collect::<Vec<_>>(), ["name"], "{trace}");
    }
    adapter.stop();
    assert_eq!(Outside::take(&layout), before);
}

/// A script outside a project is named by the path it was run by: the
/// editor gets that path from a program that runs here, the recording's copy
/// from a replay, read below it, and from a dump, which may come from
/// anywhere, the name alone.
#[test]
fn a_script_named_by_its_path_is_shown_from_where_it_may_be_read() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("named-by-path");
    let _ = std::fs::remove_dir_all(&dir);
    let (work, away, outside) = (dir.join("work"), dir.join("away"), dir.join("outside"));
    for made in [&work, &away, &outside] {
        std::fs::create_dir_all(made).unwrap();
    }
    let script = away.join("panics.to");
    let program = "fn main() {\n    panic(\"boom\")\n}\n";
    std::fs::write(&script, program).unwrap();
    std::fs::write(outside.join("secret.to"), "the secret\n").unwrap();
    let name = script.to_str().unwrap();
    // Where the editor is shown `main`, in a session `launch` starts.
    let shown = |launch: Value| {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.ask("launch", launch);
        adapter.ask("setExceptionBreakpoints", json!({ "filters": ["panic"] }));
        adapter.ask("configurationDone", json!({}));
        let stopped = adapter.until("stopped");
        let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
        let frames = trace["stackFrames"].as_array().unwrap();
        let main = frames.iter().find(|frame| frame["name"] == "main").unwrap_or_else(|| panic!("{trace}"));
        adapter.stop();
        main["source"].clone()
    };
    // The program runs here: the path it was run by.
    let source = shown(json!({ "program": script, "cwd": work }));
    assert_eq!(source, json!({ "name": name, "path": name }));
    // A recording, as on another machine where the script is not: its copy.
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let recorded = common::command(tondo).args(["run", "--record", "run", name]).current_dir(&work).output().unwrap();
    assert!(!recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    std::fs::remove_file(&script).unwrap();
    let kept = work.join("run/sources").join(name.trim_start_matches('/'));
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), program);
    let source = shown(json!({ "replay": "run", "cwd": work }));
    assert_eq!(source, json!({ "name": name, "path": kept }));
    // A copy that a link takes out of the recording is none.
    std::fs::remove_file(&kept).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.to"), &kept).unwrap();
    let source = shown(json!({ "replay": "run", "cwd": work }));
    assert_eq!(source, json!({ "name": name }));
    // A dump: the name alone, though the script is here again.
    std::fs::write(&script, program).unwrap();
    let built = common::command(tondo).args(["build", name, "--output", "panics"]).current_dir(&work).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(work.join("panics")).env("TONDO_DUMP", work.join("dumps")).output().unwrap();
    let dump = std::fs::read_dir(work.join("dumps")).unwrap().next().unwrap().unwrap().path();
    let source = shown(json!({ "dump": dump, "cwd": work }));
    assert_eq!(source, json!({ "name": name }));
}

/// A project whose `src` is a link to a directory outside it. A program
/// that runs here is the user's own, so the editor gets its files through
/// the link, as it gets a script by the path it was run by; a dump of the
/// same build names the same files, and may come from anywhere, so the
/// editor gets none of them through the link.
#[test]
fn a_linked_source_directory_is_followed_only_by_a_program_that_runs_here() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("linked-sources");
    let _ = std::fs::remove_dir_all(&dir);
    let (project, shared) = (dir.join("linked"), dir.join("shared"));
    std::fs::create_dir_all(shared.join("src")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("tondo.toml"), "[package]\nname = \"linked\"\n").unwrap();
    std::fs::write(shared.join("src/main.to"), "fn main() {\n    panic(\"boom\")\n}\n").unwrap();
    std::os::unix::fs::symlink("../shared/src", project.join("src")).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", ".", "--output", "panics"]).current_dir(&project).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(project.join("panics")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    // Without the file, a dump's frame is shown by its name, and by a
    // reference to the commit it was built from when its table names a
    // repository, as a checkout of this one does.
    let table: Value = serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
    let repository = table["sources"].as_str().unwrap().lines().any(|line| {
        let fields: Vec<&str> = line.split('\t').collect();
        fields[0] == "R" && fields.get(2).is_some_and(|repository| !repository.is_empty())
    });
    let elsewhere = match repository {
        true => json!({
            "name": "src/main.to",
            "path": "src/main.to",
            "sourceReference": 1,
            "origin": "at the commit it was built from",
        }),
        false => json!({ "name": "src/main.to" }),
    };
    // Each session, and where the editor is shown `main`.
    let rows = [
        (
            "a program that runs here",
            json!({ "program": ".", "cwd": project }),
            json!({ "name": "src/main.to", "path": project.join("src/main.to") }),
        ),
        ("a dump of the same build", json!({ "dump": dump, "cwd": project }), elsewhere),
    ];
    for (session, launch, expected) in rows {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.ask("launch", launch);
        adapter.ask("setExceptionBreakpoints", json!({ "filters": ["panic"] }));
        adapter.ask("configurationDone", json!({}));
        let stopped = adapter.until("stopped");
        let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
        let frames = trace["stackFrames"].as_array().unwrap();
        let main = frames.iter().find(|frame| frame["name"] == "main").unwrap_or_else(|| panic!("{trace}"));
        adapter.stop();
        assert_eq!(main["source"], expected, "{session}");
    }
}

#[test]
fn a_call_in_a_replay_changes_nothing() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.sync\n\ntype Order = { id: Int, hours: Int }\n\n\
        fn isLate(order: Order): Bool {\n    order.hours > 24\n}\n\n\
        fn bump(cell: sync.Atomic[Int]): Int {\n    _ = cell.add(1)\n    cell.load()\n}\n\n\
        fn main() {\n    let order = Order { id: 1, hours: 30 }\n    let cell = sync.Atomic(10)\n    \
        console.println(\"{order.id}\")\n    console.println(\"end {cell.load()}\")\n}\n";
    std::fs::write(dir.join("late.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let ran = common::command(tondo_bin)
        .args(["run", "--record", "recording", "late.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(tondo_bin)
        .args(["debug", "--json", "--replay", "recording"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let line = program.lines().position(|l| l.contains("end {cell")).unwrap() + 1;
    let script = format!(
        "break late.to:{line}\ncontinue\ncall isLate(order)\ncall bump(cell)\ncall bump(cell)\ntick\nprint cell\nback\nquit\n"
    );
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let value = |name: &str| lines.iter().filter(|l| l["name"] == name).map(|l| l["value"].clone()).collect::<Vec<_>>();
    assert_eq!(value("isLate(order)"), [json!("true")], "{lines:?}");
    // Each call starts from the run as it was.
    assert_eq!(value("bump(cell)"), [json!("11"), json!("11")], "{lines:?}");
    assert_eq!(value("cell"), [json!("sync.Atomic { value: 10 }")], "{lines:?}");
    // And the run goes on: back to the line before.
    let stops: Vec<&Value> = lines.iter().filter_map(|l| l.get("stopped")).collect();
    assert!(stops.last().unwrap()["at"].as_str().unwrap().contains(&format!("late.to:{}", line - 1)), "{lines:?}");
}

#[test]
fn a_call_in_the_replay_of_a_test_changes_nothing() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-test-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"called\"\nversion = \"0.1.0\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "pub fn doubled(value: Int): Int {\n    value * 2\n}\n\nfn main() {}\n")
        .unwrap();
    let test = "test failing {\n    let value = 21\n    let result = doubled(value)\n    assert(result == 41, \"not it\")\n}\n";
    std::fs::write(dir.join("src/main_test.to"), test).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let ran = common::command(tondo_bin).args(["test", "--record", "recordings"]).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let recording = std::fs::read_dir(dir.join("recordings")).unwrap().next().unwrap().unwrap().path();
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(tondo_bin)
        .arg("debug")
        .arg("--json")
        .arg("--replay")
        .arg(&recording)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let script = "break src/main_test.to:4\ncontinue\ncall doubled(value) + 1\nprint result\nquit\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let value = |name: &str| lines.iter().find(|l| l["name"] == name).map(|l| l["value"].clone());
    assert_eq!(value("doubled(value) + 1"), Some(json!("43")), "{lines:?}");
    assert_eq!(value("result"), Some(json!("42")), "{lines:?}");
}

#[test]
fn a_task_that_waits_shows_what_its_registers_held() {
    // The tables of the runtime's frames are those of ELF.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-waiting");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    let program = "import std.console\nimport std.time\n\n\
        fn consume(job: Int, limit: Int, inbox: Receiver[Int]): Int {\n    var seen = job * 3\n    \
        var count = limit + 5\n    for {\n        let next = inbox.receive()\n        match next {\n            \
        some(value) => {\n                seen = seen + value\n                count = count + 1\n                \
        if value > 100 {\n                    console.println(\"{seen} {count} {limit}\")\n                }\n            \
        }\n            none => {\n                return seen + count\n            }\n        }\n    }\n}\n\n\
        fn main() {\n    let (sender, inbox) = channel[Int]()\n    let job = spawn consume(7, 40, inbox)\n    \
        sender.send(5)\n    sender.send(6)\n    time.sleep(time.milliseconds(200))\n    \
        panic(\"look at the task that waits\")\n    job.wait()\n}\n";
    std::fs::write(dir.join("waits.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "waits.to", "--output", "waits"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(dir.join("waits")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    let read = common::command(tondo_bin).args(["dump", "read"]).arg(&dump).args(["locals", "2"]).output().unwrap();
    let locals = String::from_utf8_lossy(&read.stdout);
    assert!(locals.contains("seen: Int = 32"), "{locals}");
    assert!(locals.contains("count: Int = 47"), "{locals}");
    assert!(locals.contains("limit: Int = 40"), "{locals}");
}

#[test]
fn what_is_secret_stays_out_of_dumps_and_the_debugger() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("secret");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\n@secret\ntype Token = String\n\ntype Wrapped = Token\n\n\
        @secret\ntype Pair[T] = { first: T, second: T }\n\n\
        type User = { name: String, @secret password: String, token: Token, tokens: Array[Token] }\n\n\
        enum Login {\n    Anonymous,\n    Named { user: String, @secret pin: Int },\n}\n\n\
        type Held = { user: String, code: Int }\n\n@secret\ntype Cred = Held\n\n@secret\ntype Both = (String, Int)\n\n\
        @secret\ntype Code = Int\n\ntype Over = Cred\n\n\
        context Auth = {\n    who: String = \"nobody\"\n    @secret session: String = \"\"\n}\n\n\
        fn work(user: User, _wrapped: Wrapped, pair: Pair[Int], login: Login, cred: Cred, over: Over) {\n    \
        with Auth { who: \"ximena\", session: \"s3cr3t\" }\n    console.println(user.password)\n    \
        console.println(\"{pair.first}\")\n    \
        if user.tokens.length() > 0 {\n        panic(\"stop here\")\n    }\n    \
        console.println(\"{cred.value.code} {over.value.value.code}\")\n}\n\n\
        fn main() {\n    let tail = \"ter2\"\n    \
        let cred = Cred(Held { user: \"own{tail}\", code: 987650001 })\n    \
        let both = Both((\"two{tail}\", 987650002))\n    let code = Code(987650003)\n    \
        let over = Over(Cred(Held { user: \"over{tail}\", code: 987650004 }))\n    \
        let user = User { name: \"ximena\", password: \"hun{tail}\", \
        token: Token(\"abc{tail}\"), tokens: [Token(\"k1{tail}\")] }\n    \
        for item in [Cred(Held { user: \"item{tail}\", code: 987650005 }), cred] {\n        \
        work(user, Wrapped(Token(\"xyz{tail}\")), Pair { first: 1, second: 2 }, \
        Login.Named { user: \"ximena\", pin: 987654321 }, item, over)\n        \
        console.println(item.value.user)\n    }\n    \
        console.println(\"{cred.value.user} {cred.value.code} {both.value.0} {both.value.1} {code.value} {over.value.value.user}\")\n}\n";
    std::fs::write(dir.join("secret.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    // The program itself sees its values.
    let ran = common::command(tondo).args(["run", "secret.to"]).current_dir(&dir).output().unwrap();
    assert!(String::from_utf8_lossy(&ran.stdout).contains("hunter2\n1\n"), "{ran:?}");
    // `cred`, `both`, `item` and `over` are kept by their parts in a release build.
    let secrets = [
        "hunter2",
        "s3cr3t",
        "987654321",
        "xyzter2",
        "abcter2",
        "k1ter2",
        "ownter2",
        "twoter2",
        "987650001",
        "987650002",
        "987650003",
        "987650004",
        "987650005",
        "overter2",
        "itemter2",
    ];
    let leaks = |text: &str| secrets.iter().any(|s| text.contains(s));
    // In every build, and in the texts of a debug build's objects.
    for (name, flags) in [("release", &[][..]), ("debug", &["--debug"][..])] {
        let built = common::command(tondo)
            .args(["build", "secret.to", "--output", name])
            .args(flags)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let dumps = dir.join(format!("{name}-dumps"));
        std::fs::create_dir_all(&dumps).unwrap();
        let ran = common::command(dir.join(name)).env("TONDO_DUMP", &dumps).output().unwrap();
        assert!(!ran.status.success());
        let dump = std::fs::read_dir(&dumps).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(&dump).unwrap();
        assert!(!leaks(&text), "{text}");
        let read = common::command(tondo).args(["dump", "read"]).arg(&dump).arg("locals").output().unwrap();
        let locals = String::from_utf8_lossy(&read.stdout);
        assert!(locals.contains("password: <secret>, token: <secret>, tokens: [<secret>]"), "{locals}");
        assert!(locals.contains("login: Login = Login.Named(\"ximena\", <secret>)"), "{locals}");
        // Nothing of it at all when the service says so.
        let dumps = dir.join(format!("{name}-off"));
        std::fs::create_dir_all(&dumps).unwrap();
        common::command(dir.join(name)).env("TONDO_DUMP", &dumps).env("TONDO_DUMP_VALUES", "off").output().unwrap();
        let dump = std::fs::read_dir(&dumps).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(&dump).unwrap();
        assert!(!text.contains("ximena") && !text.contains("<secret>"), "{text}");
        let read = common::command(tondo).args(["dump", "read"]).arg(&dump).arg("locals").output().unwrap();
        assert!(String::from_utf8_lossy(&read.stderr).contains("TONDO_DUMP_VALUES=off"), "{read:?}");
    }
    // The debugger shows the same, and a part cannot be opened.
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(tondo)
        .args(["debug", "secret.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let line = program.lines().position(|l| l.contains("panic(")).unwrap() + 1;
    let script =
        format!("break secret.to:{line}\ncontinue\nlocals\nprint user.password\nprint user.tokens[0]\ncontext\nquit\n");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    // What the program wrote comes first.
    let text = text.split_once("stopped at").unwrap().1;
    assert!(!leaks(text), "{text}");
    assert!(text.contains("user.password = <secret>"), "{text}");
    assert!(text.contains("user.tokens[0] = <secret>"), "{text}");
    assert!(text.contains("session = <secret>"), "{text}");
}

/// `TONDO_WAKES=1` keeps each task's last waits and wakes, which `blocked`
/// shows of the tasks that wait: where each parked, who handed it a value
/// and what ended each wait.
#[test]
fn a_dump_keeps_each_task_s_waits_and_wakes() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-wakes");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A task takes the first value, which is there, and waits for each of
    // the others, which come at a line of the program's input: the test
    // gives one once it saw the wait, so that the value is handed over.
    let waits = "import std.console\n\n\
        fn take(values: Receiver[Int]) {\n    var count = 0\n    for count < 3 {\n        \
        _ = values.receive()\n        count += 1\n    }\n}\n\n\
        fn main() {\n    let (sender, values) = channel[Int]()\n    sender.send(1)\n    \
        let taker = spawn take(values)\n    for value in 2..4 {\n        _ = console.readLine()\n        \
        sender.send(value)\n    }\n    taker.wait()\n}\n";
    std::fs::write(dir.join("waits.to"), waits).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "waits.to", "--debug", "--output", "waits"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let blocked = |wakes: bool| {
        let mut child = Started::new(
            common::command(dir.join("waits"))
                .env("TONDO_DIAGNOSTICS", "1")
                .env("TONDO_WAKES", if wakes { "1" } else { "0" })
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.id().to_string();
        // Until the task waits, parked `times` times when its wakes are
        // kept, which only asking sees.
        let waiting = |times: usize| {
            let last = std::cell::RefCell::new(String::new());
            let asking = || {
                let asked = common::command(tondo_bin).args(["blocked", &pid, "--json"]).output().unwrap();
                *last.borrow_mut() = format!("{asked:?}");
                let graph: Value = serde_json::from_slice(&asked.stdout).ok().filter(|_| asked.status.success())?;
                let taker = graph["waits"].as_array()?.iter().find(|t| t["id"] == 2)?;
                let did: Vec<&Value> = taker["wakes"].as_array().unwrap().iter().map(|w| &w["did"]).collect();
                let parked = did.iter().filter(|did| **did == "parked").count();
                let waits = !wakes || parked >= times && did.last().is_some_and(|did| *did == "parked");
                waits.then(|| graph["waits"].clone())
            };
            until_showing(&format!("the task's wait number {times}"), asking, || last.borrow().clone())
        };
        waiting(1);
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
        let waits = waiting(2);
        let text = common::command(tondo_bin).args(["blocked", &pid]).output().unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
        let ended = until("the program's end, once its task has its third value", || child.try_wait().unwrap());
        assert!(ended.success(), "{ended}");
        (waits, String::from_utf8_lossy(&text.stdout).into_owned())
    };
    let (waits, text) = blocked(true);
    let taker = waits.as_array().unwrap().iter().find(|t| t["id"] == 2).unwrap_or_else(|| panic!("{waits}"));
    assert_eq!(taker["woken"], false, "{taker}");
    let wakes = taker["wakes"].as_array().unwrap();
    let did = |what: &str| wakes.iter().filter(|w| w["did"] == what).collect::<Vec<_>>();
    let parked = did("parked");
    assert!(parked.iter().all(|w| w["for"] == "a value of a channel"), "{taker}");
    assert!(parked.iter().all(|w| w["at"].as_str().unwrap().contains("waits.to:6 in take")), "{taker}");
    assert_eq!(did("handed")[0]["from"], 1, "{taker}");
    assert!(did("ran").iter().any(|w| w["by"] == "a wake"), "{taker}");
    assert_eq!(wakes.last().unwrap()["did"], "parked", "{taker}");
    assert!(text.contains("task 1 handed it a value") && text.contains("it ran again, after a wake"), "{text}");
    // Without it, nothing is kept.
    let (waits, text) = blocked(false);
    assert!(waits.as_array().unwrap().iter().all(|t| t["wakes"] == json!([])), "{waits}");
    assert!(!text.contains("its last waits and wakes"), "{text}");
}

/// A call from a thread of C is a task that ends as the call returns, for the
/// tools too: the log of waits and wakes lets go of it, where a program that
/// starts such threads again and again kept a list for each, and a trace says
/// that it finished.
#[test]
fn a_call_from_a_thread_of_c_ends_for_the_tools_too() {
    let program = r#"import std.console
import std.env
import std.ffi

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

extern fn pthread_join(thread: UInt64, result: Pointer[Pointer[ffi.Void]?]?): ffi.CInt

fn one(): Int {
    1
}

unsafe fn calls(argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    let counter = ffi.fromContext[Pointer[Int]](argument?)
    counter.write(counter.read() + (spawn one()).wait())
    none
}

fn main() {
    unsafe {
        let counter = ffi.allocate[Int]()
        let context = ffi.context(counter)
        let thread = ffi.allocate[UInt64]()
        for _ in 0..(Int.parse(env.args()[0]) ?? 1) {
            _ = pthread_create(thread, none, calls, context)
            _ = pthread_join(thread.read(), none)
        }
        console.println("{counter.read()}")
        ffi.freeContext[Pointer[Int]](context)
        ffi.free(counter)
        ffi.free(thread)
    }
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("calls-from-c-end");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("calls.to"), program).unwrap();
    // The program itself takes some 350 blocks, with 500 threads or 2,000.
    let run = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "calls.to", "--", "3000"])
        .envs([("TONDO_WAKES", "1"), ("TONDO_HEAP_CHECK", "1"), ("TONDO_HEAP_CHECK_BLOCKS", "1500")])
        .current_dir(&dir)
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert_eq!((&*stdout, &*stderr), ("3000\n", ""));
    let traced = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["trace", "--output", "out", "--", "calls.to", "3"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(traced.status.success(), "{}", String::from_utf8_lossy(&traced.stderr));
    let timeline: Value = serde_json::from_slice(&std::fs::read(dir.join("out.json")).unwrap()).unwrap();
    // Nothing of Tondo's started the calls: they have a number for a name.
    let mut last = std::collections::BTreeMap::new();
    for event in timeline["traceEvents"].as_array().unwrap() {
        let called = event["name"].as_str().is_some_and(|name| name.starts_with("task "));
        if called && event["args"]["then"].is_string() {
            last.insert(event["args"]["task"].as_u64(), &event["args"]["then"]);
        }
    }
    assert!(last.len() == 3 && last.values().all(|then| *then == "finished"), "{last:?}");
}

/// `blocked` lists a task in any wait for something of the program's, not
/// only for a lock, a channel, a task or a place of a limit, and says what
/// each waits for, and which task computes a context's initial value.
#[test]
fn blocked_says_what_each_kind_of_wait_is_for() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("blocked-kinds");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Each function waits for a thing that does not come, until the program
    // ends at a line of its input.
    let waits = "import std.console\nimport std.io\nimport std.json\nimport std.sync\nimport std.time\n\n\
        context Shared = {\n    opened: sync.Mutex[Bool] = sync.Mutex(false)\n    size: Int = measured()\n}\n\n\
        fn measured(): Int {\n    Shared.opened.updateWhen((open) { open }, (_) {})\n    1\n}\n\n\
        fn reads() {\n    _ = Shared.size\n}\n\n\
        fn acquires(places: sync.Semaphore) {\n    _ = places.acquire()\n}\n\n\
        fn meets(meeting: sync.Barrier) {\n    meeting.wait()\n}\n\n\
        fn receives(values: Receiver[Int]) {\n    _ = values.receive()\n}\n\n\
        fn chooses(values: Receiver[Int], others: Receiver[Int]) {\n    select {\n        \
        let _ = values.receive() => {}\n        let _ = others.receive() => {}\n        \
        time.sleep(time.minutes(60)) => {}\n    }\n}\n\n\
        fn waitsAll(values: Receiver[Int]) {\n    var group = Group[Unit]()\n    \
        group.add(spawn receives(values))\n    group.add(spawn receives(values))\n    \
        group.wait()\n}\n\n\
        fn waitsNext(values: Receiver[Int]) {\n    var group = Group[Unit]()\n    \
        group.add(spawn receives(values))\n    group.add(spawn receives(values))\n    \
        _ = group.next()\n}\n\n\
        fn parses(document: json.Reader) {\n    _ = document.next()\n}\n\n\
        fn main() {\n    let (_input, stream) = io.pipe(16)\n    let document = json.readerFrom(stream)\n    \
        spawn detached parses(document)\n    spawn detached parses(document)\n    \
        let (_sender, values) = channel[Int]()\n    let places = sync.Semaphore(1)\n    \
        let _taken = places.acquire()\n    spawn detached reads()\n    spawn detached reads()\n    spawn detached acquires(places)\n    \
        spawn detached meets(sync.Barrier(3))\n    spawn detached chooses(values, values)\n    \
        spawn detached waitsAll(values)\n    spawn detached waitsNext(values)\n    console.println(\"ready\")\n    \
        _ = console.flush()\n    _ = console.readLine()\n}\n";
    std::fs::write(dir.join("kinds.to"), waits).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "kinds.to", "--output", "kinds"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(dir.join("kinds"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let pid = child.id().to_string();
    let last = std::cell::RefCell::new(String::new());
    // The function that waits, and what its line ends with, less the
    // numbers of the tasks, which their start decides.
    let expected = [
        ("measured", "for a std.sync value to change, in `updateWhen`"),
        ("reads", "for the initial value of `Shared.size`, which task # computes"),
        ("acquires", "for a permit of a semaphore, all taken"),
        ("meets", "for a barrier that 1 of 3 tasks reached"),
        ("chooses", "for a value of one of 2 channels or a time"),
        ("waitsAll", "for tasks # and # of a group to end"),
        ("waitsNext", "for the first of tasks # and # of a group to end"),
        ("json.Reader.next", "for its turn at a reader or a writer that another task uses"),
    ];
    let asking = || {
        let asked = common::command(tondo_bin).args(["blocked", &pid]).output().unwrap();
        let said = String::from_utf8_lossy(&asked.stdout).into_owned();
        last.replace(said.clone());
        let all = expected.iter().all(|(function, end)| {
            said.lines().any(|line| {
                let words: Vec<&str> = line.split(' ').collect();
                let plain: Vec<&str> = words
                    .iter()
                    .enumerate()
                    .map(|(at, word)| match word.parse::<u64>() {
                        Ok(_) if at > 0 && ["task", "tasks"].contains(&words[at - 1]) => "#",
                        Ok(_) if at > 1 && words[at - 1] == "and" => "#",
                        _ => word,
                    })
                    .collect();
                line.contains(&format!(" in {function} ")) && plain.join(" ").ends_with(end)
            })
        });
        all.then_some(())
    };
    until_showing("each task's wait", asking, || last.borrow().clone());
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
    let ended = until("the program's end", || child.try_wait().unwrap());
    assert!(ended.success(), "{ended}");
}

/// A signal that comes before `main`'s task exists cancels it as it starts:
/// its first wait ends, and its `defer`s run. The program stands still there
/// for a debugger, which holds it until the signal was sent. So does one that
/// comes as soon as the program's socket is open, where the program is held
/// (`TONDO_RT_STALLS_HOLD`). But one that waits for the tool that traces it,
/// up to five seconds, ends at once, by the signal.
#[test]
fn a_signal_before_main_starts_cancels_it() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("early-signal");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\n\
        fn main() {\n    defer console.println(\"cleaned up\")\n    console.println(\"main runs\")\n    \
        time.sleep(time.minutes(60))\n    console.println(\"slept whole\")\n}\n";
    std::fs::write(dir.join("early.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "early.to", "--debug", "--output", "early"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let child = Started::new(
        common::command(dir.join("early"))
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_DEBUG", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let pid = child.id();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    until("the program's answer to the debugger", || {
        let attached = adapter.respond("attach", json!({ "processId": pid, "cwd": dir }));
        (attached["success"] == true).then_some(())
    });
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    adapter.ask("configurationDone", json!({}));
    let run = common::ended(child.take(), "a program told to end before it starts");
    let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert_eq!((run.status.code(), &*stdout), (Some(143), "main runs\ncleaned up\n"), "{stderr}");

    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for (signal, status) in [(libc::SIGTERM, 143), (libc::SIGINT, 130)] {
        let child = Started::new(
            common::command(dir.join("early"))
                .env("TONDO_DIAGNOSTICS", "1")
                .env("TONDO_RT_STALLS_HOLD", "listened 1")
                .env("TONDO_RT_STALLS_NOTE", &notes)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let hold = notes.join("listened");
        until("the hold at the program's socket", || hold.exists().then_some(()));
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        std::fs::remove_file(&hold).unwrap();
        let run = common::ended(child.take(), "a program told to end as its socket opened");
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert_eq!((run.status.code(), &*stdout), (Some(status), "main runs\ncleaned up\n"), "{stderr}");
    }

    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut traced = common::command(dir.join("early"));
        traced.env("TONDO_TRACE", "1").stdout(Stdio::piped()).stderr(Stdio::piped());
        // A shell with no job control has what it starts with `&` ignore
        // SIGINT, these tests too, and a program ignores what its parent did
        // until it catches it: the signal would do nothing, and `main` run whole.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut traced, move || {
                libc::signal(signal, libc::SIG_DFL);
                Ok(())
            });
        }
        let child = Started::new(traced.spawn().unwrap());
        let socket = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }));
        let socket = socket.join(child.id().to_string());
        let _tool = until("the program's socket", || std::os::unix::net::UnixStream::connect(&socket).ok());
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let run = common::ended(child.take(), "a program told to end as it waits for its tool");
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        let ended = std::os::unix::process::ExitStatusExt::signal(&run.status);
        assert_eq!((ended, &*stdout), (Some(signal), ""), "{stderr}");
    }
}

/// A tool that looks at a program before it registered its contexts, which
/// its main task does as it starts, finds none and changes nothing: the
/// program reads them as ever, and a later look shows them. The main task
/// stands there (`stalls::Point::Contexts`) until the first look came back, which
/// reads its contexts, as it does of no task that may run.
#[test]
fn a_look_before_the_contexts_are_registered_keeps_none_from_the_program() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("early-look");
    let _ = std::fs::remove_dir_all(&dir);
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let program = "import std.console\n\n\
        context Shop = {\n    city: String = \"Vigo\"\n    size: Int = \"four\".length()\n}\n\n\
        fn main() {\n    console.println(\"{Shop.city} {Shop.size}\")\n    \
        with Shop { city: \"Lugo\" }\n    _ = console.flush()\n    _ = console.readLine()\n    console.println(\"end\")\n}\n";
    std::fs::write(dir.join("shop.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "shop.to", "--output", "shop"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(dir.join("shop"))
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", "contexts 1")
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let pid = child.id().to_string();
    let look = |name: &str| {
        let file = dir.join(name);
        tondo(&["dump", &pid, "--output", file.to_str().unwrap(), "--json"]);
        let dump: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        dump["tasks"][0]["contexts"].clone()
    };
    let hold = notes.join("contexts");
    until("the hold of the main task", || hold.exists().then_some(()));
    assert_eq!(look("early.dump.json"), json!([]));
    std::fs::remove_file(&hold).unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "Vigo 4\n");
    // The line may come out before the `with`: asked for until it shows.
    let set = json!([{ "name": "Shop", "fields": { "city": "\"Lugo\"" } }]);
    until("the context a `with` set", || (look("late.dump.json") == set).then_some(()));
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "end\n");
    let ended = until("the program's end", || child.try_wait().unwrap());
    assert!(ended.success(), "{ended}");
}

#[test]
fn a_dump_says_who_waits_for_whom() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-why");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    // One task holds a lock while it waits, and five wait for the lock. The
    // program goes on at a line of its input, once the test saw them wait.
    let waits = "import std.console\nimport std.sync\nimport std.time\n\n\
        fn hold(lock: sync.Mutex[Int], gate: Receiver[Int]) {\n    lock.update((value) {\n        \
        _ = gate.receive()\n        value = value + 1\n    })\n}\n\n\
        fn want(lock: sync.Mutex[Int]) {\n    lock.update((value) { value = value + 1 })\n}\n\n\
        fn main() {\n    let order = \"order-77\"\n    let lock = sync.Mutex(0)\n    \
        let (sender, gate) = channel[Int]()\n    let holder = spawn hold(lock, gate)\n    \
        _ = console.readLine()\n    var group = Group[Unit]()\n    for _ in 0..5 {\n        \
        group.add(spawn want(lock))\n    }\n    _ = console.readLine()\n    \
        time.sleep(time.milliseconds(200))\n    \
        console.println(\"ready\")\n    if order != \"\" {\n        panic(\"look now\")\n    }\n    \
        sender.close()\n    holder.wait()\n    group.wait()\n}\n";
    std::fs::write(dir.join("waits.to"), waits).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "waits.to", "--debug", "--output", "waits"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The program with its five tasks at the lock, and its input. The holder
    // waits before them, as the longest wait below is its own.
    let standing = |dumps: &Path| {
        let mut child = Started::new(
            common::command(dir.join("waits"))
                .env("TONDO_DIAGNOSTICS", "1")
                .env("TONDO_DUMP", dumps)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut input = child.stdin.take().unwrap();
        let pid = child.id().to_string();
        let blocked = |what: &str, there: fn(&Value) -> bool| {
            until(what, || {
                let asked = common::command(tondo_bin).args(["blocked", &pid, "--json"]).output().unwrap();
                let graph = serde_json::from_slice(&asked.stdout).ok().filter(|_| asked.status.success())?;
                there(&graph).then_some(())
            })
        };
        blocked("the holder's wait", |graph| graph["longest"]["task"] == 2);
        std::io::Write::write_all(&mut input, b"\n").unwrap();
        blocked("five waits for the lock", |graph| {
            graph["holding"][0]["holds_up"].as_array().is_some_and(|tasks| tasks.len() == 5)
        });
        (child, input)
    };
    // Time is what is under test: the program waits 200 ms more before it
    // panics, which the longest wait counts.
    let (mut child, input) = standing(&dir.join("dumps"));
    drop(input);
    child.wait().unwrap();
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().next().unwrap().unwrap().path();
    let read = |view: &[&str]| tondo(&[&["dump", "read", dump.to_str().unwrap()], view, &["--json"]].concat());
    let why = &read(&["why"])["why"];
    assert_eq!(why["holding"][0]["task"], 2, "{why}");
    assert_eq!(why["holding"][0]["holds_up"].as_array().unwrap().len(), 5, "{why}");
    assert_eq!(why["longest"]["task"], 2, "{why}");
    assert!(why["longest"]["ms"].as_u64().unwrap() >= 200, "{why}");
    assert_eq!(why["crowded"][0]["count"], 5, "{why}");
    let stacks = read(&["stacks"]);
    assert_eq!(stacks["stacks"][0]["count"], 5, "{stacks}");
    assert!(stacks["stacks"][0]["stack"][0].as_str().unwrap().contains("in want"), "{stacks}");
    // The text of a value, with where it is.
    let found = read(&["find", "ORDER-77"]);
    let value = found["found"].as_array().unwrap().iter().find(|f| f["in"] == "value");
    assert_eq!(value.unwrap()["path"], "order", "{found}");
    let none = read(&["find", "nothing-of-this"]);
    assert_eq!(none["found"], json!([]), "{none}");
    // Two tasks that wait for each other are a cycle.
    std::fs::create_dir_all(dir.join("deadlock")).unwrap();
    let cases = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/cases/run/panic_deadlock_locks.to");
    let built = common::command(tondo_bin).args(["build", cases, "--output"]).arg(dir.join("cycle")).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(dir.join("cycle")).env("TONDO_DUMP", dir.join("deadlock")).output().unwrap();
    let dump = std::fs::read_dir(dir.join("deadlock")).unwrap().next().unwrap().unwrap().path();
    let why = tondo(&["dump", "read", dump.to_str().unwrap(), "why", "--json"]);
    let cycle = why["why"]["cycles"][0].as_array().unwrap();
    assert_eq!((cycle.len(), &cycle[0]["task"], &cycle[1]["task"]), (2, &json!(1), &json!(2)), "{why}");
    // The debugger shows the same of a program that stands still.
    let (mut child, input) = standing(Path::new("off"));
    let errors = common::Errors::of("tondo debug");
    let mut debugger = Started::new(
        common::command(tondo_bin)
            .args(["debug", &child.id().to_string()])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(errors.file())
            .spawn()
            .unwrap(),
    );
    let line = waits.lines().position(|l| l.contains("panic(")).unwrap() + 1;
    let script = format!("break waits.to:{line}\ncontinue\nblocked\nquit\n");
    std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    let mut said = BufReader::new(debugger.stdout.take().unwrap());
    let mut text = String::new();
    said.read_line(&mut text).unwrap();
    assert!(text.contains("breakpoint 1 at"), "{text}");
    // The breakpoint is in place: the program goes on to it.
    drop(input);
    std::io::Read::read_to_string(&mut said, &mut text).unwrap();
    debugger.wait().unwrap();
    child.wait().unwrap();
    assert!(text.contains("task 2 holds up 5 tasks (3, 4, 5, 6, 7)"), "{text}");
}

#[test]
fn dumps_come_on_a_schedule_and_differ() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-schedule");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    // It grows at each line it is given, and ends with its input.
    let program = "import std.console\n\nfn main() {\n    var items: Array[String] = []\n    \
        for console.readLine() != none {\n        for i in 0..20 {\n            \
        items.push(\"item {i} of {items.length()}\")\n        }\n    }\n}\n";
    std::fs::write(dir.join("grows.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo)
        .args(["build", "grows.to", "--debug", "--output", "grows"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(dir.join("grows"))
            .env("TONDO_DUMP", dir.join("dumps"))
            .env("TONDO_DUMP_WHEN", "every=200ms,keep=2")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Until it let go of its first dump, for the two after it, which only
    // asking sees.
    let there = || dumps_in(&dir.join("dumps"));
    let two = || {
        child.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
        let (dumps, first) = (there(), format!("-{}-1.dump.json.gz", child.id()));
        (dumps.len() >= 2 && !dumps.iter().any(|dump| dump.to_string_lossy().ends_with(&first))).then_some(())
    };
    until_showing("two dumps without the first", two, || format!("{:?}", there()));
    drop(child.stdin.take());
    let ended = until("the program's end with its input", || child.try_wait().unwrap());
    assert!(ended.success(), "{ended}");
    let mut dumps = there();
    dumps.sort_by_key(|dump| dump.metadata().unwrap().modified().unwrap());
    // One more, if the program ended as the oldest was about to go.
    assert!((2..=3).contains(&dumps.len()), "{dumps:?}");
    let diff = common::command(tondo).arg("dump").arg("diff").args(&dumps[dumps.len() - 2..]).output().unwrap();
    let text = String::from_utf8_lossy(&diff.stdout);
    assert!(diff.status.success(), "{}", String::from_utf8_lossy(&diff.stderr));
    // What it says depends on where each dump found the task.
    assert!(text.contains(" later:"), "{text}");
    let wrong = common::command(dir.join("grows"))
        .env("TONDO_DUMP", dir.join("dumps"))
        .env("TONDO_DUMP_WHEN", "sometimes")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("every=5m"), "{wrong:?}");
}

/// In `tondo debug` of a build without probes, a Ctrl-C whose picture of the
/// program cannot be taken says why, tells of no stop, and leaves the next
/// Ctrl-C to ask again.
#[test]
fn a_pause_that_fails_is_told_and_asked_again() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pause-fails");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    console.println(\"ready\")\n    \
        _ = console.flush()\n    _ = console.readLine()\n}\n";
    std::fs::write(dir.join("reads.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "reads.to", "--output", "reads"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let started = |command: &mut std::process::Command| {
        Started::new(command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap())
    };
    let mut child = started(common::command(dir.join("reads")).env("TONDO_DIAGNOSTICS", "1"));
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let pid = child.id().to_string();
    let mut debugger = started(common::command(tondo_bin).args(["debug", &pid, "--json"]).current_dir(&dir));
    let mut said = BufReader::new(debugger.stdout.take().unwrap());
    let mut told = |key: &str| loop {
        let mut line = String::new();
        assert!(said.read_line(&mut line).unwrap() > 0, "it ended with no `{key}`");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert!(value.get("stopped").is_none(), "{value}");
        if value.get(key).is_some() {
            break;
        }
    };
    debugger.stdin.as_mut().unwrap().write_all(b"continue\n").unwrap();
    told("running");
    // Without its socket nobody else reaches the program.
    let sockets = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }));
    std::fs::remove_file(sockets.join(&pid)).unwrap();
    for _ in 0..2 {
        assert_eq!(unsafe { libc::kill(debugger.id() as i32, libc::SIGINT) }, 0);
        told("error");
    }
    drop(child.stdin.take());
    told("exited");
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_signal_asks_for_a_dump_and_dumps_show_what_grows() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-trend");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::create_dir_all(dir.join("small")).unwrap();
    // It grows until the file `enough` is there; its rounds only bound a hang.
    // It says that it does with the file `growing`, as a slow machine may take
    // any number of dumps before `main`.
    let program = "import std.console\nimport std.fs\nimport std.time\n\nfn main() {\n    \
        var kept: Array[String] = []\n    \
        for round in 0..12000 {\n        for i in 0..400 {\n            \
        kept.push(\"value {round} {i} with more text in it, as a cache that never lets go of what it holds\")\n        \
        }\n        if round == 2 {\n            _ = fs.writeText(\"growing\", \"\")\n        }\n        \
        if fs.exists(\"enough\") {\n            break\n        }\n        \
        time.sleep(time.milliseconds(10))\n    }\n    console.println(\"{kept.length()}\")\n}\n";
    std::fs::write(dir.join("leaks.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "leaks.to", "--output", "leaks"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let leaks = |dumps: &str, when: &str| {
        let mut leaks = common::command(dir.join("leaks"));
        leaks.current_dir(&dir).env("TONDO_DUMP", dir.join(dumps)).env("TONDO_DUMP_WHEN", when);
        // The places come from samples, one in 512 KiB unless told: between
        // the first dump and the last a program with slow rounds grows by
        // some 800 KiB, which one run in four had no sample of.
        leaks.env("TONDO_HEAP_RATE", "16384");
        Started::new(leaks.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
    };
    // The dumps that came once the program had said that it was under way.
    let since = |dumps: &str, file: &str| {
        until(&format!("the file `{file}`"), || dir.join(file).exists().then_some(()));
        let before = dumps_in(&dir.join(dumps));
        let dumps = dir.join(dumps);
        move || dumps_in(&dumps).into_iter().filter(|dump| !before.contains(dump)).collect::<Vec<_>>()
    };
    let child = leaks("dumps", "every=200ms,keep=100");
    let came = since("dumps", "growing");
    let pid = child.id().to_string();
    assert!(common::command("kill").args(["-QUIT", &pid]).status().unwrap().success());
    // It goes on, until there are the dump it was asked for and, of those it
    // takes by itself, the three a trend takes and one more, as the first may
    // have been taken before `main` and written now: a slow machine takes
    // seconds for each.
    until("the dump asked for and four more", || {
        let dumps = came();
        let asked = dumps.iter().filter(|d| d.to_string_lossy().contains("-quit-")).count();
        (asked == 1 && dumps.len() >= 5).then_some(())
    });
    std::fs::write(dir.join("enough"), "").unwrap();
    let output = child.take().wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let kept: usize = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap();
    assert!(kept > 0 && kept.is_multiple_of(400), "{output:?}");
    let dumps = dumps_in(&dir.join("dumps"));
    let asked = dumps.iter().find(|d| d.to_string_lossy().contains("-quit-1.dump.json.gz"));
    let asked = asked.unwrap_or_else(|| panic!("{dumps:?}"));
    let summary = tondo(&["dump", "read", asked.to_str().unwrap(), "--json"]);
    let summary = summary["summary"].as_str().unwrap();
    assert!(summary.contains("dumped on a signal"), "{summary}");
    let trend = tondo(&["dump", "trend", dir.join("dumps").to_str().unwrap(), "--json"]);
    assert!(trend["dumps"].as_u64().unwrap() >= 3, "{trend}");
    // What it keeps lies in the region of `main`, which `held`, the heap's
    // alone, does not count.
    assert_eq!(trend["regions"]["rising"], true, "{trend}");
    let trend_text = |dumps: &str| {
        let shown = common::command(tondo_bin).args(["dump", "trend"]).arg(dir.join(dumps)).output().unwrap();
        String::from_utf8(shown.stdout).unwrap()
    };
    let text = trend_text("dumps");
    let regions = text.lines().find(|line| line.starts_with("memory regions: ")).unwrap_or_else(|| panic!("{text}"));
    assert!(regions.contains(", up ") && regions.ends_with(" a minute"), "{text}");
    // A dump's summary says it too, of any dump taken while `main` ran.
    let says_regions = |dump: &std::path::PathBuf| {
        tondo(&["dump", "read", dump.to_str().unwrap(), "--json"])["summary"]
            .as_str()
            .unwrap()
            .contains(" in regions, ")
    };
    assert!(dumps.iter().any(says_regions), "{dumps:?}");
    let first = trend["memory"][0]["place"].as_str().unwrap_or_else(|| panic!("{trend}"));
    assert!(first.contains("leaks.to:9"), "{trend}");
    // Tasks left behind pile up in one place too.
    let piling = "import std.console\nimport std.fs\nimport std.time\n\n\
        fn forgotten() {\n    time.sleep(time.seconds(60))\n}\n\n\
        fn pile() {\n    _ = fs.writeText(\"piling\", \"\")\n    \
        for true {\n        spawn detached forgotten()\n        \
        time.sleep(time.milliseconds(20))\n    }\n}\n\n\
        fn main() {\n    spawn detached pile()\n    _ = console.readLine()\n}\n";
    std::fs::write(dir.join("piles.to"), piling).unwrap();
    let built =
        common::command(tondo_bin).args(["build", "piles.to", "--output", "piles"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::create_dir_all(dir.join("piled")).unwrap();
    let mut child = Started::new(
        common::command(dir.join("piles"))
            .current_dir(&dir)
            .env("TONDO_DUMP", dir.join("piled"))
            .env("TONDO_DUMP_WHEN", "every=300ms,keep=100")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // They pile up until there are the three dumps a trend takes, and one
    // more, as above.
    let came = since("piled", "piling");
    until("four dumps of the pile", || (came().len() >= 4).then_some(()));
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let trend = tondo(&["dump", "trend", dir.join("piled").to_str().unwrap(), "--json"]);
    let place = trend["tasks"]["piling"][0]["place"].as_str().unwrap_or_else(|| panic!("{trend}"));
    assert!(place.contains("piles.to:6 in forgotten"), "{trend}");
    // A kind of request that takes longer from dump to dump, whichever its
    // numbers; the one that does not stays out.
    std::fs::create_dir_all(dir.join("slow")).unwrap();
    for (index, ms) in [10, 40, 90].into_iter().enumerate() {
        let dump = serde_json::json!({
            "dump": 1, "time_ms": 1000 * (index + 1), "info": { "pid": 1 }, "tasks": [], "counters": [],
            "served": [
                { "method": "GET", "path": format!("/users/{index}?full=1"), "ms": ms },
                { "method": "GET", "path": "/health", "ms": 1 },
            ],
        });
        std::fs::write(dir.join(format!("slow/{index}.dump.json")), dump.to_string()).unwrap();
    }
    let trend = tondo(&["dump", "trend", dir.join("slow").to_str().unwrap(), "--json"]);
    assert_eq!(trend["slowing"].as_array().map(Vec::len), Some(1), "{trend}");
    assert_eq!(trend["slowing"][0]["request"], "GET /users/*", "{trend}");
    assert_eq!(trend["slowing"][0]["last_ms"], 90.0, "{trend}");
    // What a program lets go of once its `main` ended is no part of how it
    // grew, however many dumps come before its process ends; nor is `main`
    // itself, which a dump before it started has not, a task that piles up.
    std::fs::create_dir_all(dir.join("over")).unwrap();
    let over = [(0, false), (100, true), (200, true), (300, true), (0, false), (0, false)];
    for (index, (held, runs)) in over.iter().enumerate() {
        let main = json!({ "id": 1, "main": true, "state": "waits", "stack": [], "spawned": [] });
        let dump = json!({
            "dump": 1, "time_ms": 1000 * (index + 1), "info": { "pid": 1 },
            "tasks": if *runs { json!([main]) } else { json!([]) },
            "counters": [{ "name": "memory.held", "kind": "gauge", "unit": "bytes", "value": held }],
        });
        std::fs::write(dir.join(format!("over/{index}.dump.json")), dump.to_string()).unwrap();
    }
    let trend = tondo(&["dump", "trend", dir.join("over").to_str().unwrap(), "--json"]);
    assert_eq!((&trend["held"]["rising"], &trend["held"]["last"]), (&json!(true), &json!(0.0)), "{trend}");
    // Nothing of it lay in regions, and the trend says nothing of them.
    assert_eq!(trend["regions"], Value::Null, "{trend}");
    // It grew by less than its samples can tell, and it says how to take more.
    let few = &trend["few_samples"];
    assert_eq!(
        (&few["bytes"], &few["rate"], &few["variable"]),
        (&json!(200.0), &json!(524288.0), &json!("TONDO_HEAP_RATE=16384")),
        "{trend}"
    );
    let text = trend_text("over");
    assert!(
        text.ends_with(
            "the places come from one sample in 512.0 KiB, and the memory grew by 200 B: run it longer, or with \
             TONDO_HEAP_RATE=16384\n"
        ),
        "{text}"
    );
    assert!(text.contains("memory held: 0 B to 0 B, up ") && !text.contains("memory regions"), "{text}");
    assert_eq!(trend["tasks"]["rising"], false, "{trend}");
    // Four samples or more are enough, on the heap or in the regions, and
    // so is a memory that does not grow.
    std::fs::create_dir_all(dir.join("enough_samples")).unwrap();
    for (held, regions, few) in [(3, 0, true), (0, 3, true), (2, 1, true), (4, 0, false), (2, 2, false), (0, 0, false)]
    {
        for index in 0..3 {
            let counter = |name: &str, samples: i64| {
                let value = 1000 + samples * index * 1024 / 2;
                json!({ "name": name, "kind": "gauge", "unit": "bytes", "value": value })
            };
            let dump = json!({
                "dump": 1, "time_ms": 1000 * (index + 1), "info": { "pid": 1 }, "heap": { "rate": 1024 },
                "tasks": [{ "id": 1, "main": true, "state": "waits", "stack": [], "spawned": [] }],
                "counters": [counter("memory.held", held), counter("memory.regions", regions)],
            });
            std::fs::write(dir.join(format!("enough_samples/{index}.dump.json")), dump.to_string()).unwrap();
        }
        let trend = tondo(&["dump", "trend", dir.join("enough_samples").to_str().unwrap(), "--json"]);
        assert_eq!(!trend["few_samples"].is_null(), few, "{held} and {regions}: {trend}");
        if few {
            assert_eq!(trend["few_samples"]["variable"], "TONDO_HEAP_RATE=32", "{trend}");
        }
    }
    // Fewer dumps than `keep` fit in the room they are given.
    std::fs::remove_file(dir.join("enough")).unwrap();
    let child = leaks("small", "every=200ms,size=1k");
    until("the first dump to go", || {
        let dumps = dumps_in(&dir.join("small"));
        let first = |dump: &std::path::PathBuf| dump.to_string_lossy().ends_with("-1.dump.json.gz");
        (!dumps.is_empty() && !dumps.iter().any(first)).then_some(())
    });
    std::fs::write(dir.join("enough"), "").unwrap();
    let ran = child.take().wait_with_output().unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(std::fs::read_dir(dir.join("small")).unwrap().count(), 1);
}

/// What a program keeps shows by its place whether it lies on the heap, as
/// in a debug build, or in a region, as in a release one: in what changed
/// between two dumps, in what stands out in one, and in what is found in it.
#[test]
fn memory_in_regions_has_its_places_too() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-regions");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    var kept: Array[String] = []\n    for round in 0..2 {\n        \
        for i in 0..20000 {\n            kept.push(\"value {round} {i} with more text in it\")\n        }\n        \
        console.println(\"{kept.length()}\")\n        _ = console.readLine()\n    }\n    \
        console.println(\"{kept.length()}\")\n}\n";
    std::fs::write(dir.join("keeps.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    for (name, build, in_regions) in [("region", None, true), ("heap", Some("--debug"), false)] {
        let mut building = common::command(tondo_bin);
        building.args(["build", "keeps.to", "--output", name]).args(build).current_dir(&dir);
        let built = building.output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let mut child = Started::new(
            common::command(dir.join(name))
                .env("TONDO_DIAGNOSTICS", "1")
                .env("TONDO_HEAP_RATE", "4096")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let pid = child.id().to_string();
        let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut dumps = Vec::new();
        for kept in ["20000", "40000"] {
            // It holds them all, and waits for its input.
            assert_eq!(said.next().unwrap().unwrap(), kept);
            let dump = dir.join(format!("{name}-{kept}.dump.json")).to_str().unwrap().to_string();
            let dumped = common::command(tondo_bin).args(["dump", &pid, "--output", &dump]).output().unwrap();
            assert!(dumped.status.success(), "{}", String::from_utf8_lossy(&dumped.stderr));
            dumps.push(dump);
            std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
        }
        assert!(child.wait().unwrap().success());
        let place =
            if in_regions { "String at keeps.to:7 in main, in regions" } else { "String at keeps.to:7 in main" };
        let grew = |diff: &Value, place: &str| {
            let places = diff["memory"].as_array().unwrap();
            places.iter().filter(|at| at["place"] == place).map(|at| at["bytes"].as_f64().unwrap()).sum::<f64>()
        };
        let diff = tondo(&["dump", "diff", &dumps[0], &dumps[1], "--json"]);
        assert!(grew(&diff, place) > 0.0, "{diff}");
        let why = tondo(&["dump", "read", &dumps[1], "why", "--json"]);
        let first = &why["why"]["memory"][0];
        assert_eq!((&first["site"], &first["in_regions"]), (&json!("keeps.to:7 in main"), &json!(in_regions)), "{why}");
        // The shares are of all the memory, the heap's and the regions'.
        let sum: f64 = why["why"]["memory"].as_array().unwrap().iter().map(|at| at["bytes"].as_f64().unwrap()).sum();
        assert!(sum <= why["why"]["bytes"].as_f64().unwrap(), "{why}");
        let text = |view: &[&str]| {
            let shown = common::command(tondo_bin).args(["dump", "read", &dumps[1]]).args(view).output().unwrap();
            String::from_utf8(shown.stdout).unwrap()
        };
        let line = if in_regions { " from keeps.to:7 in main, in regions\n" } else { " from keeps.to:7 in main\n" };
        for view in [&["why"][..], &["find", "keeps.to:7"]] {
            assert!(text(view).contains(line), "{view:?}: {}", text(view));
        }
        if !in_regions {
            continue;
        }
        // A place that has both, as one whose values go to a region only at
        // times, is there twice, each apart.
        let mut both: Value = serde_json::from_slice(&std::fs::read(&dumps[1]).unwrap()).unwrap();
        both["heap"]["samples"] = both["heap"]["region_samples"].clone();
        let written = dir.join("both.dump.json").to_str().unwrap().to_string();
        std::fs::write(&written, both.to_string()).unwrap();
        let diff = tondo(&["dump", "diff", &dumps[0], &written, "--json"]);
        assert!(grew(&diff, place) > 0.0 && grew(&diff, "String at keeps.to:7 in main") > 0.0, "{diff}");
        let found = tondo(&["dump", "read", &written, "find", "keeps.to:7", "--json"]);
        let found = found["found"].as_array().unwrap();
        for apart in [true, false] {
            assert!(found.iter().any(|at| at["in"] == "memory" && at["in_regions"] == apart), "{found:?}");
        }
    }
}

/// A program tells it is up before its `main` starts, as with its socket: a
/// `kill -QUIT` then asks for a dump as at any other time, and the program
/// goes on.
#[test]
fn a_signal_before_main_asks_for_a_dump() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-early");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::write(dir.join("early.to"), "import std.console\n\nfn main() {\n    console.println(\"ran\")\n}\n")
        .unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "early.to", "--output", "early"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // Traced from its start, it waits a while for a tool before `main`.
    let mut child = common::command(dir.join("early"))
        .env("TONDO_DUMP", dir.join("dumps"))
        .env("TONDO_TRACE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let socket = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() })).join(&pid);
    let mut tool = until("the program's socket", || std::os::unix::net::UnixStream::connect(&socket).ok());
    assert!(common::command("kill").args(["-QUIT", &pid]).status().unwrap().success());
    until("the dump of the signal, or the program's end", || {
        (!dumps_in(&dir.join("dumps")).is_empty() || child.try_wait().unwrap().is_some()).then_some(())
    });
    // The tool it waits for, so that it goes on now; gone if it ended.
    let _ = std::io::Write::write_all(&mut tool, b"trace\n");
    let output = common::ended(child, "the program");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "ran\n");
    let dumps = dumps_in(&dir.join("dumps"));
    assert!(dumps.len() == 1 && dumps[0].to_string_lossy().ends_with("-quit-1.dump.json.gz"), "{dumps:?}");
    let summary = tondo(&["dump", "read", dumps[0].to_str().unwrap(), "--json"]);
    assert!(summary["summary"].as_str().unwrap().contains("dumped on a signal"), "{summary}");
}

/// A program answers its tools before its `main` starts, and then has its
/// places already: a logpoint asked for in between is taken, and met.
#[test]
fn a_logpoint_asked_for_before_main_is_taken() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logpoint-early");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    let line = console.readLine() ?? \"\"\n    \
        console.println(\"ran {line}\")\n}\n";
    std::fs::write(dir.join("early.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "early.to", "--output", "early"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // Traced from its start, it waits a while for a tool before `main`.
    let mut child = Started::new(
        common::command(dir.join("early"))
            .env("TONDO_TRACE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = child.id().to_string();
    let socket = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() })).join(&pid);
    let mut tracer = until("the program's socket", || std::os::unix::net::UnixStream::connect(&socket).ok());
    let mut tool = Started::new(
        common::command(tondo_bin)
            .args(["logpoint", &pid, "early.to:5", "met {line}", "--max", "1", "--for", "300"])
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut said = String::new();
    BufReader::new(tool.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.contains("a logpoint on early.to:5"), "{said}");
    // The tool it waits for, so that it goes on now.
    let _ = tracer.write_all(b"trace\n");
    child.stdin.as_mut().unwrap().write_all(b"now\n").unwrap();
    let mut met = String::new();
    std::io::Read::read_to_string(&mut tool.stdout.take().unwrap(), &mut met).unwrap();
    assert!(met.contains("met \"now\""), "{met}");
}

#[test]
fn a_dump_of_a_server_has_its_requests_in_flight() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-requests");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    let port = free_port();
    let program = format!(
        "import std.console\nimport std.http\nimport std.time\n\nfn slow(id: Int): String {{\n    \
         console.println(\"handling {{id}}\")\n    let _ = console.flush()\n    time.sleep(time.seconds(60))\n    \
         \"done {{id}}\"\n}}\n\nfn main(): !http.HttpError {{\n    var app = http.App()\n    \
         app.get(\"/slow/:id\", slow)\n    app.listen({port})?\n}}\n"
    );
    std::fs::write(dir.join("server.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin)
        .args(["build", "server.to", "--output", "server"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut server = Started::new(
        common::command(dir.join("server"))
            .env("TONDO_DUMP", dir.join("dumps"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut handling = BufReader::new(server.stdout.take().unwrap());
    // The client holds its connection open while the handler sleeps.
    let mut client = until("the server's port", || std::net::TcpStream::connect(("127.0.0.1", port)).ok());
    std::io::Write::write_all(&mut client, b"GET /slow/77?token=hidden HTTP/1.1\r\nHost: here\r\n\r\n").unwrap();
    let sent = std::time::Instant::now();
    // The handler says when it has the request, which the signal finds.
    let mut line = String::new();
    handling.read_line(&mut line).unwrap();
    assert_eq!(line, "handling 77\n");
    let pid = server.id().to_string();
    assert!(common::command("kill").args(["-QUIT", &pid]).status().unwrap().success());
    let dump = until("the dump of SIGQUIT", || dumps_in(&dir.join("dumps")).into_iter().next());
    // A file is there before all of it; a dump that reads is all of it.
    let requests: Value = until("the whole dump", || {
        let read =
            common::command(tondo_bin).args(["dump", "read"]).arg(&dump).args(["requests", "--json"]).output().unwrap();
        read.status.success().then(|| serde_json::from_slice(&read.stdout).unwrap())
    });
    let _ = server.kill();
    let output = server.take().wait_with_output().unwrap();
    let request = &requests["requests"][0];
    assert_eq!(request["method"], "GET", "{requests}");
    assert_eq!(request["path"], "/slow/77", "{requests}");
    assert_ne!(request["task"], 0, "{requests}");
    // How long it was in flight: no longer than since it was sent.
    assert!(request["ms"].as_u64().unwrap() <= sent.elapsed().as_millis() as u64, "{requests}");
    // A breakpoint on requests stops the task that takes one.
    let debugged = dir.join("debugged");
    std::fs::create_dir_all(&debugged).unwrap();
    let debug_port = free_port();
    let program = format!(
        "import std.http\n\nfn main(): !http.HttpError {{\n    var app = http.App()\n    \
         app.get(\"/one\", () {{ \"done\" }})\n    app.listen({debug_port})?\n}}\n"
    );
    std::fs::write(debugged.join("server.to"), program).unwrap();
    let mut debugger = common::command(tondo_bin)
        .args(["debug", "--json", "server.to"])
        .current_dir(&debugged)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(debugged.join("errors")).unwrap())
        .spawn()
        .unwrap();
    let mut commands = debugger.stdin.take().unwrap();
    std::io::Write::write_all(&mut commands, b"break on request\ncontinue\n").unwrap();
    let mut connected =
        until("the debugged server's port", || std::net::TcpStream::connect(("127.0.0.1", debug_port)).ok());
    std::io::Write::write_all(&mut connected, b"GET /one HTTP/1.1\r\nHost: here\r\n\r\n").unwrap();
    let mut said = BufReader::new(debugger.stdout.take().unwrap());
    let mut stop = String::new();
    while !stop.contains("serves GET /one") {
        stop.clear();
        assert!(said.read_line(&mut stop).unwrap() > 0, "the debugger ended before the request");
    }
    assert!(stop.contains("server.to:5"), "{stop}");
    // `quit` ends what it debugs too.
    std::io::Write::write_all(&mut commands, b"quit\n").unwrap();
    drop(commands);
    let _ = debugger.wait();
    // What came before it, in order.
    let events = tondo(&["dump", "read", dump.to_str().unwrap(), "events", "--json"]);
    let what: Vec<&str> = events["events"].as_array().unwrap().iter().map(|e| e["what"].as_str().unwrap()).collect();
    let came = what.iter().position(|w| *w == "request").unwrap_or_else(|| panic!("{events}"));
    // The task of its connection, which takes it, started before it came.
    let taker = &events["events"][came]["task"];
    let started =
        events["events"].as_array().unwrap()[..came].iter().any(|e| e["what"] == "spawned" && e["other"] == *taker);
    assert!(started, "{events}");
    assert!(events["events"][came]["text"].as_str().unwrap().contains("GET /slow/77"), "{events}");
    // What breaks the copy that shows the values says nothing here.
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!said.contains("memory allocation") && !said.contains("panicked"), "{said}");
}

/// A replay of the till: the input given, then the commands' output.
fn replayed(dir: &Path, name: &str, program: &str, commands: &str) -> String {
    std::fs::write(dir.join(format!("{name}.to")), program).unwrap();
    let mut run = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", &format!("{name}.rec"), &format!("{name}.to")])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut run.stdin.take().unwrap(), b"tea,250\ncake,4.00\nwater,100\n").unwrap();
    let recorded = run.wait_with_output().unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let mut replay = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", &format!("{name}.rec")])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut replay.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    String::from_utf8(replay.wait_with_output().unwrap().stdout).unwrap()
}

#[test]
fn a_replay_gives_a_change_to_the_line_and_the_call_that_made_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-till");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cents = "import std.console\n\nfn cents(sale: String): Int {\n    match sale.splitOnce(\",\") {\n        some((_, amount)) => match Int.parse(amount.trim()) {\n            ok(value) => value\n            err(_) => 0\n        }\n        none => 0\n    }\n}\n\n";
    // What a line does after a call is the line's, not the last line the
    // call ran.
    let program = format!(
        "{cents}fn main() {{\n    var total = 0\n    for {{\n        match console.readLine() {{\n            some(sale) => total += cents(sale)\n            none => break\n        }}\n    }}\n    console.println(\"total {{total}}\")\n}}\n"
    );
    let text = replayed(&dir, "added", &program, "break added.to:21\ncontinue\ntimeline total\nwhy total\nquit\n");
    assert!(text.contains("250  at added.to:17 in main"), "{text}");
    assert!(text.contains("at added.to:17 in main (`total` became 350 on this line)"), "{text}");
    assert!(!text.contains("in cents"), "{text}");
    // And so in a session that records its history as it runs, where the
    // lines of a call do not change the caller's bindings either.
    let program = format!(
        "{cents}fn main() {{
    var total = 0
    for sale in [\"tea,250\", \"cake,4.00\", \"water,100\"] {{
        total += cents(sale)
    }}
    console.println(\"total {{total}}\")
}}
"
    );
    std::fs::write(dir.join("listed.to"), program).unwrap();
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "listed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "record\nbreak listed.to:18\ncontinue\nwhy total\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("`total` became 350 on this line"), "{text}");
    assert!(text.contains("`total` was 250, from listed.to:16 in main"), "{text}");
    assert!(!text.contains("in cents"), "{text}");
    // A binding of a function called again has the values of this call
    // alone: where it has none yet, not the last call's.
    let program = format!(
        "{cents}fn main() {{\n    var total = 0\n    for {{\n        match console.readLine() {{\n            some(sale) => {{\n                let amount = cents(sale)\n                total += amount\n            }}\n            none => break\n        }}\n    }}\n    console.println(\"total {{total}}\")\n}}\n"
    );
    let commands = "break kept.to:24\ncontinue\nlast amount == 0\nwhy amount\norigins amount\nquit\n";
    let text = replayed(&dir, "kept", &program, commands);
    assert!(text.contains("at kept.to:5 in cents (`amount` became \"4.00\" on this line)"), "{text}");
    assert!(text.contains("error: `amount` has no value here yet"), "{text}");
    assert!(!text.contains("\"250\""), "{text}");
    // A value that stays the same from one turn to the next came from where
    // it last changed: a scan that starts at a checkpoint where a line goes
    // on after a call, as this breakpoint's, saw it before it began.
    let program = "import std.console\n\nfn main() {\n    let rolls = [4, 5, 5, 6]\n    var total = 0\n    for i in 0..4 {\n        let roll = rolls[i]\n        total += roll\n        console.println(\"{i}: {roll}\")\n    }\n    console.println(\"total {total}\")\n}\n";
    let commands = "break repeated.to:9\ncontinue\ncontinue\ncontinue\ncontinue\nreverse\nwhy total\nquit\n";
    let text = replayed(&dir, "repeated", program, commands);
    assert!(text.contains("`roll` was 5, from repeated.to:7 in main"), "{text}");
    assert!(text.contains("`total` was 9, from repeated.to:8 in main"), "{text}");
}

#[test]
fn a_line_stops_once_however_many_blocks_it_takes() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-one-stop");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.http\n\nfn main(): !http.HttpError {\n    var app = http.App()\n    app.get(\n        \"/hit\",\n        (_) {\n            let s = 1\n            http.Reply.text(\"hit {s}\")\n        },\n    )\n    let reply = app.client().get(\"/hit\")?\n    console.println(\"{reply.status()}\")\n}\n";
    std::fs::write(dir.join("once.to"), program).unwrap();
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "once.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "break once.to:10\ncontinue\ncontinue\ncontinue\ncontinue\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(text.matches("stopped at once.to:10").count(), 1, "{text}");
    assert!(text.contains("200"), "{text}");
    // Nor does a step from it stay on it.
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "once.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "break once.to:10\ncontinue\nnext\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(text.matches("stopped at once.to:10").count(), 1, "{text}");
    // Where the ways of a `??` or of a map's entry meet, and a loop's test
    // after its step, built after the code that leads to them.
    let program = "import std.console\n\nfn main() {\n    var counts: Map[String, Int] = [:]\n    var other: Map[String, Int] = [:]\n    for word in [\"to\", \"be\"] {\n        counts[word] = (counts[word] ?? 0) + 1\n        other[word, default: 0] += 1\n    }\n    console.println(\"{counts} {other}\")\n}\n";
    std::fs::write(dir.join("joined.to"), program).unwrap();
    let debug = |commands: &str| {
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "joined.to"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
        String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap()
    };
    let text = debug("break joined.to:7\nbreak joined.to:8\ncontinue\ncontinue\ncontinue\ncontinue\ncontinue\n");
    let stops: Vec<&str> = text.lines().filter(|line| line.contains("stopped at")).collect();
    assert_eq!(stops.len(), 4, "{text}");
    assert!(stops.iter().step_by(2).all(|stop| stop.contains("joined.to:7")), "{text}");
    let text = debug("break joined.to:8\ncontinue\nnext\nprint other\nquit\n");
    assert!(text.contains("stopped at joined.to:6 in main (step)"), "{text}");
    assert!(text.contains("other: Map[String, Int] = [\"to\": 1]"), "{text}");
    // The loop's line once a turn, and once more for the test that ends it.
    let text = debug("break joined.to:6\ncontinue\ncontinue\ncontinue\ncontinue\ncontinue\n");
    assert_eq!(text.matches("stopped at joined.to:6").count(), 3, "{text}");
    // What the line did by its probe that goes on is the line's: `why`
    // gives the line, with the entry's value whole.
    let text = debug("record\nbreak joined.to:8 if word == \"be\"\ncontinue\nnext\nwhy other\nquit\n");
    assert!(text.contains("`other` became [\"to\": 1, \"be\": 1] on this line"), "{text}");
    assert!(!text.contains("\"be\": 0"), "{text}");
    // And so in a replay of the run.
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "joined.rec", "joined.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let mut replay = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "joined.rec"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "break joined.to:8 if word == \"be\"\ncontinue\nnext\nwhy other\nquit\n";
    std::io::Write::write_all(&mut replay.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(replay.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("`other` became [\"to\": 1, \"be\": 1] on this line"), "{text}");
    assert!(!text.contains("\"be\": 0"), "{text}");
    // A value a call gave comes from the line of the function that made
    // it, which its causes go on from.
    let program = "import std.console\n\nfn shout(text: String): String {\n    text.toUpper()\n}\n\nfn main() {\n    var counts: Map[String, Int] = [:]\n    for each in [\"to\", \"be\"] {\n        let word = shout(each)\n        counts[word, default: 0] += 1\n    }\n    console.println(\"{counts}\")\n}\n";
    std::fs::write(dir.join("shouted.to"), program).unwrap();
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "shouted.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "record\nbreak shouted.to:11 if word == \"BE\"\ncontinue\nnext\nwhy counts\nquit\n";
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("`word` was \"BE\", from shouted.to:4 in shout"), "{text}");
    // And so in a replay.
    let recorded = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "shouted.rec", "shouted.to"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let mut replay = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "shouted.rec"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = "break shouted.to:11 if word == \"BE\"\ncontinue\nnext\nwhy counts\nquit\n";
    std::io::Write::write_all(&mut replay.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let text = String::from_utf8(replay.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("`word` was \"BE\", from shouted.to:4 in shout"), "{text}");
}

/// The processes of these process groups, from /proc, as each says it in
/// its `stat`, which emulation keeps as it is; a zombie, which no one has
/// reaped, as in a container whose first process does not, ran.
fn in_groups(groups: &[i32]) -> Vec<i32> {
    let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // After the name: the state, the parent and the group.
            let fields: Vec<&str> = stat.rsplit_once(") ").map_or(Vec::new(), |(_, rest)| rest.split(' ').collect());
            fields.len() > 2 && fields[0] != "Z" && fields[2].parse().is_ok_and(|group: i32| groups.contains(&group))
        })
        .collect()
}

/// Until `holds` does, which `what` names.
fn soon(what: &str, holds: impl Fn() -> bool) {
    until(what, || holds().then_some(()))
}

/// The processes `pid` started, as `pgrep -P` lists them.
fn children(pid: u32) -> Vec<i32> {
    let listed = common::command("pgrep").args(["-P", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&listed.stdout).lines().filter_map(|line| line.trim().parse().ok()).collect()
}

/// Whether a process ended: no process has its pid, or one that ended
/// and that no one reaped, as in a container whose first process does not.
fn ended(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } != 0 {
        return true;
    }
    // BusyBox's `ps`, which is Alpine's, takes no process.
    if cfg!(target_os = "linux") {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
        return stat.map_or(true, |stat| stat.rsplit_once(") ").is_none_or(|(_, state)| state.starts_with(['Z', 'X'])));
    }
    let state = common::command("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&state.stdout).trim_start().starts_with('Z')
}

const ENDLESS: &str = "import std.console\nimport std.time\n\nfn main() {\n    let start = time.now()\n    var round = 0\n    for start.elapsed() < time.seconds(60) {\n        round += 1\n        console.println(\"round {round}\")\n        time.sleep(time.milliseconds(20))\n    }\n}\n";

/// A debugger ended by SIGTERM or SIGHUP, as a script, an editor or a
/// closed terminal ends it, ends the program it started, as `quit` does,
/// which would otherwise run on alone in a group of its own; and so does
/// the editor's adapter, and when its input ends with no `disconnect`, as
/// when the editor is killed. A program the adapter attached to goes on.
#[test]
fn a_debugger_ended_by_a_signal_ends_its_program() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-ended");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("endless.to"), ENDLESS).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "endless.to", "--debug", "--output", "endless"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // By its bare name, which is in this directory and not on PATH.
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        let errors = common::Errors::of("tondo debug");
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "endless"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(errors.file())
            .spawn()
            .unwrap();
        let program = until("the debugged program", || children(debugger.id()).first().copied());
        unsafe { libc::kill(debugger.id() as i32, signal) };
        let status = debugger.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(signal), "{status}");
        soon(&format!("the program's end after signal {signal}"), || ended(program));
    }
    type End = fn(&mut Adapter) -> bool;
    let ends: [(&str, End); 2] = [("SIGTERM", Adapter::terminate), ("the end of its input", Adapter::leave)];
    // The editor's adapter, with what it launched, which writes nothing: a
    // write would end it, as nobody reads its output once the adapter ends.
    std::fs::write(dir.join("quiet.to"), "import std.time\n\nfn main() {\n    time.sleep(time.minutes(5))\n}\n")
        .unwrap();
    for (how, end) in ends {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.ask("launch", json!({ "program": "quiet.to", "cwd": dir }));
        adapter.ask("configurationDone", json!({}));
        let program = until("the adapter's program", || children(adapter.id()).first().copied());
        assert!(end(&mut adapter), "the adapter never ended after {how}");
        soon(&format!("the end of the adapter's program after {how}"), || ended(program));
    }
    // A program it attached to, stopped at a breakpoint, goes on.
    let printed = dir.join("printed");
    let mut running = Started::new(
        common::command(dir.join("endless"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdout(std::fs::File::create(&printed).unwrap())
            .spawn()
            .unwrap(),
    );
    let lines = || std::fs::read_to_string(&printed).unwrap_or_default().lines().count();
    soon("a line of the program", || lines() > 0);
    for (how, end) in ends {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.ask("attach", json!({ "processId": running.id(), "cwd": dir }));
        let source = dir.join("endless.to");
        adapter.ask("setBreakpoints", json!({ "source": { "path": source }, "breakpoints": [{ "line": 9 }] }));
        adapter.ask("configurationDone", json!({}));
        let stop = adapter.until("stopped");
        assert_eq!(stop["reason"], "breakpoint", "{stop}");
        // Time is what is under test: a line written before the stop may reach
        // the file after it, on a machine with little CPU, and what counts is
        // that no more come meanwhile.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let stopped = lines();
        // Time is what is under test: a program that went on would print.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(lines(), stopped, "the program went on at its breakpoint");
        assert!(end(&mut adapter), "the adapter never ended after {how}");
        soon("a line of the program once its debugger is gone", || lines() > stopped);
        assert!(running.try_wait().unwrap().is_none(), "the program the adapter attached to ended");
    }
    let _ = running.kill();
    let _ = running.wait();
}

/// A test that drops its adapter while the program it launched runs, as
/// one that fails before its end does, after `disconnect` or without it,
/// leaves no program running: a program left behind would outlive the
/// test, holding what the test's process held.
#[test]
fn a_dropped_adapter_ends_the_program_it_launched() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dropped-adapter");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // It ends by itself long past the cap, so that a program this test
    // fails to end does not run for ever.
    let program = "import std.time\n\nfn main() {\n    let start = time.now()\n    \
        for start.elapsed() < time.minutes(10) {\n        time.sleep(time.milliseconds(20))\n    }\n}\n";
    std::fs::write(dir.join("waiting.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "waiting.to", "--debug", "--output", "waiting"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for disconnected in [false, true] {
        let mut adapter = Adapter::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        adapter.ask("launch", json!({ "program": "waiting", "cwd": dir }));
        adapter.ask("configurationDone", json!({}));
        let program = until("the adapter's program", || children(adapter.id()).first().copied());
        if disconnected {
            adapter.ask("disconnect", json!({}));
        }
        drop(adapter);
        soon(&format!("the end of the program, disconnected: {disconnected}"), || ended(program));
    }
}

/// A `launch` that the adapter refuses once the program runs, as that of a build
/// without probes, ends the program: the editor has no session to end it with.
#[test]
fn a_refused_launch_ends_the_program_it_started() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("refused-launch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // It ends by itself long past the cap, as in the test above.
    let program = "import std.time\n\nfn main() {\n    let start = time.now()\n    \
        for start.elapsed() < time.minutes(10) {\n        time.sleep(time.milliseconds(20))\n    }\n}\n";
    std::fs::write(dir.join("waiting.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "waiting.to", "--output", "waiting"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // It says its pid, which the program keeps.
    common::script(&dir.join("waiting.sh"), "#!/bin/sh\necho $$ > pid\nexec ./waiting\n");
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    let refused = adapter.refused("launch", json!({ "program": "waiting.sh", "cwd": dir }));
    assert!(refused.contains("is debugged in a build with --debug"), "{refused}");
    let program = std::fs::read_to_string(dir.join("pid")).unwrap().trim().parse().unwrap();
    soon("the end of the program", || ended(program));
}

/// A task a logpoint holds goes on as soon as the tool that holds it
/// ends, even when the logpoint ended with its last time.
#[test]
fn a_held_task_goes_on_when_its_tool_ends() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logpoint-held");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("endless.to"), ENDLESS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "endless.to", "--output", "endless"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let printed = dir.join("printed");
    let mut running = Started::new(
        common::command(dir.join("endless"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdout(std::fs::File::create(&printed).unwrap())
            .spawn()
            .unwrap(),
    );
    let lines = || std::fs::read_to_string(&printed).unwrap_or_default().lines().count();
    soon("a line of the program", || lines() > 0);
    let pid = running.id().to_string();
    // It serves the tools from before `main`, which printed its line.
    let errors = common::Errors::of("tondo logpoint");
    let mut tool = common::command(tondo)
        .args(["logpoint", &pid, "endless.to:9", "{round}", "--stop", "60"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(tool.stdout.take().unwrap());
    let mut line = String::new();
    // The tool says the round first, which the line it stands at prints.
    let mut round = None;
    while !line.contains("stands here") {
        line.clear();
        assert!(said.read_line(&mut line).unwrap() > 0, "a logpoint that holds its task");
        round = round.or(line.trim().parse::<usize>().ok());
    }
    let round = round.expect("the round the task stands at");
    // Time is what is under test: a task that went on would print its
    // round. The lines of the rounds before may come only now, as a program
    // does not deliver what it prints at once.
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(lines() < round, "the task went on while its tool held it at round {round}: {} lines", lines());
    unsafe { libc::kill(tool.id() as i32, libc::SIGTERM) };
    tool.wait().unwrap();
    soon("the line of its round once its tool ended", || lines() >= round);
    let _ = running.kill();
    let _ = running.wait();
}

/// A program for a stop on the line that ends with `// here`, and that stop.
/// The program says on its standard error that its `main` runs, as it serves
/// the tools from before, when it does not know its places yet. It starts
/// what it does once told on its standard input, which `stopped` tells it
/// when the tool said that the logpoint is in place, and that returns when
/// the tool said that the task stands there.
struct StopHere {
    dir: PathBuf,
    program: Started,
    line: usize,
}

impl StopHere {
    fn build(name: &str, program: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stops.to"), program).unwrap();
        let built = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "stops.to", "--output", "stops"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        dir
    }

    fn start(dir: &Path, workers: &str, output: Stdio) -> StopHere {
        let started = common::command(dir.join("stops"))
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_WORKERS", workers)
            .stdin(Stdio::piped())
            .stdout(output)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut started = Started::new(started);
        let mut said = String::new();
        BufReader::new(started.stderr.take().unwrap()).read_line(&mut said).unwrap();
        assert_eq!(said, "ready\n");
        let program = std::fs::read_to_string(dir.join("stops.to")).unwrap();
        let line = program.lines().position(|line| line.ends_with("// here")).unwrap() + 1;
        StopHere { dir: dir.into(), program: started, line }
    }

    fn stopped(&mut self) -> Started {
        let pid = self.program.id();
        let mut tool = Started::new(
            common::command(env!("CARGO_BIN_EXE_tondo"))
                .args(["logpoint", &pid.to_string(), &format!("stops.to:{}", self.line), "--stop", "300"])
                .args(["--for", "300"])
                .current_dir(&self.dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(tool.stderr.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.contains("a logpoint on stops.to"), "{line}");
        self.program.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
        let mut said = BufReader::new(tool.stdout.take().unwrap());
        while !line.contains("stands here") {
            line.clear();
            assert!(said.read_line(&mut line).unwrap() > 0, "a task that stands");
        }
        tool.stdout = Some(said.into_inner());
        tool
    }
}

/// A program that computes in a loop with no safe point does not stop for a
/// logpoint, and the tool says that reason and what gives the loop one, as
/// asking again does not help while it runs.
#[test]
fn a_loop_without_a_safe_point_says_why_it_takes_no_logpoint() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let program = "import std.console\nimport std.time\n\n\
        fn main() {\n    console.eprintln(\"ready\")\n    let start = time.now()\n    var turns = 0\n    \
        for start.elapsed() < time.seconds(3600) {\n        turns += 1\n    }\n    \
        console.println(\"{turns}\") // here\n}\n";
    let stops = StopHere::start(&StopHere::build("stop-never", program), "4", Stdio::null());
    let pid = stops.program.id().to_string();
    let line = format!("stops.to:{}", stops.line);
    // The tool may come before the loop starts, and then waits for a hit.
    let refused = until("the refusal", || {
        let said = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["logpoint", &pid, &line, "--for", "1"])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&said.stderr).into_owned();
        said.contains("did not stop for the logpoint").then_some(said)
    });
    assert!(refused.contains("a thread ran on without a safe point"), "{refused}");
    assert!(refused.contains("`tasks.checkpoint()` in it is one"), "{refused}");
}

/// A logpoint set before such a loop, whose tool goes while the loop runs,
/// cannot be taken out then: the program still answers the tools, `ps`, a
/// dump and another logpoint, which hears why it is refused.
#[test]
fn a_loop_without_a_safe_point_keeps_no_tool_waiting_for_one_that_left() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let program = "import std.console\nimport std.time\n\n\
        fn main() {\n    console.eprintln(\"ready\")\n    let _ = console.readLine()\n    \
        console.print(\"loops\\n\")\n    let _ = console.flush()\n    let start = time.now()\n    var turns = 0\n    \
        for start.elapsed() < time.seconds(3600) {\n        turns += 1\n    }\n    \
        console.println(\"{turns}\") // here\n}\n";
    let mut stops = StopHere::start(&StopHere::build("stop-left", program), "4", Stdio::piped());
    let pid = stops.program.id().to_string();
    let line = format!("stops.to:{}", stops.line);
    let tool = |args: &[&str]| common::command(env!("CARGO_BIN_EXE_tondo")).args(args).output().unwrap();
    let mut left = Started::new(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["logpoint", &pid, &line, "--for", "3600"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut said = String::new();
    BufReader::new(left.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.contains("a logpoint on stops.to"), "{said}");
    stops.program.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
    let mut printed = BufReader::new(stops.program.stdout.take().unwrap());
    said.clear();
    printed.read_line(&mut said).unwrap();
    assert_eq!(said, "loops\n");
    // Killed, it closes its connection, which the program hears before what
    // the next tool asks.
    left.kill().unwrap();
    left.wait().unwrap();
    // Again and again, as a tool gives up soon on a program that a busy
    // machine does not run.
    until("the refusal", || {
        let refused = tool(&["logpoint", &pid, &line, "--for", "1"]);
        String::from_utf8_lossy(&refused.stderr).contains("did not stop for the logpoint").then_some(())
    });
    until("its row", || {
        String::from_utf8_lossy(&tool(&["ps"]).stdout).lines().any(|r| r.starts_with(&pid)).then_some(())
    });
    let dump = stops.dir.join("left.json");
    until("a dump", || tool(&["dump", &pid, "--output", dump.to_str().unwrap()]).status.success().then_some(()));
    assert!(std::fs::read_to_string(&dump).unwrap().contains("stops.to"));
}

/// What a program printed before a breakpoint is out when the tool hears of
/// the stop, with another task at work, which leaves no worker idle to
/// deliver it (decision 464).
#[test]
fn what_was_printed_before_a_stop_is_out_when_its_tool_hears_of_it() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let program = "import std.console\nimport std.tasks\n\n\
        fn works() {\n    for true {\n        tasks.checkpoint()\n    }\n}\n\n\
        fn main() {\n    console.eprintln(\"ready\")\n    let _ = console.readLine()\n    spawn detached works()\n    console.print(\"before the stop\")\n    \
        console.println(\", after it\") // here\n}\n";
    let dir = &StopHere::build("stop-printed", program);
    std::thread::scope(|scope| {
        for workers in ["1", "4"] {
            scope.spawn(move || {
                let printed = dir.join(format!("printed-{workers}"));
                let output = std::fs::File::create(&printed).unwrap();
                let mut stops = StopHere::start(dir, workers, output.into());
                let _tool = stops.stopped();
                assert_eq!(std::fs::read_to_string(&printed).unwrap(), "before the stop", "{workers} workers");
            });
        }
    });
}

/// The same in a debug build and a live one, whose output is delivered at
/// each line: the part of a line before the breakpoint is out too.
#[test]
fn what_was_printed_before_a_stop_is_out_in_a_debug_build_and_a_live_one() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console\nimport std.tasks\n\n\
        fn works() {\n    for true {\n        tasks.checkpoint()\n    }\n}\n\n\
        fn main() {\n    console.eprintln(\"ready\")\n    let _ = console.readLine()\n    spawn detached works()\n    \
        console.print(\"before the stop\")\n    console.println(\", after it\")\n}\n";
    std::thread::scope(|scope| {
        for how in ["--debug", "--live"] {
            scope.spawn(move || {
                let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-printed{how}"));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("stops.to"), program).unwrap();
                let printed = dir.join("printed");
                // `tondo run` becomes the program it runs.
                let mut running = Started::new(
                    common::command(env!("CARGO_BIN_EXE_tondo"))
                        .args(["run", how, "stops.to"])
                        .current_dir(&dir)
                        .env("TONDO_DIAGNOSTICS", "1")
                        .stdin(Stdio::piped())
                        .stdout(std::fs::File::create(&printed).unwrap())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap(),
                );
                let mut errors = BufReader::new(running.stderr.take().unwrap());
                let mut said = String::new();
                while !said.ends_with("ready\n") {
                    assert!(errors.read_line(&mut said).unwrap() > 0, "{how}: {said}");
                }
                let mut adapter = Adapter::start();
                adapter.ask("initialize", json!({ "adapterID": "tondo" }));
                adapter.ask("attach", json!({ "processId": running.id(), "cwd": dir }));
                let source = json!({ "path": dir.join("stops.to") });
                adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [{ "line": 15 }] }));
                adapter.ask("configurationDone", json!({}));
                running.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
                let stop = adapter.until("stopped");
                assert_eq!(stop["reason"], "breakpoint", "{how}: {stop}");
                assert_eq!(std::fs::read_to_string(&printed).unwrap(), "before the stop", "{how}");
            });
        }
    });
}

/// A stop does not wait for whoever reads the program's output, who may be
/// waiting for the stop: with a pipe nobody reads, nearly full as the task
/// stops, the tool hears of it, and what the program printed comes whole
/// once read, in order, whichever delivery each part went with.
#[test]
fn a_stop_does_not_wait_for_the_reader_of_the_output() {
    if !cfg!(target_os = "linux") {
        return;
    }
    // A pipe holds 64 KiB: the first lines go whole, and the next, short of
    // what the buffer delivers by itself, do not fit.
    let program = "import std.console\nimport std.tasks\n\n\
        fn works() {\n    for true {\n        tasks.checkpoint()\n    }\n}\n\n\
        fn lines(from: Int, to: Int) {\n    for line in from..to {\n        \
        console.println(\"line {line} of what the program printed before it stops\")\n    }\n}\n\n\
        fn main() {\n    console.eprintln(\"ready\")\n    let _ = console.readLine()\n    spawn detached works()\n    lines(0, 1000)\n    \
        let _ = console.flush()\n    lines(1000, 2000)\n    \
        console.println(\"after it\") // here\n}\n";
    let dir = &StopHere::build("stop-unread", program);
    std::thread::scope(|scope| {
        for workers in ["1", "4"] {
            scope.spawn(move || {
                let mut stops = StopHere::start(dir, workers, Stdio::piped());
                let mut tool = stops.stopped();
                let _ = tool.kill();
                let mut read = String::new();
                stops.program.stdout.take().unwrap().read_to_string(&mut read).unwrap();
                let lines = (0..2000).map(|line| format!("line {line} of what the program printed before it stops\n"));
                let whole = lines.chain(["after it\n".to_string()]).collect::<String>();
                assert!(read == whole, "{workers} workers: {} bytes of {}", read.len(), whole.len());
            });
        }
    });
}

/// The start of a program that computes until the file `go` is there.
const UNTIL_TOLD: &str = "import std.console
import std.fs
import std.time

fn main() {
    var round = 0
    var told = false
    for not told {
        round = round + 1
        if round % 2000 == 0 {
            time.sleep(time.milliseconds(1))
            told = fs.exists(\"go\")
        }
    }
    console.println(\"rounds {round}\")
";

/// A run whose end was recorded, and the copies of the program that hold it,
/// which wait for a replay long after the run: they end with the test.
struct Recorded {
    status: std::process::ExitStatus,
    printed: String,
    said: String,
    held: Vec<i32>,
}

impl Drop for Recorded {
    fn drop(&mut self) {
        // Each is a group of its own, with the copies a replay made of it.
        for &copy in &self.held {
            unsafe { libc::kill(-copy, libc::SIGKILL) };
        }
    }
}

/// Records the end of a run of `file`, which starts with `UNTIL_TOLD`, in
/// `name`, and has it end once the recording let its start go.
#[must_use = "the copies that hold the end go with it"]
fn record_its_end(dir: &Path, name: &str, file: &str) -> Recorded {
    let _ = std::fs::remove_file(dir.join("go"));
    let child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", name, "--last", "200ms", "--hold", "2m", file])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let child = Started::new(child);
    until("the start of the run let go", || {
        let held = std::fs::read_to_string(dir.join(name).join("held")).ok()?;
        (!held.starts_with("0 0\n") && !dir.join(name).join("calls").exists()).then_some(())
    });
    std::fs::write(dir.join("go"), "").unwrap();
    let ran = common::ended(child.take(), "the recorded run");
    let held = std::fs::read_to_string(dir.join(name).join("held")).unwrap();
    let held = held.lines().filter_map(|line| line.split_once(' ')?.1.parse().ok()).filter(|&pid| pid > 1).collect();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Recorded { status: ran.status, printed: text(&ran.stdout), said: text(&ran.stderr), held }
}

/// A copy that a recording keeps goes on as the program, under a number of its own: past
/// an `exec` that failed in the run it gives that error, and starts nothing, though the
/// program that was not there is there by then.
#[test]
fn going_back_in_the_end_of_a_run_starts_no_program() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-last-exec");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = format!(
        "import std.process\n{UNTIL_TOLD}    match process.command(\"./later\").exec() {{\n        \
         err(error) => console.println(\"failed: {{error}}\")\n    }}\n    round = round + 1\n    \
         panic(\"the end\")\n}}\n"
    );
    std::fs::write(dir.join("fails.to"), &source).unwrap();
    let ran = record_its_end(&dir, "fail", "fails.to");
    assert!(!ran.status.success());
    // Some of it is only in the copies.
    assert!(!dir.join("fail/calls").exists());
    std::fs::write(dir.join("later"), "#!/bin/sh\necho later >> ran\n").unwrap();
    std::fs::set_permissions(dir.join("later"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "fail"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = source.lines().position(|line| line == "    round = round + 1").unwrap() + 1;
    let commands = format!("break fails.to:{line}\ncontinue\nback 2\ncontinue\nquit\n");
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
    let told = String::from_utf8(debugger.wait_with_output().unwrap().stdout).unwrap();
    let stops = format!("stopped at fails.to:{line} in main (breakpoint 1)");
    assert_eq!(told.matches(&stops).count(), 2, "{told}");
    assert!(!dir.join("ran").exists(), "a copy started the program: {told}");
}

/// The end of a run that `--last` keeps is in copies of the program, which would
/// have its maps of files too, and not what these held: from its first map on
/// there are no more. A replay reads what the run read, and leaves the file as
/// it is by then, whether the run mapped it before its first copy or after two.
#[test]
fn a_replay_of_the_end_of_a_run_leaves_the_files_it_mapped() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let maps = "    let file = unix.open(\"mapped\", unix.O_RDWR)?\n    \
                let write = unix.PROT_READ | unix.PROT_WRITE\n    \
                let all = unsafe { unix.Mapping.of(ref file, 5, write, unix.MAP_SHARED)? }\n";
    // Time is what is under test: that no copy is taken in several times what is
    // kept, though the run passes probes enough for one to be due.
    let goes_on = "    let started = time.now()\n    var last = 0\n    var going = true\n    \
                   for going {\n        round = round + 1\n        if round % 2000 == 0 {\n            \
                   time.sleep(time.milliseconds(5))\n            \
                   last = Int(unsafe { all.pointer().read() })\n            \
                   unsafe { all.pointer().write(Byte(last % 90 + 1) ?? 0) }\n            \
                   going = started.elapsed() < time.seconds(1)\n        }\n    }\n    \
                   console.println(\"saw {last}\")\n    panic(\"the end\")\n}\n";
    let until_told = UNTIL_TOLD
        .replace("import std.time\n", "import std.os\nimport std.os.unix\nimport std.time\n")
        .replace("fn main() {", "fn main(): !os.Errno {");
    let programs = [
        ("after", format!("{until_told}{maps}{goes_on}")),
        (
            "before",
            format!(
                "import std.console\nimport std.os\nimport std.os.unix\nimport std.time\n\n\
                            fn main(): !os.Errno {{\n    var round = 0\n{maps}{goes_on}"
            ),
        ),
    ];
    for (name, source) in programs {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("debug-last-maps-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mapped"), "aaaaa").unwrap();
        std::fs::write(dir.join("maps.to"), source).unwrap();
        let args = ["run", "--record", "maps", "--last", "200ms", "--hold", "2m", "maps.to"];
        let (_copies, ran) = match name {
            "after" => {
                let copies = record_its_end(&dir, "maps", "maps.to");
                let printed = copies.printed.clone();
                (Some(copies), printed)
            }
            _ => {
                let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
                assert!(String::from_utf8_lossy(&ran.stderr).contains("the end"), "{ran:?}");
                (None, String::from_utf8(ran.stdout).unwrap())
            }
        };
        assert_eq!(dir.join("maps/calls").exists(), name == "before", "{name}: the start of the run");
        let saw = ran.lines().find(|line| line.starts_with("saw ")).expect("what the run saw").to_string();
        std::fs::write(dir.join("mapped"), "ZZZZZ").unwrap();
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--replay", "maps"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), b"continue\nquit\n").unwrap();
        let replayed = common::ended(debugger, "the replay of the end");
        let said = String::from_utf8_lossy(&replayed.stdout).into_owned() + &String::from_utf8_lossy(&replayed.stderr);
        assert_eq!(std::fs::read(dir.join("mapped")).unwrap(), b"ZZZZZ", "{name}: {said}");
        assert!(said.lines().any(|line| line == saw), "{name}: {saw}: {said}");
        assert!(said.contains("the end") && !said.contains("the replay ends here"), "{name}: {said}");
    }
}

/// A failed run has its report however long ago the oldest copy was taken, as a replay
/// does not wait: what counts is what it took of the processor from there, which the
/// recording says.
#[test]
fn a_quiet_run_has_its_report() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-last-quiet");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Time is what is under test: more than 10 s on the clock.
    let source = format!("{UNTIL_TOLD}    time.sleep(time.seconds(11))\n    panic(\"the end\")\n}}\n");
    std::fs::write(dir.join("quiet.to"), source).unwrap();
    let ran = record_its_end(&dir, "quiet", "quiet.to");
    assert!(ran.said.contains("what the end of the run held is in quiet/report.txt"), "{}", ran.said);
    let busy = std::fs::read(dir.join("quiet/busy")).unwrap();
    let [oldest, end] = [0, 8].map(|at| u64::from_le_bytes(busy[at..at + 8].try_into().unwrap()));
    assert!(0 < oldest && oldest < end, "{oldest} {end}");
}

/// A run that became another with `exec` has its report, however busy the other is: what
/// that one takes of the processor is not to be replayed. One killed after an `exec` that
/// failed did not end there.
#[test]
fn the_report_of_a_run_counts_nothing_of_the_program_it_became() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-last-becomes");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run = |name: &str, last: &str| {
        let source = format!(
            "import std.console\nimport std.process\n\nfn main() {{\n    console.println(\"own\")\n    \
             assert(process.command(\"./later\").exec().isErr())\n    {last}\n}}\n"
        );
        std::fs::write(dir.join(format!("{name}.to")), source).unwrap();
        let mut tondo = common::command(env!("CARGO_BIN_EXE_tondo"));
        let tondo = tondo.args(["run", "--record", name, "--last", "1s", &format!("{name}.to")]);
        let ran = tondo.current_dir(&dir).output().unwrap();
        assert!(!ran.status.success());
        (String::from_utf8_lossy(&ran.stderr).into_owned(), std::fs::read(dir.join(name).join("busy")).unwrap())
    };
    // The system ends it once it took 12 s of the processor, as over 10 s give no report.
    let busy = r#"_ = process.command("sh", "-c", "ulimit -t 12; while :; do :; done").exec()"#;
    let (said, _) = run("becomes", busy);
    assert!(said.contains("what the end of the run held is in becomes/report.txt"), "{said}");
    let (said, busy) = run("killed", r#"_ = process.command("sh", "-c", "kill -9 $PPID").run()"#);
    assert_eq!(busy, [0; 16], "{said}");
}

/// The last copies of a run that takes no more, as it mapped a file, live for
/// as long as it does, past what `--hold` says: they are its recording.
#[test]
fn a_run_that_mapped_a_file_keeps_its_last_copies() {
    let imports = "import std.os\nimport std.os.unix\nimport std.time\n";
    let body = "    let file = unix.open(\"mapped\", unix.O_RDONLY)?
    let all = unsafe { unix.Mapping.of(ref file, 5, unix.PROT_READ, unix.MAP_PRIVATE)? }
    console.println(\"goes on {all.length()}\")
";
    keeps_its_last_copies("debug-last-map", imports, ": !os.Errno", body);
}

/// The same of one that started a thread of C.
#[test]
fn a_run_with_a_thread_of_c_keeps_its_last_copies() {
    let imports = "import std.ffi
import std.time

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

unsafe fn nothing(argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    argument
}
";
    let body = "    unsafe {
        let thread = ffi.allocate[UInt64]()
        pthread_create(thread, none, nothing, none)
        ffi.free(thread)
    }
    console.println(\"goes on 5\")
";
    keeps_its_last_copies("debug-last-thread", imports, "", body);
}

fn keeps_its_last_copies(name: &str, imports: &str, gives: &str, body: &str) {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("mapped"), "aaaaa").unwrap();
    let until_told =
        UNTIL_TOLD.replace("import std.time\n", imports).replace("fn main() {", &format!("fn main(){gives} {{"));
    let source = format!(
        "{until_told}{body}    for not fs.exists(\"end\") {{\n        time.sleep(time.milliseconds(5))\n    }}\n    panic(\"the end\")\n}}\n"
    );
    std::fs::write(dir.join("long.to"), source).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "--record", "long", "--last", "200ms", "--hold", "1s", "long.to"])
        .current_dir(&dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut printed = BufReader::new(child.stdout.take().unwrap());
    let child = Started::new(child);
    let held = || std::fs::read_to_string(dir.join("long/held")).ok();
    until("the start of the run let go", || held().filter(|held| !held.starts_with("0 0\n")));
    std::fs::write(dir.join("go"), "").unwrap();
    let mut line = String::new();
    while line != "goes on 5\n" {
        line.clear();
        assert!(printed.read_line(&mut line).unwrap() > 0, "the run ended before it went on");
    }
    let copies: Vec<i32> = held()
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once(' ')?.1.parse().ok())
        .filter(|&pid| pid > 1)
        .collect();
    assert!(!copies.is_empty());
    // Time is what is under test: that several times what they wait ends none.
    std::thread::sleep(Duration::from_secs(4));
    // One that ended is still there, dead, until its parent, the run, does.
    let lives = |copy: &i32| !ended(*copy);
    let left: Vec<bool> = copies.iter().map(lives).collect();
    // It fails, which leaves them to their time, from then on.
    std::fs::write(dir.join("end"), "").unwrap();
    assert!(!common::ended(child.take(), "the long run").status.success());
    assert!(left.iter().all(|&left| left), "{left:?}");
    until("the end of the copies", || (!copies.iter().any(lives)).then_some(()));
}

/// The editor that asks for a stop at the entry of a recording that let its
/// start go has it where the recording starts, in the task that stands there,
/// and `configurationDone` leaves it so.
#[test]
fn stop_on_entry_holds_a_recording_of_the_end_of_a_run() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("entry-held");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Task 1 waits for the one that stands.
    let turns = UNTIL_TOLD.replace("fn main() {", "fn turns() {");
    let program = format!(
        "{turns}}}\n\nfn main() {{\n    let job = spawn turns()\n    job.wait()\n    let few = [1]\n    \
        let at = few.length()\n    console.println(\"{{few[at]}}\")\n}}\n"
    );
    std::fs::write(dir.join("held.to"), program).unwrap();
    let _recorded = record_its_end(&dir, "rec", "held.to");
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "rec", "cwd": dir, "stopOnEntry": true }));
    // A program whose stop is lost ends, and the test with it.
    adapter.ask("configurationDone", json!({}));
    let stop = adapter.until("stopped");
    assert_eq!(stop["reason"], "entry", "{stop}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": stop["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["name"], "turns", "{stop} {stack}");
    // Only a program that still stands takes a step.
    adapter.ask("next", json!({ "threadId": stop["threadId"] }));
    let step = adapter.until("stopped");
    assert_eq!(step["reason"], "step", "{step}");
    adapter.ask("disconnect", json!({ "terminateDebuggee": true }));
}

/// A replay's debugger ended by a signal ends the copies it made, and
/// leaves those the recording holds.
#[test]
fn a_replay_ended_by_a_signal_ends_its_copies() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-replay-ended");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crashes.to"), format!("{UNTIL_TOLD}    panic(\"the end\")\n}}\n")).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let ran = record_its_end(&dir, "crash", "crashes.to");
    assert!(!ran.status.success());
    let held = &ran.held;
    let errors = common::Errors::of("tondo debug");
    let mut debugger = common::command(tondo)
        .args(["debug", "--replay", "crash"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), b"continue\nback\n").unwrap();
    // A held copy is a group of its own, and the copies a replay makes of it
    // are in it.
    let copies = || in_groups(held).into_iter().filter(|pid| !held.contains(pid)).collect::<Vec<i32>>();
    soon("the replay's copies", || copies().len() >= 2);
    unsafe { libc::kill(debugger.id() as i32, libc::SIGTERM) };
    debugger.wait().unwrap();
    // A copy the program made as the debugger ended, which it never heard
    // of, ends once it sees the debugger gone, in at most ten seconds.
    soon("the end of the replay's copies", || copies().is_empty());
    assert!(held.iter().all(|&pid| in_groups(held).contains(&pid)), "a held copy went");
}

/// The report of a run that failed says where the bindings its last line reads
/// came from, and not one whose name is a word of a text there: it looked for
/// each word, in replays of all that the recording held.
#[test]
fn a_report_follows_the_code_of_the_last_line() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("report-words");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console

fn main() {
    let end = 5
    var turns = 0
    for n in 0..100 {
        turns += n
    }
    console.println(\"{end}\")
    panic(\"the end, {turns}\")
}
";
    std::fs::write(dir.join("words.to"), source).unwrap();
    // Longer than the run, which is kept whole.
    let mut ran = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = ran.args(["run", "--record", "words", "--last", "1h", "words.to"]).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let report = std::fs::read_to_string(dir.join("words/report.txt")).unwrap();
    assert!(report.contains("the run ended in task 1, at words.to:10 in main"), "{report}");
    assert!(report.contains("  end = 5\n") && report.contains("  turns = 4950\n"), "{report}");
    assert!(
        report.contains("where `turns` came from: `turns` became 4950 on this line, at words.to:7 in main"),
        "{report}"
    );
    assert!(!report.contains("where `end` came from"), "{report}");
}

/// The report of a run longer than the copy of its replay kept nearest to its end
/// says where a value set near the end came from, and one set before every copy,
/// which it looks for from the start, once.
#[test]
fn a_report_finds_what_was_set_before_its_copies() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("report-copies");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "fn main() {
    var first = 1
    first += 6
    let rounds = 200_000
    var turns = 0
    for n in 0..rounds {
        turns = (turns + n) % 1_000_003
    }
    panic(\"{first} {turns}\")
}
";
    std::fs::write(dir.join("long.to"), source).unwrap();
    // Longer than the run, which is kept whole.
    let mut ran = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = ran.args(["run", "--record", "long", "--last", "1h", "long.to"]).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let report = std::fs::read_to_string(dir.join("long/report.txt")).unwrap();
    let from = |what: &str| report.lines().any(|line| line.contains(what));
    assert!(from("`first` came from: `first` became 7 on this line, at long.to:3 in main"), "{report}");
    assert!(from("`turns` came from: `turns` became 840003 on this line, at long.to:7 in main"), "{report}");
    // The end of the loop's range, which every turn of it reads.
    assert!(from("`rounds` was 200000, from long.to:4 in main"), "{report}");
}

/// The copies of the replay may be within a call: what its callers hold came from
/// their own lines, and not from the one of the call that ran first after the copy. An
/// argument that is the same in each call came from the line of its own.
#[test]
fn a_report_finds_what_the_callers_of_its_copies_set() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("report-callers");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "fn spin(rounds: Int): Int {
    var turns = 0
    for n in 0..rounds {
        turns = (turns + n) % 1_009
    }
    turns
}

fn step(k: Int, m: Int): Int {
    k + m
}

fn main() {
    let base = 7
    let early = step(base, 1)
    let spun = spin(100_000)
    let twice = [1, 2].map(n => n * base + spin(20_000))
    let last = step(base, early)
    let total = spun + base + twice[1] + last
    panic(\"total {total}\")
}
";
    std::fs::write(dir.join("call.to"), source).unwrap();
    let mut ran = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = ran.args(["run", "--record", "call", "--last", "1h", "call.to"]).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let report = std::fs::read_to_string(dir.join("call/report.txt")).unwrap();
    // Each place that a value of `name` came from, as the report has them.
    let places = |name: &str| {
        let was = format!("`{name}` was ");
        let causes = report.lines().filter(|line| line.contains(&was));
        let mut places: Vec<&str> =
            causes.filter_map(|line| line.split("from call.to:").nth(1)?.split(" (").next()).collect();
        places.dedup();
        places
    };
    assert_eq!(places("base"), ["14 in main"], "{report}");
    assert_eq!(places("spun"), ["6 in spin"], "{report}");
    assert_eq!(places("twice"), ["17 in main"], "{report}");
    assert_eq!(places("k"), ["18 in main", "15 in main"], "{report}");
}

/// A cell that refers to itself is shown once, and `...` where it comes again:
/// the report of a failed run has it, and a replay's `locals` and `call` answer.
/// Showing it had no end, and ended the program. Many cells that refer to each
/// other have ways through them without end, as good as a tree whose branches are the
/// same at each of 40 levels, and a list may be longer than the stack: all have
/// `<more>` where they go on, and no line is said to have given them their value. A type
/// with a `debug.View` is shown by it on the way. Cells wired otherwise are another text,
/// so the line that did it is found; and links that something else holds too are the same
/// text, so no line that only took hold of one is.
#[test]
fn a_cell_that_refers_to_itself_is_shown_once() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("shown-cycle");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.debug
import std.sync

type Node = { n: Int, next: sync.Mutex[Ref[Node]?] }

type Money = Int

impl debug.View[String] for Money {
    fn view(self): String {
        \"{self.value} coins\"
    }
}

type Buyer = { cost: Money, next: sync.Mutex[Ref[Buyer]?] }

type Hub = { near: sync.Mutex[Array[Ref[Hub]]] }

enum Tree {
    Leaf
    Node(Tree, Tree)
}

enum List {
    End
    Link(Int, List)
}

enum Ring {
    End
    Cell(sync.Mutex[Ring])
    Link(Int, Ring)
}

fn rest(ring: Ring): Ring {
    match ring {
        Ring.Link(_, left) => left
        _ => Ring.End
    }
}

fn twice(n: Int): Int {
    n * 2
}

fn main() {
    let node = Ref(Node { n: 1, next: sync.Mutex(none) })
    node.value.next.set(node)
    let pair = (node, node)
    let cost = Money(5)
    let buyer = Ref(Buyer { cost: cost, next: sync.Mutex(none) })
    buyer.value.next.set(buyer)
    var list = List.End
    for n in 0..20_000 {
        list = List.Link(n, list)
    }
    var tree = Tree.Leaf
    for _ in 0..40 {
        tree = Tree.Node(tree, tree)
    }
    var hubs: Array[Ref[Hub]] = []
    for _ in 0..20 {
        hubs.push(Ref(Hub { near: sync.Mutex([]) }))
    }
    for hub in hubs {
        hub.value.near.set(hubs)
    }
    let first = Ref(Node { n: 1, next: sync.Mutex(none) })
    let second = Ref(Node { n: 1, next: sync.Mutex(none) })
    first.value.next.set(second)
    second.value.next.set(first)
    second.value.next.set(second)
    let back = sync.Mutex(Ring.End)
    let ring = Ring.Link(1, Ring.Link(2, Ring.Link(3, Ring.Cell(back))))
    back.set(ring)
    let held = rest(rest(ring))
    let more = [held, held]
    let counted = twice(hubs.length())
    let again = counted + hubs.length()
    match some(again) {
        some(got) => panic(\"{got} {again} {hubs.length()}\")
        none => {}
    }
}
";
    std::fs::write(dir.join("cycle.to"), source).unwrap();
    // Longer than the run, which is kept whole.
    let mut ran = common::command(env!("CARGO_BIN_EXE_tondo"));
    let ran = ran.args(["run", "--record", "held", "--last", "1h", "cycle.to"]).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let node = "Ref { value: Node { n: 1, next: sync.Mutex { value: some(Ref { value: ... }) } } }";
    let report = std::fs::read_to_string(dir.join("held/report.txt")).unwrap();
    let whole = |line: String| report.lines().any(|said| said == line);
    assert!(whole(format!("  node = {node}")), "{:.4000}", report);
    // Twice in one value is not in itself.
    assert!(whole(format!("  pair = ({node}, {node})")), "{:.4000}", report);
    assert!(report.contains("  hubs = [Ref { value: Hub { near: "), "{:.4000}", report);
    assert!(report.contains("  tree = Tree.Node(Tree.Node("), "{:.4000}", report);
    assert!(report.contains("  list = List.Link(19999, List.Link(19998, "), "{:.4000}", report);
    // Where a value that is cut came from is not left out without a word: neither of what
    // the last line reads, nor of what gave it.
    let cut = "`hubs` goes on past what is shown of it (`<more>`), and what changed there is not known";
    assert!(report.contains(&format!("\nwhere `hubs` came from is not known: {cut}")), "{:.4000}", report);
    // Of a line that gave another too, and once for all that read it.
    let again = report.split("\nwhere ").find(|origin| origin.starts_with("`again` came from: ")).unwrap_or(&report);
    assert_eq!(again.matches(cut).count(), 1, "{:.4000}", report);
    assert!(again.ends_with("\n  └ `hubs` is not known, as above"), "{:.4000}", report);
    // A cause with none of its own has no list of them, rather than null.
    let told = std::fs::read_to_string(dir.join("held/report.json")).unwrap();
    assert!(told.contains(r#""above": true"#) && !told.contains(r#""causes": null"#), "{told:.4000}");
    // What a pattern binds on the last line has its value there, and no line before gave it.
    assert!(whole("  got = 60".into()) && !report.contains("where `got`"), "{:.4000}", report);
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "--replay", "held"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let line = source.lines().position(|l| l.contains("panic(")).unwrap() + 1;
    let script = format!(
        "break cycle.to:{line}\ncontinue\nlocals\ncall twice(21)\nprint node\nprint buyer\norigins hubs\nprint first\n\
         origins first\nprint ring\norigins ring\nquit\n"
    );
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap_or_else(|| panic!("{lines:?}"));
    assert!(locals.iter().any(|l| l["name"] == "node" && l["value"] == node), "{locals:?}");
    let value = |name: &str| lines.iter().find(|l| l["name"] == name).map(|l| l["value"].clone());
    assert_eq!(value("twice(21)"), Some(json!("42")), "{lines:?}");
    assert_eq!(value("node"), Some(json!(node)), "{lines:?}");
    let buyer = r#"Ref { value: Buyer { cost: "5 coins", next: sync.Mutex { value: some(Ref { value: ... }) } } }"#;
    assert_eq!(value("buyer"), Some(json!(buyer)), "{lines:?}");
    let refused = |l: &Value| l["error"].as_str().is_some_and(|e| e.contains("`hubs` goes on past what is shown"));
    assert!(lines.iter().any(refused), "{lines:?}");
    let first = "Ref { value: Node { n: 1, next: sync.Mutex { value: some(Ref { value: Node { n: 1, \
                 next: sync.Mutex { value: some(Ref { value: ... }) } } }) } } }";
    assert_eq!(value("first"), Some(json!(first)), "{lines:?}");
    let ring = "Ring.Link(1, Ring.Link(2, Ring.Link(3, Ring.Cell(sync.Mutex { value: Ring.Link(1, Ring.Link(2, \
                Ring.Link(3, Ring.Cell(sync.Mutex { value: ... })))) }))))";
    assert_eq!(value("ring"), Some(json!(ring)), "{lines:?}");
    let origins: Vec<&Value> = lines.iter().filter_map(|l| l.get("origins")).collect();
    for wired in ["second.value.next.set(second)", "back.set(ring)"] {
        let line = source.lines().position(|l| l.contains(wired)).unwrap() + 1;
        assert!(origins.iter().any(|o| o["at"] == format!("cycle.to:{line} in main")), "{wired}: {origins:?}");
    }
    // The history of a program that runs says it too. Each of these views gives the other.
    let source = "import std.debug

type A = { a: Int }

type B = { b: Int }

impl debug.View[B] for A {
    fn view(self): B {
        B { b: self.a }
    }
}

impl debug.View[A] for B {
    fn view(self): A {
        A { a: self.b }
    }
}

fn main() {
    let told = A { a: 1 }
    let next = told.a + 1
    let sum = next + told.a
    _ = sum
}
";
    std::fs::write(dir.join("told.to"), source).unwrap();
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "told.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let line = |text: &str| source.lines().position(|l| l.contains(text)).unwrap() + 1;
    let script = format!("record 100\nbreak told.to:{}\ncontinue\nwhy sum\nquit\n", line("_ = sum"));
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let stops = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let causes = stops.filter_map(|l| l["stopped"]["causes"].as_array().cloned()).next_back().unwrap_or_default();
    let cause = |name: &str| causes.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name}: {text}"));
    assert_eq!(cause("next")["value"], "2", "{text}");
    assert!(cause("told")["unknown"].as_str().is_some_and(|why| why.contains("`told` goes on past")), "{text}");
}

/// What the tools read of a value they read in the text that shows it, so a value of
/// any width has all of it there: `print` finds a part past thousands of cells, also
/// of cells shared by others that are shared, whatever they hold, and `origins` says the
/// line that changed one, and the one that changed the end of a long list.
#[test]
fn a_large_value_is_shown_whole() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("shown-large");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = "import std.console

type City = { name: String }

type User = { id: Int, city: Ref[City] }

type Street = { name: String, numbers: Array[Int] }

type Nested = { n: Int, within: Array[Nested] }

type Named = { n: Int, within: Map[String, Named] }

enum Expr {
    Num(Int)
    Neg(Expr)
}

fn made(links: Int, last: Int): Expr {
    var expr = Expr.Num(last)
    for _ in 0..links {
        expr = Expr.Neg(expr)
    }
    expr
}

fn main() {
    var users: Array[Ref[User]] = []
    for id in 0..10 {
        users.push(Ref(User { id: id, city: Ref(City { name: \"city {id % 3}\" }) }))
    }
    var kept: Array[Ref[User]] = []
    var exprs: Array[Expr] = []
    for n in 0..2000 {
        kept.push(users[n % 10])
        exprs.push(made(3, n))
    }
    var hundred = made(100, 1)
    var thousands = made(3000, 1)
    exprs[1900] = made(3, 7)
    hundred = made(100, 2)
    thousands = made(3000, 2)
    var nested = Nested { n: 0, within: [] }
    var named = Named { n: 0, within: [:] }
    for n in 1..=20_000 {
        nested = Nested { n: n, within: [nested] }
        named = Named { n: n, within: [\"k\": named] }
    }
    let street = Ref(Street { name: \"Main\", numbers: [1000].repeat(400) })
    let homes = [Ref(street), Ref(street)]
    let wide = kept.map(user => homes[user.value.id % 2])
    console.println(\"{kept.length()}\")
    _ = (exprs, hundred, thousands, nested, named, wide)
}
";
    let line = |text: &str| source.lines().position(|l| l.contains(text)).unwrap() + 1;
    let commands = format!(
        "break large.to:{}\ncontinue\nprint kept[1907].value.city.value.name\nprint wide[1900].value.value.name\nprint exprs[1900]\n\
         origins exprs[1900]\norigins hundred\norigins thousands\nprint hundred\nprint thousands\n\
         print nested\nprint named\nprint nested.within[0].n\nquit\n",
        line("console.println")
    );
    let said = replayed(&dir, "large", source, &commands);
    let has = |text: String| assert!(said.contains(&text), "no {text}: {:.6000}", said);
    has("\"city 1\"".into());
    has("\"Main\"".into());
    // Deeper than the stack of the thread that answers, which goes on after them.
    has("nested: Nested = Nested { n: 20000, within: [Nested { n: 19999, ".into());
    has("named: Named = Named { n: 20000, within: [\"k\": Named { n: 19999, ".into());
    has("`nested.within[0].n` is not a part of what is shown of `nested`, which goes on past it (`<more>`)".into());
    has("Expr.Neg(Expr.Neg(Expr.Neg(Expr.Num(7))))".into());
    for changed in ["exprs[1900] =", "hundred = made(100, 2)", "thousands = made(3000, 2)"] {
        has(format!("on this line, at large.to:{} in main", line(changed)));
    }
    has(format!("hundred: Expr = {}2{}", "Expr.Neg(".repeat(100) + "Expr.Num(", ")".repeat(101)));
}

#[test]
fn a_recording_keeps_the_end_of_a_run() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-last");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crashes.to"), format!("{UNTIL_TOLD}    panic(\"the end\")\n}}\n")).unwrap();
    std::fs::write(dir.join("ends.to"), format!("{UNTIL_TOLD}}}\n")).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let ran = record_its_end(&dir, "crash", "crashes.to");
    assert!(!ran.status.success());
    let said = &ran.said;
    assert!(said.contains("the end of the run is held in crash for 2m"), "{said}");
    // The start of the run went, with what recorded it.
    assert!(!dir.join("crash/calls").exists());
    // What it held is on disk, for after the copies.
    let report = std::fs::read_to_string(dir.join("crash/report.txt")).unwrap();
    assert!(report.contains("the run ended in task 1, at crashes.to:16 in main"), "{report}");
    assert!(report.contains("round = "), "{report}");
    let held = std::fs::read_to_string(dir.join("crash/held")).unwrap();
    let first: u64 = held.split(' ').next().unwrap().parse().unwrap();
    assert!(first > 0, "{held}");
    // Twice: a copy stays for the next one.
    for _ in 0..2 {
        let mut debugger = common::command(tondo)
            .args(["debug", "--replay", "crash"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let commands = "continue\nprint round\nback\ntick\nfirst round > 0\nquit\n";
        std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), commands.as_bytes()).unwrap();
        let output = debugger.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains(&format!("the recording keeps the run from probe {first} on")), "{text}");
        assert!(text.contains("the end"), "{text}");
        assert!(text.contains("round: Int = "), "{text}");
    }
    // The editor starts from it too, and goes on to the panic.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "crash", "cwd": dir }));
    adapter.ask("setExceptionBreakpoints", json!({ "filters": ["panic"] }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "exception", "{stopped}");
    adapter.ask("stepBack", json!({ "threadId": stopped["threadId"] }));
    adapter.until("stopped");
    adapter.stop();
    // One that goes well leaves nothing behind.
    let ran = record_its_end(&dir, "end", "ends.to");
    assert!(ran.status.success());
    let said = &ran.said;
    assert!(said.contains("the run went well"), "{said}");
    assert_eq!(std::fs::read_to_string(dir.join("end/held")).unwrap(), "");
    let debugger = common::command(tondo).args(["debug", "--replay", "end"]).current_dir(&dir).output().unwrap();
    assert!(String::from_utf8_lossy(&debugger.stderr).contains("are gone"), "{debugger:?}");
}

/// A run recorded where an older one lies is the one that its replay runs:
/// the older one left the copies of its end, and this one ended before its
/// first. What the recording did not write stays.
#[test]
fn a_recording_takes_out_what_an_older_one_left() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-recorded-twice");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("long.to"), format!("{UNTIL_TOLD}    panic(\"the long end\")\n}}\n")).unwrap();
    std::fs::write(dir.join("short.to"), "fn main() {\n    panic(\"the short end\")\n}\n").unwrap();
    let _older = record_its_end(&dir, "rec", "long.to");
    let rec = dir.join("rec");
    std::fs::create_dir_all(rec.join("children/1")).unwrap();
    for mine in ["notes", "calls.txt", "calls."] {
        std::fs::write(rec.join(mine), "mine").unwrap();
    }
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let args = ["run", "--record", "rec", "--last", "1h", "short.to"];
    let ran = common::command(tondo).args(args).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let mut debugger = common::command(tondo)
        .args(["debug", "--replay", "rec"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut debugger.stdin.take().unwrap(), b"continue\nquit\n").unwrap();
    let replayed = debugger.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&replayed.stdout).into_owned() + &String::from_utf8_lossy(&replayed.stderr);
    assert!(said.contains("the short end") && !said.contains("the long end"), "{said}");
    let mut names: Vec<String> =
        std::fs::read_dir(&rec).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let segment = |name: &String| name.strip_prefix("calls.").is_some_and(|n| n.parse::<u32>().is_ok());
    assert!(!names.iter().any(|name| name == "held" || name == "children" || segment(name)), "{names:?}");
    assert!(["notes", "calls.txt", "calls."].iter().all(|mine| names.iter().any(|name| name == mine)), "{names:?}");
}

#[test]
fn debug_adapter_cancels_a_long_search() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-cancel");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    var total = 0\n    for i in 0..3000000 {\n        total = total + i\n    }\n    console.println(\"{total}\")\n}\n";
    std::fs::write(dir.join("long.to"), program).unwrap();
    let args = ["run", "--record", "run", "long.to"];
    let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo", "supportsProgressReporting": true }));
    adapter.ask("launch", json!({ "replay": "run", "cwd": dir }));
    let path = dir.join("long.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 8 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    adapter.send("timeline", json!({ "expression": "total", "frameId": frame }));
    let started = adapter.until("progressStart");
    assert_eq!(started["cancellable"], true, "{started}");
    let began = std::time::Instant::now();
    adapter.send("cancel", json!({ "progressId": started["progressId"] }));
    let answer = adapter.response("timeline");
    assert_eq!((&answer["success"], &answer["message"]), (&json!(false), &json!("cancelled")), "{answer}");
    assert!(began.elapsed().as_secs() < 60, "{:?}", began.elapsed());
    adapter.until("progressEnd");
    // Where it stopped, the session goes on.
    let again = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    assert_eq!(again["stackFrames"][0]["line"], 8, "{again}");
    adapter.stop();
    // A replay on its way to a far probe stops where it got to.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "replay": "run", "cwd": dir }));
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 4 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    adapter.ask("seek", json!({ "tick": 5_500_000 }));
    adapter.ask("pause", json!({ "threadId": 1 }));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "pause", "{stopped}");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(trace["stackFrames"][0]["source"]["name"], "long.to", "{trace}");
    adapter.stop();
}

#[test]
fn debug_adapter_reads_and_writes_memory_and_shows_instructions() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-memory");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn twice(n: Int): Int {\n    n * 2\n}\n\nfn main() {\n    var count = 21\n    let text = \"tondo\"\n    count = twice(count)\n    let pair = Pair { left: 5, right: 9 }\n    console.println(\"{count} {text} {pair.right}\")\n}\n\ntype Pair = {\n    left: Int\n    right: Int\n}\n";
    let path = dir.join("memory.to");
    std::fs::write(&path, program).unwrap();
    let mut adapter = Adapter::start();
    let capabilities = adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    assert_eq!(capabilities["supportsDisassembleRequest"], true, "{capabilities}");
    adapter.ask("launch", json!({ "program": "memory.to", "cwd": dir }));
    adapter
        .ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 4 }, { "line": 12 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let pc = |at: usize| trace["stackFrames"][at]["instructionPointerReference"].as_str().unwrap().to_string();
    // The instructions around a stop, of the line it stopped at.
    let shown = adapter
        .ask("disassemble", json!({ "memoryReference": pc(0), "instructionOffset": -4, "instructionCount": 12 }));
    let list = shown["instructions"].as_array().unwrap();
    assert_eq!(list.len(), 12, "{shown}");
    let at = list.iter().position(|i| i["address"] == pc(0)).unwrap_or_else(|| panic!("{} in {shown}", pc(0)));
    assert_eq!(list[at]["line"], 4, "{shown}");
    assert!(!list[at]["instruction"].as_str().unwrap().is_empty(), "{shown}");
    // Exactly where it stopped: after the call of the probe.
    let before = list[at - 1]["instruction"].as_str().unwrap();
    assert!(before.starts_with("call") || before.starts_with("blr"), "{shown}");
    let addresses: Vec<u64> =
        list.iter().map(|i| u64::from_str_radix(&i["address"].as_str().unwrap()[2..], 16).unwrap()).collect();
    assert!(addresses.windows(2).all(|pair| pair[0] < pair[1]), "{shown}");
    // A caller's, at the call.
    let there = adapter.ask("disassemble", json!({ "memoryReference": pc(1), "instructionCount": 1 }));
    assert_eq!(there["instructions"][0]["line"], 10, "{there}");
    // Where a binding's bytes are.
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    let scopes = adapter.ask("scopes", json!({ "frameId": frame }));
    let reference = scopes["scopes"][0]["variablesReference"].clone();
    let variables = adapter.ask("variables", json!({ "variablesReference": reference }));
    let named =
        |name: &str| variables["variables"].as_array().unwrap().iter().find(|v| v["name"] == name).unwrap().clone();
    let count = named("count");
    assert_eq!(count["value"], "42", "{variables}");
    let memory = count["memoryReference"].clone();
    let read = adapter.ask("readMemory", json!({ "memoryReference": memory, "count": 8 }));
    assert_eq!(read["data"], "KgAAAAAAAAA=", "{read}");
    // A string's, on the heap.
    let text = adapter.ask("readMemory", json!({ "memoryReference": named("text")["memoryReference"], "count": 256 }));
    assert_ne!(text["data"], read["data"], "{text}");
    // A part's, as it opens and as an expression.
    let parts = adapter.ask("variables", json!({ "variablesReference": named("pair")["variablesReference"] }));
    let right = parts["variables"].as_array().unwrap().iter().find(|v| v["name"] == "right").unwrap();
    let read = adapter.ask("readMemory", json!({ "memoryReference": right["memoryReference"], "count": 8 }));
    assert_eq!(read["data"], "CQAAAAAAAAA=", "{read}");
    let part = adapter.ask("evaluate", json!({ "expression": "pair.right", "frameId": frame, "context": "watch" }));
    assert_eq!(part["memoryReference"], right["memoryReference"], "{part}");
    // Writing, and what the program then has.
    let wrote = adapter.ask("writeMemory", json!({ "memoryReference": memory, "data": "BwAAAAAAAAA=" }));
    assert_eq!(wrote["bytesWritten"], 8, "{wrote}");
    adapter.until("invalidated");
    let printed = adapter.ask("evaluate", json!({ "expression": "count", "frameId": frame, "context": "watch" }));
    assert_eq!(printed["result"], "7", "{printed}");
    // What is not there is not read, and does not crash the program.
    let nothing = adapter.ask("readMemory", json!({ "memoryReference": "0x10", "count": 16 }));
    assert_eq!((&nothing["unreadableBytes"], &nothing["data"]), (&json!(16), &json!("")), "{nothing}");
    assert!(
        adapter.refused("writeMemory", json!({ "memoryReference": "0x10", "data": "AAAA" })).contains("0 of the 3")
    );
    adapter.ask("continue", json!({ "threadId": 1 }));
    let output = adapter.until("output");
    assert!(output["output"].as_str().unwrap().contains("7 tondo 9"), "{output}");
    adapter.until("terminated");
    adapter.stop();
}

const SPAWNING: &str = r#"import std.console

fn work(start: Int, done: Sender[Int]) {
    var total = start
    for i in 0..5 {
        total += i
    }
    done.send(total)
}

fn launch(done: Sender[Int]) {
    spawn work(100, done)
}

fn main() {
    let (done, results) = channel[Int](2)
    launch(done)
    let got = results.receive()
    console.println("{got}")
}
"#;

/// A task's stack goes on with where it was spawned; `locals` says what
/// changed; a breakpoint can be one task's; the history is searched by a
/// condition; `until` runs to a line; `snapshot` gives a stop at once.
#[test]
fn debugger_follows_tasks_and_searches_history() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-spawn");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("spawning.to"), SPAWNING).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "spawning.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "record\nbreak spawning.to:6 task 1\nbreak spawning.to:6 task 2\ncontinue\nstack\nlocals\nnext\nnext\n\
        locals\nback until total == 100\nforward 100\ndelete 2\nuntil 8\nsnapshot\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<(&str, &str, &Value)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), s["why"].as_str().unwrap(), &s["back"]))
        .collect();
    assert_eq!(
        stops[1..],
        [
            ("spawning.to:6 in work", "breakpoint 2", &Value::Null),
            ("spawning.to:5 in work", "step", &Value::Null),
            ("spawning.to:6 in work", "breakpoint 2", &Value::Null),
            ("spawning.to:5 in work", "history", &json!(1)),
            ("spawning.to:6 in work", "history", &json!(0)),
            ("spawning.to:8 in work", "until", &Value::Null),
        ]
    );
    let stack = lines.iter().find(|l| l.get("stack").is_some()).unwrap();
    assert_eq!(stack["spawned"], json!(["spawning.to:12 in launch", "spawning.to:17 in main"]));
    let locals: Vec<&Vec<Value>> = lines.iter().filter_map(|l| l["locals"].as_array()).collect();
    let changed = |locals: &Vec<Value>| -> Vec<String> {
        locals.iter().filter(|l| l["changed"] == true).map(|l| l["name"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!((changed(locals[0]), changed(locals[1])), (vec![], vec!["i".to_string()]));
    let snapshot = lines.iter().find_map(|l| l.get("snapshot")).unwrap();
    assert_eq!((&snapshot["task"], &snapshot["why"]), (&json!(2), &json!("until")));
    assert_eq!(snapshot["frames"][0]["at"], "spawning.to:8 in work");
    let total = snapshot["frames"][0]["locals"].as_array().unwrap().iter().find(|l| l["name"] == "total").unwrap();
    assert_eq!(total["value"], "110");
    assert!(snapshot["before"].as_array().unwrap().len() >= 5, "{snapshot}");
    // The editor shows where the task was spawned after its frames.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "spawning.to", "cwd": dir }));
    let path = dir.join("spawning.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 6 }] }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let names: Vec<&str> =
        trace["stackFrames"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["work", "spawned at", "launch", "main"]);
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [] }));
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
    adapter.stop();
}

const COUNTED: &str = r#"import std.console
import std.diagnostics
import std.env
import std.time

fn count(name: String, done: Sender[String]) {
    var total = 0
    for i in 0..3 {
        total += i
    }
    done.send("{name} {total}")
}

fn main() {
    // With no room, one side of each send waits for the other.
    let (done, finished) = channel[String](0)
    spawn count("a", done.copy())
    spawn count("b", done)
    console.println(finished.receive() ?? "")
    console.println(finished.receive() ?? "")
    // The worker that stood in for a frozen task retires once it is thawed.
    let total = () { diagnostics.metrics().find((each) { each.name == "workers.total" }).map((each) { each.value }) ?? -1 }
    for total() > env.workers() {
        time.sleep(time.milliseconds(1))
    }
    console.println("workers back at their number: {total() == env.workers()}")
}
"#;

/// Breakpoints at events: a task starts, a channel is used, a wait is long;
/// a frozen task stays while the others go on, and the worker that stood in
/// for it retires once it is thawed (`step_back`).
#[test]
fn debugger_stops_at_events_and_freezes_tasks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-events");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("counted.to"), COUNTED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "counted.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break on spawn\ncontinue\ndelete 1\nfreeze 2\nbreak on send\ncontinue\ntasks\ndelete 2\nthaw 2\n\
        break on wait 0\ncontinue\ndelete 3\nbreak on nothing\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<(&str, &Value, &str)> = lines
        .iter()
        .filter_map(|l| l.get("stopped"))
        .map(|s| (s["at"].as_str().unwrap(), &s["task"], s["why"].as_str().unwrap()))
        .collect();
    // The first of the two tasks to start, as the workers take them.
    let (at, task, why) = stops[1];
    assert!(matches!(task.as_u64(), Some(2 | 3)), "{stops:?}");
    let spawned = format!("task {task} starts, spawned at counted.to:{} in main", 15 + task.as_u64().unwrap());
    assert_eq!((at, why), ("counted.to:7 in count", spawned.as_str()));
    // Task 2 frozen at its first line, task 3 sends.
    assert_eq!(stops[2], ("counted.to:11 in count", &json!(3), "sends on a channel that holds 0 of 0"));
    let tasks = lines.iter().find_map(|l| l["tasks"].as_array()).unwrap();
    // Stands frozen, if it started: task 3 may have come first, and it then
    // stops at its first line once it runs.
    assert!(task != 2 || tasks.iter().any(|t| t["task"] == 2 && t["why"] == "frozen"), "{tasks:?}");
    // Thawed, a task waits on the channel, main for a value or another for
    // main to take its own, whichever came first.
    let waited = stops[3].2;
    let on_channel = waited.ends_with(" ms to receive from a channel") || waited.ends_with(" ms to send on a channel");
    assert!(waited.starts_with("waited ") && on_channel, "{stops:?}");
    assert!(lines.iter().any(|l| l["error"].as_str().is_some_and(|e| e.starts_with("break on takes"))));
    assert!(text.contains("a 3\n") && text.contains("b 3\n"), "{text}");
    assert!(text.contains("workers back at their number: true\n"), "{text}");
    // The editor's event filters.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "counted.to", "cwd": dir }));
    adapter.ask("setExceptionBreakpoints", json!({ "filters": ["spawn"] }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    assert!(matches!(stopped["threadId"].as_u64(), Some(2 | 3)), "{stopped}");
    adapter.ask("setExceptionBreakpoints", json!({ "filters": [] }));
    adapter.ask("continue", json!({ "threadId": stopped["threadId"] }));
    adapter.until("terminated");
    adapter.stop();
}

/// A wait that ended says what it was for, and nothing that changed as it
/// ended: of a barrier not how many tasks reached it, as all of them had.
#[test]
fn a_wait_that_ended_at_a_barrier_counts_no_tasks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-barrier");
    std::fs::create_dir_all(&dir).unwrap();
    // Whichever of the two comes first waits for the other.
    let program = "import std.sync\n\nfn meets(meeting: sync.Barrier) {\n    meeting.wait()\n}\n\n\
        fn main() {\n    let meeting = sync.Barrier(2)\n    let other = spawn meets(meeting)\n    \
        meeting.wait()\n    other.wait()\n}\n";
    std::fs::write(dir.join("met.to"), program).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "met.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // More than the waits there are: at the barrier, and for the other task.
    let script = format!("break on wait 0\n{}", "continue\n".repeat(4));
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let whys: Vec<String> = lines.filter_map(|l| l["stopped"]["why"].as_str().map(str::to_string)).collect();
    let waited = whys.iter().find(|why| why.contains("barrier")).unwrap_or_else(|| panic!("{text}"));
    assert!(waited.starts_with("waited ") && waited.ends_with(" ms for the tasks of a barrier"), "{waited}");
}

const HELD_FIRST: &str = r#"import std.console
import std.diagnostics
import std.env
import std.ffi
import std.time

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

extern fn pthread_join(thread: UInt64, result: Pointer[Pointer[ffi.Void]?]?): ffi.CInt

extern fn usleep(microseconds: UInt32): ffi.CInt

fn one(): Int {
    1
}

fn total(): Int {
    diagnostics.metrics().find(each => each.name == "workers.total").map(each => each.value) ?? -1
}

/// A thread of C that starts the program's first task, and with it the
/// workers, once a worker stands in the place of `main`, which the tool
/// holds: until then the only worker is `main`'s. A minute without one
/// says so, rather than hold the test until its cap.
unsafe fn first(_: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    let start = time.now()
    for total() < 2 and start.elapsed() < time.minutes(1) {
        _ = usleep(1000u32)
    }
    if total() < 2 {
        console.println("no worker stood in for main")
    }
    _ = (spawn one()).wait()
    none
}

fn main() {
    let thread = ffi.allocate[UInt64]()
    unsafe {
        _ = pthread_create(thread, none, first, none)
    }
    console.println("held here")
    unsafe {
        _ = pthread_join(thread.read(), none)
        ffi.free(thread)
    }
    let start = time.now()
    for total() > env.workers() and start.elapsed() < time.minutes(1) {
        time.sleep(time.milliseconds(1))
    }
    console.println("workers at their number: {total() == env.workers()}, {total()} of {env.workers()}")
}
"#;

/// A task a tool holds before the workers start has a worker in its place,
/// which their start counts beside those given; the one that stood in
/// retires once the tool lets the task go, and the program keeps its
/// number. Counted as only those given, the workers were one short once it
/// retired, and the program saw a deadlock with a worker still running a
/// task.
#[test]
fn a_task_held_before_the_workers_start_keeps_their_number() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-held-first");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("held.to"), HELD_FIRST).unwrap();
    let line = HELD_FIRST.lines().position(|line| line.contains("\"held here\"")).unwrap() + 1;
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "held.to"])
        .env("TONDO_WORKERS", "2")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script =
        format!("break held.to:{line}\ncontinue\nfreeze 1\nbreak on spawn\ncontinue\nthaw 1\ndelete 2\ncontinue\n");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = common::ended(child, "the debugger of a task held first");
    let (text, said) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && !text.contains("no worker stood in"), "{text}{said}");
    assert!(text.contains("\nworkers at their number: true, 2 of 2\n"), "{text}{said}");
}

const FROZEN: &str = r#"import std.console
import std.sync

fn stays() {
    console.println("held here")
}

fn computes(begun: Sender[Bool], now: sync.Atomic[Bool]) {
    begun.send(true)
    for not now.load() {}
}

fn main() {
    let kept = spawn stays()
    let now = sync.Atomic(false)
    let (begins, begun) = channel[Bool](1)
    let job = spawn computes(begins, now)
    _ = begun.receive()
    console.println("main goes on")
    now.store(true)
    job.wait()
    kept.wait()
    console.println("over")
}
"#;

/// The worker in the place of one whose task a tool holds does not count
/// against twice the program's workers: with one worker, a task frozen and
/// another that computes in the place it left, `main` goes on. Counted, no
/// worker was put beside that one, and `main` waited until the thaw.
#[test]
fn a_task_frozen_beside_one_that_computes_leaves_a_worker_for_main() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-frozen-beside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("frozen.to"), FROZEN).unwrap();
    let line = |text: &str| FROZEN.lines().position(|line| line.contains(text)).unwrap() + 1;
    let (held, goes_on) = (line("\"held here\""), line("\"main goes on\""));
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "frozen.to"])
        .env("TONDO_WORKERS", "1")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = format!(
        "break frozen.to:{held}\ncontinue\nfreeze 2\nbreak frozen.to:{goes_on}\ncontinue\nthaw 2\ndelete 2\ncontinue\n"
    );
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = common::ended(child, "the debugger of a task frozen beside one that computes");
    let (text, said) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let stopped = format!("task 1 stopped at frozen.to:{goes_on} in main");
    assert!(output.status.success() && text.contains(&stopped) && text.contains("\nover\n"), "{text}{said}");
}

const RETAINED: &str = r#"import std.console

type Entry = { name: String, data: Array[Int] }

fn fill(cache: Ref[Array[Entry]], count: Int): Array[Entry] {
    var more = cache.value
    for i in 0..count {
        more.push(Entry { name: "entry {i}", data: [i, i + 1] })
    }
    more
}

fn main() {
    let first = fill(Ref([]), 3)
    let kept = Ref(first)
    let second = fill(kept, 50)
    console.println("{second.length()}")
}
"#;

/// `retainers` says what keeps a value alive, and `memory` where the
/// objects were made and how that grew since it last counted.
#[test]
fn debugger_tells_what_holds_memory() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-memory");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("retained.to"), RETAINED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "retained.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break retained.to:16\ncontinue\nmemory\nretainers first\nnext\nmemory\nretainers nothing\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let counted: Vec<&Value> = lines.iter().filter_map(|l| l.get("memory")).collect();
    assert!(counted[0]["objects"].as_u64() > Some(0), "{:?}", counted[0]);
    let places = counted[0]["places"].as_array().unwrap();
    assert!(places.iter().any(|p| p["at"] == "retained.to:8 in fill"), "{places:?}");
    // A line later, a place that made more says so.
    let grown = counted[1]["places"].as_array().unwrap();
    assert!(grown.iter().any(|p| p["more"].as_i64() > Some(0)), "{grown:?}");
    let held = lines.iter().find_map(|l| l.get("retainers")).unwrap();
    assert!(held["object"].as_str().unwrap().ends_with("made at retained.to:8 in fill"), "{held}");
    assert_eq!(held["stacks"], json!([1]));
    assert!(lines.iter().any(|l| l["error"].as_str().is_some_and(|e| e.contains("nothing"))));
}

const VIEWED: &str = r#"import std.console
import std.debug

type Stack = { top: Int?, below: Array[Int] }

impl debug.View[Array[Int]] for Stack {
    fn view(self): Array[Int] {
        match self.top {
            some(top) => self.below.concat([top])
            none => self.below
        }
    }
}

type Holder = { name: String, stack: Stack }

type Id = Int

impl debug.View[String] for Id {
    fn view(self): String {
        "id {self.value}"
    }
}

fn main() {
    let stack = Stack { top: some(3), below: [1, 2] }
    let holder = Holder { name: "h", stack: stack }
    let id = Id(7)
    let ids = [id: [id]]
    console.println("{stack.below.length()} {holder.name} {id.value} {ids.length()}")
}
"#;

/// A type with a `debug.View` shows as its view, also inside another
/// value, and its value as it is is at hand as `raw()`. So does a newtype,
/// whose value has no view.
#[test]
fn debugger_shows_views() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-views");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("viewed.to"), VIEWED).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "viewed.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script =
        "break viewed.to:30\ncontinue\nlocals\nprint stack[2]\nprint stack.raw().top\nchildren stack\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap();
    assert_eq!((&locals[0]["value"], &locals[0]["viewed"]), (&json!("[1, 2, 3]"), &json!(true)));
    assert_eq!(locals[1]["value"], "Holder { name: \"h\", stack: [1, 2, 3] }");
    assert_eq!((&locals[2]["value"], &locals[2]["viewed"]), (&json!("\"id 7\""), &json!(true)));
    assert_eq!(locals[3]["value"], "[\"id 7\": [\"id 7\"]]");
    let printed: Vec<(&str, &str)> = lines
        .iter()
        .filter(|l| l["name"].is_string())
        .map(|l| (l["name"].as_str().unwrap(), l["value"].as_str().unwrap()))
        .collect();
    assert_eq!(printed, [("stack[2]", "3"), ("stack.raw().top", "some(3)")]);
    let parts = lines.iter().find_map(|l| l["children"].as_array()).unwrap();
    assert_eq!(
        (&parts[0]["path"], &parts[0]["value"]),
        (&json!("stack.raw()"), &json!("Stack { top: some(3), below: [1, 2] }"))
    );
    assert_eq!(parts.len(), 4);
}

/// Each way in which a value holds another: the binding's type, where `V` is
/// the type held and `ManyV` a newtype of an array of it, what makes it, where
/// `V(1)` is one, and how it shows, where `<>` is the view.
const WITHIN: &[(&str, &str, &str, &str)] = &[
    ("reference", "Ref[V]", "Ref(V(1))", "Ref { value: <> }"),
    ("mutex", "sync.Mutex[V]", "sync.Mutex(V(1))", "sync.Mutex { value: <> }"),
    ("lock", "sync.RwLock[V]", "sync.RwLock(V(1))", "sync.RwLock { value: <> }"),
    ("atomic", "sync.Atomic[V]", "sync.Atomic(V(1))", "sync.Atomic { value: <> }"),
    ("variant", "Choice[V]", "Choice.One(V(1))", "Choice[OfVariant].One(<>)"),
    ("named", "Choice[V]", "Choice.Named { part: V(1) }", "Choice[OfNamed].Named(<>)"),
    ("pair", "(V, Int)", "(V(1), 2)", "(<>, 2)"),
    ("optional", "V?", "V(1)", "some(<>)"),
    ("good", "V ! String", "ok(V(1))", "ok(<>)"),
    ("bad", "String ! V", "err(V(1))", "err(<>)"),
    ("array", "Array[V]", "[V(1)]", "[<>]"),
    ("deque", "Deque[V]", "Deque[V]()\n    deque.push(V(1))", "[<>]"),
    ("key", "Map[V, Int]", "[V(1): 2]", "[<>: 2]"),
    ("entry", "Map[Int, V]", "[2: V(1)]", "[2: <>]"),
    ("set", "Set[V]", "Set[V(1)]", "Set[<>]"),
    ("union", "V | Int", "V(1)", "OfUnion: <>"),
    ("record", "Holder[V]", "Holder { part: V(1) }", "Holder[OfRecord] { part: <> }"),
    ("newtype", "ManyV", "ManyV([V(1)])", "[<>]"),
    ("deep", "Ref[Choice[ManyV]]", "Ref(Choice.One(ManyV([V(1)])))", "Ref { value: Choice[ManyOfDeep].One([<>]) }"),
    ("viewed", "Giving[V]", "Giving { part: V(1) }", "Ref { value: <> }"),
];

/// A type with a `debug.View` shows as its view within whatever holds it,
/// where no function has one in a binding of its own: also what a closure
/// captured, and what a function returns.
#[test]
fn debugger_shows_views_within_every_value() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-views-within");
    std::fs::create_dir_all(&dir).unwrap();
    let viewed = |name: &str| {
        format!(
            "type {name} = Int\n\nimpl debug.View[String] for {name} {{\n    fn view(self): String {{\n        \"a {name}\"\n    }}\n}}\n\n"
        )
    };
    let mut program = "import std.console\nimport std.debug\nimport std.sync\n\n\
        enum Choice[T] {\n    One(T)\n    Named { part: T }\n}\n\n\
        type Holder[T] = { part: T }\n\n\
        type Giving[T] = { part: T }\n\n\
        impl[T: Copy] debug.View[Ref[T]] for Giving[T] {\n    fn view(self): Ref[T] {\n        Ref(self.part)\n    }\n}\n\n"
        .to_string();
    let own = |name: &str| format!("Of{}{}", name[..1].to_uppercase(), &name[1..]);
    for (name, ..) in WITHIN {
        program += &viewed(&own(name));
        program += &format!("type Many{0} = Array[{0}]\n\n", own(name));
    }
    program += &(viewed("Captured") + &viewed("Returned"));
    program += "fn gives(): Ref[Returned] {\n    Ref(Returned(1))\n}\n\nfn main() {\n";
    let of = |text: &str, name: &str| text.replace("V", &own(name));
    for (name, ty, made, _) in WITHIN {
        let word = if made.contains('\n') { "var" } else { "let" };
        program += &format!("    {word} {name}: {} = {}\n", of(ty, name), of(made, name));
    }
    program += "    let held = Ref(Captured(1))\n    let inside = () {\n        let same = held == held\n        \
                console.println(\"inside {same}\")\n    }\n    inside()\n    console.println(\"{gives() == gives()}\")\n}\n";
    std::fs::write(dir.join("within.to"), &program).unwrap();
    let line = |text: &str| program.lines().position(|l| l.contains(text)).unwrap() + 1;
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "within.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = format!(
        "break within.to:{}\nbreak within.to:{}\nbreak within.to:{}\ncontinue\nlocals\ncontinue\nlocals\ncontinue\nfinish\ncontinue\n",
        line("    inside()"),
        line("inside {same}"),
        line("    Ref(Returned(1))"),
    );
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let stops: Vec<&Vec<Value>> = lines.iter().filter_map(|l| l["locals"].as_array()).collect();
    let shown = |stop: usize, name: &str| {
        let local = stops.get(stop).and_then(|locals| locals.iter().find(|l| l["name"] == name));
        local.map_or(String::new(), |l| l["value"].as_str().unwrap_or_default().to_string())
    };
    let mut wrong: Vec<String> = Vec::new();
    for (name, _, _, expected) in WITHIN {
        let expected = expected.replace("<>", &format!("\"a {}\"", own(name)));
        let found = shown(0, name);
        if found != expected {
            wrong.push(format!("{name}: {found}, not {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{}\n{text}\n{}", wrong.join("\n"), String::from_utf8_lossy(&output.stderr));
    assert_eq!(shown(1, "held"), "Ref { value: \"a Captured\" }", "{text}");
    let returned: Vec<&str> = lines.iter().filter_map(|l| l["stopped"]["returned"]["value"].as_str()).collect();
    assert_eq!(returned, ["Ref { value: \"a Returned\" }"], "{text}");
}

const LARGER_VIEWS: &str = r#"import std.console
import std.debug
import std.reflect

type Wrap[T] = { part: T }

impl[T: Copy] debug.View[(Wrap[Array[T]], Wrap[T?])] for Wrap[T] {
    fn view(self): (Wrap[Array[T]], Wrap[T?]) {
        (Wrap { part: [self.part] }, Wrap { part: self.part })
    }
}

type There[T] = { there: T }

type Back[T] = { back: T }

impl[T: Copy] debug.View[Back[T?]] for There[T] {
    fn view(self): Back[T?] {
        Back { back: self.there }
    }
}

impl[T: Copy] debug.View[There[T]] for Back[T] {
    fn view(self): There[T] {
        There { there: self.back }
    }
}

type Later[T] = { make: fn(): T }

impl[T: Copy] debug.View[(String, T)] for Later[T] {
    fn view(self): (String, T) {
        let make = self.make
        ("later", make())
    }
}

type Deep[T] = { deep: T }

fn deeper[T](value: T, levels: Int): Int {
    if levels == 0 { 0 } else { deeper([value], levels - 1) }
}

impl[T: Copy] debug.View[Int] for Deep[T] {
    fn view(self): Int {
        deeper(self.deep, 3)
    }
}

type Point = { x: Int }

type Made[T] = { made: T }

impl[T: reflect.Reflect + Send] debug.View[Point] for Made[T] {
    fn view(self): Point {
        reflect.convert(self.made)
    }
}

type Own[T] = { own: T }

impl[T: Copy + Send] debug.View[String] for Own[T] {
    fn view(self): String {
        "owned"
    }
}

type Told = Int

impl debug.View[String] for Told {
    fn view(self): String {
        "only the view says it"
    }
}

fn main() {
    let wrap = Wrap { part: 1 }
    let there = There { there: 2 }
    let nested = Later[Later[Int]] { make: () => Later[Int] { make: () => 3 } }
    let deep = Deep { deep: 4 }
    let made = Made { made: "5" }
    let owned = Own { own: 6 }
    let lent: Own[Pointer[Int]?] = Own { own: none }
    let told = Told(7)
    console.println("{wrap.part} {there.there} {deep.deep} {made.made} {told.value}")
    _ = nested
    _ = owned
    _ = lent
}
"#;

/// A view may give a larger type that has the same view, and so on without end:
/// that one is shown as it is. A smaller type has its view, as one within itself.
/// A view that would not compile for its type is none, as the program never calls
/// it: the value is shown as it is, and nothing is said of the program.
#[test]
fn debugger_ends_the_views_of_ever_larger_types() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-larger-views");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("larger.to"), LARGER_VIEWS).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "larger.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stop = LARGER_VIEWS.lines().position(|l| l.contains("console.println")).unwrap() + 1;
    let script = format!("break larger.to:{stop}\ncontinue\nlocals\ncontinue\n");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let locals = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|l| l["locals"].is_array());
    let locals = locals.unwrap_or_else(|| panic!("no locals: {text}"));
    let shown: Vec<(&str, &str)> = locals["locals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["name"].as_str().unwrap(), l["value"].as_str().unwrap()))
        .collect();
    let expected = [
        ("wrap", "(Wrap[Array[Int]] { part: [1] }, Wrap[Int?] { part: some(1) })"),
        ("there", "There[Int?] { there: some(2) }"),
        ("nested", "(\"later\", (\"later\", 3))"),
        ("deep", "Deep[Int] { deep: 4 }"),
        ("made", "Made[String] { made: \"5\" }"),
        ("owned", "\"owned\""),
        ("lent", "Own[Pointer[Int]?] { own: none }"),
        ("told", "\"only the view says it\""),
    ];
    assert_eq!(shown, expected, "{text}");
    // A build that nothing stops has none of them.
    for (flags, has) in [(&["--no-logpoints"][..], false), (&["--no-logpoints", "--debug"], true), (&[], true)] {
        let built = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "larger.to", "--output", "larger"])
            .args(flags)
            .current_dir(&dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&built.stderr);
        assert!(built.status.success() && said.is_empty(), "{flags:?}: {said}");
        let bytes = std::fs::read(dir.join("larger")).unwrap();
        let told = b"only the view says it";
        assert_eq!(bytes.windows(told.len()).any(|w| w == told), has, "{flags:?}");
    }
}

const ENDLESS_VIEWS: &str = r#"import std.console
import std.debug

type A = { a: Int }

type B = { b: Int }

impl debug.View[B] for A {
    fn view(self): B {
        B { b: self.a }
    }
}

impl debug.View[A] for B {
    fn view(self): A {
        A { a: self.b }
    }
}

type Left = { n: Int }

type Right = { n: Int }

impl debug.View[Array[Right]] for Left {
    fn view(self): Array[Right] {
        [Right { n: self.n }].repeat(30)
    }
}

impl debug.View[Array[Left]] for Right {
    fn view(self): Array[Left] {
        [Left { n: self.n }].repeat(30)
    }
}

type Page = { rows: Array[Int] }

type Table = { page: Page }

impl debug.View[Ref[Table]] for Page {
    fn view(self): Ref[Table] {
        Ref(Table { page: self })
    }
}

type Halves = { n: Int }

impl debug.View[Array[Halves]] for Halves {
    fn view(self): Array[Halves] {
        if self.n == 0 { [] } else { [Halves { n: self.n - 1 }, Halves { n: self.n - 1 }] }
    }
}

type Tree = { n: Int, kids: Array[Tree] }

impl debug.View[(Int, Array[Tree])] for Tree {
    fn view(self): (Int, Array[Tree]) {
        (self.n, self.kids)
    }
}

fn main() {
    let a = A { a: 1 }
    let left = Left { n: 1 }
    let page = Page { rows: [1] }
    let halves = Halves { n: 60 }
    var deep = Tree { n: 77, kids: [] }
    for n in 0..200 {
        deep = Tree { n: n, kids: [deep] }
    }
    var full = Tree { n: 0, kids: [] }
    var wide = Tree { n: 88, kids: [] }
    for n in 1..=17 {
        wide = Tree { n: n, kids: [full, wide] }
        full = Tree { n: n, kids: [full, full] }
    }
    console.println("{a.a} {left.n} {page.rows} {halves.n} {deep.n} {wide.n}")
}
"#;

/// Views that give each other's type have no end, and no larger type to tell it by: the
/// stack ends them, with `<more>`, also where each gives 30 of the other or makes a cell
/// around it, and the program goes on. So with one that ends after more ways than can be
/// written. A tree that the program holds has its view at every node, 200 deep or
/// with 262,143 of them.
#[test]
fn debugger_ends_the_views_that_give_each_other() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-endless-views");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("endless.to"), ENDLESS_VIEWS).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "endless.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stop = ENDLESS_VIEWS.lines().position(|l| l.contains("console.println")).unwrap() + 1;
    let (deep, wide) = (format!("deep{}.0", ".1[0]".repeat(200)), format!("wide{}.0", ".1[1]".repeat(17)));
    let asked = ["a", "left", "page", "halves", &deep, &wide];
    let prints: String = asked.iter().map(|path| format!("print {path}\n")).collect();
    let script = format!("break endless.to:{stop}\ncontinue\n{prints}continue\n");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let value = |name: &str| {
        let line = lines.iter().find(|l| l["path"] == name).unwrap_or_else(|| panic!("no {name:.20}: {text:.6000}"));
        line["value"].as_str().unwrap()
    };
    assert_eq!(value("a"), "<more>");
    assert!(value("left").starts_with("[[[["), "{:.200}", value("left"));
    assert!(value("page").starts_with("Ref { value: Table { page: Ref { value: "), "{:.200}", value("page"));
    assert!(value("halves").starts_with("[[[["), "{:.200}", value("halves"));
    assert_eq!((value(&deep), value(&wide)), ("77", "88"));
    assert!(output.status.success() && text.contains("1 1 [1] 60 199 17"), "{text:.6000}");
}

const OVERFLOWN_VIEWS: &str = r#"import std.console
import std.debug

type Leaf = { n: Int, names: Array[String] }

impl debug.View[String] for Leaf {
    fn view(self): String {
        "leaf {self.n}"
    }
}

type Tree = { n: Int, kids: Array[Tree], leaves: Array[Leaf] }

impl debug.View[(Int, Array[Leaf], Array[Tree])] for Tree {
    fn view(self): (Int, Array[Leaf], Array[Tree]) {
        (self.n, self.leaves, self.kids)
    }
}

fn down(n: Int, held: Array[Tree]): Int {
    if n == 0 { held.length() } else { down(n + 1, held) + held.length() }
}

fn main() {
    var tree = Tree { n: 0, kids: [], leaves: [Leaf { n: 0, names: ["x"] }] }
    for n in 1..=5 {
        tree = Tree { n: n, kids: [tree], leaves: [Leaf { n: n, names: ["x"] }] }
    }
    let all = [tree]
    console.println("{down(1, all)} {all.length()}")
}
"#;

/// The dump of a stack overflow shows its values on the stack of the signal, which has
/// room for the views within others.
/// `down` reads `held` after its call, so that a release build keeps it in each frame: where
/// the stack ends inside `down`, and what is alive there, is each target's own.
#[test]
fn a_stack_overflows_dump_shows_views_within_views() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("overflown-views");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("over.to"), OVERFLOWN_VIEWS).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "over.to", "--output", "over"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("over")).env("TONDO_DUMP", &dir).current_dir(&dir).output().unwrap();
    assert!(String::from_utf8_lossy(&ran.stderr).contains("stack overflow"), "{ran:?}");
    let dump: Value = serde_json::from_slice(&std::fs::read(dumps_in(&dir).pop().expect("a dump")).unwrap()).unwrap();
    let tree = (1..=5).fold("(0, [\"leaf 0\"], [])".to_string(), |kid, n| format!("({n}, [\"leaf {n}\"], [{kid}])"));
    let values = dump["values"].as_array().unwrap();
    let held = values.iter().find(|value| value["name"] == "held").unwrap_or_else(|| panic!("{values:?}"));
    assert_eq!(held["value"], format!("[{tree}]"));
}

const DEEPEST: &str = r#"import std.console
import std.env

fn down(n: Int): Int {
    if n == 0 { 0 } else { down(n - 1) + n }
}

fn wider(k: Int, n: Int, a: Int, b: Int): Int {
    if k == 0 { down(n) } else { wider(k - 1, n, b, a) + k + a * b }
}

fn main() {
    let args = env.args()
    let k = Int.parse(args.get(0) ?? "0") ?? 0
    let n = Int.parse(args.get(1) ?? "1") ?? 1
    let sum = spawn wider(k, n, k, n)
    console.println("{sum.wait()}")
}
"#;

/// `DEEPEST`, whose last call allocates when a third argument says how much.
const LAST_ALLOCATES: &str = r#"import std.console
import std.env

fn down(n: Int, size: Int): Int {
    if n > 0 {
        down(n - 1, size) + n
    } else if size == 0 {
        0
    } else {
        [n].repeat(size)[n]
    }
}

fn wider(k: Int, n: Int, size: Int, a: Int, b: Int): Int {
    if k == 0 { down(n, size) } else { wider(k - 1, n, size, b, a) + k + a * b }
}

fn main() {
    let args = env.args()
    let k = Int.parse(args.get(0) ?? "0") ?? 0
    let n = Int.parse(args.get(1) ?? "1") ?? 1
    let size = Int.parse(args.get(2) ?? "0") ?? 0
    let sum = spawn wider(k, n, size, k, n)
    console.println("{sum.wait()}")
}
"#;

/// The dumps of the stacks that `program` overflows, each with the frames before those of
/// `down` 16 bytes wider. `then` says with how many calls and how much to allocate, from
/// which it is and how many calls fit in the stack.
fn overflown(name: &str, program: &str, then: fn(usize, usize) -> [usize; 2]) -> Vec<Value> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("deepest.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "deepest.to", "--output", "deepest"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = |wider: usize, [calls, size]: [usize; 2], dump: &Path| {
        let mut command = common::command(dir.join("deepest"));
        command.args([wider, calls, size].map(|n| n.to_string())).env("TONDO_DUMP", dump).current_dir(&dir);
        command.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    };
    let mut bounds = (1, 1 << 20);
    let mut ran = Vec::new();
    // A frame of `down` has 96 bytes, six times what each wider one moves its end.
    for wider in 0..6 {
        let (mut fits, mut over) = bounds;
        while over - fits > 1 {
            let calls = (fits + over) / 2;
            match run(wider + 3, [calls, 0], Path::new("off")).wait().unwrap().success() {
                true => fits = calls,
                false => over = calls,
            }
        }
        bounds = (fits - 64, over);
        let dumps = dir.join(wider.to_string());
        ran.push((run(wider + 3, then(wider, fits), &dumps), dumps));
    }
    let read = |(mut ran, dumps): (std::process::Child, PathBuf)| {
        assert!(!ran.wait().unwrap().success());
        serde_json::from_slice(&std::fs::read(dumps_in(&dumps).pop().expect("a dump")).unwrap()).unwrap()
    };
    ran.into_iter().map(read).collect()
}

/// The first three values of `n` in a dump, each with its frame.
fn first_of_n(dump: &Value) -> Vec<(u64, &str)> {
    let shown = dump["values"].as_array().unwrap().iter().filter(|value| value["name"] == "n");
    shown.take(3).map(|v| (v["frame"].as_u64().unwrap(), v["value"].as_str().unwrap())).collect()
}

/// A stack may end as a function takes its frame, before it saved what its caller
/// kept in registers: at its first instruction where a call writes no stack, as on
/// arm64. The dump has that caller and its values too.
#[test]
fn a_stack_overflows_dump_has_the_caller_of_the_last_call() {
    for dump in overflown("overflown-deepest", DEEPEST, |_, fits| [fits + 1, 0]) {
        let shown = first_of_n(&dump);
        // The last call is of `down(1)`, which has `down(0)` inlined: frame 0 when the
        // stack ended in it, and otherwise that of `down(2)`, which was making it.
        let made = shown[0].0;
        assert!(made <= 1, "{shown:?}");
        assert_eq!(shown, [(made, "2"), (made + 1, "3"), (made + 2, "4")]);
    }
}

/// A stack may end inside the allocator, whose code keeps no frame pointer: the dump has
/// the program's calls and their values all the same.
#[test]
fn a_stack_that_ends_in_the_allocator_has_the_program_s_calls() {
    // The last call allocates with less than one frame of `down` left, or than two, which
    // no way through the allocator fits in.
    for dump in overflown("overflown-allocator", LAST_ALLOCATES, |wider, fits| [fits - wider % 2, 1000]) {
        // On macOS nothing says what the allocator had saved as it took a frame.
        if cfg!(target_os = "linux") {
            assert_eq!(first_of_n(&dump), [(0, "0"), (1, "1"), (2, "2")]);
        }
        let stacks = dump["tasks"].as_array().unwrap().iter().map(|task| task["stack"].as_array().unwrap());
        let shown = |address: &Value| dump["frames"][address.as_str().unwrap()].to_string();
        let deepest: Vec<String> = stacks.max_by_key(|stack| stack.len()).unwrap().iter().take(40).map(shown).collect();
        assert!(deepest.iter().filter(|frames| frames.contains("down")).count() > 20, "{deepest:?}");
    }
}

#[cfg(target_os = "linux")]
const EACH_ALLOCATES: &str = r#"import std.console
import std.env

fn down(n: Int): Int {
    let taken = [n].repeat(100)
    if n < 0 { 0 } else { down(n + 1) + taken[9] }
}

fn wider(k: Int, a: Int, b: Int): Int {
    if k == 0 { down(1) } else { wider(k - 1, b, a) + k + a * b }
}

fn main() {
    let k = Int.parse(env.args().get(0) ?? "0") ?? 0
    let sum = spawn wider(k, k, k)
    console.println("{sum.wait()}")
}
"#;

/// The report of a fault in the allocator reads the unwind tables, which a stripped
/// executable has too. Where they are not there, or are not what they were, it is whole
/// all the same, with the calls it knows, and says that no table told the others.
#[cfg(target_os = "linux")]
#[test]
fn a_fault_in_the_allocator_is_reported_with_no_table_or_a_damaged_one() {
    use object::{Object, ObjectSection};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("damaged-tables");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("each.to"), EACH_ALLOCATES).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "each.to", "--strip", "--output", "whole"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let whole = std::fs::read(dir.join("whole")).unwrap();
    let file = object::File::parse(whole.as_slice()).unwrap();
    let section = |name: &str| {
        let (start, size) = file.section_by_name(name).unwrap().file_range().unwrap();
        start as usize..(start + size) as usize
    };
    let (index, records) = (section(".eh_frame_hdr"), section(".eh_frame"));
    // The segment that says where the index is, of type 0x6474e550.
    let headers = u64::from_le_bytes(whole[32..40].try_into().unwrap()) as usize;
    let mut segments = (headers..).step_by(56);
    let segment = segments.find(|&at| whole[at..at + 4] == 0x6474_e550u32.to_le_bytes()).unwrap();
    let damaged = |name: &str, damage: &dyn Fn(&mut [u8])| {
        let mut bytes = whole.clone();
        damage(&mut bytes);
        std::fs::write(dir.join(name), bytes).unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    damaged("absent", &|bytes| bytes[segment..segment + 4].fill(0));
    damaged("counts-more", &|bytes| bytes[index.start + 8..index.start + 12].fill(0x7f));
    damaged("points-out", &|bytes| {
        bytes[index.clone()][12..].as_chunks_mut::<8>().0.iter_mut().for_each(|entry| entry[4..].fill(0x7f))
    });
    damaged("taken-out", &|bytes| bytes[segment + 32..segment + 48].fill(0));
    // The word of each record that says how far back what it shares with others is.
    let shared = |bytes: &[u8]| -> Vec<usize> {
        let entries = bytes[index.clone()][12..].as_chunks::<8>().0;
        let at = |entry: &[u8; 8]| i32::from_le_bytes(entry[4..].try_into().unwrap());
        entries.iter().map(|entry| index.start.wrapping_add_signed(at(entry) as isize) + 4).collect()
    };
    damaged("shares-far", &|bytes| shared(bytes).into_iter().for_each(|at| bytes[at..at + 4].fill(0x7f)));
    damaged("too-long", &|bytes| bytes[records.clone()].fill(0xff));
    damaged("without-end", &|bytes| bytes[records.clone()].fill(0x80));
    damaged("empty", &|bytes| bytes[records.clone()].fill(0));
    damaged("changed", &|bytes| bytes[records.clone()].iter_mut().step_by(7).for_each(|byte| *byte ^= 0x5a));
    let report = |name: &str, wider: usize| {
        let ran = common::command(dir.join(name)).arg(wider.to_string()).env("TONDO_DUMP", "off").output().unwrap();
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert_eq!(ran.status.signal(), Some(11), "{name}: {said}");
        assert_eq!(said.matches("fatal: ").count(), 1, "{name}: {said}");
        assert!(said.contains("fatal: stack overflow: a task used all of its 8 MiB stack"), "{name}: {said}");
        said
    };
    for wider in 3..6 {
        let said = report("whole", wider);
        assert!(said.contains("  down") && !said.contains("no table says"), "{said}");
    }
    for name in [
        "absent",
        "taken-out",
        "counts-more",
        "points-out",
        "shares-far",
        "too-long",
        "without-end",
        "empty",
        "changed",
    ] {
        let said: Vec<String> = (3..6).map(|wider| report(name, wider)).collect();
        // Not where the stack ended in `down` itself.
        assert!(said.iter().any(|said| said.contains("no table says what called it")), "{name}: {said:?}");
    }
}

const PANICKING_STEP: &str = r#"import std.console

fn named(n: Int): String {
    if n > 1 {
        panic("too many: {n}")
    }
    "one"
}

fn main() {
    let got = recover {
        let first = named(1)
        let second = named(2)
        "{first} {second}"
    }
    console.println("failed: {got.isErr()}")
}
"#;

/// A step over a call that panics goes to the `recover` around it, and shows
/// nothing for what the function returned: a panic leaves it with no value.
#[test]
fn debugger_steps_over_a_call_that_panics() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-panicking-step");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("panicking.to"), PANICKING_STEP).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "panicking.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break panicking.to:12\ncontinue\nnext\nnext\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let returned: Vec<&str> = text.lines().filter(|l| l.contains("\"returned\"")).collect();
    assert_eq!(returned.len(), 1, "{text}");
    assert!(returned[0].contains("\\\"one\\\""), "{text}");
    assert!(text.contains("failed: true"), "{text}");
}

const FAILING_VIEW: &str = r#"import std.console
import std.debug

type Seen = { value: Int }

impl debug.View[String] for Seen {
    fn view(self): String {
        if self.value < 0 {
            panic("no view of {self.value}")
        }
        "seen {self.value}"
    }
}

fn work(n: Int): Int {
    let all = [Seen { value: 1 }, Seen { value: n }, Seen { value: 3 }]
    console.println("at {n} of {all.length()}")
    n * 2
}

fn main() {
    match recover { work(-7) } {
        ok(doubled) => console.println("made {doubled}")
        err(crash) => console.println("crashed: {crash.message}")
    }
}
"#;

/// A view that panics as the debugger shows its value ends the program with its
/// report, and does not go to a `recover` that the program runs.
#[test]
fn debugger_shows_a_view_that_panics() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-failing-view");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("failing.to"), FAILING_VIEW).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "failing.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break failing.to:17\ncontinue\nlocals\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let (text, told) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(told.contains("panic[P0008]: explicit-panic: no view of -7\n --> failing.to:9:13"), "{told}");
    assert!(!told.contains("SIGSEGV") && !text.contains("crashed"), "{text}\n{told}");
}

const WAITING_VIEW: &str = r#"import std.console
import std.debug
import std.sync
import std.time

type Cell = { value: Int }

type Shown = { name: String, all: Array[Int] }

impl debug.View[Shown] for Cell {
    fn view(self): Shown {
        time.sleep(time.hours(1))
        Shown { name: "cell", all: [self.value] }
    }
}

fn works(started: sync.Atomic[Int]) {
    defer {
        let mine = Cell { value: 8 }
        console.println("cleans up {mine.value}")
    }
    _ = started.add(1)
    time.sleep(time.hours(1))
}

fn main() {
    let started: sync.Atomic[Int] = sync.Atomic(0)
    let task = spawn works(started)
    for started.load() == 0 {
        time.sleep(time.milliseconds(1))
    }
    task.cancel()
    console.println("ends")
}
"#;

/// A view that waits as the debugger shows its value, in a task that was
/// cancelled, gives none: the debugger says so, and the program goes on.
#[test]
fn debugger_shows_a_view_that_waits_in_a_cancelled_task() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-waiting-view");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("waiting.to"), WAITING_VIEW).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "waiting.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break waiting.to:20\ncontinue\nlocals\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let (text, told) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(text.contains("its view waits, and its task is cancelled"), "{text}\n{told}");
    assert!(text.contains("cleans up 8") && text.contains("ends") && !told.contains("SIGSEGV"), "{text}\n{told}");
}

/// A breakpoint that captures gives the stack and the bindings where its
/// condition holds, and the program goes on.
#[test]
fn debugger_captures_without_stopping() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-capture");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("spawning.to"), SPAWNING).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "spawning.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break spawning.to:6 if i == 2 capture\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let captured: Vec<&Value> = lines.iter().filter_map(|l| l.get("captured")).collect();
    assert_eq!(captured.len(), 1, "{lines:?}");
    assert_eq!((&captured[0]["at"], &captured[0]["task"]), (&json!("spawning.to:6 in work"), &json!(2)));
    let total = captured[0]["locals"].as_array().unwrap().iter().find(|l| l["name"] == "total").unwrap();
    assert_eq!(total["value"], "101");
    // It never stopped: the program ran to its end.
    assert_eq!(lines.iter().filter(|l| l.get("stopped").is_some()).count(), 1);
    assert!(text.contains("some(110)"), "{text}");
}

#[test]
fn every_object_of_a_debug_build() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("objects");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dumped.to"), DUMPED).unwrap();
    let executable = dir.join("dumped");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "dumped.to", "--debug", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = common::command(&executable)
        .env("TONDO_DIAGNOSTICS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    let file = dir.join("objects.dump.json");
    let pid = child.id().to_string();
    let output =
        common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", &pid, "--output"]).arg(&file).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    drop(child.stdin.take());
    child.wait().unwrap();

    let file = file.to_str().unwrap();
    let types = tondo(&["dump", "read", file, "objects", "--json"])["objects"].clone();
    let strings = types["types"].as_array().unwrap().iter().find(|t| t["type"] == "String").unwrap();
    assert!(strings["objects"].as_u64().unwrap() >= 20000, "{types}");
    // One of the strings the channel keeps, and what keeps it.
    let dump: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let entry = dump["objects"]["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["text"] == "entry 7 entry 7 entry 7 entry 7 entry 7 entry 7 entry 7 entry 7 entry 7 entry 7 ");
    let address = entry.unwrap()["address"].as_str().unwrap();
    let object = tondo(&["dump", "read", file, "object", address, "--json"])["object"].clone();
    assert_eq!(object["type"], "String");
    let chain = object["chain"].as_array().unwrap();
    assert_eq!(chain[0], "task 1");
    assert!(chain[1].as_str().unwrap().starts_with("(Sender[String], Receiver[String])"), "{object}");
}

/// A dump of a debug build shows each task's contexts, and computes a
/// context's initial value to show it, in the thread that stopped the
/// program: that code, a line at a time, does not wait for the program to
/// go on, which only that thread would let it do, and the next stop does
/// not wait for that thread either, so each dump has its objects.
#[test]
fn a_debug_build_dumps_the_contexts_it_computes() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump_computed");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn named(): String {\n    let parts = [\"comp\", \"uted\"]\n    \"{parts[0]}{parts[1]}\"\n}\n\n\
                   context Settings = {\n    name: String = named()\n}\n\n\
                   fn main() {\n    console.println(\"ready\")\n    let _ = console.flush()\n    let _ = console.readLine()\n    console.println(Settings.name)\n}\n";
    std::fs::write(dir.join("computed.to"), program).unwrap();
    let executable = dir.join("computed");
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "computed.to", "--debug", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(&executable)
            .env("TONDO_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let pid = child.id().to_string();
    for n in 0..2 {
        let file = dir.join(format!("computed-{n}.dump.json"));
        let mut dumping =
            common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", &pid, "--output"]).arg(&file).spawn().unwrap();
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(dumping.wait().unwrap()));
        // The cap bounds a hang: a dump that works ends in milliseconds.
        let Ok(status) = ended.recv_timeout(std::time::Duration::from_secs(120)) else {
            let _ = child.kill();
            panic!("dump {n} of a debug build never ended");
        };
        assert!(status.success());
        let dump: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(dump["objects"]["list"].is_array(), "dump {n}: {}", dump["objects_missing"]);
    }
    // A dump that could not stop the program, as the runtime writes it,
    // says why it has no objects.
    let file = dir.join("computed-1.dump.json");
    let mut dump: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    dump.as_object_mut().unwrap().remove("objects");
    dump["objects_missing"] = json!("the program did not stop for the dump within 2 s");
    let missing = dir.join("missing.dump.json");
    std::fs::write(&missing, dump.to_string()).unwrap();
    let read = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["dump", "read"])
        .arg(&missing)
        .arg("objects")
        .output()
        .unwrap();
    assert!(!read.status.success());
    let said = String::from_utf8_lossy(&read.stderr);
    assert!(said.contains("this dump has no objects: the program did not stop for the dump within 2 s"), "{said}");
    let summary = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", "read"]).arg(&missing).output().unwrap();
    let said = String::from_utf8_lossy(&summary.stdout);
    assert!(said.contains("no objects: the program did not stop for the dump within 2 s"), "{said}");
    drop(child.stdin.take());
    line.clear();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "computed\n");
    assert!(child.wait().unwrap().success());
}

const STOPPING: &str = "import std.console

fn pick(values: Array[Int], at: Int): Int {
    return values[at]
}

fn main() {
    var total = 0
    for i in 0..4 {
        total = total + i
    }
    console.println(\"{total}\")
    console.println(\"{pick([1, 2], total)}\")
}
";

/// A logpoint writes and goes on; a count of hits stops at the one asked
/// for; a binding changes; and a panic stops where the program's code
/// panicked, before it unwinds.
#[test]
fn debugger_logs_counts_changes_and_stops_at_panics() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-stops");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stopping.to"), STOPPING).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--json", "stopping.to"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let script = "break stopping.to:10 log at {i}: {total}\nbreak stopping.to:10 hits 3\ncontinue\nset total 40\ncontinue\nlocals\nframe 1\nprint total\ncontinue\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let lines: Vec<Value> =
        String::from_utf8_lossy(&output.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let logged: Vec<&str> = lines.iter().filter_map(|l| l["logged"].as_str()).collect();
    assert_eq!(logged, ["at 0: 0", "at 1: 0", "at 2: 1", "at 3: 42"], "{lines:?}");
    let stops: Vec<&Value> = lines.iter().filter_map(|l| l.get("stopped")).collect();
    assert_eq!(
        (stops[1]["why"].as_str(), stops[1]["at"].as_str()),
        (Some("breakpoint 2"), Some("stopping.to:10 in main"))
    );
    let set = lines.iter().find(|l| l["name"] == "total").unwrap();
    assert_eq!(set["value"], "40");
    // 40, then + 2 and + 3: `pick` reads past the end, and the panic
    // stops there.
    let panic = stops[2]["why"].as_str().unwrap();
    assert!(panic.starts_with("panic[P0001]: bounds: index 45 is out of bounds"), "{panic}");
    assert_eq!(stops[2]["at"], "stopping.to:4 in pick");
    let locals = lines.iter().find_map(|l| l["locals"].as_array()).unwrap();
    assert_eq!(locals.iter().find(|l| l["name"] == "at").unwrap()["value"], "45");
    let total = lines.iter().filter(|l| l["name"] == "total").nth(1).unwrap();
    assert_eq!(total["value"], "45");
    assert!(lines.iter().any(|l| l.get("exited").is_some()));
}

/// The Debug Adapter Protocol for one test: requests in order, and what
/// comes back. Dropped, as when an assertion fails before the end, it ends
/// the adapter as `terminate` does, which ends the program it launched too.
struct Adapter {
    /// The adapter, until it is waited for.
    child: Option<Started>,
    /// Its input, until it is closed.
    input: Option<std::process::ChildStdin>,
    output: BufReader<std::process::ChildStdout>,
    seq: u64,
    events: Vec<Value>,
}

impl Adapter {
    fn start() -> Adapter {
        Adapter::with(&[])
    }

    /// With the cache of `tondo` in a directory of its own.
    fn start_in(cache: &Path) -> Adapter {
        Adapter::with(&[("XDG_CACHE_HOME", cache.as_os_str())])
    }

    fn with(variables: &[(&str, &std::ffi::OsStr)]) -> Adapter {
        Adapter::taking(&[], variables)
    }

    /// With options of `tondo dap`.
    fn taking(args: &[&str], variables: &[(&str, &std::ffi::OsStr)]) -> Adapter {
        let mut child = Started::new(
            common::command(env!("CARGO_BIN_EXE_tondo"))
                .arg("dap")
                .args(args)
                .envs(variables.iter().copied())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Adapter { child: Some(child), input, output, seq: 0, events: Vec::new() }
    }

    fn ask(&mut self, command: &str, arguments: Value) -> Value {
        let message = self.respond(command, arguments);
        assert_eq!(message["success"], true, "{message}");
        message["body"].clone()
    }

    /// Why the adapter refused a request.
    fn refused(&mut self, command: &str, arguments: Value) -> String {
        let message = self.respond(command, arguments);
        assert_eq!(message["success"], false, "{message}");
        message["message"].as_str().unwrap_or_default().to_string()
    }

    fn respond(&mut self, command: &str, arguments: Value) -> Value {
        self.send(command, arguments);
        self.response(command)
    }

    /// A request, whose response comes later.
    fn send(&mut self, command: &str, arguments: Value) {
        self.seq += 1;
        let text =
            json!({ "seq": self.seq, "type": "request", "command": command, "arguments": arguments }).to_string();
        let input = self.input.as_mut().expect("the adapter's input, before it was closed");
        std::io::Write::write_all(input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes()).unwrap();
    }

    fn response(&mut self, command: &str) -> Value {
        loop {
            let message = dap_read(&mut self.output);
            if message["type"] == "response" && message["command"] == command {
                return message;
            }
            self.events.push(message);
        }
    }

    /// The arguments of a request the adapter makes of the editor.
    fn asked(&mut self, command: &str) -> Value {
        // It may have come while the answer to another request was awaited.
        if let Some(at) = self.events.iter().position(|e| e["type"] == "request" && e["command"] == command) {
            return self.events.remove(at)["arguments"].clone();
        }
        loop {
            let message = dap_read(&mut self.output);
            if message["type"] == "request" && message["command"] == command {
                return message["arguments"].clone();
            }
            // No more requests come: waiting would hang the tests.
            assert!(message["event"] != "terminated", "the session ended before `{command}`: {:?}", self.events);
            self.events.push(message);
        }
    }

    fn until(&mut self, event: &str) -> Value {
        if let Some(at) = self.events.iter().position(|e| e["event"] == event) {
            return self.events.remove(at)["body"].clone();
        }
        loop {
            let message = dap_read(&mut self.output);
            if message["event"] == event {
                return message["body"].clone();
            }
            // No more events come: waiting would hang the tests.
            assert!(message["event"] != "terminated", "the session ended before `{event}`: {:?}", self.events);
            self.events.push(message);
        }
    }

    /// Stops at a verified breakpoint in a single test and removes it
    /// before stepping, as one line can have several probes.
    fn in_test(project: &str, source: &str, name: &str, line: u64) -> (Self, Value, Value) {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(project);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
        let file = dir.join("src/main_test.to");
        std::fs::write(&file, source).unwrap();
        let mut adapter = Self::start();
        adapter.ask("initialize", json!({ "adapterID": "tondo" }));
        let test = format!("{project}::unit::{project}::{name}");
        adapter.ask("launch", json!({ "program": ".", "cwd": dir, "test": test }));
        let source = json!({ "path": file });
        let set = adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [{ "line": line }] }));
        assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
        adapter.ask("configurationDone", json!({}));
        let stop = adapter.until("stopped");
        assert_eq!(stop["reason"], "breakpoint", "{stop}");
        let thread = stop["threadId"].clone();
        let frames = adapter.ask("stackTrace", json!({ "threadId": thread }))["stackFrames"].take();
        assert_eq!(frames[0]["line"], line, "{frames}");
        adapter.ask("setBreakpoints", json!({ "source": source, "breakpoints": [] }));
        (adapter, thread, frames)
    }

    /// Ask for the variables of every scope the adapter offers, including
    /// any new one. Check the names separately so a missing scope fails too.
    fn expand_scopes(&mut self, frame: &Value, expected: &[&str]) -> Value {
        let scopes = self.ask("scopes", json!({ "frameId": frame }));
        let mut shown = json!({});
        let mut names = Vec::new();
        for scope in scopes["scopes"].as_array().unwrap() {
            let name = scope["name"].as_str().unwrap();
            let reference = &scope["variablesReference"];
            assert!(reference.as_u64().unwrap() > 0, "{scope}");
            let values = self.ask("variables", json!({ "variablesReference": reference }));
            assert!(values["variables"].is_array(), "{name}: {values}");
            shown[name] = values["variables"].clone();
            names.push(name);
        }
        assert_eq!(names, expected, "{scopes}");
        shown
    }

    fn marker(&mut self, shown: &Value) -> Value {
        let context = &shown["Context"][0];
        assert_eq!(context["name"], "Marker", "{shown}");
        let fields = self.ask("variables", json!({ "variablesReference": context["variablesReference"] }));
        assert_eq!(fields["variables"][0]["name"], "id", "{fields}");
        fields["variables"].clone()
    }

    fn pass(mut self, thread: &Value) {
        self.ask("continue", json!({ "threadId": thread }));
        self.until("terminated");
        assert!(
            self.events.iter().any(|e| e["body"]["output"].as_str().is_some_and(|s| s.contains("the test passed"))),
            "{:?}",
            self.events
        );
        self.stop();
    }

    /// Ends the session as an editor does, and waits until the adapter has
    /// ended the program it launched, and itself.
    fn stop(mut self) {
        self.ask("disconnect", json!({}));
        assert!(self.ended(), "the adapter never ended after `disconnect`");
    }

    /// The adapter's process id.
    fn id(&self) -> u32 {
        self.child.as_ref().expect("the adapter, before it was waited for").id()
    }

    /// Ends the adapter as an editor that goes away does, by SIGTERM, on
    /// which it ends the program it launched before itself, and waits for
    /// it: whether it ended. Killing it outright would leave that program
    /// running with no parent, and so would a kill right after `disconnect`,
    /// which the adapter answers before it ends the program.
    fn terminate(&mut self) -> bool {
        if let Some(child) = &self.child {
            // Until it is waited for, its pid is no other process's.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        }
        self.ended()
    }

    /// Closes the adapter's input with no `disconnect`, as the system does
    /// when the editor is killed, and waits for it: whether it ended.
    fn leave(&mut self) -> bool {
        self.input = None;
        self.ended()
    }

    /// Waits for the adapter to end, at most the cap of a hang, after which
    /// it kills it: whether it ended by itself.
    fn ended(&mut self) -> bool {
        let Some(started) = self.child.take() else { return true };
        let mut child = started.take();
        let pid = child.id() as i32;
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(child.wait()));
        let ended = waited.recv_timeout(common::CAP).is_ok();
        if !ended {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        ended
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        if !self.terminate() && !std::thread::panicking() {
            panic!("the adapter never ended in {} s after SIGTERM", common::CAP.as_secs());
        }
    }
}

const TICKING: &str = "enum Mode {
    Quiet
    Loud
}

fn word(): String {
    \"v1\"
}

let _mode = Ref(Mode.Quiet)
var turns = 0
for {
    turns = (turns + word().length()) % 1000
}
";

/// Debug Live: a panic stops, a fix is saved and reloaded, and going on starts
/// the function again with what its caller has.
#[test]
fn debug_live_starts_again_what_panicked() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debug-live-panic");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("shares.to");
    let program = "import std.console\n\nfn share(total: Int, by: Int): Int {\n    total / by\n}\n\n\
        fn main() {\n    var seen = 0\n    for seen < 3 {\n        seen += 1\n        \
        console.println(\"{seen} {share(12, 2 - seen)}\")\n    }\n}\n";
    std::fs::write(&file, program).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "shares.to", "cwd": dir, "live": true }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "exception", "{stopped}");
    let stack = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(stack["stackFrames"][0]["name"], "share", "{stack}");
    let fixed = program.replace("    total / by\n", "    if by == 0 {\n        return 0\n    }\n    total / by\n");
    std::fs::write(&file, fixed).unwrap();
    let reloaded = adapter.ask("reload", json!({}));
    assert!(reloaded["changed"].as_array().unwrap().contains(&json!("share")), "{reloaded}");
    adapter.ask("continue", json!({ "threadId": stopped["threadId"] }));
    let mut said = String::new();
    while !said.contains("3 -12") {
        said.push_str(adapter.until("output")["output"].as_str().unwrap());
    }
    assert!(said.contains("1 12") && said.contains("2 0"), "{said}");
    adapter.stop();
}

/// A `restartFrame` the program refuses leaves it stopped, and the variables
/// the editor shows still answer.
#[test]
fn debug_adapter_keeps_its_variables_when_a_frame_does_not_restart() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-refused");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn main() {\n    let kept = [1, 2]\n    let total = [\n        kept.length(),\n        \
                   kept.length(),\n    ]\n    console.println(\"{total.length()}\")\n}\n";
    std::fs::write(dir.join("kept.to"), program).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "kept.to", "cwd": dir, "live": true }));
    let breakpoints = json!([{ "line": 6 }]);
    adapter.ask("setBreakpoints", json!({ "source": { "path": dir.join("kept.to") }, "breakpoints": breakpoints }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let frame = adapter.ask("stackTrace", json!({ "threadId": 1 }))["stackFrames"][0].clone();
    assert_eq!(frame["line"], 6, "{frame}");
    let scopes = adapter.ask("scopes", json!({ "frameId": frame["id"] }));
    let locals = json!({ "variablesReference": scopes["scopes"][0]["variablesReference"] });
    let shown = adapter.ask("variables", locals.clone());
    assert_eq!(shown["variables"][0]["name"], "kept", "{shown}");
    let refused = adapter.refused("restartFrame", json!({ "frameId": frame["id"] }));
    assert!(refused.contains("it restarts where one starts, at lines 4–5, 9"), "{refused}");
    // Each answer has references of its own.
    let after = adapter.ask("variables", locals);
    assert_eq!(after["variables"][0]["value"], shown["variables"][0]["value"], "{after}");
    let items = json!({ "variablesReference": shown["variables"][0]["variablesReference"] });
    assert_eq!(adapter.ask("variables", items)["variables"][1]["value"], "2");
    adapter.stop();
}

/// Debug Live: the request `reload` says what changed, or why it did not,
/// and whether the change needs the program started again.
#[test]
fn debug_adapter_reloads_a_live_build() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-live");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("ticking.to");
    std::fs::write(&file, TICKING).unwrap();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "ticking.to", "cwd": dir, "live": true }));
    adapter.until("initialized");
    adapter.ask("configurationDone", json!({}));
    std::fs::write(&file, TICKING.replace("\"v1\"", "\"v2\"")).unwrap();
    let reloaded = adapter.ask("reload", json!({}));
    assert_eq!(reloaded["changed"], json!(["word"]), "{reloaded}");
    std::fs::write(&file, TICKING.replace("\"v1\"\n}", "\"v2\"\n")).unwrap();
    let refused = adapter.ask("reload", json!({}));
    assert_eq!(refused["restart"], false, "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("not reloaded"), "{refused}");
    std::fs::write(&file, TICKING.replace("    Quiet\n", "").replace("Ref(Mode.Quiet)", "Ref(Mode.Loud)")).unwrap();
    let refused = adapter.ask("reload", json!({}));
    assert_eq!(refused["restart"], true, "{refused}");
    adapter.stop();
}

#[test]
fn debug_adapter_stops_at_panics_and_opens_dumps() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-panics");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stopping.to"), STOPPING).unwrap();
    let mut adapter = Adapter::start();
    let capabilities = adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    assert_eq!(capabilities["exceptionBreakpointFilters"][0]["filter"], "panic");
    adapter.ask("launch", json!({ "program": "stopping.to", "cwd": dir }));
    adapter.until("initialized");
    adapter.ask("setExceptionBreakpoints", json!({ "filters": ["panic"] }));
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    assert_eq!(stopped["reason"], "exception");
    assert!(stopped["text"].as_str().unwrap().contains("index 6 is out of bounds"), "{stopped}");
    let info = adapter.ask("exceptionInfo", json!({ "threadId": stopped["threadId"] }));
    assert_eq!(info["exceptionId"], "panic");
    adapter.ask("continue", json!({ "threadId": stopped["threadId"] }));
    adapter.until("terminated");
    adapter.stop();

    // A dump of a program that panicked: its task and where it was.
    let crashes = dir.join("crashes");
    let _ = std::fs::remove_dir_all(&crashes);
    std::fs::create_dir_all(&crashes).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "stopping.to"])
        .env("TONDO_DUMP", &crashes)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let dump = std::fs::read_dir(&crashes).unwrap().next().unwrap().unwrap().path();
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": dump, "cwd": dir }));
    adapter.until("initialized");
    adapter.ask("configurationDone", json!({}));
    let stopped = adapter.until("stopped");
    let threads = adapter.ask("threads", json!({}));
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1, "{threads}");
    let trace = adapter.ask("stackTrace", json!({ "threadId": stopped["threadId"] }));
    let frames = trace["stackFrames"].as_array().unwrap();
    let pick = frames.iter().find(|f| f["name"] == "pick").unwrap_or_else(|| panic!("{trace}"));
    assert_eq!((pick["line"].as_u64(), pick["source"]["name"].as_str()), (Some(4), Some("stopping.to")));
    // What the failed check's code still held, each with its value, and
    // its task. The index is always there, as the check reads it; the
    // array only where the code that reports the panic left its register
    // alone, as on x86-64 and not on aarch64.
    let scopes = adapter.expand_scopes(&pick["id"], &["Bindings", "Task", "Memory"]);
    let bindings = &scopes["Bindings"];
    let shown: Vec<_> =
        bindings.as_array().unwrap().iter().map(|v| format!("{} = {}", v["name"], v["value"])).collect();
    assert!(shown.contains(&"\"at\" = \"6\"".to_string()), "{bindings}");
    assert!(shown.iter().all(|s| ["\"at\" = \"6\"", "\"values\" = \"[1, 2]\""].contains(&s.as_str())), "{bindings}");
    if cfg!(target_arch = "x86_64") {
        assert!(shown.contains(&"\"values\" = \"[1, 2]\"".to_string()), "{bindings}");
    }
    assert_eq!(scopes["Task"][0]["name"], "state");
    for site in scopes["Memory"].as_array().unwrap() {
        assert!(site["value"].as_str().unwrap().contains(" bytes in "), "{site}");
    }
    adapter.stop();
}

/// A core of a running child as the kernel writes one, from what `/proc`
/// says of it: its memory and files, and the signal that would have ended
/// it. `None` under an emulator, whose process is not the program.
#[cfg(target_os = "linux")]
fn core_of(pid: u32, executable: &Path, core: &Path) -> Option<()> {
    use std::os::unix::fs::FileExt;
    let le = |value: u64| value.to_le_bytes();
    let auxv = std::fs::read(format!("/proc/{pid}/auxv")).unwrap();
    let entry = auxv.as_chunks::<16>().0.iter().find(|pair| pair[..8] == le(9))?;
    let entry = u64::from_le_bytes(entry[8..].try_into().unwrap());
    let memory = std::fs::File::open(format!("/proc/{pid}/mem")).unwrap();
    let (mut files, mut names, mut segments) = (Vec::new(), Vec::new(), Vec::new());
    let mut image = false;
    for line in std::fs::read_to_string(format!("/proc/{pid}/maps")).unwrap().lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (start, end) = fields[0].split_once('-').unwrap();
        let (start, end) = (u64::from_str_radix(start, 16).unwrap(), u64::from_str_radix(end, 16).unwrap());
        let offset = u64::from_str_radix(fields[2], 16).unwrap();
        let path = fields.get(5).copied().unwrap_or_default();
        if path.starts_with('/') {
            files.extend([le(start), le(end), le(offset / 4096)].concat());
            names.extend(path.as_bytes().iter().copied().chain([0]));
            image |= start <= entry && entry < end && Path::new(path) == executable;
        }
        // As the kernel does: what the program wrote, not its code.
        if fields[1].starts_with('r') && !fields[1].contains('x') && !path.starts_with("[v") {
            let mut bytes = vec![0; (end - start) as usize];
            if memory.read_exact_at(&mut bytes, start).is_ok() {
                segments.push((start, bytes));
            }
        }
    }
    if !image {
        return None;
    }
    let mut mapped = [le(files.len() as u64 / 24), le(4096)].concat();
    mapped.extend(files);
    mapped.extend(names);
    let mut status = vec![0; 112 + 34 * 8];
    status[32..36].copy_from_slice(&pid.to_le_bytes());
    let mut signal = vec![0; 128];
    signal[0] = 6;
    let notes = [(1u32, status), (6, auxv), (0x4649_4c45, mapped), (0x5349_4749, signal)];
    let mut note = Vec::new();
    for (kind, bytes) in notes {
        note.extend(5u32.to_le_bytes());
        note.extend((bytes.len() as u32).to_le_bytes());
        note.extend(kind.to_le_bytes());
        note.extend(b"CORE\0\0\0\0");
        note.extend(&bytes);
        note.resize(note.len().next_multiple_of(4), 0);
    }
    let machine: u16 = if cfg!(target_arch = "x86_64") { 62 } else { 183 };
    let mut header = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    header.extend(4u16.to_le_bytes());
    header.extend(machine.to_le_bytes());
    header.extend(1u32.to_le_bytes());
    header.extend([0; 8]);
    header.extend(le(64));
    header.extend([0; 8]);
    header.extend([0; 4]);
    header.extend(64u16.to_le_bytes());
    header.extend(56u16.to_le_bytes());
    header.extend((segments.len() as u16 + 1).to_le_bytes());
    header.extend([0; 6]);
    let mut at = 64 + 56 * (segments.len() as u64 + 1);
    let mut entry = |kind: u32, address: u64, size: u64| {
        header.extend(kind.to_le_bytes());
        header.extend([0; 4]);
        header.extend([le(at), le(address), [0; 8], le(size), le(size), [0; 8]].concat());
        at += size;
    };
    entry(4, 0, note.len() as u64);
    for (address, bytes) in &segments {
        entry(1, *address, bytes.len() as u64);
    }
    header.extend(note);
    for (_, bytes) in segments {
        header.extend(bytes);
    }
    std::fs::write(core, header).unwrap();
    Some(())
}

#[cfg(target_os = "linux")]
#[test]
fn reads_a_core_with_the_tasks_that_waited() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("observe-core");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn deep(rounds: Int): Int {\n    let _ = console.readLine()\n    rounds + 1\n}\n\n\
        fn middle(rounds: Int): Int {\n    let value = deep(rounds)\n    console.println(\"{value}\")\n    value\n}\n\n\
        enum Way { Fast, Slow(Int) }\n\n\
        type Order = { id: Int, tags: Array[String], note: String?, @secret pin: Int, way: Way, stock: Map[String, Int], kinds: Set[String] }\n\n\
        fn main() {\n    let order = Order { id: 7, tags: [\"a\", \"b\"], note: some(\"hi\"), pin: 1234, way: Way.Slow(3), stock: [\"tea\": 2], kinds: Set[\"x\"] }\n    \
        let other = spawn middle(2)\n    console.println(\"ready\")\n    let _ = console.flush()\n    \
        console.println(\"{other.wait()} {order.id} {order.tags.length()}\")\n}\n";
    std::fs::write(dir.join("waits.to"), program).unwrap();
    let executable = dir.join("waits");
    let build = |output: &Path, flags: &[&str]| {
        let status = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "waits.to", "--output"])
            .arg(output)
            .args(flags)
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(status.success());
    };
    // Without its symbols: the table of lines stays.
    build(&executable, &["--strip"]);
    let mut child = common::command(&executable)
        .env("TONDO_DUMP", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");
    // The task that reads, and `main` that waits for it, get to their waits
    // after the program says it is ready.
    until_waiting(child.id(), 2, &dir.join("before.json"));
    let core = dir.join("waits.core");
    let written = core_of(child.id(), &executable, &core);
    child.kill().unwrap();
    child.wait().unwrap();
    if written.is_none() {
        return;
    }

    let core = core.to_str().unwrap();
    let dump = tondo(&["dump", "read", core, "--json"]);
    assert!(dump["summary"].as_str().unwrap().contains("SIGABRT (signal 6)"), "{dump}");
    let stacks = tondo(&["dump", "read", core, "stacks", "--json"]);
    let text = stacks.to_string();
    assert!(text.contains("waits.to:23 in main"), "{text}");
    assert!(text.contains("waits.to:4 in deep") && text.contains("waits.to:9 in middle"), "{text}");
    // What it waited for, and what it did before.
    let tasks = tondo(&["dump", "read", core, "tasks", "--json"]).to_string();
    assert!(tasks.contains("a task to end"), "{tasks}");
    let events = tondo(&["dump", "read", core, "events", "--json"]).to_string();
    assert!(events.contains("\"spawned\""), "{events}");
    // A number of a task that waited, through the frames of the runtime.
    let locals = tondo(&["dump", "read", core, "locals", "2", "--json"]).to_string();
    assert!(locals.contains("rounds") && locals.contains("\"2\""), "{locals}");
    // A value of the program's own type, with its secrets kept.
    let locals = tondo(&["dump", "read", core, "locals", "1", "--json"]).to_string();
    let shown = "Order { id: 7, tags: [\\\"a\\\", \\\"b\\\"], note: some(\\\"hi\\\"), pin: <secret>, way: Way.Slow(3), stock: [\\\"tea\\\": 2], kinds: Set[\\\"x\\\"] }";
    assert!(locals.contains(shown), "{locals}");

    // In the editor, as any dump.
    let mut adapter = Adapter::start();
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "dump": core, "cwd": dir }));
    adapter.until("initialized");
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let threads = adapter.ask("threads", json!({}));
    assert!(threads["threads"].as_array().unwrap().len() >= 2, "{threads}");
    adapter.stop();

    // As a file, for a program that moved, for all that reads a dump.
    let moved = dir.join("elsewhere");
    std::fs::rename(&executable, &moved).unwrap();
    let refused = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", "read", core]).output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--executable"));
    let dumps = dir.join("dumps");
    std::fs::create_dir_all(&dumps).unwrap();
    let output = dumps.join("waits.dump.json");
    let args = ["dump", "core", core, "--executable", moved.to_str().unwrap(), "--output"];
    let answer = tondo(&[&args[..], &[output.to_str().unwrap(), "--json"]].concat());
    assert_eq!(answer["file"], output.to_str().unwrap());
    assert_eq!(tondo(&["dump", "group", dumps.to_str().unwrap(), "--json"])["groups"][0]["count"], 1);
    // From a pipe, as `core_pattern` gives it, leaving only the dump.
    let piped = dumps.join("piped.dump.json");
    let args = ["dump", "core", "-", "--executable", moved.to_str().unwrap(), "--output", piped.to_str().unwrap()];
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(args)
        .stdin(std::fs::File::open(core).unwrap())
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(std::fs::read_dir(&dumps).unwrap().count(), 2);
    assert_eq!(tondo(&["dump", "group", dumps.to_str().unwrap(), "--json"])["groups"][0]["count"], 2);
    // A failure as an issue, by the start of its signature.
    let group = tondo(&["dump", "group", dumps.to_str().unwrap(), "--json"]);
    let signature = group["groups"][0]["signature"].as_str().unwrap();
    let issue = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["dump", "issue", dumps.to_str().unwrap(), &signature[..6]])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&issue.stdout);
    assert!(said.starts_with("# SIGABRT") && said.contains("Seen 2 times") && said.contains("```"), "{said}");

    // Another build is not this one.
    build(&dir.join("other"), &["--debug"]);
    let args = ["dump", "core", core, "--executable", "other"];
    let refused = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--executable"), "{refused:?}");
    // Over a gigabyte, which only a failure is read from.
    std::fs::remove_file(core).unwrap();
}

/// A text in each of its forms, which `text_layout` describes: what the
/// runtime's dump and a core show of each, the core read by the toolchain
/// without the runtime.
#[cfg(target_os = "linux")]
const TEXTS: &str = r#"import std.console

/// Made in its region: a text whose length the compiler does not bound.
fn joined(parts: Array[String]): String {
    parts.join("+")
}

/// Holds a text and pieces of one on the heap, as another task reads them.
fn kept(text: String, pieces: Array[String]): Int {
    text.length() + pieces.length()
}

fn main() {
    let short = "abc"
    let literal = "a literal of many bytes"
    let n = console.readLine() ?? "0"
    let framed = "n is {n}!"
    let pieces = "alpha-one bravo-two charlie-three delta-four".split(" ")
    let piece = pieces[2]
    let region = joined(pieces)
    let heap = "{n} on the heap, past what a frame holds of a text made there"
    let shared = "echo-five foxtrot-six golf-seven hotel-eight".split(" ")
    let other = spawn kept(heap, shared)
    let sharedPiece = shared[1]
    console.println("ready")
    let _ = console.flush()
    let _ = console.readLine()
    console.println("{short} {literal} {framed} {piece} {region} {heap} {sharedPiece} {other.wait()}")
}
"#;

#[cfg(target_os = "linux")]
#[test]
fn a_dump_and_a_core_show_every_form_of_a_text() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("observe-texts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("texts.to"), TEXTS).unwrap();
    let file = dir.join("texts.to");
    let file = file.to_str().unwrap();
    // Where each text is made, as a release build makes it: if one of these
    // changes, the program no longer holds every form.
    let made = tondo(&["optimizations", file, "--function", "main", "--json"]);
    let made: Vec<(u64, String)> = made["optimizations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["line"].as_u64().unwrap(), r["text"].as_str().unwrap().to_string()))
        .collect();
    let at = |line: u64, said: &str| made.iter().any(|(l, text)| *l == line && text.contains(said));
    assert!(at(17, "made in the frame"), "framed: {made:?}");
    assert!(at(18, "goes in a region"), "pieces of a region's room: {made:?}");
    assert!(at(5, "goes in a region"), "a text of a region: {made:?}");
    assert!(at(21, "made on the heap"), "a text of the heap: {made:?}");
    assert!(at(22, "stays on the heap"), "pieces of a block of the heap: {made:?}");

    let executable = dir.join("texts");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "texts.to", "--output"])
        .arg(&executable)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = common::command(&executable)
        .env("TONDO_DUMP", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"42\n").unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");
    let dump = dir.join("texts.json");
    until_waiting(child.id(), 1, &dump);
    let core = dir.join("texts.core");
    let cored = core_of(child.id(), &executable, &core);
    child.kill().unwrap();
    child.wait().unwrap();

    let expected = [
        ("short", "abc"),
        ("literal", "a literal of many bytes"),
        ("n", "42"),
        ("framed", "n is 42!"),
        ("piece", "charlie-three"),
        ("region", "alpha-one+bravo-two+charlie-three+delta-four"),
        ("heap", "42 on the heap, past what a frame holds of a text made there"),
        ("sharedPiece", "foxtrot-six"),
    ];
    let mut read = vec![dump];
    read.extend(cored.map(|()| core.clone()));
    for file in read {
        let locals = tondo(&["dump", "read", file.to_str().unwrap(), "locals", "1", "--json"]);
        let bindings = locals["locals"]["bindings"].as_array().unwrap();
        for (name, text) in expected {
            let shown = bindings.iter().find(|b| b["name"] == name).map(|b| b["value"].clone());
            assert_eq!(shown, Some(json!(format!("{text:?}"))), "{name} in {}: {locals}", file.display());
        }
    }
    if cored.is_some() {
        // Over a gigabyte, which only a failure is read from.
        std::fs::remove_file(core).unwrap();
    }
}

/// A cell that may be in a cycle starts the collector's thread, which is the
/// runtime's: a run with one is copied as any other, both as `--last` records
/// its end and as its replay keeps checkpoints. A thread of the program's would
/// be lost in a copy, so a run that has them is not copied.
#[test]
fn a_run_with_a_cell_is_copied() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-cell");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let node = "\ntype Node = { next: sync.Mutex[Ref[Node]?] }\n\nfn main() {\n    \
        let node = Ref(Node { next: sync.Mutex(none) })\n    node.value.next.set(node)\n";
    let last =
        UNTIL_TOLD.replace("import std.time\n\nfn main() {\n", &format!("import std.sync\nimport std.time\n{node}"));
    assert!(last.contains(node));
    std::fs::write(dir.join("last.to"), format!("{last}    panic(\"the end\")\n}}\n")).unwrap();
    // Waits until the start of the run went, which takes a copy.
    let last = record_its_end(&dir, "last", "last.to");
    assert!(!last.status.success());
    let whole = format!(
        "import std.sync\n{node}    var total = 0\n    for n in 0..200000 {{\n        total += n % 7\n    }}\n    \
         _ = total\n    _ = node\n}}\n"
    );
    std::fs::write(dir.join("whole.to"), &whole).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let recorded = common::command(tondo).args(["run", "--record", "whole", "whole.to"]).current_dir(&dir).output();
    let recorded = recorded.unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let line = whole.lines().position(|line| line.ends_with("_ = total")).unwrap() + 1;
    let commands = dir.join("commands");
    std::fs::write(&commands, format!("checkpoints 1\nbreak whole.to:{line}\ncontinue\ncheckpoints\nquit\n")).unwrap();
    let replay = common::command(tondo)
        .args(["debug", "--json", "--replay", "whole"])
        .current_dir(&dir)
        .stdin(std::fs::File::open(&commands).unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let said = common::ended(replay, "the replay of a run with a cell");
    let said = String::from_utf8_lossy(&said.stdout);
    let lines = said.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let kept = lines.filter_map(|line| line["checkpoints"].as_array().map(Vec::len)).max();
    assert!(kept.is_some_and(|kept| kept > 4), "{said}");
}

/// A copy a replay keeps as it runs stands at its checkpoint without the
/// table of the debugger, which what is compiled for a call adds to.
#[test]
fn a_call_answers_at_a_checkpoint_a_replay_kept() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-kept-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn step(value: Int): Int {\n    value % 7 + 1\n}\n\nfn main() {\n    var total = 0\n    \
        for i in 0..100000 {\n        total += step(i)\n    }\n    _ = total\n}\n";
    std::fs::write(dir.join("kept.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let recorded =
        common::command(tondo_bin).args(["run", "--record", "run", "kept.to"]).current_dir(&dir).output().unwrap();
    assert!(recorded.status.success());
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(tondo_bin)
        .args(["debug", "--json", "--replay", "run"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut commands = child.stdin.take().unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap());
    std::io::Write::write_all(&mut commands, b"checkpoints 1\nbreak kept.to:10\ncontinue\ncheckpoints\n").unwrap();
    // What used to happen was to wait for ever.
    let pid = child.id().to_string();
    let (ended, ending) = std::sync::mpsc::channel::<()>();
    let limit = std::thread::spawn(move || {
        if ending.recv_timeout(std::time::Duration::from_secs(300)).is_err() {
            let _ = common::command("kill").args(["-KILL", &pid]).status();
        }
    });
    let mut read = || {
        let mut line = String::new();
        assert!(said.read_line(&mut line).unwrap() > 0, "the debugger ended");
        serde_json::from_str::<Value>(&line).unwrap_or(Value::Null)
    };
    let kept = loop {
        let line = read();
        if let Some(kept) = line["checkpoints"].as_array().filter(|kept| kept.len() > 4) {
            break kept[kept.len() / 2].as_u64().unwrap();
        }
    };
    let script = format!("seek {kept}\ncall step(5)\nquit\n");
    std::io::Write::write_all(&mut commands, script.as_bytes()).unwrap();
    let answer = loop {
        let line = read();
        if line["name"] == "step(5)" {
            break line;
        }
    };
    assert_eq!(answer["value"], "6");
    drop(commands);
    drop(ended);
    limit.join().unwrap();
    let _ = child.wait();
}

/// A dump of a build without probes shows nothing rather than what a slot
/// happens to hold: of a parameter the inliner found unused, or of a binding
/// its line has not reached.
#[test]
fn a_dump_does_not_make_values_up() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-made-up");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    let program = "import std.console\n\nenum Mode { Fast, Slow(Int) }\n\ntype Pair = { left: Int, right: Int }\n\n\
        fn check(value: Int, mode: Mode): Int {\n    if value > 10 {\n        panic(\"no\")\n    }\n    \
        let later = Pair { left: value + 1, right: value * 2 }\n    console.println(\"{later.left} {later.right}\")\n    \
        later.left\n}\n\nfn main() {\n    console.println(\"{check(1, Mode.Fast)}\")\n    \
        console.println(\"{check(20, Mode.Slow(3))}\")\n}\n";
    std::fs::write(dir.join("up.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "up.to", "--output", "up"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("up")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    assert!(!ran.status.success());
    let file = std::fs::read_dir(dir.join("dumps")).unwrap().flatten().next().unwrap().path();
    let dump: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let values = dump["values"].as_array().unwrap();
    let named = |name: &str| values.iter().filter(|v| v["name"] == name).count();
    assert_eq!(named("value"), 1, "{values:?}");
    assert_eq!(named("mode"), 0, "{values:?}");
    assert_eq!(named("later"), 0, "{values:?}");
}

#[test]
fn a_failure_in_a_dump_becomes_a_test() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n").unwrap();
    let program = "import std.console\n\npub type Item = { name: String, price: Float }\n\n\
        pub enum Mode { Fast, Slow(Int) }\n\npub fn Item.total(self, rate: Float): Float {\n    \
        let sum = self.price * rate\n    if sum > 10.0 {\n        panic(\"too much\")\n    }\n    sum\n}\n\n\
        pub fn órden(item: Item, rate: Float, mode: Mode): Float {\n    let total = item.total(rate)\n    \
        _ = mode\n    total\n}\n\nfn main() {\n    let item = Item { name: \"tea\", price: 9.5 }\n    \
        console.println(\"{órden(item, 1.5, Mode.Slow(3))}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "--debug", "--output", "shop"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran =
        common::command(dir.join("shop")).env("TONDO_DUMP", dir.join("dumps")).current_dir(&dir).output().unwrap();
    assert!(!ran.status.success());
    let dump = std::fs::read_dir(dir.join("dumps")).unwrap().flatten().next().unwrap().path();
    let test = |args: &[&str]| {
        let run =
            common::command(tondo_bin).args(["dump", "test"]).arg(&dump).args(args).current_dir(&dir).output().unwrap();
        assert!(run.status.success(), "{run:?}");
        serde_json::from_slice::<Value>(&run.stdout).unwrap()
    };
    // The innermost: a method, on what it was called on.
    let answer = test(&["--json"]);
    assert_eq!(answer["test"], "failedInItemTotal", "{answer}");
    assert_eq!(answer["reproduces"], true, "{answer}");
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("let receiver = Item { name: \"tea\", price: 9.5 }"), "{written}");
    assert!(written.contains("receiver.total(rate)"), "{written}");
    // One further out, with an enum, beside it, whose name begins outside ASCII.
    let answer = test(&["--frame", "1", "--json"]);
    assert_eq!(answer["test"], "failedInÓrden", "{answer}");
    assert_eq!(answer["reproduces"], true, "{answer}");
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("let mode = Mode.Slow(3)") && written.contains("failedInItemTotal"), "{written}");
    // A benchmark of the call instead, as for a dump of a slow moment, in a
    // file that imports `std.testing` for it; here the call fails, as the
    // dump's did, and says so.
    let answer = test(&["--frame", "1", "--bench", "--json"]);
    assert_eq!(
        (&answer["test"], &answer["bench"], &answer["fails"]),
        (&json!("benchÓrden"), &json!(true), &json!(true))
    );
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.starts_with("import std.testing\n\n// From a dump:"), "{written}");
    // Its answer is not checked, and it says so (testing 10.4).
    let unchecked = "    // What `órden` gives is not checked: hold it with `assert(testing.bench(...) == ...)`\n    \
        _ = testing.bench(\"órden\", () => órden(item, rate, mode))\n";
    assert!(written.contains(unchecked), "{written}");
    // A dump from anywhere, whose file has a name a build would not give, as
    // one of another project beside this one: no test is written.
    let next_door = dir.with_file_name("next-door");
    let _ = std::fs::remove_dir_all(&next_door);
    std::fs::create_dir_all(next_door.join("src")).unwrap();
    std::fs::copy(dir.join("tondo.toml"), next_door.join("tondo.toml")).unwrap();
    std::fs::write(next_door.join("src/main.to"), program).unwrap();
    let ours = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    let original: Value = serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
    for case in common::confinement::NAMES.iter().filter(|case| !case.clean) {
        let crafted = dir.join("crafted.dump.json");
        std::fs::write(&crafted, renamed(&original, "src/main.to", case.name).to_string()).unwrap();
        let run = common::command(tondo_bin).args(["dump", "test"]).arg(&crafted).current_dir(&dir).output().unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        assert!(!run.status.success(), "`{}`, {}: {said}", case.name.escape_debug(), case.why);
        assert!(!next_door.join("src/main_test.to").exists(), "a test was written in another project");
        assert_eq!(std::fs::read_to_string(dir.join("src/main_test.to")).unwrap(), ours);
    }
    // A dump whose innermost frame is outside, by its name or through a
    // link here that leaves, and whose next one is here: it stops, rather
    // than passing over the first for the next, and writes nothing.
    std::os::unix::fs::symlink(next_door.join("src"), dir.join("linked")).unwrap();
    for name in ["../next-door/src/main.to", "linked/main.to"] {
        let mut crafted = original.clone();
        let mut moved = 0;
        for value in crafted["values"].as_array_mut().unwrap() {
            let at = value["at"].as_str().unwrap_or_default();
            if at.ends_with(" in Item.total") {
                value["at"] = json!(at.replace("src/main.to", name));
                moved += 1;
            }
        }
        assert!(moved > 0, "{original}");
        let path = dir.join("crafted.dump.json");
        std::fs::write(&path, crafted.to_string()).unwrap();
        let run = common::command(tondo_bin).args(["dump", "test"]).arg(&path).current_dir(&dir).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(!run.status.success() && said.contains("is outside the directory here"), "`{name}`: {said}");
        assert!(!next_door.join("src/main_test.to").exists(), "a test was written in another project");
        assert_eq!(std::fs::read_to_string(dir.join("src/main_test.to")).unwrap(), ours, "`{name}`");
    }
}

/// `value` with `from` written `to` in each of its texts.
fn renamed(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => json!(text.replace(from, to)),
        Value::Array(list) => Value::Array(list.iter().map(|item| renamed(item, from, to)).collect()),
        Value::Object(fields) => {
            Value::Object(fields.iter().map(|(name, field)| (name.clone(), renamed(field, from, to))).collect())
        }
        other => other.clone(),
    }
}

/// The dump of a crash, which stops nobody, is made of many looks at a program that
/// starts and ends tasks all the time, until one finds each in its place: none that
/// runs is left with no frame. A machine busy enough may end that search first, so two
/// such dumps of three are asked for: where the looks were too few, one in twenty was.
#[test]
fn a_crash_of_a_busy_program_shows_where_each_task_is() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.console
import std.ffi

fn small(n: Int): Int {
    var total = n
    for i in 0..2000 {
        total = total ^ (i * 31)
    }
    total
}

fn starts(n: Int, began: Sender[Int]): Int {
    var total = (spawn small(n)).wait()
    began.send(n)
    for {
        total = total ^ (spawn small(n)).wait()
    }
}

fn main() {
    let (begins, began) = channel[Int](4)
    let _all = (0..4).collect().map((n) { spawn starts(n, begins.copy()) })
    for _ in 0..4 {
        _ = began.receive()
    }
    unsafe {
        let bad = ffi.allocate[Int](1)
        bad.write(8)
        console.println(\"{bad.cast[Pointer[Int]]().read().read()}\")
    }
}
";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("crash-busy");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("busy.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin).args(["build", "busy.to", "--output", "busy"]).current_dir(&dir).output();
    let built = built.unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut lost = Vec::new();
    for round in 0..3 {
        let dumps = dir.join(format!("dumps-{round}"));
        let run = common::command(dir.join("busy")).env("TONDO_DUMP", &dumps).env("TONDO_WORKERS", "8").output();
        let said = String::from_utf8_lossy(&run.unwrap().stderr).into_owned();
        let dump = std::fs::read_dir(&dumps).unwrap().next().expect(&said).unwrap().path();
        let dump: Value = serde_json::from_slice(&std::fs::read(dump).unwrap()).unwrap();
        let tasks = dump["tasks"].as_array().unwrap();
        assert!(tasks.len() > 4, "{dump}");
        match tasks.iter().filter(|task| task["state"] == "runs" && task["stack"] == json!([])).count() {
            0 => {}
            count => lost.push(count),
        }
    }
    assert!(lost.len() < 2, "tasks that run and have no frame, in each dump that has one: {lost:?}");
}

/// A dump of a program that does not stop, one of whose threads keeps the signal
/// that asks where it is from coming, as a library of C may, is there soon. It has
/// the locks of a task that waits, and none, not an empty list, of one that may
/// have run meanwhile: `tondo dump` says that they were not read.
#[test]
fn a_dump_says_whose_locks_it_did_not_read() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let program = "import std.console
import std.ffi
import std.sync

extern fn sigemptyset(set: Pointer[UInt64]): ffi.CInt
extern fn sigaddset(set: Pointer[UInt64], signal: ffi.CInt): ffi.CInt
extern fn pthread_sigmask(how: ffi.CInt, set: Pointer[UInt64], old: Pointer[UInt64]?): ffi.CInt
extern fn sleep(seconds: ffi.CUInt): ffi.CUInt

context Run = {
    over: sync.Atomic[Int] = sync.Atomic(0)
}

fn computes(began: Sender[Int]): Int {
    unsafe {
        let set = ffi.allocate[UInt64](16)
        _ = sigemptyset(set)
        _ = sigaddset(set, 27)
        _ = pthread_sigmask(0, set, none)
        ffi.free(set)
    }
    let over = Run.over
    began.send(1)
    var turns = 0
    for over.load() == 0 {
        turns += 1
    }
    turns
}

fn keeps(cell: sync.Mutex[Int], began: Sender[Int]) {
    cell.update((_) {
        began.send(1)
        _ = unsafe { sleep(3600u32) }
    })
}

fn main() {
    let (begins, began) = channel[Int](2)
    let computer = spawn computes(begins.copy())
    let keeper = spawn keeps(sync.Mutex(0), begins)
    _ = began.receive()
    _ = began.receive()
    console.println(\"ready\")
    _ = console.flush()
    _ = began.receive()
    keeper.wait()
    console.println(\"{computer.wait()}\")
}
";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-unread-locks");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("keeps.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo_bin).args(["build", "keeps.to", "--output", "keeps"]).current_dir(&dir).output();
    let built = built.unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(dir.join("keeps")).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let path = dir.join("keeps.dump.json");
    // It says that it began just before it calls C.
    let dump = until("a dump with the task in C", || {
        let asked = common::command(tondo_bin).args(["dump", &child.id().to_string(), "--output"]).arg(&path).output();
        let asked = asked.unwrap();
        assert!(asked.status.success(), "{}", String::from_utf8_lossy(&asked.stderr));
        let dump: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        dump["tasks"].as_array().unwrap().iter().any(|task| task["state"] == "in C").then_some(dump)
    });
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(dump["stopped"], false, "{dump}");
    let of = |state: &str| dump["tasks"].as_array().unwrap().iter().find(|task| task["state"] == state).expect(state);
    for state in ["in C", "runs"] {
        let task = of(state);
        assert!(task.get("locks").is_none() && task.get("contexts").is_none(), "{state}: {task}");
    }
    assert_eq!(of("waits")["locks"], json!([]), "{dump}");
    let shown = common::command(tondo_bin).args(["dump", "read"]).arg(&path).arg("tasks").output().unwrap();
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert_eq!(shown.matches("its locks and contexts were not read").count(), 2, "{shown}");
}

/// A dump of a debug build stops a task that computes, without calling
/// anything, at its next line, and has its bindings there, which `dump
/// test --bench` makes a benchmark of.
#[test]
fn a_dump_stops_a_task_that_computes_at_its_next_line() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-computes");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"spins\"\nversion = \"0.1.0\"\n").unwrap();
    // `spin` says it is ready from inside, and goes on while the program
    // keeps it going, so that a dump asked for after it finds it there; a
    // benchmark of it, with no `with`, runs one round.
    let program = "import std.console\nimport std.sync\n\ncontext Run = {\n    going: sync.Atomic[Bool] = sync.Atomic(false)\n}\n\n\
        fn spin(seed: Int, rounds: Int): Int {\n    var total = seed\n    var said = false\n    for {\n        \
        for i in 0..rounds {\n            total = (total + i) % 1000003\n        }\n        \
        if not Run.going.load() {\n            return total\n        }\n        if not said {\n            \
        console.println(\"ready\")\n            let _ = console.flush()\n            said = true\n        }\n    }\n}\n\n\
        fn main() {\n    with Run { going: sync.Atomic(true) }\n    console.println(\"{spin(0, 200000)}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "--debug", "--output", "spins"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Started::new(
        common::command(dir.join("spins"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdout(Stdio::piped())
            .current_dir(&dir)
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let dump = dir.join("spins.dump.json");
    let taken =
        common::command(tondo_bin).args(["dump", &child.id().to_string(), "--output"]).arg(&dump).output().unwrap();
    assert!(taken.status.success(), "{}", String::from_utf8_lossy(&taken.stderr));
    child.kill().unwrap();
    child.wait().unwrap();
    let read: Value = serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
    assert_eq!(read["stopped"], true, "{read}");
    let rounds = read["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "rounds" && v["at"].as_str().is_some_and(|at| at.ends_with("in spin")));
    assert_eq!(rounds.map(|rounds| &rounds["value"]), Some(&json!("200000")), "{read}");
    let made = common::command(tondo_bin)
        .args(["dump", "test"])
        .arg(&dump)
        .args(["--bench", "--json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let made: Value = serde_json::from_slice(&made.stdout).unwrap();
    assert_eq!((&made["test"], &made["fails"]), (&json!("benchSpin"), &json!(false)), "{made}");
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("// From a dump of the program as it ran\ntest benchSpin {\n"), "{written}");
    assert!(
        written.contains(
            "    let rounds = 200000\n    // What `spin` gives is not checked: hold it with `assert(testing.bench(...) == ...)`\n    \
             _ = testing.bench(\"spin\", () => spin(seed, rounds))\n"
        ),
        "{written}"
    );
}

/// A recording gives `dump test --bench` the call of a function that ran
/// the most lines, with its values, or the one that ran at a probe.
#[test]
fn a_recorded_call_becomes_a_benchmark() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("recorded-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"rec\"\nversion = \"0.1.0\"\n").unwrap();
    let program = "import std.console\n\nfn work(rounds: Int, label: String): Int {\n    var total = 0\n    \
        for i in 0..rounds {\n        total += i % 7\n    }\n    total\n}\n\nfn main() {\n    \
        for rounds in [10, 500, 40] {\n        console.println(\"{work(rounds, \"r{rounds}\")}\")\n    }\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let run = |args: &[&str]| common::command(tondo_bin).args(args).current_dir(&dir).output().unwrap();
    let recorded = run(&["run", "--record", "run.rec"]);
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stderr));
    let made = run(&["dump", "test", "run.rec", "--bench", "--function", "work", "--json"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("    let rounds = 500\n    let label = \"r500\"\n"), "{written}");
    assert!(written.contains("testing.bench(\"work\", () => work(rounds, label))"), "{written}");
    // After the longest call ends, the next is the last, of 40 rounds.
    let said = written.split("// From a recording: the call of work at probe ").nth(1).unwrap_or_default();
    let numbers: Vec<u64> = said.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).take(2).collect();
    let after = (numbers[0] + numbers[1] + 30).to_string();
    let made = run(&["dump", "test", "run.rec", "--bench", "--function", "work", "--at", &after, "--json"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("test benchWork2 {\n    let rounds = 40\n"), "{written}");
    let missing = run(&["dump", "test", "run.rec", "--bench"]);
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--function <name> says whose call to take"));
}

/// A core of macOS, as `gcore` takes it of a program signed to allow it. It
/// writes gigabytes, so it runs when asked: `TONDO_TEST_MACOS_CORE=1`.
#[cfg(target_os = "macos")]
#[test]
fn reads_a_core_of_macos() {
    if std::env::var_os("TONDO_TEST_MACOS_CORE").is_none() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("observe-core-macos");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn stay(rounds: Int): Int {\n    time.sleep(time.seconds(30))\n    \
        rounds + 1\n}\n\nfn main() {\n    let other = spawn stay(2)\n    console.println(\"ready\")\n    \
        let _ = console.flush()\n    console.println(\"{other.wait()}\")\n}\n";
    std::fs::write(dir.join("stays.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "stays.to", "--output", "stays"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let allow = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
        <key>com.apple.security.get-task-allow</key><true/></dict></plist>\n";
    std::fs::write(dir.join("allow.plist"), allow).unwrap();
    let signed = common::command("codesign")
        .args(["-s", "-", "-f", "--entitlements", "allow.plist", "stays"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    let mut child =
        common::command(dir.join("stays")).env("TONDO_DIAGNOSTICS", "1").stdout(Stdio::piped()).spawn().unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    until_waiting(child.id(), 2, &dir.join("before.json"));
    let taken = common::command("gcore")
        .args(["-o", "stays.core", &child.id().to_string()])
        .current_dir(&dir)
        .output()
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(taken.status.success(), "{taken:?}");
    let dump = dir.join("stays.dump.json");
    let args = ["dump", "core", "stays.core", "--executable", "stays", "--output", "stays.dump.json"];
    let ran = common::command(tondo_bin).args(args).current_dir(&dir).output().unwrap();
    let _ = std::fs::remove_file(dir.join("stays.core"));
    assert!(ran.status.success(), "{ran:?}");
    let dump = dump.to_str().unwrap();
    let stacks = tondo(&["dump", "read", dump, "stacks", "--json"]).to_string();
    assert!(stacks.contains("stays.to:5 in stay"), "{stacks}");
    assert!(stacks.contains("in main"), "{stacks}");
}

#[test]
fn a_directory_of_dumps_is_a_page_that_stays_up_to_date() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    use std::io::{Read, Write};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dump-serve");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::write(dir.join("falls.to"), "fn main() {\n    panic(\"it <fell>\")\n}\n").unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "falls.to", "--output", "falls"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{built:?}");
    let fall = || {
        let ran = common::command(dir.join("falls")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
        assert!(!ran.status.success());
    };
    let mut server = Started::new(
        common::command(tondo_bin)
            .args(["dump", "serve"])
            .arg(dir.join("dumps"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut url = String::new();
    BufReader::new(server.stdout.take().unwrap()).read_line(&mut url).unwrap();
    assert!(url.starts_with("http://"), "the server printed {url:?}: {}", server.words());
    let address = url.trim().trim_start_matches("http://").trim_end_matches('/').to_string();
    let mut get = |path: &str| {
        let asked = || {
            let mut stream = std::net::TcpStream::connect(&address)?;
            write!(stream, "GET {path} HTTP/1.1\r\nHost: here\r\n\r\n")?;
            let mut answer = String::new();
            stream.read_to_string(&mut answer).map(|_| answer)
        };
        asked().unwrap_or_else(|error| panic!("the server did not answer {path}: {error}; {}", server.words()))
    };
    assert!(get("/").contains("0 failures in 0 dumps"));
    // A dump that comes is on the page, escaped, and opens its report.
    fall();
    let page = get("/");
    assert!(page.contains("1 failures in 1 dumps") && page.contains("it &lt;fell&gt;"), "{page}");
    let link = page.split("href=\"").nth(1).unwrap().split('"').next().unwrap();
    assert!(get(link).contains("falls.to"), "{link}");
    assert!(page.contains("<svg") && page.contains("<rect"), "{page}");
    assert!(get("/?since=-x;rm").starts_with("HTTP/1.1 404"));
    // A request names failures and nothing else of this machine.
    assert!(get("/failure/..%2f..%2fetc%2fpasswd").starts_with("HTTP/1.1 404"));
    assert!(get("/etc/passwd").starts_with("HTTP/1.1 404"));
    server.kill().unwrap();
    server.wait().unwrap();
    // And once, to a file.
    let page = dir.join("page.html");
    let args = ["dump", "serve", "dumps", "--output", "page.html"];
    assert!(common::command(tondo_bin).args(args).current_dir(&dir).status().unwrap().success());
    assert!(std::fs::read_to_string(page).unwrap().contains("it &lt;fell&gt;"));
}

/// A dump that came through a disk or a person: whatever a field holds, its
/// views say what they can. The Nightly's, for the processes it starts.
#[test]
fn a_damaged_dump_does_not_end_the_viewer() {
    if std::env::var_os("TONDO_SWEEP").is_none() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("damaged-dumps");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    std::fs::write(dir.join("ends.to"), "fn main() {\n    let values = [1, 2]\n    panic(\"{values[1]}\")\n}\n")
        .unwrap();
    let compiler = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(compiler).args(["build", "ends.to", "--output", "ends"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    common::command(dir.join("ends")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    let first = std::fs::read_dir(dir.join("dumps")).unwrap().flatten().next().unwrap().path();
    let whole: Value = serde_json::from_slice(&std::fs::read(first).unwrap()).unwrap();
    fn paths(value: &Value, at: String, found: &mut Vec<String>) {
        match value {
            Value::Object(fields) => {
                fields.iter().for_each(|(key, value)| paths(value, format!("{at}/{key}"), found));
            }
            Value::Array(items) => {
                items.iter().take(2).enumerate().for_each(|(i, value)| paths(value, format!("{at}/{i}"), found));
            }
            _ => {}
        }
        found.push(at);
    }
    let mut found = Vec::new();
    paths(&whole, String::new(), &mut found);
    found.retain(|path| !path.is_empty());
    let damaged = dir.join("damaged.dump.json");
    let shown = damaged.to_str().unwrap();
    let out = dir.join("out");
    let out = out.to_str().unwrap();
    let views: [&[&str]; 11] = [
        &["read", shown],
        &["read", shown, "why"],
        &["read", shown, "tasks"],
        &["read", shown, "stacks"],
        &["read", shown, "requests"],
        &["read", shown, "locals"],
        &["read", shown, "heap"],
        &["read", shown, "objects"],
        &["report", shown, "--output", out],
        &["redact", shown, out],
        &["test", shown],
    ];
    for path in &found {
        for value in [json!(null), json!(7), json!("x"), json!([]), json!({})] {
            let mut dump = whole.clone();
            *dump.pointer_mut(path).unwrap() = value.clone();
            std::fs::write(&damaged, dump.to_string()).unwrap();
            for view in views {
                let ran = common::command(compiler).arg("dump").args(view).output().unwrap();
                let said = String::from_utf8_lossy(&ran.stderr);
                assert!(!said.contains("is a bug of tondo"), "{path} as {value}, {view:?}: {said}");
            }
        }
    }
}

/// With nothing set up, `kill -QUIT` says where the tasks are, and ends it.
#[test]
fn sigquit_says_where_the_tasks_are() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sigquit");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn stuck() {\n    console.println(\"in stuck\")\n    \
                   let _ = console.flush()\n    time.sleep(time.seconds(60))\n}\n\nfn main() {\n    stuck()\n}\n";
    std::fs::write(dir.join("quit.to"), program).unwrap();
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo_bin).args(["build", "quit.to", "--output", "quit"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command(dir.join("quit")).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The program says when it is in `stuck`, where the signal finds it.
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "in stuck\n");
    common::command("kill").args(["-QUIT", &child.id().to_string()]).status().unwrap();
    let ended = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(said.contains("SIGQUIT") && said.contains("stuck  quit.to:"), "{said}");
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&ended.status), Some(3), "{said}");
}

/// What `tondo dap` is given goes into what it builds, and a static build is
/// debugged as any other.
#[test]
fn the_adapter_debugs_a_static_build() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("dap-static");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("solid.to"), "fn main() {\n    let value = 41\n    _ = value + 1\n}\n").unwrap();
    let mut adapter = Adapter::taking(&["--static"], &[]);
    adapter.ask("initialize", json!({ "adapterID": "tondo" }));
    adapter.ask("launch", json!({ "program": "solid.to", "cwd": dir }));
    let path = dir.join("solid.to");
    adapter.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": [{ "line": 3 }] }));
    adapter.ask("configurationDone", json!({}));
    adapter.until("stopped");
    let trace = adapter.ask("stackTrace", json!({ "threadId": 1 }));
    let frame = trace["stackFrames"][0]["id"].clone();
    let value = adapter.ask("evaluate", json!({ "expression": "value", "frameId": frame }));
    assert_eq!(value["result"], "41", "{value}");
    adapter.ask("continue", json!({ "threadId": 1 }));
    adapter.until("terminated");
}

/// The adapter debugs a test in the order a failure named, seed or choices,
/// and says what it does not take.
#[test]
fn debug_adapter_takes_an_order_of_tasks() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("daporders");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test holds {\n    assert(1 == 1)\n}\n").unwrap();
    for (order, takes) in [("at:0.1", true), ("2a", true), ("at:x", false), ("not an order", false)] {
        let mut child = Started::new(
            common::command(env!("CARGO_BIN_EXE_tondo"))
                .arg("dap")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut asked = |seq: u32, command: &str, arguments: Value| {
            let text = json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }).to_string();
            std::io::Write::write_all(&mut input, format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
                .unwrap();
            loop {
                let message = dap_read(&mut output);
                if message["type"] == "response" && message["command"] == command {
                    return message;
                }
            }
        };
        asked(1, "initialize", json!({ "adapterID": "tondo" }));
        let test = "daporders::unit::daporders::holds";
        let launched = asked(2, "launch", json!({ "program": ".", "cwd": dir, "test": test, "schedule": order }));
        assert_eq!(launched["success"], takes, "{order}: {launched}");
        let _ = child.kill();
        let _ = child.wait();
    }
}
