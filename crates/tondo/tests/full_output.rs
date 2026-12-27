//! A program whose output nobody reads, as a pager left at its first page: a
//! task that waits for the reader holds up neither the tools, nor the
//! collector, nor the other tasks, and a crash is told all the same. Each
//! output here is a pipe that is full before the program starts, so that what
//! it writes waits at once, and until the test reads. And one that was started
//! without its output, its input or its error.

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
    let (reader, writer) = std::io::pipe().unwrap();
    let held = fill(&writer);
    (reader, writer, held)
}

/// Fills what is left of a pipe, and gives how much that was.
fn fill(mut writer: &std::io::PipeWriter) -> usize {
    let waits = |on: bool| unsafe {
        let flags = libc::fcntl(writer.as_raw_fd(), libc::F_GETFL);
        let flags = if on { flags & !libc::O_NONBLOCK } else { flags | libc::O_NONBLOCK };
        assert_eq!(libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, flags), 0);
    };
    waits(false);
    let mut held = 0;
    for size in [4096, 1] {
        while let Ok(count) = writer.write(&vec![b'.'; size]) {
            held += count;
        }
    }
    waits(true);
    writer.flush().unwrap();
    held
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

/// Programs that rest with output to deliver, which a thread of the runtime
/// writes then, and go on while it waits for the reader.
const RESTS: &str = r#"import std.cli
import std.console
import std.env
import std.process
import std.time

extern fn abort()

fn rests() {
    for _ in 0..200 {
        time.sleep(time.milliseconds(1))
    }
}

fn shows(exits: Bool) {
    let live = cli.Live()
    live.show("its last text")
    console.println("a line")
    rests()
    console.eprintln("it ends")
    if exits {
        process.exit(0)
    }
}

fn prints(name: Int) {
    let rest = "-".repeat(1000)
    for n in 0..100 {
        console.println("{name} {n} {rest}")
        console.eprintln("{name} {n}")
    }
}

fn main() {
    match env.args().last() ?? "" {
        "lines" => {
            for n in 0..200 {
                console.println("line {n}")
                console.eprintln("{n}")
                time.sleep(time.milliseconds(1))
            }
        }
        "live" => {
            shows(false)
            console.println("after it")
        }
        "exit" => shows(true)
        "end" => {
            let live = cli.Live()
            live.show("its last text")
            console.println("a line")
            rests()
            live.end()
            console.eprintln("it ends")
        }
        "crash" => {
            for n in 0..40 {
                console.println("{n} {"-".repeat(1000)}")
            }
            rests()
            unsafe { abort() }
        }
        "abort" => {
            console.println("a line")
            rests()
            console.println("another")
            unsafe { abort() }
        }
        "many" => {
            let others = [spawn prints(1), spawn prints(2), spawn prints(3)]
            prints(0)
            for other in others {
                other.wait()
            }
        }
        _ => {}
    }
}
"#;

/// What a thread of the runtime writes for a program at rest holds up neither
/// the program's next lines, nor its end, nor its crash; and all of it is
/// there for a late reader, in order.
#[test]
fn what_is_printed_while_the_output_waits_comes_after_it() {
    let dir = &built("full-output-rests", RESTS, &[]);
    let lines = (0..200).map(|n| format!("line {n}\n")).collect::<String>();
    let pages = (0..40).map(|n| format!("{n} {}\n", "-".repeat(1000))).collect::<String>();
    std::thread::scope(|scope| {
        for (how, says, text, status) in [
            ("lines", "199", lines.as_str(), Some(0)),
            ("live", "it ends", "a line\nits last text\nafter it\n", Some(0)),
            ("exit", "it ends", "a line\nits last text\n", Some(0)),
            ("end", "it ends", "a line\nits last text\n", Some(0)),
            ("crash", "SIGABRT", pages.as_str(), None),
            ("abort", "SIGABRT", "a line\nanother\n", None),
        ] {
            scope.spawn(move || {
                let (mut reader, writer, held) = full();
                let mut child = common::command(dir.join("full"))
                    .arg(how)
                    .env("TONDO_DUMP", "off")
                    .stdout(writer)
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let errors = errors(&mut child);
                let program = Started::new(child);
                let mut told = Vec::new();
                while !told.last().is_some_and(|line: &String| line.contains(says)) {
                    match errors.recv_timeout(common::CAP) {
                        Ok(line) => told.push(line),
                        Err(_) => panic!("{how}: it stood still while nobody read the output, after {told:?}"),
                    }
                }
                let (mut read, mut page) = (Vec::new(), [0; 4096]);
                loop {
                    // Time is what is under test: a program that does not
                    // wait for its reader ends before this one has it all.
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    match reader.read(&mut page).unwrap() {
                        0 => break,
                        count => read.extend_from_slice(&page[..count]),
                    }
                }
                assert_eq!(String::from_utf8_lossy(&read[held..]), text, "{how}");
                let ended = common::ended(program.take(), "a program that rested");
                assert_eq!(ended.status.code(), status, "{how}: {told:?}");
            });
        }
    });
}

