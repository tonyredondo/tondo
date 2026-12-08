//! What the scheduler promises, checked as a program runs
//! (`TONDO_CHECK_SCHEDULER`, language 16.14): a program that hands work
//! between tasks, sleeps on timers and wakes a task from a computation
//! breaks none of its rules, whatever the number of workers, and so never
//! ends with `P0020`. That a rule broken ends a program with `P0020` and the
//! scheduler's state is the runtime's own test (tasks/checker.rs), as only a
//! broken runtime can show it. With the checker's stops (`TONDO_RT_STALLS`),
//! a job of the host that waited for a process and a deadline race for the
//! task's wait in both orders, and so do the job's reaping of the stages a
//! deadline ended and the task's look at it, and none leaves anything
//! behind; and a monitor stopped between judging a worker held and marking
//! it marks nothing once that worker runs nothing, so no worker is added.
//! Given its choices, a run asks one of the clock at each pick, whether the
//! network's poller is there or not.

mod common;

use std::path::Path;

const PROGRAM: &str = "import std.console
import std.sync
import std.time

fn echo(from: Receiver[Int], back: Sender[Int], rounds: Int) {
    for _ in 0..rounds {
        back.send(from.receive() ?? 0)
    }
}

/// Two tasks that hand a number to each other, through the next of a worker.
fn pingPong(rounds: Int): Int {
    let (to, from) = channel[Int]()
    let (back, again) = channel[Int]()
    let other = spawn echo(from, back, rounds)
    var total = 0
    for round in 0..rounds {
        to.send(round)
        total += again.receive() ?? 0
    }
    other.wait()
    total
}

fn nap(millis: Int): Int {
    time.sleep(time.milliseconds(millis))
    millis
}

/// Computes until `stop` is set, once it has woken the task that waits.
fn compute(began: Sender[Unit], stop: sync.Atomic[Bool]) {
    began.send(())
    for not stop.load() {}
}

