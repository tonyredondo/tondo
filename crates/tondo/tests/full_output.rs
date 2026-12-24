//! A program whose output nobody reads, as a pager left at its first page: a
//! task that waits for the reader holds up neither the tools, nor the
//! collector, nor the other tasks, and a crash is told all the same. Each
//! output here is a pipe that is full before the program starts, so that what
//! it writes waits at once, and until the test reads.

#![cfg(unix)]

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

mod common;
use common::{Started, until};

/// A pipe with no room left, and how much it holds.
fn full() -> (std::io::PipeReader, std::io::PipeWriter, usize) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let waits = |on: bool| unsafe {
        let flags = libc::fcntl(writer.as_raw_fd(), libc::F_GETFL);
        let flags = if on { flags & !libc::O_NONBLOCK } else { flags | libc::O_NONBLOCK };
        assert_eq!(libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, flags), 0);
    };
    waits(false);
    let mut held = 0;
    for size in [4096, 1] {
        while let Ok(count) = (&writer).write(&vec![b'.'; size]) {
            held += count;
        }
    }
    waits(true);
    writer.flush().unwrap();
    (reader, writer, held)
}

fn built(name: &str, source: &str, options: &[&str]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("full.to"), source).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "full.to", "--output", "full"])
        .args(options)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    dir
}

fn asked(args: &[&str]) -> Result<Value, String> {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).output().unwrap();
    let said = || format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(said());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| said())
}

/// What waits, in each way a task may wait for the output's reader, beside a
/// task that makes cycles for the collector.
const WAITS: &str = r#"import std.console
import std.env
import std.process
import std.sync
import std.time

type Node = { next: sync.Mutex[Ref[Node]?] }

fn circle(made: Int): Int {
    let node = Ref(Node { next: sync.Mutex(none) })
    node.value.next.set(node)
    made + 1
}

fn waits(how: String) {
    console.print("what waits for its reader")
    match how {
        "error" => console.eprintln("a line of the errors")
        "read" => { let _ = console.readLine() }
        "exit" => process.exit(3)
        _ => { let _ = console.flush() }
    }
}

fn main() {
    let how = env.args().last() ?? "flush"
    spawn detached waits(how)
    if how == "two" {
        spawn detached waits(how)
    }
    var made = 0
    for true {
        for _ in 0..2000 {
            made = circle(made)
        }
        time.sleep(time.milliseconds(1))
    }
}
"#;

fn collections(pid: &str) -> i64 {
    let counters = asked(&["counters", pid, "--count", "1", "--json"]).unwrap();
    let all = counters["counters"].as_array().unwrap();
    all.iter().find(|c| c["name"] == "collector.collections").unwrap()["value"].as_i64().unwrap()
}

/// Whether the world stood still for a dump of the program `pid`, which has
/// `count` tasks in `waits`, if a number is given.
fn standing(pid: &str, count: impl Into<Option<usize>>, dump: &str) -> Option<()> {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", pid, "--output", dump]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let whole: Value = serde_json::from_slice(&std::fs::read(dump).unwrap()).unwrap();
    let tasks = asked(&["dump", "read", dump, "tasks", "--json"]).unwrap();
    let there = tasks["tasks"].as_array().unwrap().iter().filter(|task| task["stack"].to_string().contains("waits"));
    let there = there.count();
    (whole["stopped"] == true && count.into().is_none_or(|count| there == count)).then_some(())
}