/// However many tasks print while nobody reads, what waits stays within the
/// buffer and the write under way, and each task's lines are in order.
#[test]
fn tasks_that_print_while_nobody_reads_wait_with_the_buffer_full() {
    let dir = built("full-output-many", RESTS, &[]);
    let (mut reader, writer, held) = full();
    let mut child =
        common::command(dir.join("full")).arg("many").stdout(writer).stderr(Stdio::piped()).spawn().unwrap();
    let errors = errors(&mut child);
    let program = Started::new(child);
    // At least a buffer of 64 KiB, of lines of 1,005 bytes; and at most
    // another one, in the write under way, which may have begun with less.
    let mut printed = 0;
    while printed < 60 {
        errors.recv_timeout(common::CAP).expect("a buffer of lines while nobody reads");
        printed += 1;
    }
    // Time is what is under test: that no more is printed meanwhile.
    while errors.recv_timeout(std::time::Duration::from_millis(300)).is_ok() {
        printed += 1;
    }
    assert!(printed <= 2 * 66, "{printed} lines were printed with nobody to read them");
    let mut read = Vec::new();
    reader.read_to_end(&mut read).unwrap();
    let read = String::from_utf8_lossy(&read[held..]).into_owned();
    assert_eq!(read.lines().count(), 400);
    for name in 0..4 {
        let own = read.lines().filter_map(|line| line.strip_prefix(&format!("{name} ")));
        let own: Vec<&str> = own.filter_map(|line| line.split(' ').next()).collect();
        assert_eq!(own, (0..100).map(|n| n.to_string()).collect::<Vec<_>>(), "task {name}");
    }
    assert!(common::ended(program.take(), "a program of four tasks").status.success());
}

/// A live region that nobody holds any more but itself, with a last text that
/// finds no room, while a thread of the runtime writes to the full pipe.
const GARBAGE: &str = r#"import std.cli
import std.console
import std.sync
import std.time

type Node = { next: sync.Mutex[Ref[Node]?], live: cli.Live? }

fn circle(live: cli.Live?) {
    let node = Ref(Node { next: sync.Mutex(none), live })
    node.value.next.set(node)
}

fn shown() {
    let live = cli.Live()
    live.show("its last text {"=".repeat(2000)}")
    circle(some(live))
}

fn main() {
    console.println("a line")
    for _ in 0..200 {
        time.sleep(time.milliseconds(1))
    }
    // Less than 1,000 bytes short of a full buffer.
    for n in 100..165 {
        console.println("{n} {"-".repeat(994)}")
    }
    shown()
    for _ in 0..20 {
        for _ in 0..1000 {
            circle(none)
        }
        time.sleep(time.milliseconds(1))
    }
    console.eprintln("it made its garbage")
    time.sleep(time.hours(1))
}
"#;

/// The collector lets a live region go and waits for no reader: `kill -QUIT`,
/// which waits for a collection to end, tells where the tasks are all the
/// same. With a thread of the collector's, and in an order of a seed, where
/// the task collects.
#[test]
fn a_region_let_go_as_garbage_holds_up_no_quit() {
    let dir = &built("full-output-garbage", GARBAGE, &[]);
    std::thread::scope(|scope| {
        for seed in [None, Some("7")] {
            scope.spawn(move || {
                let (_reader, writer, _) = full();
                let mut command = common::command(dir.join("full"));
                command.envs(seed.map(|seed| ("TONDO_RT_SCHEDULE", seed))).env("TONDO_DUMP", "off");
                let mut child = command.stdout(writer).stderr(Stdio::piped()).spawn().unwrap();
                let errors = errors(&mut child);
                let program = Started::new(child);
                // Told late, or never where the task that collects waits: the
                // signal then goes all the same, and is to be answered.
                let made = errors.recv_timeout(std::time::Duration::from_secs(10));
                unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) };
                loop {
                    match errors.recv_timeout(common::CAP) {
                        Ok(line) if line.contains("SIGQUIT: where the tasks are") => break,
                        Ok(_) => {}
                        Err(_) => panic!("seed {seed:?}: no answer to the signal; before it, {made:?}"),
                    }
                }
            });
        }
    });
}