fn main() {
    console.println(\"handed: {pingPong(20000)}\")
    let naps = for millis in 0..40 { spawn nap(millis % 7) }
    console.println(\"slept: {naps.wait().sum()}\")
    let (began, beginning) = channel[Unit]()
    let stop = sync.Atomic(false)
    let job = spawn compute(began, stop)
    _ = beginning.receive()
    stop.store(true)
    job.wait()
    console.println(\"woken beside a computation\")
}
";

#[test]
fn a_program_breaks_none_of_the_schedulers_rules() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-rules");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("rules.to"), PROGRAM).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "rules.to", "--output", "rules"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let expected = "handed: 199990000\nslept: 115\nwoken beside a computation\n";
    for workers in ["1", "2", "4"] {
        let run = common::command(dir.join("rules"))
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_WORKERS", workers)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(!stderr.contains("P0020"), "with {workers} workers a rule broke:\n{stderr}");
        assert!(run.status.success(), "with {workers} workers: {stderr}");
        assert_eq!(String::from_utf8_lossy(&run.stdout), expected, "with {workers} workers");
    }
}

/// Rounds of a started process's output under a deadline its job beats,
/// but for a stop of the seed's between the job's end and its claim of the
/// task's wait (`stalls::Point::Give`): the deadline then ends the wait,
/// the call gives back nothing and the job drops what it read. Then rounds
/// of a deadline that ends a stage: the task waits until the job reaped
/// it, which a stop between the kill and its look (`stalls::Point::Kill`)
/// lets happen first, and comes back at once in either order.
const RACE: &str = "import std.console
import std.process
import std.time

fn rounds(): String {
    var gave = 0
    var dropped = 0
    for _ in 0..12 {
        match process.command(\"printf\", \"x\").stdout(process.Output.Capture).start() {
            ok(running) => {
                // It has ended: its job's wait is short.
                time.sleep(time.milliseconds(30))
                match within time.milliseconds(20) { running.output() } {
                    ok(read) => {
                        let text = read.text() ?? \"not a text\"
                        assert(text == \"x\", text)
                        gave += 1
                    }
                    err(_) => {
                        dropped += 1
                    }
                }
            }
            err(error) => panic(\"{error}\")
        }
    }
    var ended = 0
    for _ in 0..12 {
        let since = time.now()
        let outcome = within time.milliseconds(20) { process.command(\"sleep\", \"5\").output() }
        if not outcome.isOk() and since.elapsed().seconds() < 2 {
            ended += 1
        }
    }
    \"{gave} {dropped} {ended}\"
}

fn main() {
    // In a task, which starts the workers, and the checker with its stops.
    let job = spawn rounds()
    console.println(job.wait())
}
";

#[test]
fn a_host_job_and_a_deadline_race_in_both_orders_and_leave_nothing() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-race");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("race.to"), RACE).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "race.to", "--output", "race"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let (mut gave, mut dropped) = (0, 0);
    for seed in 1..=8 {
        let run = common::command(dir.join("race"))
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS", seed.to_string())
            .env("TONDO_RT_CHECK_LEAKS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "with the seed {seed}: {stderr}");
        let stdout = String::from_utf8_lossy(&run.stdout);
        let counts: Vec<u32> = stdout.split_whitespace().map(|count| count.parse().unwrap()).collect();
        assert_eq!(counts.len(), 3, "with the seed {seed}: {stdout}");
        assert_eq!(counts[0] + counts[1], 12, "with the seed {seed}: {stdout}");
        assert_eq!(counts[2], 12, "with the seed {seed}, a round that ended a stage was late: {stdout}");
        gave += counts[0];
        dropped += counts[1];
    }
    assert!(gave > 0, "no job claimed the wait before the deadline, over eight seeds");
    assert!(dropped > 0, "no deadline ended the wait before the job claimed it, over eight seeds");
}

/// A worker held while `main` waits beside it, which ends its task and
/// sleeps while the monitor, which judged it held, stops between that look
/// and its mark (`stalls::Point::Mark`): under the lock the monitor finds
/// it free and marks nothing, or the mark would stay on a worker that runs
/// nothing and the worker put beside it would not retire while that one
/// sleeps, which the checker's eighth rule names (the retirement lost once
/// in 22,180 runs of workers_seeking.to on arm64). The hold computes, and
/// each millisecond looks through a call of C, which leaves its worker
/// held as `fs.exists` would not, for the file the monitor leaves as it
/// stops (`TONDO_RT_STALLS_NOTE`): it ends inside the stop, whenever the
/// monitor's due look comes.
const MARKED_FREE: &str = "import std.console
import std.diagnostics
import std.env
import std.ffi
import std.time

extern fn access(path: ffi.CString, mode: ffi.CInt): ffi.CInt

/// Wakes `main`, next to this worker, then holds the worker until the
/// file `note` is there, or for 400 ms.
fn hold(began: Sender[Unit], note: String) {
    let marking = ffi.toCString(note)
    began.send(())
    let first = time.now()
    var seen = false
    for not seen and first.elapsed() < time.milliseconds(400) {
        let turn = time.now()
        for turn.elapsed() < time.milliseconds(1) {}
        seen = unsafe { access(marking, 0) } == 0
    }
}

fn main() {
    let (began, beginning) = channel[Unit]()
    let held = spawn hold(began, env.args().get(0) ?? \"marking\")
    _ = beginning.receive()
    time.sleep(time.milliseconds(200))
    held.wait()
    let added = diagnostics.metrics().find(each => each.name == \"workers.added\").map(each => each.value) ?? -1
    console.println(\"added: {added}\")
}
";

/// The seed whose first stop of the monitor at `Point::Mark` lasts 50 ms,
/// the longest, with no stop at its looks before, as the runtime's test of
/// this seed holds (`tasks/stalls.rs`).
const MARK_SEED: &str = "114";

#[test]
fn the_monitor_marks_no_worker_gone_free_while_it_stopped() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-marked-free");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("marked.to"), MARKED_FREE).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "marked.to", "--output", "marked"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // A round where the monitor refused adds no worker; one where the hold
    // outlived the stop, as a busy machine may make it, adds one, rightly,
    // and the checker judges both.
    let mut refused = 0;
    for round in 1..=3 {
        let notes = dir.join(format!("notes-{round}"));
        let _ = std::fs::remove_dir_all(&notes);
        std::fs::create_dir_all(&notes).unwrap();
        let run = common::command(dir.join("marked"))
            .arg(notes.join("marking"))
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS", MARK_SEED)
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .env("TONDO_WORKERS", "1")
            .env("TONDO_DUMP", "off")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "round {round}: {stderr}");
        let stdout = String::from_utf8_lossy(&run.stdout);
        if notes.join("refused").exists() {
            refused += 1;
            assert_eq!(stdout, "added: 0\n", "round {round}, where the monitor refused: {stderr}");
        } else {
            assert!(stdout == "added: 0\n" || stdout == "added: 1\n", "round {round}: {stdout}{stderr}");
        }
    }
    assert!(refused > 0, "in no round of three did the monitor, stopped before its mark, find the worker free");
}

/// Two tasks that give way two hundred times each while a timer waits, with
/// a listener made before them (`first`) or after: the poller is there for
/// their picks, or not yet. A worker that looks at the network's events at
/// every sixty-first pick then picks as it would have, so a run given its
/// choices asks the same of the clock either way.
const CLOCK_CHOICES: &str = "import std.console
import std.env
import std.net
import std.tasks
import std.time

fn turns(count: Int): Int {
    var total = 0
    for each in 0..count {
        total += each
        tasks.checkpoint()
    }
    total
}

fn main(): !net.NetError {
    let first = env.args().get(0) == \"first\"
    let sleeper = spawn time.sleep(time.milliseconds(50))
    let before: net.Listener? = if first { net.listen(\"127.0.0.1\", 0)? } else { none }
    let a = spawn turns(200)
    let b = spawn turns(200)
    console.println(\"{a.wait() + b.wait()}\")
    let after: net.Listener? = if first { none } else { net.listen(\"127.0.0.1\", 0)? }
    sleeper.wait()
    _ = (before, after)
}
";

#[test]
fn a_run_given_its_choices_asks_the_clock_once_a_pick_with_the_poller_there() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-clock-choices");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("clock.to"), CLOCK_CHOICES).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "clock.to", "--output", "clock"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The choices of the clock a run made: `d <choice> 2` with no tasks.
    let asked = |listen: &str| {
        let out = dir.join(format!("choices-{listen}.txt"));
        let run = common::command(dir.join("clock"))
            .arg(listen)
            .env("TONDO_RT_ORDER", "0")
            .env("TONDO_RT_ORDER_OUT", &out)
            .env("TONDO_DUMP", "off")
            .output()
            .unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "39800\n");
        let choices = std::fs::read_to_string(&out).unwrap();
        choices.lines().filter(|line| line.starts_with("d ") && line.ends_with(" 2 ")).count()
    };
    let (first, last) = (asked("first"), asked("last"));
    assert!(last > 400, "the clock was asked {last} times");
    assert_eq!(first, last, "with the poller there, the clock was asked {first} times, and {last} without");
}