#[test]
fn a_task_that_waits_for_the_outputs_reader_holds_nothing_up() {
    let dir = &built("full-output-waits", WAITS, &[]);
    std::thread::scope(|scope| {
        for how in ["flush", "two", "error", "read", "exit"] {
            scope.spawn(move || {
                let (mut reader, writer, held) = full();
                // An error waits for the output only where the two meet.
                let errors = if how == "error" { writer.try_clone().unwrap().into() } else { Stdio::null() };
                let mut program = Started::new(
                    common::command(dir.join("full"))
                        .arg(how)
                        .current_dir(dir)
                        .env("TONDO_DIAGNOSTICS", "1")
                        .stdin(Stdio::piped())
                        .stdout(writer)
                        .stderr(errors)
                        .spawn()
                        .unwrap(),
                );
                let pid = &program.id().to_string();
                let answers = ["counters", pid, "--count", "1", "--json"];
                until(&format!("{how}: the program's answer"), || asked(&answers).ok().map(drop));
                let dump = dir.join(format!("{how}.dump.json"));
                let count = if how == "two" { 2 } else { 1 };
                until(&format!("{how}: a dump with the task that waits"), || {
                    standing(pid, count, dump.to_str().unwrap())
                });
                // The tools' next stop, and the collector's.
                let before = collections(pid);
                until(&format!("{how}: a collection"), || (collections(pid) > before).then_some(()));
                // Only Linux lets a program change its code.
                if cfg!(target_os = "linux") {
                    let point = common::command(env!("CARGO_BIN_EXE_tondo"))
                        .args(["logpoint", pid, "full.to:12", "made {made}", "--max", "1"])
                        .current_dir(dir)
                        .output()
                        .unwrap();
                    let said = String::from_utf8_lossy(&point.stdout);
                    assert!(said.contains("made "), "{how}: {said}{}", String::from_utf8_lossy(&point.stderr));
                }
                // Once read, what waited is there whole.
                let mut text = "what waits for its reader".repeat(count);
                if how == "error" {
                    text.push_str("a line of the errors\n");
                }
                let mut read = vec![0; held + text.len()];
                reader.read_exact(&mut read).unwrap();
                assert_eq!(String::from_utf8_lossy(&read[held..]), text, "{how}");
                if how == "exit" {
                    drop(reader);
                    let ended = common::ended(program.take(), "a program that exits");
                    assert_eq!(ended.status.code(), Some(3));
                } else {
                    let _ = program.kill();
                }
            });
        }
    });
}

const CRASHES: &str = r#"import std.console
import std.env
import std.time

fn deeper(n: Int): Int {
    if n < 0 { 0 } else { 1 + deeper(n + 1) * 3 }
}

fn third(values: Array[Int]): Int {
    values[2]
}

fn main() {
    console.println("what the program wrote")
    match env.args().last() {
        some("overflow") => { let _ = deeper(1) }
        some("deadlock") => {
            let (sender, receiver) = channel[Int]()
            let _ = receiver.receive()
            sender.send(1)
        }
        some("eprintln") => console.eprintln("a line of the errors")
        some("asked") => {
            console.eprintln("it runs")
            time.sleep(time.hours(1))
        }
        _ => { let _ = third([1]) }
    }
}
"#;

/// The lines of standard error, as they come.
fn errors(child: &mut Child) -> std::sync::mpsc::Receiver<String> {
    let lines = BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok);
    let (told, says) = std::sync::mpsc::channel();
    std::thread::spawn(move || lines.map(|line| told.send(line)).take_while(Result::is_ok).count());
    says
}

#[test]
fn a_crash_is_told_while_nobody_reads_the_output() {
    let dir = &built("full-output-crashes", CRASHES, &[]);
    std::thread::scope(|scope| {
        for (how, says, status) in [
            ("panic", "panic[P0001]", Some(101)),
            ("deadlock", "panic[P0013]", Some(101)),
            ("overflow", "fatal: stack overflow", None),
            ("eprintln", "a line of the errors", Some(0)),
            // `kill -QUIT`, once it says that it runs: it may sleep by then
            // or still be where it said so.
            ("asked", "  main  full.to:2", None),
        ] {
            scope.spawn(move || {
                let (mut reader, writer, held) = full();
                let mut child = common::command(dir.join("full"))
                    .arg(how)
                    .current_dir(dir)
                    .env("TONDO_DUMP", "off")
                    .stdout(writer)
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let lines = errors(&mut child);
                let program = Started::new(child);
                if how == "asked" {
                    assert_eq!(lines.recv_timeout(common::CAP).as_deref(), Ok("it runs"));
                    unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) };
                }
                let mut told = Vec::new();
                while !told.last().is_some_and(|line: &String| line.contains(says)) {
                    match lines.recv_timeout(common::CAP) {
                        Ok(line) => told.push(line),
                        Err(_) => panic!("{how}: not told while nobody read the output, but {told:?}"),
                    }
                }
                // What the program wrote is still there for a late reader.
                let mut read = Vec::new();
                reader.read_to_end(&mut read).unwrap();
                assert_eq!(String::from_utf8_lossy(&read[held..]), "what the program wrote\n", "{how}");
                let ended = common::ended(program.take(), "a program that crashed");
                assert_eq!(ended.status.code(), status, "{how}: {told:?}");
            });
        }
    });
}