/// A terminal with its screen, held by a dead cycle alone.
const SCREEN: &str = r#"import std.cli
import std.console
import std.sync
import std.time

type Node = { next: sync.Mutex[Ref[Node]?], held: Ref[cli.Terminal]? }

fn circle(held: Ref[cli.Terminal]?) {
    let node = Ref(Node { next: sync.Mutex(none), held })
    node.value.next.set(node)
}

fn main(): !cli.TerminalError {
    circle(Ref(cli.Terminal(screen: true)?))
    console.eprintln("on its screen")
    _ = console.readLine()
    for _ in 0..20 {
        for _ in 0..1000 {
            circle(none)
        }
        time.sleep(time.milliseconds(1))
    }
    console.eprintln("it made its garbage")
    time.sleep(time.hours(1))
}
"#;

/// The collector lets a terminal go and waits for no reader to leave its
/// screen: `kill -QUIT` has its dump meanwhile, and the program, which goes on
/// after a dump, leaves the screen once somebody reads. With a thread of the
/// collector's, and in an order of a seed, where the task collects.
#[test]
fn a_screen_let_go_as_garbage_holds_up_no_quit() {
    let dir = &built("full-output-screen", SCREEN, &[]);
    let dumps = &dir.join("dumps");
    let _ = std::fs::remove_dir_all(dumps);
    std::fs::create_dir_all(dumps).unwrap();
    std::thread::scope(|scope| {
        for seed in [None, Some("7")] {
            scope.spawn(move || {
                let (keys, terminal) = common::pseudo_terminal();
                let (mut reader, writer) = std::io::pipe().unwrap();
                let mut command = common::command(dir.join("full"));
                command.envs(seed.map(|seed| ("TONDO_RT_SCHEDULE", seed))).env("TONDO_DUMP", dumps);
                command.stdin(terminal).stdout(writer.try_clone().unwrap()).stderr(Stdio::piped());
                let mut child = command.spawn().unwrap();
                let errors = errors(&mut child);
                let program = Started::new(child);
                assert_eq!(errors.recv_timeout(common::CAP).as_deref(), Ok("on its screen"), "seed {seed:?}");
                fill(&writer);
                std::fs::File::from(keys.try_clone().unwrap()).write_all(b"\n").unwrap();
                // Never told where the task that collects waits: the signal
                // then goes all the same, and is to be answered.
                let made = errors.recv_timeout(std::time::Duration::from_secs(10));
                unsafe { libc::kill(program.id() as i32, libc::SIGQUIT) };
                loop {
                    match errors.recv_timeout(common::CAP) {
                        Ok(line) if line.contains("-quit-1.dump.json.gz") => break,
                        Ok(_) => {}
                        Err(_) => panic!("seed {seed:?}: no dump on the signal; before it, {made:?}"),
                    }
                }
                let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
                assert_eq!(unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }, 0);
                let mut read = Vec::new();
                until("the screen left", || {
                    let _ = reader.read_to_end(&mut read);
                    read.ends_with(b"\x1b[?1049l").then_some(())
                });
            });
        }
    });
}

/// A connected socket whose close waits, for an hour, until its peer takes what
/// it was sent, held by a dead cycle alone.
#[cfg(target_os = "linux")]
const LINGERS: &str = r#"import std.console
import std.env
import std.ffi
import std.os.unix
import std.sync
import std.time

extern fn socket(domain: ffi.CInt, kind: ffi.CInt, protocol: ffi.CInt): ffi.CInt

extern fn connect(fd: ffi.CInt, address: Pointer[Byte], length: ffi.CUInt): ffi.CInt

extern fn setsockopt(
    fd: ffi.CInt,
    level: ffi.CInt,
    name: ffi.CInt,
    value: Pointer[Int32],
    length: ffi.CUInt,
): ffi.CInt

extern fn send(fd: ffi.CInt, bytes: Pointer[Byte], count: ffi.CSize, flags: ffi.CInt): Int

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Ref[unix.Fd]?
}

fn circle(held: Ref[unix.Fd]?) {
    let node = Ref(Node { next: sync.Mutex(none), held })
    node.value.next.set(node)
}

