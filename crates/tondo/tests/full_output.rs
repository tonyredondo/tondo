//! A program whose output nobody reads, as a pager left at its first page: a
//! task that waits for the reader holds up neither the tools, nor the
//! collector, nor the other tasks. Each output here is a pipe that is full
//! before the program starts, so that what it writes waits at once, and until
//! the test reads.

#![cfg(unix)]

use serde_json::Value;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;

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

fn built(name: &str, source: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("full.to"), source).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "full.to", "--output", "full"])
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

/// The tasks of the program `pid` in `waits`, when it has `count` of them and
/// the world stood still for the dump.
fn standing(pid: &str, count: usize, dump: &str) -> Option<()> {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dump", pid, "--output", dump]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let whole: Value = serde_json::from_slice(&std::fs::read(dump).unwrap()).unwrap();
    let tasks = asked(&["dump", "read", dump, "tasks", "--json"]).unwrap();
    let there = tasks["tasks"].as_array().unwrap().iter().filter(|task| task["stack"].to_string().contains("waits"));
    (whole["stopped"] == true && there.count() == count).then_some(())
}

#[test]
fn a_task_that_waits_for_the_outputs_reader_holds_nothing_up() {
    let dir = &built("full-output-waits", WAITS);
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