/// With both in one pipe, as `2>&1 | less`, an error comes neither before
/// what was printed first nor inside a line of it. The program writes more
/// than the pipe holds, and nobody reads until it takes no more; then a page
/// at a time.
#[test]
fn errors_keep_their_place_in_an_output_they_share() {
    let source = "import std.console\n\nfn main() {\n    for n in 0..60 {\n        \
                  console.println(\"output {n} {\"o\".repeat(6000)}\")\n        console.eprintln(\"error {n}\")\n    }\n}\n";
    let dir = built("full-output-shared", source, &[]);
    let (mut reader, writer) = std::io::pipe().unwrap();
    let [output, errors] = [writer.try_clone().unwrap(), writer.try_clone().unwrap()];
    let child = common::command(dir.join("full")).stdout(output).stderr(errors).spawn().unwrap();
    until("the pipe full", || {
        let mut takes = libc::pollfd { fd: writer.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
        (unsafe { libc::poll(&mut takes, 1, 0) } == 0).then_some(())
    });
    drop(writer);
    let (mut read, mut page) = (Vec::new(), [0; 4096]);
    loop {
        match reader.read(&mut page).unwrap() {
            0 => break,
            count => read.extend_from_slice(&page[..count]),
        }
    }
    let read = String::from_utf8_lossy(&read).replace(&"o".repeat(6000), "whole");
    let whole = (0..60).map(|n| format!("output {n} whole\nerror {n}\n")).collect::<String>();
    assert!(read == whole, "{} lines, {read:.2000}", read.lines().count());
    assert!(common::ended(child, "a program that writes to one pipe").status.success());
}

/// Two tasks that print over a full pipe, and make cycles between lines.
const PRINTS: &str = r#"import std.console
import std.sync

type Node = { next: sync.Mutex[Ref[Node]?] }

fn prints(name: String) {
    let rest = "-".repeat(2000)
    for turn in 0..60 {
        for _ in 0..1000 {
            let node = Ref(Node { next: sync.Mutex(none) })
            node.value.next.set(node)
        }
        console.println("{name} {turn} {rest}")
    }
}

fn main() {
    let other = spawn prints("other")
    prints("main")
    other.wait()
}
"#;

/// A recorded run has one turn, which a thread that prints keeps as it waits
/// for the reader, and as it waits there for the end of a stop: the run is
/// dumped and collects all the same, and its replay prints what it did.
#[test]
fn a_recorded_run_that_prints_is_dumped_and_collects() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = &built("full-output-recorded", PRINTS, &["--debug"]);
    let _ = std::fs::remove_file(dir.join("calls"));
    let run = |how: &str| {
        let mut run = common::command(dir.join("full"));
        run.env(how, dir.join("calls")).env("TONDO_RT_SCHEDULE", "1eef").current_dir(dir).stderr(Stdio::null());
        run
    };
    let (mut reader, writer, held) = full();
    let program = Started::new(run("TONDO_RT_RECORD").env("TONDO_DIAGNOSTICS", "1").stdout(writer).spawn().unwrap());
    let pid = &program.id().to_string();
    until("the program's answer", || asked(&["counters", pid, "--count", "1", "--json"]).ok().map(drop));
    let dump = dir.join("recorded.dump.json");
    let stops = || standing(pid, None, dump.to_str().unwrap());
    until("a dump as it waits for the reader", stops);
    // Half of what it prints: it goes on, and waits again.
    let mut read = vec![0; held + 60 * 2000];
    reader.read_exact(&mut read).unwrap();
    until("a dump once somebody read", stops);
    until("a collection", || (collections(pid) > 0).then_some(()));
    reader.read_to_end(&mut read).unwrap();
    assert_eq!(common::ended(program.take(), "a recorded run").status.code(), Some(0));
    let again = common::ended(run("TONDO_RT_REPLAY").stdout(Stdio::piped()).spawn().unwrap(), "its replay");
    assert_eq!(again.status.code(), Some(0));
    assert!(
        again.stdout == read[held..],
        "it printed {} bytes, and its replay {}",
        read.len() - held,
        again.stdout.len()
    );
}