unsafe fn lingers(port: Int): unix.Fd {
    let fd = socket(2, 1, 0)
    // 127.0.0.1, as the system lays it out.
    let address = ffi.allocate[Byte](16)
    for i in 0..16 {
        address.offset(i).write(0)
    }
    address.write(2)
    address.offset(2).write(Byte(port / 256) ?? 0)
    address.offset(3).write(Byte(port % 256) ?? 0)
    address.offset(4).write(127)
    address.offset(7).write(1)
    if connect(fd, address, 16u32) != 0 {
        panic("not connected")
    }
    let linger = ffi.allocate[Int32](2)
    linger.write(1)
    linger.offset(1).write(3600)
    // SOL_SOCKET and SO_LINGER, then MSG_DONTWAIT.
    _ = setsockopt(fd, 1, 13, linger, 8u32)
    let bytes = ffi.allocate[Byte](65536)
    for send(fd, bytes, 65536u64, 0x40) > 0 {}
    unix.Fd.adopt(fd)
}

fn main() {
    circle(Ref(unsafe { lingers(Int.parse(env.args()[0]) ?? 0) }))
    for _ in 0..20 {
        for _ in 0..1000 {
            circle(none)
        }
        time.sleep(time.milliseconds(1))
    }
    console.eprintln("it made its garbage")
    time.sleep(time.hours(1))
}
"#;

/// The collector lets a socket go and waits for no peer to close it: the
/// program goes on meanwhile, and the socket is closed once the peer reads.
#[cfg(target_os = "linux")]
#[test]
fn a_socket_let_go_as_garbage_holds_up_nothing() {
    let dir = &built("full-output-lingers", LINGERS, &[]);
    std::thread::scope(|scope| {
        for seed in [None, Some("7")] {
            scope.spawn(move || {
                let listens = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let mut command = common::command(dir.join("full"));
                command.arg(listens.local_addr().unwrap().port().to_string());
                command.envs(seed.map(|seed| ("TONDO_RT_SCHEDULE", seed))).env("TONDO_DUMP", "off");
                command.stderr(Stdio::piped());
                let mut child = command.spawn().unwrap();
                let errors = errors(&mut child);
                let _program = Started::new(child);
                let (mut peer, _) = listens.accept().unwrap();
                assert_eq!(errors.recv_timeout(common::CAP).as_deref(), Ok("it made its garbage"), "seed {seed:?}");
                peer.set_read_timeout(Some(common::CAP)).unwrap();
                peer.read_to_end(&mut Vec::new()).expect("the socket closed");
            });
        }
    });
}

/// A program started without its input, its output or its error has `/dev/null` there. The
/// pipe by which the runtime hears signals took the first number that was free: what the
/// program printed went in it, and what it read came from it.
#[test]
fn a_program_started_without_a_standard_stream_hears_its_signals() {
    // Nine bytes, as the runtime's own word of a signal has, the first that of Ctrl-C.
    const SOURCE: &str = r#"import std.console
import std.fs
import std.os.unix
import std.time

const Word: String = "\u{2}1234567\n"

fn main(): !(fs.FsError | time.TimedOut) {
    // Its end only bounds a hang.
    let line = within time.minutes(1) { console.readLine() }?
    console.print(Word)
    let _ = console.flush()
    var wrote = ""
    for to in [unix.Fd.standardOutput(), unix.Fd.standardError()] {
        wrote = "{wrote} {unix.write(ref to, Word.bytes())}"
    }
    // Time is what is under test: that none of it ends the program meanwhile.
    time.sleep(time.seconds(1))
    fs.writeText("up", "{line}{wrote}")?
    time.sleep(time.minutes(20))
}
"#;
    let dir = built("without-a-stream", SOURCE, &[]);
    let app = dir.join("full");
    std::thread::scope(|scope| {
        for (name, closed) in
            [("input", "<&-"), ("output", ">&-"), ("error", "2>&-"), ("two", ">&- 2>&-"), ("all", "<&- >&- 2>&-")]
        {
            let (dir, app) = (dir.join(name), &app);
            scope.spawn(move || {
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let child = common::command("sh")
                    .args(["-c", &format!("exec \"$0\" {closed}")])
                    .arg(app)
                    .current_dir(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut child = Started::new(child);
                until(closed, || (dir.join("up").exists() || child.try_wait().unwrap().is_some()).then_some(()));
                // The number of one that ended may be another's.
                if child.try_wait().unwrap().is_none() {
                    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                }
                let ran = common::ended(child.take(), closed);
                let up = std::fs::read_to_string(dir.join("up")).unwrap_or_default();
                assert_eq!((ran.status.code(), &*up), (Some(143), "none ok(9) ok(9)"), "{closed}: {ran:?}");
            });
        }
    });
}
