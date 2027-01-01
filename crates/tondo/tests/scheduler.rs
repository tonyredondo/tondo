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
//! Held where it took its places of limits (`TONDO_RT_STALLS_HOLD`), a
//! spawn whose deadline passed or whose task was cancelled meanwhile starts
//! nothing and gives the places to the next task that waits.
//! Held with a task that it took as a stop was given up, a worker is in a
//! dump one that runs no task yet.
//! Held before its wait asks what it waits for, a read or a write that is
//! cancelled as that comes leaves it, but in a cleanup.
//! Held as it builds the runtime of the host's futures, an `accept` or a
//! `receive` that is cancelled meanwhile leaves what came.
//! Held as it puts a task in the queue while the program ends, main's
//! thread leaves none there that nobody was told of.
//! What the collector prints as it lets go of a live region comes though every
//! worker rests.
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

/// A spawn under limits, held once it took every place it needs
/// (`stalls::Point::Place`): woken by the place it waited for, it is held
/// while its deadline passes, which no wait sees, as the place's wake
/// claimed the wait before the deadline's timer could, outside a `defer` and
/// in a cancelled task's whose `within` gives grace; or, under two limits,
/// it is held while it is cancelled. Each time the next task comes to wait
/// for a place it holds meanwhile. The holder lets its place go only once
/// the test saw the spawner wait for it.
const ADMIT: &str = r#"import std.console
import std.env
import std.fs
import std.sync
import std.tasks
import std.time

fn hold(ready: Sender[Unit], gate: Receiver[Unit]) {
    ready.send(())
    _ = gate.receive()
}

fn run(ran: sync.Atomic[Int]) {
    ran.store(1)
}

fn signal(done: Sender[Unit]) {
    done.send(())
}

/// The next task to want a place of `limit`: it starts a task there that
/// says it ran.
fn next(limit: tasks.Limit, done: Sender[Unit]) {
    within limit { (spawn signal(done)).wait() }
}

/// Whether a spawn under `limit` and a deadline of `ms` started its task.
/// It says when it entered both, then waits for the place.
fn timed(limit: tasks.Limit, ran: sync.Atomic[Int], entered: Sender[time.Instant], ms: Int): String {
    let started =
        within time.milliseconds(ms), limit {
            entered.send(time.now())
            spawn run(ran)
        }
    match started {
        ok(job) => {
            job.wait()
            "started"
        }
        err(_) => "timed out"
    }
}

fn plain(
    limit: tasks.Limit,
    ran: sync.Atomic[Int],
    entered: Sender[time.Instant],
    ms: Int,
    told: Sender[String],
    ended: sync.Atomic[Int],
) {
    told.send(timed(limit, ran, entered, ms))
    ended.store(1)
}

/// The same in the `defer` of a cancelled task, whose `within` gives its
/// waits grace until its deadline.
fn graced(
    limit: tasks.Limit,
    ran: sync.Atomic[Int],
    entered: Sender[time.Instant],
    ms: Int,
    told: Sender[String],
    ended: sync.Atomic[Int],
    ready: Sender[Unit],
    idle: Receiver[Unit],
) {
    defer {
        told.send(timed(limit, ran, entered, ms))
        ended.store(1)
    }
    ready.send(())
    _ = idle.receive()
}

/// A spawn under two limits, the second full as it first tries.
fn both(
    a: tasks.Limit,
    b: tasks.Limit,
    ran: sync.Atomic[Int],
    continued: sync.Atomic[Int],
    ready: Sender[Unit],
    ended: sync.Atomic[Int],
) {
    defer {
        ended.store(1)
    }
    ready.send(())
    within a {
        within b {
            let job = spawn run(ran)
            continued.store(1)
            job.wait()
        }
    }
}

/// Cancels `job`, which waits for it to end, beside the task that goes on.
fn stop(job: Join[Unit]) {
    job.cancel()
}

/// Asks each millisecond whether the hold left its file, until it did or
/// the spawner ended without it.
fn held(note: String, ended: sync.Atomic[Int]): Bool {
    for not fs.exists(note) and ended.load() == 0 {
        time.sleep(time.milliseconds(1))
    }
    fs.exists(note)
}

/// Asks each millisecond whether the test, which saw the spawner wait for
/// its place, left the file of `note`, until it did or the spawner ended.
fn seen(note: String, ended: sync.Atomic[Int]) {
    for not fs.exists("{note}-waiting") and ended.load() == 0 {
        time.sleep(time.milliseconds(1))
    }
}

/// The spawner waits for the place `holder` keeps until `release`; woken,
/// it takes it and is held there, while the next task comes to want it
/// and the deadline passes. The test then lets it go on.
fn deadline(note: String, ms: Int, graceful: Bool) {
    let limit = tasks.limit(1)
    let (ready, readied) = channel[Unit](1)
    let (release, gate) = channel[Unit](1)
    let holder = within limit { spawn hold(ready.copy(), gate) }
    _ = readied.receive()
    let ran = sync.Atomic(0)
    let ended = sync.Atomic(0)
    let (entered, entering) = channel[time.Instant](1)
    let (told, telling) = channel[String](1)
    if graceful {
        let (stay, idle) = channel[Unit](1)
        let spawner = spawn graced(limit, ran, entered, ms, told, ended, ready, idle)
        _ = readied.receive()
        let stopper = spawn stop(spawner)
        heldPast(note, ms, limit, ran, ended, entering, telling, release, holder)
        stopper.wait()
        stay.close()
    } else {
        let spawner = spawn plain(limit, ran, entered, ms, told, ended)
        heldPast(note, ms, limit, ran, ended, entering, telling, release, holder)
        spawner.wait()
    }
}

fn heldPast(
    note: String,
    ms: Int,
    limit: tasks.Limit,
    ran: sync.Atomic[Int],
    ended: sync.Atomic[Int],
    entering: Receiver[time.Instant],
    telling: Receiver[String],
    release: Sender[Unit],
    holder: Join[Unit],
) {
    let since = entering.receive() ?? time.now()
    seen(note, ended)
    release.send(())
    holder.wait()
    if not held(note, ended) {
        console.println("no hold: the deadline came first")
        return
    }
    let (done, admitted) = channel[Unit](1)
    let waiter = spawn next(limit, done)
    // Time is what is under test: the spawner's deadline passes.
    for since.elapsed() <= time.milliseconds(ms) {
        time.sleep(time.milliseconds(1))
    }
    _ = fs.writeText("{note}-past", "")
    let outcome = telling.receive() ?? "nothing"
    _ = admitted.receive()
    waiter.wait()
    console.println("{outcome}, ran {ran.load()}, next admitted")
}

/// The spawner takes the place of `a`, waits for the one `holder` keeps of
/// `b`, and, woken, takes both and is held there, while it is cancelled and
/// the next task comes to want the place of `a`. The test then lets it go
/// on.
fn cancelled(note: String) {
    let a = tasks.limit(1)
    let b = tasks.limit(1)
    let (ready, readied) = channel[Unit](1)
    let (release, gate) = channel[Unit](1)
    let holder = within b { spawn hold(ready.copy(), gate) }
    _ = readied.receive()
    let ran = sync.Atomic(0)
    let continued = sync.Atomic(0)
    let ended = sync.Atomic(0)
    let spawner = spawn both(a, b, ran, continued, ready, ended)
    _ = readied.receive()
    seen(note, ended)
    release.send(())
    holder.wait()
    if not held(note, ended) {
        console.println("no hold")
        return
    }
    let stopper = spawn stop(spawner)
    let (done, admitted) = channel[Unit](1)
    let waiter = spawn next(a, done)
    _ = admitted.receive()
    waiter.wait()
    stopper.wait()
    console.println("ran {ran.load()}, continued {continued.load()}, next admitted")
}

fn rounds(mode: String, note: String, ms: Int) {
    match mode {
        "cancel" => cancelled(note)
        "defer" => deadline(note, ms, true)
        _ => deadline(note, ms, false)
    }
}

fn main() {
    let mode = env.args().get(0) ?? ""
    let note = env.args().get(1) ?? ""
    let ms = Int.parse(env.args().get(2) ?? "") ?? 100
    // In a task, which starts the workers, and the checker with its hold.
    (spawn rounds(mode, note, ms)).wait()
}
"#;

/// The hold of `ADMIT`: the second spawn under a limit to take its places,
/// the holder's being the first.
const ADMIT_HOLD: &str = "place 2";

/// What `ADMIT` prints in `mode`, its deadline `ms`, held at its spawn's
/// places until what should stop it came and the next task waits for a
/// place: or that the deadline came first, before the place's wake.
fn admitted(dir: &Path, mode: &str, ms: u64) -> String {
    let notes = dir.join(format!("notes-{mode}-{ms}"));
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let note = notes.join("place");
    let mut child = common::command(dir.join("admit"))
        .args([mode, note.to_str().unwrap(), &ms.to_string()])
        .env("TONDO_CHECK_SCHEDULER", "1")
        .env("TONDO_RT_STALLS_HOLD", ADMIT_HOLD)
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let blocked = || {
        let output =
            common::command(env!("CARGO_BIN_EXE_tondo")).args(["blocked", &pid]).current_dir(dir).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    // Whether a task in `function` waits for what `end` says.
    let waits = |blocked: &str, function: &str, end: &str| {
        blocked.lines().any(|line| line.contains(&format!(" in {function} has waited ")) && line.ends_with(end))
    };
    let place = "a place of a tasks.limit(1), all taken";
    // The holder lets its place go once the spawner waits for it; a
    // deadline that comes first ends the spawner, and the round.
    let spawner = if mode == "cancel" { "both" } else { "timed" };
    let waiting = common::until("the spawner's wait for its place, or the program's end", || {
        if waits(&blocked(), spawner, place) {
            return Some(true);
        }
        child.try_wait().unwrap().map(|_| false)
    });
    if waiting {
        std::fs::write(notes.join("place-waiting"), "").unwrap();
    }
    let held = common::until("the hold, or the program's end", || {
        if note.exists() {
            return Some(true);
        }
        child.try_wait().unwrap().map(|_| false)
    });
    if held {
        if mode != "cancel" {
            common::until("the deadline", || notes.join("place-past").exists().then_some(()));
        }
        // The next task waits for a place the spawn holds, and, in the
        // cancelled round, the cancel came: its task waits for the spawner.
        common::until("the next task's wait, and the cancel", || {
            let blocked = blocked();
            (waits(&blocked, "next", place) && (mode != "cancel" || waits(&blocked, "stop", "to end"))).then_some(())
        });
        std::fs::remove_file(&note).unwrap();
    }
    let run = common::ended(child, mode);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{mode}, {ms} ms: {stderr}");
    String::from_utf8_lossy(&run.stdout).trim().to_string()
}

#[test]
fn a_spawn_given_its_places_starts_nothing_once_its_deadline_or_a_cancel_came() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-admit");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("admit.to"), ADMIT).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "admit.to", "--output", "admit"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut wrong = Vec::new();
    for (mode, expected) in [
        ("deadline", "timed out, ran 0, next admitted"),
        ("defer", "timed out, ran 0, next admitted"),
        ("cancel", "ran 0, continued 0, next admitted"),
    ] {
        // The spawner must still wait for its place when the holder ends,
        // its deadline to come: a margin a slow machine may miss, as its
        // round then says, and the next gives four times as long.
        let mut rounds = Vec::new();
        for ms in [100, 400, 1600, 6400] {
            let said = admitted(&dir, mode, ms);
            let opened = !said.starts_with("no hold");
            rounds.push(format!("{ms} ms: {said}"));
            if opened {
                break;
            }
        }
        if !rounds.last().unwrap().ends_with(expected) {
            wrong.push(format!("{mode}: {}", rounds.join("; ")));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A spawner woken by the place it waited for, held before it tries again
/// (`stalls::Point::Woken`) while it is cancelled: it takes no place and
/// starts no task (11.15, 11.17), and passes the wake on to the next task
/// that waits for the place, which otherwise waits for a free place for
/// ever. The program goes on at each step only once the test saw the one
/// before: the spawner, then the next task, waiting for the place, and the
/// cancel waiting for the spawner to end.
const WOKEN: &str = r#"import std.console
import std.env
import std.fs
import std.sync
import std.tasks
import std.time

fn hold(gate: Receiver[Unit]) {
    _ = gate.receive()
}

fn run(ran: sync.Atomic[Int]) {
    ran.store(1)
}

fn signal(done: Sender[Unit]) {
    done.send(())
}

/// Starts a task under `limit`, then says it went on.
fn start(limit: tasks.Limit, ran: sync.Atomic[Int], continued: sync.Atomic[Int]) {
    within limit {
        let job = spawn run(ran)
        continued.store(1)
        job.wait()
    }
}

/// The next task to want the place of `limit`.
fn next(limit: tasks.Limit, done: Sender[Unit]) {
    within limit { (spawn signal(done)).wait() }
}

fn stop(job: Join[Unit]) {
    job.cancel()
}

/// Asks each millisecond whether the file `path` is there.
fn until(path: String) {
    for not fs.exists(path) {
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    let notes = env.args().get(0) ?? ""
    let limit = tasks.limit(1)
    let (release, gate) = channel[Unit](1)
    let holder = within limit { spawn hold(gate) }
    let ran = sync.Atomic(0)
    let continued = sync.Atomic(0)
    let spawner = spawn start(limit, ran, continued)
    until("{notes}/spawner")
    let (done, admitted) = channel[Unit](1)
    let waiter = spawn next(limit, done)
    until("{notes}/next")
    release.send(())
    holder.wait()
    until("{notes}/woken")
    let stopper = spawn stop(spawner)
    _ = admitted.receive()
    waiter.wait()
    stopper.wait()
    console.println("ran {ran.load()}, continued {continued.load()}, next admitted")
}
"#;

#[test]
fn a_spawner_woken_for_its_place_and_cancelled_passes_the_wake_on() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-woken");
    let _ = std::fs::remove_dir_all(&dir);
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(dir.join("woken.to"), WOKEN).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "woken.to", "--output", "woken"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command(dir.join("woken"))
        .arg(&notes)
        .env("TONDO_CHECK_SCHEDULER", "1")
        .env("TONDO_RT_STALLS_HOLD", "woken 1")
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    // Whether a task in `function` waits for what `end` says, as
    // `tondo blocked` lists it; false once the program ended.
    let waits = |child: &mut std::process::Child, function: &str, end: &str| {
        if child.try_wait().unwrap().is_some() {
            return Some(false);
        }
        let output = common::command(tondo).args(["blocked", &pid]).current_dir(&dir).output().unwrap();
        let blocked = String::from_utf8_lossy(&output.stdout).into_owned();
        blocked
            .lines()
            .any(|line| line.contains(&format!(" in {function} has waited ")) && line.ends_with(end))
            .then_some(true)
    };
    let place = "a place of a tasks.limit(1), all taken";
    let held = notes.join("woken");
    let mut going = true;
    for (function, file) in [("start", "spawner"), ("next", "next")] {
        going = going
            && common::until(&format!("the wait of {function} for the place"), || waits(&mut child, function, place));
        if going {
            std::fs::write(notes.join(file), "").unwrap();
        }
    }
    going = going
        && common::until("the hold of the woken spawner", || {
            if held.exists() { Some(true) } else { child.try_wait().unwrap().map(|_| false) }
        });
    if going && common::until("the cancel", || waits(&mut child, "stop", "to end")) {
        std::fs::remove_file(&held).unwrap();
    }
    let run = common::ended(child, "woken");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "ran 0, continued 0, next admitted", "{stderr}");
}

/// A task that a worker took and has not run is where it switched out, or
/// where it was spawned if it never ran, however late its worker comes: the
/// worker is held there (`stalls::Point::Take`) for as long as `main`, which
/// waits for nothing, takes a profile of the tasks.
const TAKEN: &str = "import std.console
import std.env
import std.ffi
import std.profile
import std.time

extern fn access(path: ffi.CString, mode: ffi.CInt): ffi.CInt
extern fn unlink(path: ffi.CString): ffi.CInt

fn first(stop: Receiver[Unit]) {
    for not stop.isClosed() {
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    let note = ffi.toCString(env.args()[0])
    let (tell, stop) = channel[Unit](1)
    let job = spawn first(stop)
    let start = time.now()
    for unsafe { access(note, 0) } != 0 and start.elapsed() < time.seconds(30) {
    }
    let tasks = profile.tasks().folded()
    let held = unsafe { unlink(note) } == 0
    tell.close()
    job.wait()
    console.println(\"held {held}\")
    console.print(tasks)
}
";

#[test]
fn a_task_taken_and_not_run_is_shown_where_it_is() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-taken");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("taken.to"), TAKEN).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "taken.to", "--output", "taken"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The first take is of the main task. The second is of the task it starts,
    // which never ran; the twentieth is of one that slept meanwhile, as no
    // other is ever taken.
    for (pass, stands) in [("take 2", ";main 1"), ("take 20", ";first;tondo_rt_sleep")] {
        let notes = dir.join(pass);
        std::fs::create_dir_all(&notes).unwrap();
        let run = common::command(dir.join("taken"))
            .arg(notes.join("take"))
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", pass)
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .env("TONDO_WORKERS", "2")
            .env("TONDO_DUMP", "off")
            .output()
            .unwrap();
        let said = format!("{pass}: {}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(run.status.success(), "{said}");
        let stdout = String::from_utf8_lossy(&run.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(lines.len() == 3 && lines[0] == "held true", "{said}");
        let shown = |place: &str| lines[1..].iter().any(|line| line.contains(place));
        assert!(shown(stands) && shown(";main;profile.tasks 1"), "{said}");
    }
}

/// A loop that no stop of the world ends, so that every stop is given up, and
/// `main`, which a worker takes a thousand times a second.
const PASSING: &str = "import std.console
import std.time

fn spin(n: Int): Int {
    var total = 0
    for i in 0..n {
        total += i % 7
    }
    total
}

fn main() {
    let job = spawn spin(4_000_000_000_000)
    console.println(\"started\")
    _ = console.flush()
    for time.unixTime().seconds() > 0 {
        time.sleep(time.milliseconds(1))
    }
    _ = job.wait()
}
";

/// A worker that took a task and waits for the end of a stop has not run it.
/// Once the stop is given up, and before that worker goes on, a dump says so
/// of both: the task is ready, in no queue, and the worker names no task and
/// is not free. It is held there (`stalls::Point::Gate`) as the dump looks.
///
/// The hold is of the first thread to be there, which may be another: `main`
/// itself, back from its sleep as the stop began, which waits for its end with
/// its task running; or the worker that takes `spin`, before anything keeps a
/// stop from ending whole. The program is started again then, up to twenty times.
#[test]
fn a_worker_that_has_not_run_its_task_names_none() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-gate");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("passing.to"), PASSING).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "passing.to", "--output", "passing"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let gate = dir.join("gate");
    let mut seen = Vec::new();
    let held = (0..20).find_map(|_| {
        let _ = std::fs::remove_file(&gate);
        let child = common::command(dir.join("passing"))
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", "gate 1")
            .env("TONDO_RT_STALLS_NOTE", &dir)
            .env("TONDO_WORKERS", "2")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut child = common::Started::new(child);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.as_mut().unwrap()), &mut line).unwrap();
        assert_eq!(line, "started\n");
        let pid = child.id().to_string();
        let dump = || -> serde_json::Value {
            let file = dir.join("passing.dump.json");
            let asked = common::command(tondo).args(["dump", &pid, "--output"]).arg(&file).output().unwrap();
            assert!(asked.status.success(), "{}", String::from_utf8_lossy(&asked.stderr));
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap()
        };
        // The stop of a dump is what a worker with `main` in hand waits for.
        common::until("a thread held at the end of a stop", || {
            dump();
            gate.exists().then_some(())
        });
        let dump = dump();
        let main = dump["tasks"].as_array().unwrap().iter().find(|task| task["main"] == true).unwrap();
        let in_hand = main["state"] == "ready" && main["ready"].is_null();
        seen.push(format!("stopped {}, main {main}, {}", dump["stopped"], dump["scheduler"]["workers"]));
        (dump["stopped"] == false && in_hand).then_some((child, dump))
    });
    let (_child, dump) = held.unwrap_or_else(|| panic!("no worker was held with `main` in hand:\n{}", seen.join("\n")));
    let tasks = dump["tasks"].as_array().unwrap();
    let workers = dump["scheduler"]["workers"].as_array().unwrap();
    for worker in workers.iter().filter(|worker| worker["task"].is_number()) {
        let task = tasks.iter().find(|task| task["id"] == worker["task"]).unwrap();
        assert_eq!(task["state"], "runs", "{worker} {task}");
    }
    assert!(workers.iter().any(|worker| worker["task"].is_null() && worker["free"] == false), "{workers:?}");
    assert!(gate.exists(), "the hold ended before the dump did");
}

/// A task inside a function of C is where it called it in a program that no
/// tool watches: the frame of its call says whose it is. The cases' runner
/// serves the tools, so it is no case.
const IN_C: &str = "import std.console
import std.ffi
import std.profile
import std.time

extern fn usleep(micros: ffi.CInt): ffi.CInt

fn held(stop: Receiver[Unit]) {
    for not stop.isClosed() {
        _ = unsafe { usleep(20000) }
    }
}

fn main() {
    let (tell, stop) = channel[Unit](1)
    let job = spawn held(stop)
    let start = time.now()
    var found = false
    for not found and start.elapsed() < time.seconds(10) {
        time.sleep(time.milliseconds(1))
        found = profile.tasks().folded().lines().any(line => line.endsWith(\";held 1\"))
    }
    tell.close()
    job.wait()
    console.println(\"in the function that called C: {found}\")
}
";

#[test]
fn a_task_in_c_is_shown_where_it_called_with_no_tool() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-in-c");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("called.to"), IN_C).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "called.to", "--output", "called"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run =
        common::command(dir.join("called")).env_remove("TONDO_DIAGNOSTICS").env_remove("TONDO_DUMP").output().unwrap();
    let said = String::from_utf8_lossy(&run.stdout).into_owned() + &String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success() && said == "in the function that called C: true\n", "{said}");
}

/// `main` panics on its own thread as a task waits, whose cleanup the program
/// waits for: once cancelled, that task is next to `main`'s worker, which
/// runs it, or one turn in 61 puts it in the queue. A `Ref` that holds itself
/// keeps the `Join` of both tasks, and both have it: while they run it is not
/// garbage, so `main` finds no task to end and wait for, and its thread leaves
/// the loop. The other worker
/// computes until `main` ends, so that the turns of `main`'s thread are those
/// of the tasks it starts and waits for, two for each of `turns`; and for a
/// while more, or it takes the one that waits next to `main`'s worker, as an
/// idle worker may after 20 us, which an emulated `main` needs to come back.
const LEFT: &str = r#"import std.console
import std.env
import std.sync
import std.time

type Shelf = {
    kept: sync.Mutex[Array[Join[Unit]]]
    itself: sync.Mutex[Ref[Shelf]?]
}

fn nothing() {}

fn holds(shelf: Ref[Shelf], began: sync.Atomic[Bool], over: sync.Atomic[Bool]) {
    began.store(true)
    for not over.load() {}
    let from = time.now()
    for from.elapsed() < time.milliseconds(200) and shelf.value.itself.get().isSome() {}
}

fn waits(shelf: Ref[Shelf], from: Receiver[Int], ready: sync.Atomic[Bool]) {
    defer {
        if shelf.value.itself.get().isSome() {
            console.println("its cleanup ran")
        }
    }
    ready.store(true)
    _ = from.receive()
}

fn main() {
    let turns = Int.parse(env.args().get(0) ?? "") ?? 0
    let (began, over, ready) = (sync.Atomic(false), sync.Atomic(false), sync.Atomic(false))
    let (to, from) = channel[Int]()
    let shelf = Ref(Shelf { kept: sync.Mutex([]), itself: sync.Mutex(none) })
    shelf.value.itself.set(shelf)
    let waiting = spawn waits(shelf, from, ready)
    let other = spawn holds(shelf, began, over)
    for not began.load() {}
    shelf.value.kept.set([waiting, other])
    for _ in 0..turns {
        (spawn nothing()).wait()
    }
    over.store(true)
    if ready.load() {
        panic("main panics")
    }
    to.send(1)
}
"#;

/// Held with the task in hand, one turn in 61, until the program ended and
/// the other worker slept, `main`'s thread puts it in the queue and leaves:
/// it wakes the other for it, and the cleanup runs. As it left before, with
/// nobody told, the checker ended the program with `P0020`, and without it
/// the end took the whole grace with the cleanup not run.
#[test]
fn main_leaves_no_task_it_put_in_the_queue() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-left");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("left.to"), LEFT).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "left.to", "--output", "left"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut held = false;
    // The 61st turn of `main`'s thread is its last with 30, or with fewer if
    // the scheduler takes more turns for the rest of the program; with more,
    // it comes while the program still runs. One run in ten or so gives the
    // other worker the task that waits first, a turn less.
    for turns in (24..=30).rev().cycle().take(210) {
        let notes = dir.join("notes");
        let _ = std::fs::remove_dir_all(&notes);
        std::fs::create_dir_all(&notes).unwrap();
        let stderr = notes.join("stderr");
        let mut child = common::command(dir.join("left"))
            .arg(turns.to_string())
            .env("TONDO_WORKERS", "2")
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", "own 1")
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .env("TONDO_DIAGNOSTICS", "1")
            .env("TONDO_DUMP", "off")
            .stdout(std::process::Stdio::piped())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let note = notes.join("own");
        held = common::until("the hold, or the program's end", || {
            if note.exists() { Some(true) } else { child.try_wait().unwrap().map(|_| false) }
        });
        if held {
            // Time is what is under test: longer than the five seconds that the cleanups
            // have, which leave out what a test holds.
            std::thread::sleep(std::time::Duration::from_secs(6));
            let pid = child.id().to_string();
            let said = common::until("the other worker's sleep, the program ended", || {
                // Ended with nothing said, it would be asked until the time is up.
                if let Some(status) = child.try_wait().unwrap() {
                    let stderr = std::fs::read_to_string(&stderr).unwrap();
                    panic!("the program ended while it was held, {status}: {stderr}");
                }
                let output = common::command(tondo).args(["blocked", &pid]).current_dir(&dir).output().unwrap();
                let said = String::from_utf8_lossy(&output.stdout).into_owned();
                said.contains("1 asleep").then_some(said)
            });
            // Or its thread takes the task itself, and this shows nothing.
            assert!(!said.contains(" in main has waited"), "`main` has not ended: {said}");
            std::fs::remove_file(&note).unwrap();
        }
        let run = common::ended(child, "left");
        let stderr = std::fs::read_to_string(&stderr).unwrap();
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(stderr.contains("main panics") && !stderr.contains("P0020"), "{turns} turns: {stderr}");
        assert_eq!(stdout.trim(), "its cleanup ran", "{turns} turns: {stderr}");
        if held {
            break;
        }
    }
    assert!(held, "no count of turns ended the program with a task in hand");
}

/// A writer held as it lets go of a lock that another task's `updateWhen`
/// waits on (`stalls::Point::Unlock`), while one more comes to `updateWhen`.
/// That one looks at the new value once: the writer wakes those who waited
/// for its change before another task can read it, or the last to come reads
/// it, waits for the next, and is woken by this one. The program goes on at
/// each step only once the test saw the one before.
const UNLOCKED: &str = r#"import std.console
import std.env
import std.fs
import std.sync
import std.time

fn early(cell: sync.Mutex[Int]) {
    cell.updateWhen((value) { value == 2 }, (_) {})
}

fn late(cell: sync.Mutex[Int], looks: Sender[Int]) {
    cell.updateWhen((value) {
        looks.send(value)
        value == 2
    }, (_) {})
}

fn write(cell: sync.Mutex[Int]) {
    cell.set(1)
}

/// Asks each millisecond whether the file `path` is there.
fn until(path: String) {
    for not fs.exists(path) {
        time.sleep(time.milliseconds(1))
    }
}

fn main() {
    let notes = env.args().get(0) ?? ""
    let cell = sync.Mutex(0)
    let (looks, looked) = channel[Int](8)
    let first = spawn early(cell)
    until("{notes}/early")
    let writer = spawn write(cell)
    until("{notes}/held")
    let last = spawn late(cell, looks)
    writer.wait()
    fs.writeText("{notes}/written", "").expect("the note")
    until("{notes}/looked")
    cell.set(2)
    first.wait()
    last.wait()
    console.println("looked at {for value in looked { value }}")
}
"#;

#[test]
fn a_writer_wakes_those_who_wait_for_its_change_before_others_read_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-unlock");
    let _ = std::fs::remove_dir_all(&dir);
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(dir.join("unlock.to"), UNLOCKED).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "unlock.to", "--output", "unlock"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command(dir.join("unlock"))
        .arg(&notes)
        .env("TONDO_CHECK_SCHEDULER", "1")
        .env("TONDO_RT_STALLS_HOLD", "unlock 1")
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    // Until a task in `function` waits for one of `things`, as `tondo
    // blocked` lists it; false once the program ended.
    let mut waits = |function: &str, things: [&str; 2]| {
        common::until(&format!("the wait of {function}"), || {
            if child.try_wait().unwrap().is_some() {
                return Some(false);
            }
            let output = common::command(tondo).args(["blocked", &pid]).current_dir(&dir).output().unwrap();
            let blocked = String::from_utf8_lossy(&output.stdout).into_owned();
            let line = blocked.lines().find(|line| line.contains(&format!(" in {function} has waited ")))?;
            things.iter().any(|thing| line.contains(thing)).then_some(true)
        })
    };
    let change = "a std.sync value to change";
    let held = notes.join("unlock");
    let note = |name: &str| std::fs::write(notes.join(name), "").unwrap();
    if waits("early", [change; 2]) {
        note("early");
        common::until("the hold of the writer", || held.exists().then_some(()));
        note("held");
        // For the lock, which the writer still has, or for the next change.
        if waits("late", ["a std.sync lock", change]) {
            std::fs::remove_file(&held).unwrap();
            // The writer woke whom it wakes before it ended: one that waits
            // for a change after that has looked at this one.
            common::until("the writer's end", || notes.join("written").exists().then_some(()));
            if waits("late", [change; 2]) {
                note("looked");
            }
        }
    }
    let run = common::ended(child, "unlock");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "looked at [1, 2]", "{stderr}");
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
/// file `note` is there, or for 10 s: when it began and when it saw the
/// note, -1 if it did not, in microseconds of the system's clock.
fn hold(began: Sender[Unit], note: String): (Int, Int) {
    let marking = ffi.toCString(note)
    began.send(())
    let start = time.unixTime().microseconds()
    let first = time.now()
    var seen = false
    for not seen and first.elapsed() < time.seconds(10) {
        let turn = time.now()
        for turn.elapsed() < time.milliseconds(1) {}
        seen = unsafe { access(marking, 0) } == 0
    }
    (start, if seen { time.unixTime().microseconds() } else { -1 })
}

fn main() {
    let (began, beginning) = channel[Unit]()
    let held = spawn hold(began, env.args().get(0) ?? \"marking\")
    _ = beginning.receive()
    let slept = time.unixTime().microseconds()
    time.sleep(time.milliseconds(200))
    let woke = time.unixTime().microseconds()
    let (start, saw) = held.wait()
    let added = diagnostics.metrics().find(each => each.name == \"workers.added\").map(each => each.value) ?? -1
    console.println(\"began {start} saw {saw} slept {slept} woke {woke}\")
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
    // outlived the stop adds one, rightly, and the checker judges both. A
    // quarter of a processor holds the program's threads off up to 75 ms at
    // a time, past the stop's 50 ms, and the monitor, woken first, then
    // finds the hold still on: one round in five to one in two there, each
    // on its own, so rounds go on until one refuses, for a minute at most.
    // What each saw is kept for a failure to say, as it shows on a busy
    // machine alone.
    let since = std::time::Instant::now();
    let (mut refused, mut seen, mut round) = (false, Vec::new(), 0);
    while !refused && (round == 0 || since.elapsed() < std::time::Duration::from_secs(60)) {
        round += 1;
        let notes = dir.join(format!("notes-{round}"));
        let _ = std::fs::remove_dir_all(&notes);
        std::fs::create_dir_all(&notes).unwrap();
        let start = std::time::SystemTime::now();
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
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(lines.len() == 2 && lines[0].starts_with("began "), "round {round}: {stdout}{stderr}");
        if notes.join("refused").exists() {
            refused = true;
            assert_eq!(lines[1], "added: 0", "round {round}, where the monitor refused: {stderr}");
        } else {
            assert!(lines[1] == "added: 0" || lines[1] == "added: 1", "round {round}: {stdout}{stderr}");
        }
        seen.push(format!("round {round}: {}", marked_round(start, &notes, lines[0], lines[1], &stderr)));
    }
    assert!(
        refused,
        "in no round of {round}, over {} s, did the monitor, stopped before its mark, find the worker free:\n{}",
        since.elapsed().as_secs(),
        seen.join("\n")
    );
}

/// What a round of `MARKED_FREE` that began at `start` saw, in ms from
/// then: which of the three that make the monitor refuse did not hold,
/// with the times read, the notes the monitor left in `notes` and what
/// the program printed. The program prints `began <µs> saw <µs> slept <µs>
/// woke <µs>` of the system's clock: `main` goes to sleep when the worker
/// runs it, after the hold with one worker, and leaves the worker free.
/// The notes are dated by the file system's clock, which may be a tick
/// behind.
fn marked_round(start: std::time::SystemTime, notes: &Path, times: &str, added: &str, stderr: &str) -> String {
    let base = start.duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i128;
    let at = |word: &str| -> Option<f64> {
        let words: Vec<&str> = times.split_whitespace().collect();
        let micros: i128 = words.iter().position(|each| *each == word).and_then(|i| words.get(i + 1)?.parse().ok())?;
        (micros >= 0).then(|| (micros - base) as f64 / 1000.0)
    };
    let noted = |name: &str| -> Option<f64> {
        let dated = std::fs::metadata(notes.join(name)).and_then(|file| file.modified()).ok()?;
        Some(match dated.duration_since(start) {
            Ok(after) => after.as_secs_f64() * 1000.0,
            Err(before) => -before.duration().as_secs_f64() * 1000.0,
        })
    };
    let (began, saw, slept, woke) = (at("began"), at("saw"), at("slept"), at("woke"));
    let (marking, refusal) = (noted("marking"), noted("refused"));
    let verdict = match (marking, saw, refusal) {
        (_, _, Some(_)) => "all three held: the monitor refused".to_string(),
        (None, _, None) => {
            "did not hold: the monitor's look inside the hold; it never stopped before a mark".to_string()
        }
        (Some(_), None, None) => {
            "did not hold: the monitor's look inside the hold; the hold ended after 10 s without `marking`".to_string()
        }
        // The first stop before a mark lasts 50 ms with this seed.
        (Some(_), Some(saw), None) => match slept.map(|slept| slept - saw) {
            // Main ran before the hold ended, on a worker put beside it.
            Some(after) if after < 0.0 => format!(
                "did not hold: the hold, held off past the stop, saw `marking` {:.1} ms after main went to sleep \
                 on the worker put beside it",
                -after
            ),
            Some(after) if after < 50.0 => format!(
                "did not hold: the idle path inside the stop; main went to sleep {after:.1} ms after the hold saw \
                 `marking`, and the monitor still found the worker held"
            ),
            after => format!(
                "did not hold: the worker free before the stop ends; main went to sleep {} after the hold saw \
                 `marking`, past the stop's 50 ms",
                after.map_or("at no time read".to_string(), |after| format!("{after:.1} ms"))
            ),
        },
    };
    let shown = |time: Option<f64>| time.map_or("none".to_string(), |ms| format!("{ms:.1} ms"));
    format!(
        "{verdict}; the hold began at {}, saw `marking` at {}, main went to sleep at {} and woke at {}; `marking` \
         dated {}, `refused` {}; {added}; stderr: {:?}",
        shown(began),
        shown(saw),
        shown(slept),
        shown(woke),
        shown(marking),
        shown(refusal),
        stderr.trim()
    )
}

/// Two tasks that give way two hundred times each while a timer waits, with
/// a listener made before them (`first`) or after: the poller is there for
/// their picks, or not yet. A worker that looks at the network's events at
/// every sixty-first pick then picks as it would have, so a run given its
/// choices asks the same of the clock either way. The timer is of an hour,
/// cancelled at the end, so that it waits through every pick however slow
/// the machine: one of 50 ms ended among the picks of a loaded one, after
/// which no pick asked the clock.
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
    let sleeper = spawn time.sleep(time.hours(1))
    let before: net.Listener? = if first { net.listen(\"127.0.0.1\", 0)? } else { none }
    let a = spawn turns(200)
    let b = spawn turns(200)
    console.println(\"{a.wait() + b.wait()}\")
    let after: net.Listener? = if first { none } else { net.listen(\"127.0.0.1\", 0)? }
    sleeper.cancel()
    _ = (before, after)
}
";

#[test]
fn a_run_given_its_choices_asks_the_clock_once_a_pick_with_the_poller_there() {
    use std::os::unix::fs::MetadataExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-clock-choices");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("clock.to"), CLOCK_CHOICES).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "clock.to", "--output", "clock"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The choices of the clock a run made: `c <choice> 2`.
    let asked = |listen: &str| {
        let out = dir.join(format!("choices-{listen}.txt"));
        let given = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(&out).unwrap();
        let is = |found: std::fs::Metadata| format!("{}:{}", found.dev(), found.ino());
        let (program, memory) = (dir.join("clock").metadata().unwrap(), given.metadata().unwrap());
        let name = format!("{}:{}:{}", is(program), is(memory), out.display());
        let run = common::command(dir.join("clock"))
            .arg(listen)
            .env("TONDO_RT_ORDER", "0")
            .env("TONDO_RT_ORDER_OUT", name)
            .env("TONDO_DUMP", "off")
            .output()
            .unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "39800\n");
        let choices = std::fs::read_to_string(&out).unwrap();
        choices.lines().filter(|line| line.starts_with("c ")).count()
    };
    let (first, last) = (asked("first"), asked("last"));
    assert!(last > 400, "the clock was asked {last} times");
    assert_eq!(first, last, "with the poller there, the clock was asked {first} times, and {last} without");
}

/// A collection that let go of the only `Join` of a task that runs, held
/// before it gives the task that join (`stalls::Point::Handed`): the task
/// ends meanwhile, or the `within` that the cycle was made in does. The
/// program goes on once it finds the hold's file, and takes it away itself.
const HANDED: &str = r#"import std.console
import std.diagnostics
import std.env
import std.fs
import std.sync
import std.time

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Array[Join[Int]]
}

/// A cycle that alone holds `held`.
fn ring(held: Array[Join[Int]]) {
    let node = Ref(Node { next: sync.Mutex(none), held: held })
    node.value.next.set(node)
}

fn works(gate: Receiver[Int], said: Sender[Int]): Int {
    let got = gate.receive() ?? 0
    said.send(got)
    got
}

/// Makes garbage until a collection holds.
fn untilHeld(note: String) {
    for not fs.exists(note) {
        for _ in 0..200 {
            ring([])
        }
        time.sleep(time.milliseconds(1))
    }
}

fn metric(name: String): Int {
    diagnostics.metrics().find(each => each.name == name).map(each => each.value) ?? 0
}

fn main() {
    let args = env.args()
    let (mode, note, ms) = (args[0], args[1], Int.parse(args[2]) ?? 0)
    let (give, gate) = channel[Int]()
    let (said, heard) = channel[Int]()
    let (_never, idle) = channel[Int]()
    let cut =
        within time.milliseconds(if mode == "within" { ms } else { 3_600_000 }) {
            ring([spawn works(gate, said)])
            untilHeld(note)
            if mode == "within" {
                _ = idle.receive()
            }
        }
    if not fs.exists(note) {
        console.println("no hold")
        give.send(0)
        return
    }
    if mode == "ended" {
        give.send(7)
        console.print("heard {heard.receive() ?? 0}, ")
        for metric("tasks.live") > 1 {
            time.sleep(time.milliseconds(1))
        }
    }
    // The collection that holds ends once it let go of the join.
    let ended = metric("collector.collections")
    _ = fs.remove(note)
    for metric("collector.collections") == ended {
        time.sleep(time.milliseconds(1))
    }
    console.print("collected, cut {cut.isErr()}")
    if mode == "within" {
        give.send(7)
        console.print(", heard {heard.receive() ?? 0}")
    }
    console.println("")
}
"#;

/// The first join a collection lets go of.
const HANDED_HOLD: &str = "handed 1";

#[test]
fn a_task_ends_or_its_within_does_as_a_collection_gives_it_its_join() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-handed");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("handed.to"), HANDED).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "handed.to", "--output", "handed"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for (mode, expected) in [("ended", "heard 7, collected, cut false"), ("within", "collected, cut true, heard 7")] {
        // The collection must hold before the deadline comes: a margin a slow
        // machine may miss, as its round then says, and the next gives more.
        let mut said = String::new();
        for ms in [400, 1600, 6400, 25600] {
            let notes = dir.join(format!("notes-{mode}-{ms}"));
            std::fs::create_dir_all(&notes).unwrap();
            let child = common::command(dir.join("handed"))
                .args([mode, notes.join("handed").to_str().unwrap(), &ms.to_string()])
                .env("TONDO_CHECK_SCHEDULER", "1")
                .env("TONDO_RT_CHECK_LEAKS", "1")
                .env("TONDO_RT_STALLS_HOLD", HANDED_HOLD)
                .env("TONDO_RT_STALLS_NOTE", &notes)
                .env("TONDO_DUMP", "off")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let run = common::ended(child, mode);
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(run.status.success(), "{mode}, {ms} ms: {stderr}");
            said = String::from_utf8_lossy(&run.stdout).trim().to_string();
            if said != "no hold" {
                break;
            }
        }
        assert_eq!(said, expected, "{mode}");
    }
}

/// A panic that only a dead cycle's `Join` holds, or held, which a collection
/// tells, or the task that took its join from one, as `main` ends.
const NOBODYS: &str = r#"import std.console
import std.diagnostics
import std.env
import std.sync
import std.time

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Array[Join[Int]]
}

/// A cycle that alone holds `held`.
fn ring(held: Array[Join[Int]]): WeakRef[Node] {
    let node = Ref(Node { next: sync.Mutex(none), held: held })
    node.value.next.set(node)
    WeakRef(node)
}

fn collections(): Int {
    diagnostics.metrics().find(each => each.name == "collector.collections").map(each => each.value) ?? 0
}

/// Makes garbage until a collection finds the cycle.
fn found(kept: WeakRef[Node]) {
    for kept.get().isSome() {
        for _ in 0..500 {
            _ = ring([])
        }
        time.sleep(time.nanoseconds(1))
    }
}

/// Belongs to the `recover` it was started in, and panics once that ended.
fn bad(gate: Receiver[Int], ends: Sender[Int]): Int {
    defer {
        ends.send(1)
    }
    _ = gate.receive()
    panic("nobody waits for this")
}

fn main() {
    let (give, gate) = channel[Int]()
    let (ends, ended) = channel[Int]()
    let kept = recover { ring([spawn bad(gate, ends)]) } ?? ring([])
    if env.args()[0] == "task" {
        found(kept)
        let last = collections()
        for collections() == last {
            _ = ring([])
        }
        give.send(1)
        _ = ended.receive()
    } else {
        give.send(1)
        _ = ended.receive()
        found(kept)
    }
    // Room for whoever has the panic to begin to tell it, which nothing says
    // it did: the program ends the same without it.
    time.sleep(time.milliseconds(20))
    console.println("main ends")
    // As no worker is at rest to do it: one tells the panic.
    _ = console.flush()
}
"#;

#[test]
fn a_panic_nobody_can_wait_for_ends_the_program_however_long_it_takes_to_tell() {
    use std::io::{BufRead, Read, Write};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-nobodys");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nobodys.to"), NOBODYS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "nobodys.to", "--output", "nobodys"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for teller in ["task", "collection"] {
        // Its error output is a full pipe, which nobody reads yet.
        let (mut said, mut full) = std::io::pipe().unwrap();
        let blocks = |fd: i32, blocks: bool| {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            let flags = if blocks { flags & !libc::O_NONBLOCK } else { flags | libc::O_NONBLOCK };
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
        };
        let fd = std::os::fd::AsRawFd::as_raw_fd(&full);
        blocks(fd, false);
        for size in [4096, 1] {
            while full.write(&vec![b'.'; size]).is_ok() {}
        }
        blocks(fd, true);
        let mut child = common::Started::new(
            common::command(dir.join("nobodys"))
                .arg(teller)
                .env("TONDO_DUMP", "off")
                .stdout(std::process::Stdio::piped())
                .stderr(full)
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "main ends\n", "{teller}");
        // Time is what is under test: nothing ends the program meanwhile.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(child.try_wait().unwrap(), None, "{teller}: the program ended with its panic untold");
        let reading = std::thread::spawn(move || {
            let mut text = Vec::new();
            said.read_to_end(&mut text).unwrap();
            String::from_utf8_lossy(&text).trim_start_matches('.').to_string()
        });
        let status = common::ended(child.take(), teller).status;
        let said = reading.join().unwrap();
        assert_eq!(status.code(), Some(101), "{teller}: {said}");
        assert!(said.contains("explicit-panic: nobody waits for this"), "{teller}: {said}");
    }
}

/// A task ends with a panic, and while its cleanup runs another panic comes: an
/// ordinary one, or one that only a dead cycle's `Join` held, which that cleanup
/// may have a collection find itself.
const TWO_PANICS: &str = r#"import std.console
import std.diagnostics
import std.env
import std.sync
import std.time

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Array[Join[Int]]
}

/// A cycle that alone holds `held`.
fn ring(held: Array[Join[Int]]): WeakRef[Node] {
    let node = Ref(Node { next: sync.Mutex(none), held: held })
    node.value.next.set(node)
    WeakRef(node)
}

fn collections(): Int {
    diagnostics.metrics().find(each => each.name == "collector.collections").map(each => each.value) ??
        0
}

fn garbage() {
    for _ in 0..500 {
        _ = ring([])
    }
    time.sleep(time.nanoseconds(1))
}

/// Makes garbage until a collection has let go of what `kept` held: a
/// `WeakRef` gives none from when one finds the cycle, before it does, so
/// another has to end.
fn collected(kept: WeakRef[Node]) {
    for kept.get().isSome() {
        garbage()
    }
    let ended = collections()
    for collections() == ended {
        garbage()
    }
}

/// Belongs to the `recover` it was started in, and panics once that ended.
fn bad(gate: Receiver[Int]): Int {
    _ = gate.receive()
    panic("nobody waits for this")
}

/// Has a collection find a panic that nobody can wait for.
fn nobodys() {
    let (give, gate) = channel[Int]()
    let kept = recover { ring([spawn bad(gate)]) }
    give.send(1)
    match kept {
        ok(found) => collected(found)
        err(_) => console.println("recovered")
    }
}

/// Says that the program cancels its tasks, as it is one of them, and the last
/// that started: those before were cancelled already.
fn tells(ready: Sender[Int], ends: Sender[Int]) {
    defer {
        ends.send(1)
    }
    ready.send(1)
    time.sleep(time.minutes(10))
}

fn second(go: Receiver[Int], ordinary: Bool) {
    _ = go.receive()
    if ordinary {
        panic("an ordinary one")
    }
    nobodys()
}

/// Panics, and its cleanup waits until the second panic has the program cancel
/// its tasks, which would have cancelled this one before. The cleanup may have
/// that panic found itself.
fn first(go: Sender[Int], start: Receiver[Int], ended: Receiver[Int], finds: Bool) {
    _ = start.receive()
    defer {
        if finds { nobodys() } else { go.send(1) }
        _ = ended.receive()
        // A wait, where a cancel that came before lands.
        time.sleep(time.milliseconds(1))
        console.println("saved")
    }
    panic("the first")
}

fn main() {
    let args = env.args()
    let (go, gone) = channel[Int](1)
    let (start, starts) = channel[Int](1)
    let (ready, started) = channel[Int](1)
    let (ends, ended) = channel[Int](1)
    if args[0] == "detached" {
        spawn detached first(go, starts, ended, false)
        spawn detached second(gone, args[1] == "ordinary")
        spawn detached tells(ready, ends)
        _ = started.receive()
        start.send(1)
        time.sleep(time.minutes(10))
    } else {
        spawn detached second(gone, args[1] == "ordinary")
        spawn detached tells(ready, ends)
        _ = started.receive()
        start.send(1)
        first(go, starts, ended, args[1] == "found")
    }
}
"#;

/// Neither cancels the first task, whose cleanup goes on (language 11.11), with
/// any number of workers and in an order.
#[test]
fn a_second_panic_leaves_the_cleanup_of_the_first() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-two-panics");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("two.to"), TWO_PANICS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo).args(["build", "two.to", "--output", "two"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ways = ["1", "2", "4"].map(|workers| ("TONDO_WORKERS", workers.to_string()));
    let ways: Vec<_> =
        ways.into_iter().chain((1..=12).map(|seed| ("TONDO_RT_SCHEDULE", format!("{seed:x}")))).collect();
    let mut lost = Vec::new();
    for (whose, which) in [
        ("main", "ordinary"),
        ("detached", "ordinary"),
        ("main", "nobodys"),
        ("detached", "nobodys"),
        ("main", "found"),
    ] {
        let told = if which == "ordinary" { "an ordinary one" } else { "nobody waits for this" };
        for (name, value) in &ways {
            let run = common::ended(
                common::command(dir.join("two"))
                    .args([whose, which])
                    .env(name, value)
                    .env("TONDO_DUMP", "off")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
                which,
            );
            let said = String::from_utf8_lossy(&run.stderr);
            assert_eq!(run.status.code(), Some(101), "{whose} {which} {name}={value}: {said}");
            assert!(said.contains("the first") && said.contains(told), "{whose} {which} {name}={value}: {said}");
            if run.stdout != b"saved\n" {
                lost.push(format!("{whose} {which} {name}={value}"));
            }
        }
    }
    assert!(lost.is_empty(), "{} runs lost what the cleanup saves: {lost:#?}", lost.len());
}

/// A task that panicked reports it, for as long as the test does not read it,
/// and meanwhile the end of another's panic cancels the tasks.
const REPORT_UNDER_WAY: &str = r#"import std.console
import std.env
import std.time

/// Belongs to the `recover` it was started in, and panics once that ended.
fn bad(gate: Receiver[Int], said: String): Int {
    _ = gate.receive()
    panic(said)
}

/// Panics, itself or with what a task it waits for panicked with. The report
/// is longer than a pipe holds, and so lasts until the test reads it.
fn held(go: Receiver[Int], saved: Sender[Int], own: Bool) {
    let said = "the held one, ".repeat(100000)
    let (give, gate) = channel[Int](1)
    let jobs = if own { [] } else { recover { [spawn bad(gate, said)] } ?? [] }
    _ = go.receive()
    // Last: the program has the time that `tells` holds until then.
    defer {
        saved.send(1)
    }
    defer {
        // A wait, where a cancel that came before lands.
        time.sleep(time.milliseconds(1))
        console.println("saved")
    }
    if own {
        panic(said)
    }
    give.send(1)
    _ = jobs.wait()
}

/// Says that the program cancels its tasks, as it is one of them, and the last
/// that started, and leaves it the time that the others take.
fn tells(ready: Sender[Int], saved: Receiver[Int]) {
    defer {
        _ =
            within time.minutes(5) {
                console.println("cancelled")
                _ = console.flush()
                _ = saved.receive()
            }
    }
    ready.send(1)
    time.sleep(time.minutes(10))
}

/// Panics first, and cancels the others once the test says so.
fn main() {
    let (go, gone) = channel[Int](1)
    let (ready, started) = channel[Int](1)
    let (saved, all) = channel[Int](1)
    spawn detached held(gone, saved, env.args()[0] == "own")
    spawn detached tells(ready, all)
    _ = started.receive()
    defer {
        go.send(1)
        _ = within time.minutes(5) { console.readLine() }
    }
    panic("the one that ends the program")
}
"#;

/// The task ends with its panic from before the report, not from after it: the
/// other's does not cancel it, and its cleanup goes on (language 11.11).
#[test]
fn a_panic_while_another_is_reported_leaves_its_cleanup() {
    use std::io::{BufRead, Read, Write};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-report-under-way");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("held.to"), REPORT_UNDER_WAY).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "held.to", "--output", "held"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut lost = Vec::new();
    for whose in ["own", "waited"] {
        for workers in ["2", "4"] {
            let mut child = common::Started::new(
                common::command(dir.join("held"))
                    .arg(whose)
                    .env("TONDO_WORKERS", workers)
                    .env("TONDO_DUMP", "off")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let mut errors = child.stderr.take().unwrap();
            let mut told = Vec::new();
            while !String::from_utf8_lossy(&told).contains("the held one") {
                let mut some = [0; 4096];
                let read = errors.read(&mut some).unwrap();
                assert!(read > 0, "{whose} {workers}: {}", String::from_utf8_lossy(&told));
                told.extend_from_slice(&some[..read]);
            }
            child.stdin.take().unwrap().write_all(b"go\n").unwrap();
            let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
            let mut said = String::new();
            output.read_line(&mut said).unwrap();
            assert_eq!(said, "cancelled\n", "{whose} {workers}");
            // The report goes on, and then the cleanup.
            errors.read_to_end(&mut told).unwrap();
            output.read_to_string(&mut said).unwrap();
            assert_eq!(common::ended(child.take(), whose).status.code(), Some(101), "{whose} {workers}");
            if said != "cancelled\nsaved\n" {
                lost.push(format!("{whose} {workers}"));
            }
        }
    }
    assert!(lost.is_empty(), "{} runs lost what the cleanup saves: {lost:#?}", lost.len());
}

/// A detached task gives a file whose last bytes the system does not take yet,
/// alone or before the `Join` of a task that panicked.
const GIVES: &str = r#"import std.console
import std.env
import std.fs

/// Belongs to the `recover` it was started in, and panics once that ended.
fn bad(gate: Receiver[Int], ends: Sender[Int]): Int {
    defer {
        ends.send(1)
    }
    _ = gate.receive()
    panic("nobody waits for this")
}

fn opened(path: String): fs.File ! fs.FsError {
    var log = fs.open(path, fs.OpenMode.Write)?
    log.write("whole")?
    log
}

/// Calls nothing that may wait, so that no cancel is seen in it: one would have
/// it let go of both before it ends.
fn gives(log: fs.File ! fs.FsError, jobs: Array[Join[Int]]): (fs.File ! fs.FsError, Array[Join[Int]]) {
    (log, jobs)
}

fn main() {
    let args = env.args()
    let (give, gate) = channel[Int]()
    let (ends, ended) = channel[Int]()
    let jobs = if args[1] == "panic" { recover { [spawn bad(gate, ends)] } ?? [] } else { [] }
    if args[1] == "panic" {
        give.send(1)
        _ = ended.receive()
    }
    _ = spawn detached gives(opened(args[0]), jobs)
    console.println("main ends")
    _ = console.flush()
}
"#;

/// The program of `GIVES`, in a directory of its own, and a full pipe with a
/// name, its reader and its writer: the file it opens, which nobody reads yet.
fn gives(mode: &str) -> (common::Started, std::fs::File, std::fs::File) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("scheduler-gives-{mode}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("gives.to"), GIVES).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "gives.to", "--output", "gives"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let path = dir.join("file");
    let (read, full) = full_fifo(&path);
    let child = common::command(dir.join("gives"))
        .args([path.to_str().unwrap(), mode])
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    (common::Started::new(child), read, full)
}

/// A FIFO made at `path`, full: its end to read and one to write.
fn full_fifo(path: &Path) -> (std::fs::File, std::fs::File) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let open = |write: bool| {
        let mut options = std::fs::OpenOptions::new();
        options.read(!write).write(write).custom_flags(libc::O_NONBLOCK).open(path).unwrap()
    };
    let (read, mut full) = (open(false), open(true));
    for size in [4096, 1] {
        while full.write(&vec![b'.'; size]).is_ok() {}
    }
    (read, full)
}

/// What `read` gives, which a thread of its own waits for; the cap only bounds
/// a hang, whose program ends as the test does.
fn capped<T: Send + 'static>(what: &str, read: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, given) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(read()));
    given.recv_timeout(common::CAP).unwrap_or_else(|why| panic!("{what} never came: {why}"))
}

/// All that the pipe of `gives` was given, once nobody writes to it any more.
fn written(mut read: std::fs::File, full: std::fs::File) -> String {
    use std::io::Read;
    drop(full);
    let fd = std::os::fd::AsRawFd::as_raw_fd(&read);
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) }, 0);
    capped("the end of the file", move || {
        let mut text = String::new();
        read.read_to_string(&mut text).unwrap();
        text
    })
}

#[test]
fn main_waits_for_the_file_a_detached_task_gives() {
    use std::io::BufRead;
    let (mut child, read, full) = gives("file");
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let line = capped("the end of `main`", move || {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        line
    });
    assert_eq!(line, "main ends\n");
    // Time is what is under test: nothing ends the program meanwhile.
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(child.try_wait().unwrap(), None, "the program ended with a file half written");
    assert_eq!(written(read, full).trim_start_matches('.'), "whole");
    let run = common::ended(child.take(), "file");
    assert!(run.status.success(), "{:?}: {}", run.status, String::from_utf8_lossy(&run.stderr));
}

/// Leaves a file with text not written yet to a dead cycle: by itself; as a
/// collection has just found the cycle, and another thread closes it; as what a
/// task gave that ended before `main`; beside a writer of gzip over a pipe that
/// nobody reads, whose close never ends; before or after a second file, a full
/// FIFO; and under a reader and a writer of gzip. `unpack` writes what a file of gzip holds.
const LEAVES: &str = r#"import std.console
import std.env
import std.fs
import std.gzip
import std.io
import std.sync

type Node = {
    next: sync.Mutex[Ref[Node]?]
    file: fs.File?
    writer: io.Writer?
    reader: io.Reader?
    held: Array[Join[fs.File ! fs.FsError]]
}

/// Lives as long as the program.
context Kept = {
    readers: sync.Mutex[Array[io.Reader]] = sync.Mutex([])
}

fn ring(
    file: fs.File? = none,
    writer: io.Writer? = none,
    reader: io.Reader? = none,
    held: Array[Join[fs.File ! fs.FsError]] = [],
): WeakRef[Node] {
    let node = Ref(
        Node { next: sync.Mutex(none), file: file, writer: writer, reader: reader, held: held },
    )
    node.value.next.set(node)
    WeakRef(node)
}

fn opened(path: String): fs.File ! fs.FsError {
    var log = fs.open(path, fs.OpenMode.Write)?
    log.write("whole")?
    log
}

fn gives(path: String, given: Sender[Int]): fs.File ! fs.FsError {
    defer {
        given.send(1)
    }
    opened(path)
}

fn main(): !fs.FsError {
    let args = env.args()
    let path = args[1]
    match args[0] {
        "alone" => _ = ring(file: opened(path)?)
        "found" => {
            let kept = ring(file: opened(path)?)
            for kept.get().isSome() {
                for _ in 0..200 {
                    _ = ring()
                }
            }
        }
        "given" => {
            let (given, gave) = channel[Int](1)
            _ = ring(held: [spawn gives(path, given)])
            _ = gave.receive()
        }
        "beside" => {
            let (to, from) = io.pipe(capacity: 12)
            Kept.readers.update(all => all.push(from))
            let stuck = gzip.writer(to)
            _ = stuck.write("nobody reads it")
            _ = ring(writer: stuck)
            _ = ring(file: opened(path)?)
        }
        "first" => {
            _ = ring(file: opened(args[2])?)
            _ = ring(file: opened(path)?)
        }
        "last" => {
            _ = ring(file: opened(path)?)
            _ = ring(file: opened(args[2])?)
        }
        "read" => {
            fs.writeText(path, "")?
            var log = fs.open(path, fs.OpenMode.ReadWrite)?
            log.write("whole")?
            _ = ring(reader: gzip.reader(log.reader()))
        }
        "packed" => {
            let file = fs.open(path, fs.OpenMode.Write)?
            let packed = gzip.writer(io.multiWriter(file.writer(), io.discard()))
            _ = packed.write("whole")
            _ = ring(writer: packed)
        }
        _ => match gzip.decompress(fs.readBytes(path)?) {
            ok(data) => console.print(String.fromBytes(data) ?? "not text")
            err(error) => console.print("{error}")
        }
    }
}
"#;

/// What a program wrote to a file is in it once the program ended, though only a
/// dead cycle holds the file and whether or not a collection came.
#[test]
fn a_file_in_a_dead_cycle_is_whole_once_the_program_ends() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-leaves");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("leaves.to"), LEAVES).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "leaves.to", "--output", "leaves"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let path = dir.join("file");
    let run = |way: &str, name: &str, value: &str| {
        let _ = std::fs::remove_file(&path);
        let mut command = common::command(dir.join("leaves"));
        command.args([way, path.to_str().unwrap()]).env(name, value);
        let child = command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        let run = common::ended(child, way);
        assert!(run.status.success(), "{way}: {:?}: {}", run.status, String::from_utf8_lossy(&run.stderr));
        std::fs::read(&path).unwrap()
    };
    // More of what another thread closes, which was whole now and then.
    for (way, times) in [("alone", 1), ("given", 1), ("beside", 1), ("read", 1), ("found", 20)] {
        for (name, value) in [("TONDO_WORKERS", "4"), ("TONDO_WORKERS", "1"), ("TONDO_RT_SCHEDULE", "0")] {
            for _ in 0..times {
                assert_eq!(String::from_utf8(run(way, name, value)).unwrap(), "whole", "{way}, {name}={value}");
            }
        }
    }
    // The file is whole while the full FIFO, closed before it or after, holds
    // the end of the program, which comes once the FIFO is read.
    let fifo = dir.join("fifo");
    let seeds: Vec<String> = (0..=20).map(|seed| seed.to_string()).collect();
    for way in ["first", "last"] {
        let orders = seeds.iter().map(|seed| ("TONDO_RT_SCHEDULE", seed.as_str()));
        for (name, value) in [("TONDO_WORKERS", "4"), ("TONDO_WORKERS", "1")].into_iter().chain(orders) {
            let _ = (std::fs::remove_file(&path), std::fs::remove_file(&fifo));
            let (read, full) = full_fifo(&fifo);
            let mut command = common::command(dir.join("leaves"));
            command.args([way, path.to_str().unwrap(), fifo.to_str().unwrap()]).env(name, value);
            let mut child = common::Started::new(command.spawn().unwrap());
            common::until("the file beside a full FIFO", || (std::fs::read(&path).ok()? == b"whole").then_some(()));
            assert_eq!(child.try_wait().unwrap(), None, "{way}, {name}={value}: ended with the FIFO full");
            // A blocking read on macOS has waited for EOF even after the
            // child exited and all its bytes arrived. Keep the FIFO nonblocking
            // and check again when it is only temporarily empty.
            use std::io::Read;
            drop(full);
            let mut read = read;
            let mut bytes = Vec::new();
            let progress = std::cell::Cell::new((0, 0, None));
            let pid = child.id();
            common::until_showing(
                &format!("{way}, {name}={value}: EOF on the FIFO of pid {pid}"),
                || match read.read_to_end(&mut bytes) {
                    Ok(_) => Some(()),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let data = bytes.iter().skip_while(|&&b| b == b'.').count();
                        progress.set((bytes.len(), data, child.try_wait().unwrap()));
                        None
                    }
                    Err(e) => panic!("{way}, {name}={value}: cannot read FIFO: {e}"),
                },
                || {
                    let (total, data, status) = progress.get();
                    let state = status.map_or_else(|| "running".to_string(), |s| s.to_string());
                    format!("{state}, {total} bytes ({data} after padding)")
                },
            );
            assert_eq!(std::str::from_utf8(&bytes).unwrap().trim_start_matches('.'), "whole", "{way}, {name}={value}");
            assert!(common::ended(child.take(), way).status.success(), "{way}, {name}={value}");
        }
    }
    run("packed", "TONDO_WORKERS", "4");
    let read = common::command(dir.join("leaves")).args(["unpack", path.to_str().unwrap()]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&read.stdout), "whole", "{}", String::from_utf8_lossy(&read.stderr));
}

/// Ends with files that hold text not written yet, by `process.exit` or by a
/// deadlock: one of `main`'s; one that another task holds as it waits; one that a
/// dead cycle does; from a `defer`; behind two FIFOs, full, that nobody reads; and
/// as other tasks open, write, close and let go of files of their own; and, once
/// told, as a task writes one out, or waits for the lock of one.
const EXITS: &str = r#"import std.console
import std.env
import std.fs
import std.process
import std.sync

type Node = {
    next: sync.Mutex[Ref[Node]?]
    file: fs.File
}

fn opened(path: String, text: String = "whole"): fs.File ! fs.FsError {
    var log = fs.open(path, fs.OpenMode.Write)?
    log.write(text)?
    log
}

fn holds(path: String, held: Sender[Int], never: Receiver[Int]): !fs.FsError {
    let log = opened(path)?
    held.send(1)
    _ = never.receive()
    log.close()?
}

fn churns(path: String, held: Sender[Int]): !fs.FsError {
    for turn in 0..1_000_000_000 {
        let log = opened("{path}-{turn % 7}")?
        if turn % 2 == 0 {
            log.close()?
        }
        if turn == 10 {
            held.send(1)
        }
    }
}

fn leaves(path: String): !fs.FsError {
    let _log = opened(path)?
    defer {
        process.exit(3)
    }
}

/// More than a file gathers, which its task writes out.
fn gathers(path: String): !fs.FsError {
    let log = opened(path, "whole ".repeat(12_000))?
    log.close()?
}

fn locks(path: String): !fs.FsError {
    var log = opened(path)?
    log.lock()?
    log.close()?
}

/// Ends the program once told to, and says that it does.
fn leavesTold() {
    _ = console.readLine()
    console.eprintln("leaves")
    process.exit(3)
}

fn main(): !fs.FsError {
    let args = env.args()
    let path = args[1]
    let (hold, held) = channel[Int](8)
    let (keep, never) = channel[Int]()
    match args[0] {
        "task" => {
            let _job = spawn holds(path, hold.copy(), never)
            _ = held.receive()
            process.exit(3)
        }
        "cycle" => {
            let node = Ref(Node { next: sync.Mutex(none), file: opened(path)? })
            node.value.next.set(node)
        }
        "plain" => {
            let _log = opened(path)?
            process.exit(3)
        }
        "defer" => leaves(path)?
        "churn" => {
            let _jobs = [1, 2, 3, 4].map(i => spawn churns("{path}-{i}", hold.copy()))
            for _ in 0..4 {
                _ = held.receive()
            }
            let _log = opened(path)?
            process.exit(3)
        }
        "disk" => {
            let _job = spawn gathers(path)
            leavesTold()
        }
        "lock" => {
            let _job = spawn locks(path)
            let _log = opened("{path}-other")?
            leavesTold()
        }
        "deadlock" => {
            let log = opened(path)?
            let job = spawn holds("{path}-other", hold.copy(), never)
            job.wait()?
            keep.send(1)
            log.close()?
        }
        _ => {
            var before: Array[fs.File] = []
            for i in 2..args.length() {
                before.push(opened(args[i], "text ".repeat(12_000))?)
            }
            let _log = opened(path)?
            process.exit(3)
        }
    }
    process.exit(3)
}
"#;

/// The path of the end that programs write to.
fn terminal_path(terminal: &std::os::fd::OwnedFd) -> std::path::PathBuf {
    let mut name = [0; 128];
    let fd = std::os::fd::AsRawFd::as_raw_fd(terminal);
    assert_eq!(unsafe { libc::ttyname_r(fd, name.as_mut_ptr(), name.len()) }, 0);
    unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap().into()
}

/// Builds `EXITS` in `dir`, new and empty.
fn exits_built(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("exits.to"), EXITS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "exits.to", "--output", "exits"]).current_dir(dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
}

/// What a `write` took is in the file once `process.exit` or a deadlock ended the
/// program, whoever holds the file, and the status is the one asked for.
#[test]
fn the_open_files_are_written_as_the_program_leaves() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-exits");
    exits_built(&dir);
    let (path, fifos) = (dir.join("file"), [dir.join("fifo"), dir.join("other")]);
    let started = |way: &str, name: &str, value: &str, before: &[std::path::PathBuf]| {
        let mut command = common::command(dir.join("exits"));
        command.arg(way).arg(&path).args(before).env(name, value).env("TONDO_DUMP", "off");
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        command.spawn().unwrap()
    };
    let modes = [("TONDO_WORKERS", "4"), ("TONDO_WORKERS", "1"), ("TONDO_RT_SCHEDULE", "0")];
    for (name, value) in modes {
        for (way, status) in [("plain", 3), ("task", 3), ("cycle", 3), ("defer", 3), ("deadlock", 101)] {
            let _ = std::fs::remove_file(&path);
            let run = common::ended(started(way, name, value, &[]), way);
            let told = String::from_utf8_lossy(&run.stderr).into_owned();
            assert_eq!(run.status.code(), Some(status), "{way}, {name}={value}: {told}");
            assert_eq!(std::fs::read(&path).unwrap(), b"whole", "{way}, {name}={value}: {told}");
        }
        // Behind what nobody reads, whose text is lost.
        let _ = std::fs::remove_file(&path);
        let full = fifos.each_ref().map(|fifo| {
            let _ = std::fs::remove_file(fifo);
            full_fifo(fifo)
        });
        let run = common::ended(started("fifos", name, value, &fifos), "fifos");
        assert_eq!(run.status.code(), Some(3), "{name}={value}: {}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(std::fs::read(&path).unwrap(), b"whole", "{name}={value}");
        drop(full);
        // Nor a terminal, which says that it has room and not how much.
        let _ = std::fs::remove_file(&path);
        let (_unread, terminal) = common::pseudo_terminal();
        let run = common::ended(started("fifos", name, value, &[terminal_path(&terminal)]), "fifos");
        assert_eq!(run.status.code(), Some(3), "{name}={value}: {}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(std::fs::read(&path).unwrap(), b"whole", "{name}={value}");
        // Whoever reads has it all.
        let _ = std::fs::remove_file(&fifos[0]);
        let name_of = std::ffi::CString::new(fifos[0].to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name_of.as_ptr(), 0o600) }, 0);
        let run = started("fifos", name, value, &fifos[..1]);
        let from = fifos[0].clone();
        let text = capped("the end of the FIFO", move || std::fs::read(from).unwrap());
        assert_eq!(String::from_utf8(text).unwrap(), "text ".repeat(12_000), "{name}={value}");
        assert_eq!(common::ended(run, "fifos").status.code(), Some(3), "{name}={value}");
    }
    for _ in 0..10 {
        let _ = std::fs::remove_file(&path);
        let run = common::ended(started("churn", "TONDO_WORKERS", "4", &[]), "churn");
        assert_eq!(run.status.code(), Some(3), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
    }
}

/// `exits` started `way`, with its input to say when it leaves.
fn exits_told(dir: &Path, way: &str, envs: &[(&str, &std::ffi::OsStr)]) -> std::process::Child {
    let mut command = common::command(dir.join("exits"));
    command.arg(way).arg(dir.join("file")).envs(envs.iter().copied()).env("TONDO_DUMP", "off");
    command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::piped()).spawn().unwrap()
}

/// Tells it to leave, and waits until it says that it does.
fn leaves(run: &mut std::process::Child) {
    use std::io::BufRead;
    drop(run.stdin.take());
    let mut said = String::new();
    std::io::BufReader::new(run.stderr.as_mut().unwrap()).read_line(&mut said).unwrap();
    assert_eq!(said, "leaves\n");
}

/// A disk has the time that it takes, whoever writes to it: the program that ends
/// waits for a task that is writing its file out.
#[test]
fn the_end_waits_for_a_file_that_a_task_is_writing_to_a_disk() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-exits-disk");
    exits_built(&dir);
    let notes = dir.join("notes");
    std::fs::create_dir(&notes).unwrap();
    let held = notes.join("write");
    let envs = [
        ("TONDO_CHECK_SCHEDULER", "1".as_ref()),
        ("TONDO_RT_STALLS_HOLD", "write 1".as_ref()),
        ("TONDO_RT_STALLS_NOTE", notes.as_os_str()),
    ];
    let mut run = exits_told(&dir, "disk", &envs);
    common::until("the write", || held.exists().then_some(()));
    leaves(&mut run);
    // Time is what is under test: longer than what nobody takes has.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(run.try_wait().unwrap().is_none(), "it left a file half written");
    std::fs::remove_file(&held).unwrap();
    let run = common::ended(run, "exits");
    assert_eq!(run.status.code(), Some(3), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(std::fs::read_to_string(dir.join("file")).unwrap(), "whole ".repeat(12_000));
}

/// A recorded program writes its files too, behind a FIFO that nobody reads, and a
/// replay of it ends the same and writes none.
#[test]
fn a_recorded_end_writes_the_open_files_and_its_replay_none() {
    use std::io::Write;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-exits-recorded");
    exits_built(&dir);
    let (path, fifo) = (dir.join("file"), dir.join("fifo"));
    let full = full_fifo(&fifo);
    let tondo = |args: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(args).current_dir(&dir).env("TONDO_DUMP", "off").stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    };
    let args = ["run", "--record", "rec", "exits.to", "--", "fifos", path.to_str().unwrap(), fifo.to_str().unwrap()];
    let run = common::ended(tondo(&args), "the recorded run");
    assert_eq!(run.status.code(), Some(3), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(std::fs::read(&path).unwrap(), b"whole");
    drop(full);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&fifo).unwrap();
    let mut replay = tondo(&["debug", "--replay", "rec"]);
    replay.stdin.take().unwrap().write_all(b"continue\nquit\n").unwrap();
    let replay = common::ended(replay, "the replay");
    let told = String::from_utf8_lossy(&replay.stdout).into_owned();
    assert_eq!(replay.status.code(), Some(3), "{told}{}", String::from_utf8_lossy(&replay.stderr));
    assert!(told.contains("the program ended"), "{told}");
    assert!(!path.exists(), "the replay wrote the file again: {told}");
}

/// A task that waits for the lock of a file, which another process has, holds that
/// file and not the end of the program, nor what the other files hold.
#[test]
fn the_end_does_not_wait_for_the_lock_of_a_file() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-exits-lock");
    exits_built(&dir);
    let locked = std::fs::File::create(dir.join("file")).unwrap();
    locked.lock().unwrap();
    let mut run = exits_told(&dir, "lock", &[]);
    #[cfg(target_os = "linux")]
    common::until("the wait for the lock", || {
        let locks = std::fs::read_to_string("/proc/locks").unwrap();
        let of = format!(" {} ", run.id());
        locks.lines().any(|lock| lock.contains("->") && lock.contains(&of)).then_some(())
    });
    leaves(&mut run);
    let run = common::ended(run, "exits");
    assert_eq!(run.status.code(), Some(3), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(std::fs::read(dir.join("file-other")).unwrap(), b"whole");
    drop(locked);
}

/// Ends by a panic whose cleanups do not fit in the time they have: one that
/// waits, one that computes and one that prints, each of which leaves a file once
/// it is past that time; by `process.exit`, with its output compressed into a pipe
/// that nobody reads, held by another task or by none, or with its errors there;
/// with a child that reads the output; with one that another task starts; and with
/// tasks that tell of a child that does not end well, or that does not start.
const ENDS: &str = r#"import std.console
import std.env
import std.fs
import std.gzip
import std.io
import std.process
import std.time

/// Once past the time there is, leaves `directory/how`.
fn goesOn(how: String, directory: String, started: Sender[Unit]) {
    defer {
        let since = time.now()
        for since.elapsed() < time.milliseconds(6_500) {
            match how {
                "waits" => time.sleep(time.milliseconds(5))
                "prints" => console.println("still here")
                _ => {}
            }
        }
        _ = fs.writeText("{directory}/{how}", "went on")
    }
    started.send(())
    time.sleep(time.hours(1))
}

fn flushes(output: Bool) {
    let stream = if output { console.stdout() } else { console.stderr() }
    _ = stream.flush()
}

/// Waits for a child, or starts one after another, and tells what goes wrong.
fn tells(how: String, started: Sender[Unit]) {
    started.send(())
    for how == "starts" {
        match process.command("true").start() {
            ok(child) => _ = child.wait()
            err(error) => panic("none started: {error}")
        }
    }
    match process.command("sleep", "3600").stderr(process.Output.Null).start() {
        ok(child) => {
            started.send(())
            let code = match child.wait() {
                ok(status) => status.code
                err(_) => -1
            }
            if how == "panics" {
                panic("the child ended with {code}")
            }
            console.eprintln("the child ended with {code}")
        }
        err(error) => panic("none started: {error}")
    }
}

fn startsOne() {
    _ = process.command("sleep", "3600").stderr(process.Output.Null).start()
}

fn main(): !(process.ProcessError | io.IoError) {
    let (hold, held) = channel[Unit](8)
    match env.args()[0] {
        "panic" => {
            let _jobs = ["waits", "computes", "prints"].map(
                how => spawn goesOn(how, env.args()[1], hold.copy()),
            )
            for _ in 0..3 {
                _ = held.receive()
            }
            panic("with cleanups that take too long")
        }
        "child" => {
            let child =
                process
                    .command("cat")
                    .stdin(process.Input.Pipe)
                    .stdout(process.Output.Null)
                    .start()?
            console.setOutput(child.stdin())
            // More than a pipe holds.
            for _ in 0..40 {
                console.println("text ".repeat(2_000))
            }
            process.exit(3)
        }
        "starts" => {
            spawn detached startsOne()
            for not fs.exists(env.args()[1]) {
                time.sleep(time.milliseconds(1))
            }
            // Written out as the program leaves, before its children end.
            console.println("leaves")
            process.exit(3)
        }
        "tells" => {
            for how in ["prints", "panics", "starts", "prints", "panics", "starts"] {
                spawn detached tells(how, hold.copy())
            }
            // One of each, and another of the four that have a child each.
            for _ in 0..10 {
                _ = held.receive()
            }
            process.exit(3)
        }
        "errors" => {
            let (writer, _reader) = io.pipe(capacity: 1)
            // Given no text it writes only as the end closes it.
            console.setError(gzip.writer(writer))
            console.println("kept")
            // Here, where the pipe still has its reader.
            process.exit(3)
        }
        how => {
            let (writer, reader) = io.pipe(capacity: 1)
            if how == "held errors" {
                console.setError(gzip.writer(writer))
                console.eprintln("kept")
            } else {
                console.setOutput(gzip.writer(writer))
                console.println("kept")
            }
            if how != "free" {
                let _job = spawn flushes(how == "held")
                // Past the ten bytes of the header, those of the text come only
                // as it is flushed, which then waits to write the rest.
                for _ in 0..11 {
                    _ = reader.read(1)?
                }
            }
            process.exit(3)
        }
    }
}
"#;

/// Builds `ENDS` in `dir`, new and empty.
fn ends_built(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("ends.to"), ENDS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "ends.to", "--output", "ends"]).current_dir(dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
}

/// Asks `run` for its dump `number`, which it writes in `here`. One that ends
/// without it says how.
fn quits_with_a_dump(run: &mut std::process::Child, here: &Path, number: usize) {
    unsafe { libc::kill(run.id() as i32, libc::SIGQUIT) };
    let file = format!("-quit-{number}.dump.json.gz");
    let dumped = |name: &std::ffi::OsStr| name.to_string_lossy().ends_with(&file);
    common::until("the dump", || {
        // Before the look, as it may write the dump and end between the two.
        let ended = run.try_wait().unwrap();
        let there = std::fs::read_dir(here).unwrap().any(|file| dumped(&file.unwrap().file_name()));
        if let Some(status) = ended.filter(|_| !there) {
            let mut told = Vec::new();
            std::io::Read::read_to_end(run.stderr.as_mut().unwrap(), &mut told).unwrap();
            panic!("the program ended without its dump, with {status}: {}", String::from_utf8_lossy(&told));
        }
        there.then_some(())
    });
}

/// Once the time of the cleanups is over none of them goes on, however long the
/// process takes to end: here the disk that holds the tools' socket. A dump asked
/// for meanwhile stops them once more for itself, and is written whole.
#[test]
fn no_cleanup_goes_on_once_its_time_is_over() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-over");
    ends_built(&dir);
    let run = |workers: &str, dumps: bool| {
        let here = dir.join(format!("{workers}-{dumps}"));
        let (notes, held) = (here.join("notes"), here.join("notes/socket"));
        std::fs::create_dir_all(&notes).unwrap();
        let mut command = common::command(dir.join("ends"));
        command.arg("panic").arg(&here).env("TONDO_WORKERS", workers).env("TONDO_DIAGNOSTICS", "1");
        command.env("TONDO_CHECK_SCHEDULER", "1").env("TONDO_RT_STALLS_HOLD", "socket 1");
        command.env("TONDO_RT_STALLS_NOTE", &notes);
        command.env("TONDO_DUMP", if dumps { here.as_os_str() } else { "off".as_ref() });
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let mut run = command.spawn().unwrap();
        common::until("the end of the time", || held.exists().then_some(()));
        if dumps {
            quits_with_a_dump(&mut run, &here, 1);
        }
        // Time is what is under test: longer than any cleanup has left.
        std::thread::sleep(std::time::Duration::from_secs(4));
        std::fs::remove_file(&held).unwrap();
        let run = common::ended(run, "ends");
        let told = String::from_utf8_lossy(&run.stderr).into_owned();
        assert_eq!(run.status.code(), Some(101), "{told}");
        assert!(told.contains("with cleanups that take too long") && !told.contains("fault"), "{told}");
        for how in ["waits", "computes", "prints"] {
            assert!(!here.join(how).exists(), "a cleanup that {how} went on, with {workers} workers: {told}");
        }
    };
    std::thread::scope(|scope| {
        for (workers, dumps) in [("4", false), ("1", false), ("4", true), ("1", true)] {
            scope.spawn(move || run(workers, dumps));
        }
    });
}

/// Every program whose cleanups run out of time says who was left and leaves the dump
/// asked for, also where `main` ended as that time began: the thread that waits for
/// its tasks and the one that counts their time come to the end at once.
#[test]
fn every_end_by_the_time_of_the_cleanups_says_who_was_left() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-said");
    ends_built(&dir);
    let ends = |number: usize| {
        let here = dir.join(number.to_string());
        std::fs::create_dir(&here).unwrap();
        let mut command = common::command(dir.join("ends"));
        command.arg("panic").arg(&here).env("TONDO_DUMP", &here).env("TONDO_WORKERS", ["1", "4"][number % 2]);
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let run = common::ended(command.spawn().unwrap(), "ends");
        let told = String::from_utf8_lossy(&run.stderr).into_owned();
        assert_eq!(run.status.code(), Some(101), "{told}");
        assert!(told.contains("tondo: the cleanups ran out of time with "), "{number}: {told}");
        let mut left = std::fs::read_dir(&here).unwrap().map(|file| file.unwrap().file_name());
        assert!(left.any(|name| name.to_string_lossy().contains("-cleanups.")), "{number} left no dump: {told}");
    };
    std::thread::scope(|scope| (0..10).for_each(|number| _ = scope.spawn(move || ends(number))));
}

/// Threads of C that start one another, each from the call that it makes to the
/// program, one in forty of which stays.
const CALLED_ON: &str = r#"import std.ffi
import std.time

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

extern fn rand(): ffi.CInt

extern fn sleep(seconds: ffi.CUInt): ffi.CUInt

extern fn usleep(micros: ffi.CUInt): ffi.CInt

fn starts() {
    unsafe {
        let thread = ffi.allocate[UInt64]()
        _ = pthread_create(thread, none, link, none)
    }
}

fn link(argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    _ = unsafe { usleep(500u32) }
    if unsafe { rand() } % 40 == 0 {
        _ = unsafe { sleep(3600u32) }
    }
    starts()
    argument
}

fn main() {
    starts()
    time.sleep(time.milliseconds(1))
    panic("the first")
}
"#;

/// A program ends as the time of its cleanups runs out though threads of C go on
/// calling it: a call that comes as no task was left, and that stays, is counted too.
#[test]
fn a_call_of_c_that_stays_holds_no_end() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-called-on");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("called.to"), CALLED_ON).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "called.to", "--output", "called"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ends = |workers: &str| {
        let mut command = common::command(dir.join("called"));
        command.env("TONDO_WORKERS", workers).env("TONDO_DUMP", "off");
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let cap = std::time::Duration::from_secs(120);
        let run = common::ended_in(cap, command.spawn().unwrap(), "a program that C calls");
        assert_eq!(run.status.code(), Some(101), "{}", String::from_utf8_lossy(&run.stderr));
    };
    std::thread::scope(|scope| (0..16).for_each(|run| _ = scope.spawn(move || ends(["1", "4"][run % 2]))));
}

/// A hold of the end holds its tasks from before the file it leaves is there, which
/// a busy disk makes late: here a FIFO, which opens for whoever reads it.
#[test]
fn a_hold_whose_file_comes_late_holds_all_the_same() {
    use std::io::{BufRead, Read};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-hold-late");
    ends_built(&dir);
    let (notes, held) = (dir.join("notes"), dir.join("notes/socket"));
    std::fs::create_dir(&notes).unwrap();
    let name = std::ffi::CString::new(held.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut command = common::command(dir.join("ends"));
    command.arg("panic").arg(&dir).env("TONDO_WORKERS", "4").env("TONDO_DIAGNOSTICS", "1").env("TONDO_DUMP", "off");
    command.env("TONDO_RT_STALLS_HOLD", "socket 1").env("TONDO_RT_STALLS_NOTE", &notes);
    command.env("TONDO_CHECK_SCHEDULER", "1");
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let mut run = command.spawn().unwrap();
    // Said once the tasks stand.
    let mut errors = std::io::BufReader::new(run.stderr.take().unwrap());
    let mut told = String::new();
    while !told.contains("ran out of time") {
        assert!(errors.read_line(&mut told).unwrap() > 0, "it ended first: {told}");
    }
    // Time is what is under test: longer than the five seconds after which the tasks
    // of an end that nobody holds go on.
    std::thread::sleep(std::time::Duration::from_secs(8));
    assert!(run.try_wait().unwrap().is_none(), "it ended with nobody at its hold: {told}");
    drop(std::fs::File::open(&held).unwrap());
    std::fs::remove_file(&held).unwrap();
    errors.read_to_string(&mut told).unwrap();
    assert_eq!(common::ended(run, "ends").status.code(), Some(101), "{told}");
    for how in ["waits", "computes", "prints"] {
        assert!(!dir.join(how).exists(), "a cleanup that {how} went on: {told}");
    }
}

/// A program that runs until it has read a line, with its dumps in `dir`, new, and
/// taken by the command `takes`, and its end held at the tools' socket, once they
/// heard of it.
fn reads_a_line(dir: &Path, takes: &str) -> common::Started {
    use std::io::BufRead;
    let _ = std::fs::remove_dir_all(dir);
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let source = "import std.console\n\nfn main() {\n    console.println(\"runs\")\n    _ = console.readLine()\n}\n";
    std::fs::write(dir.join("reads.to"), source).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "reads.to", "--output", "reads"]).current_dir(dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut command = common::command(dir.join("reads"));
    command.env("TONDO_CHECK_SCHEDULER", "1").env("TONDO_RT_STALLS_HOLD", "socket 1");
    command
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .env("TONDO_DUMP", dir)
        .env("TONDO_DUMP_COMMAND", takes)
        .current_dir(dir);
    let piped = std::process::Stdio::piped;
    let mut run = common::Started::new(command.stdin(piped()).stdout(piped()).stderr(piped()).spawn().unwrap());
    let mut said = String::new();
    std::io::BufReader::new(run.stdout.as_mut().unwrap()).read_line(&mut said).unwrap();
    assert_eq!(said, "runs\n");
    run
}

/// A dump asked for as the program ends, held here at the tools' socket, is
/// written also where the program wrote another as it ran.
#[test]
fn a_dump_at_the_end_comes_after_one_in_the_run() {
    use std::io::Write;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-dumps-twice");
    let mut run = reads_a_line(&dir, ":");
    quits_with_a_dump(&mut run, &dir, 1);
    run.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    let held = dir.join("notes/socket");
    common::until("the end of the program", || held.exists().then_some(()));
    quits_with_a_dump(&mut run, &dir, 2);
    std::fs::remove_file(&held).unwrap();
    let run = common::ended(run.take(), "reads");
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
}

/// The tools hear that the program ended once the dump under way is done with, here
/// held by its command: an editor that hears it ends the program soon after.
#[test]
fn the_tools_hear_of_the_end_after_the_dump_under_way() {
    use std::io::Write;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-dump-first");
    // Within the cap of a hang, as nothing else ends it where the test fails.
    let takes = ": > began; for n in $(seq 12000); do [ -e go ] && break; sleep 0.05; done; : > taken";
    let mut run = reads_a_line(&dir, takes);
    unsafe { libc::kill(run.id() as i32, libc::SIGQUIT) };
    common::until("the dump", || dir.join("began").exists().then_some(()));
    run.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    let (waits, told) = (dir.join("notes/end-waits"), dir.join("notes/socket"));
    common::until("the end's wait", || (waits.exists() || told.exists()).then_some(()));
    assert!(!told.exists(), "the tools heard of the end before the dump was done with");
    std::fs::write(dir.join("go"), "").unwrap();
    common::until("the end told", || told.exists().then_some(()));
    assert!(dir.join("taken").exists());
    std::fs::remove_file(&told).unwrap();
    assert_eq!(common::ended(run.take(), "reads").status.code(), Some(0));
}

/// A process that a task is starting as the program leaves ends with it, though
/// nothing has it in a list yet: it would keep the output of the program open.
#[test]
fn a_process_that_starts_as_the_program_leaves_ends_too() {
    use std::io::{BufRead, Read};
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-starts");
    ends_built(&dir);
    let (notes, held) = (dir.join("notes"), dir.join("notes/child"));
    std::fs::create_dir(&notes).unwrap();
    let mut command = common::command(dir.join("ends"));
    command.arg("starts").arg(&held).env("TONDO_CHECK_SCHEDULER", "1").env("TONDO_RT_STALLS_HOLD", "child 1");
    command.env("TONDO_RT_STALLS_NOTE", &notes).env("TONDO_DUMP", "off");
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut run = command.spawn().unwrap();
    let mut output = std::io::BufReader::new(run.stdout.take().unwrap());
    let mut said = String::new();
    output.read_line(&mut said).unwrap();
    assert_eq!(said, "leaves\n");
    std::fs::remove_file(&held).unwrap();
    let run = common::ended(run, "ends");
    assert_eq!(run.status.code(), Some(3), "{}", String::from_utf8_lossy(&run.stderr));
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(output.read_to_string(&mut said)));
    assert!(ended.recv_timeout(std::time::Duration::from_secs(20)).is_ok(), "the process went on");
}

/// `process.exit` ends the children of the program and lets none start, and no task
/// tells of either as of a failure, by a line or by a panic, however long the process
/// takes to end: here the disk that holds the tools' socket. A dump asked for
/// meanwhile is written whole.
#[test]
fn no_task_tells_of_the_children_that_the_end_ends() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-tells");
    ends_built(&dir);
    let run = |workers: &str, dumps: bool| {
        let here = dir.join(format!("{workers}-{dumps}"));
        let (notes, held) = (here.join("notes"), here.join("notes/socket"));
        std::fs::create_dir_all(&notes).unwrap();
        let mut command = common::command(dir.join("ends"));
        command.args(["tells", "-"]).env("TONDO_WORKERS", workers).env("TONDO_DIAGNOSTICS", "1");
        command.env("TONDO_CHECK_SCHEDULER", "1").env("TONDO_RT_STALLS_HOLD", "socket 1");
        command.env("TONDO_RT_STALLS_NOTE", &notes);
        command.env("TONDO_DUMP", if dumps { here.as_os_str() } else { "off".as_ref() });
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let mut run = command.spawn().unwrap();
        common::until("the end of the children", || held.exists().then_some(()));
        if dumps {
            quits_with_a_dump(&mut run, &here, 1);
        }
        // Time is what is under test: longer than one that goes on takes to tell.
        std::thread::sleep(std::time::Duration::from_secs(2));
        std::fs::remove_file(&held).unwrap();
        let run = common::ended(run, "ends");
        let told = String::from_utf8_lossy(&run.stderr).into_owned();
        let dumped = |line: &&str| dumps && common::says_of_a_dump(line);
        let told: Vec<&str> = told.lines().filter(|line| !dumped(line)).collect();
        assert_eq!((run.status.code(), told), (Some(3), vec![]), "with {workers} workers, a dump: {dumps}");
    };
    std::thread::scope(|scope| {
        for (workers, dumps) in [("4", false), ("1", false), ("4", true)] {
            scope.spawn(move || run(workers, dumps));
        }
    });
}

/// A worker of `tondo test` that ends because a test left tasks leaves them as
/// `process.exit` does: what each wrote to a file that it has open is there, and none
/// tells of its child, which the worker ends, however long the worker takes to end.
#[test]
fn no_left_task_tells_of_the_child_that_its_worker_ends() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-worker");
    let _ = std::fs::remove_dir_all(&dir);
    let (notes, held) = (dir.join("notes"), dir.join("notes/socket"));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"left\"\nversion = \"0.1.0\"\n").unwrap();
    std::fs::write(dir.join("src/lib.to"), "/// One.\npub fn one(): Int {\n    1\n}\n").unwrap();
    std::fs::write(dir.join("src/left_test.to"), LEFT_WITH_A_CHILD).unwrap();
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    // The time of the test only shortens how long its end waits for the tasks.
    command.args(["test", ".", "--timeout", "30"]).current_dir(&dir).env("TONDO_DIAGNOSTICS", "1");
    command.env("TONDO_CHECK_SCHEDULER", "1").env("TONDO_RT_STALLS_HOLD", "socket 1");
    command.env("TONDO_RT_STALLS_NOTE", &notes).env("TONDO_DUMP", "off");
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let run = command.spawn().unwrap();
    common::until("the end of the worker", || held.exists().then_some(()));
    // Time is what is under test: longer than one that goes on takes to tell.
    std::thread::sleep(std::time::Duration::from_secs(2));
    std::fs::remove_file(&held).unwrap();
    let run = common::ended(run, "tondo test");
    let said = String::from_utf8_lossy(&run.stdout).into_owned() + &String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(1), "{said}");
    assert!(said.contains("the test left 4 tasks running"), "{said}");
    let files = [0, 1, 2, 3].map(|n| std::fs::read_to_string(dir.join(format!("{n}.txt"))).unwrap());
    assert_eq!(files, ["written"; 4], "{said}");
}

const LEFT_WITH_A_CHILD: &str = r#"import std.fs
import std.process

fn waits(started: Sender[Unit], path: String): !(fs.FsError | process.ProcessError) {
    var file = fs.open(path, fs.OpenMode.Write)?
    file.write("written")?
    let child = process.command("sleep", "3600").start()?
    started.send(())
    let told = match child.wait() {
        ok(status) => "ended with {status.code}"
        err(error) => "failed: {error}"
    }
    file.write(", and its child {told}")?
    file.close()?
}

test leavesFour {
    let (started, all) = channel[Unit](4)
    for n in 0..4 {
        _ = spawn detached waits(started.copy(), "{n}.txt")
    }
    for _ in 0..4 {
        _ = all.receive()
    }
}
"#;

/// `process.exit` ends a program whose own output waits for one of its tasks,
/// which has it or not, also where only the errors go there and it is their close
/// that waits, and one whose output a child reads, before that child ends: the
/// console has no failure to tell.
#[test]
fn an_exit_does_not_wait_for_an_output_that_nobody_takes() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-ends-output");
    ends_built(&dir);
    std::thread::scope(|scope| {
        for how in ["held", "free", "held errors", "errors", "child"] {
            for workers in ["4", "1"] {
                let mut command = common::command(dir.join("ends"));
                command.arg(how).env("TONDO_WORKERS", workers).env("TONDO_DUMP", "off");
                command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
                command.stdin(std::process::Stdio::null());
                scope.spawn(move || {
                    let run = common::ended(command.spawn().unwrap(), how);
                    let told = String::from_utf8_lossy(&run.stderr).into_owned();
                    assert_eq!((run.status.code(), told.as_str()), (Some(3), ""), "{how}, with {workers} workers");
                });
            }
        }
    });
}

/// A task that let go of the file first would wait there, already done, and the
/// program end with no panic told; or `main` would, with the last count of its
/// `Join`, and never end. Told, the program has its five seconds, and may leave
/// the file.
#[test]
fn main_waits_for_the_panic_in_what_a_detached_task_gives() {
    use std::io::BufRead;
    let (mut child, read, full) = gives("panic");
    // Kept until the program ends, which has more to say.
    let mut lines = std::io::BufReader::new(child.stderr.take().unwrap()).lines();
    let (told, _lines) = capped("the panic", move || {
        (lines.any(|line| line.unwrap().contains("explicit-panic: nobody waits for this")), lines)
    });
    written(read, full);
    let status = common::ended(child.take(), "panic").status;
    assert!(told, "the panic was not told: {status:?}");
    assert_eq!(status.code(), Some(101));
}

/// A thread of C is in a call of the program's that waits for a job of its own
/// as `main` ends.
const CALL_WITH_A_JOB: &str = r#"import std.console
import std.ffi
import std.sync
import std.time

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

fn works(began: sync.Mutex[Bool]): Int {
    defer console.println("the job of a call was ended")
    began.set(true)
    time.sleep(time.hours(1))
    1
}

unsafe fn called(argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    let began = ffi.fromContext[sync.Mutex[Bool]](argument?)
    let job = spawn works(began)
    _ = job.wait()
    none
}

fn main() {
    let began = sync.Mutex(false)
    unsafe {
        let thread = ffi.allocate[UInt64](1)
        _ = pthread_create(thread, none, called, ffi.context(began))
        ffi.free(thread)
    }
    began.updateWhen((value) { value }, (_) {})
    console.println("main ends")
}
"#;

/// `main` ends the detached tasks, and those only a dead cycle holds, and not
/// the job of a call that a thread of C has not ended: C has the call, and may
/// keep it, or make another, for as long as it likes.
#[test]
fn main_leaves_the_job_of_a_call_from_c() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-call-with-a-job");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("called.to"), CALL_WITH_A_JOB).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "called.to", "--output", "called"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let child = common::command(dir.join("called"))
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "called");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "main ends\n", "{}", String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "{:?}", run.status);
}

/// A live region that only the collector lets go: it is garbage in a cycle, and
/// the last of the values made is the one that asks for a collection
/// (`SMALLEST_THRESHOLD` in the runtime's cycles.rs), which goes on while
/// `main` waits for a line.
const COLLECTED: &str = "import std.cli
import std.console
import std.sync

type Work = {
    shown: cli.Live?
    others: sync.Mutex[Array[Ref[Work]]]
}

fn cycle(shown: cli.Live?) {
    let work = Ref(Work { shown: shown, others: sync.Mutex([]) })
    work.value.others.update((list) { list.push(work) })
}

fn shows() {
    let live = cli.Live()
    live.show(\"the last text\")
    cycle(live)
}

fn main() {
    shows()
    for _ in 0..1023 { cycle(none) }
    console.println(\"{console.readLine() ?? \"nothing\"}\")
}
";

/// The collector prints the last text of a region it lets go on a thread of its
/// own, with nobody to deliver it where every worker rests: it came only as the
/// program had something to do again.
#[test]
fn what_the_collector_prints_comes_while_the_program_waits() {
    use std::io::Write;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-collected");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("collected.to"), COLLECTED).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo)
        .args(["build", "collected.to", "--output", "collected"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let said = dir.join("said");
    let mut program = common::command(dir.join("collected"));
    program.env("TONDO_WORKERS", "2").stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    program.stdout(std::fs::File::create(&said).unwrap());
    let program = common::Started::new(program.spawn().unwrap());
    let says = |text: &str| std::fs::read_to_string(&said).unwrap() == text;
    common::until("the last text of a region that was garbage", || says("the last text\n").then_some(()));
    let mut program = program.take();
    program.stdin.take().unwrap().write_all(b"go on\n").unwrap();
    let run = common::ended(program, "a program with a region that was garbage");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert!(says("the last text\ngo on\n"));
}

/// A read or a write that would wait is held before it asks what it waits for
/// (`stalls::Point::Tried`), which comes meanwhile, and a cancel with it.
const TRIED: &str = r#"import std.console
import std.env
import std.fs
import std.io
import std.sync
import std.time

fn reads(reader: io.Reader, done: sync.Atomic[Int]) {
    if reader.readLine().isOk() {
        done.store(1)
    }
}

/// Reads in its cleanup, once it is cancelled.
fn cleans(reader: io.Reader, done: sync.Atomic[Int], never: Receiver[Unit]) {
    defer reads(reader, done)
    _ = never.receive()
}

/// The pipe takes the first, and has no room for the second.
fn writes(writer: io.Writer, done: sync.Atomic[Int]) {
    for text in ["one ", "two "] {
        if writer.write(text).isOk() {
            _ = done.add(1)
        }
    }
}

fn stop(job: Join[Unit]) {
    job.cancel()
}

/// Asks each millisecond whether the file `path` is there.
fn until(path: String) {
    for not fs.exists(path) {
        time.sleep(time.milliseconds(1))
    }
}

fn main(): !(io.IoError | fs.FsError) {
    let mode = env.args().get(0) ?? ""
    let notes = env.args().get(1) ?? ""
    let done = sync.Atomic(0)
    let (keep, never) = channel[Unit](1)
    let (writer, reader) = io.pipe(4)
    let job = match mode {
        "read" => spawn reads(reader, done)
        "cleanup" => spawn cleans(reader, done, never)
        _ => spawn writes(writer, done)
    }
    var stopper: Join[Unit]? = none
    if mode == "cleanup" {
        stopper = spawn stop(job)
        until("{notes}/tried")
    } else {
        until("{notes}/tried")
        stopper = spawn stop(job)
    }
    var taken = ""
    if mode == "write" {
        taken = "{(reader.read(4)? ?? []).length()} bytes and "
    } else {
        writer.write("line\n")?
    }
    fs.writeText("{notes}/acted", "")?
    stopper?.wait()
    keep.close()
    writer.close()?
    console.println("done {done.load()}, then {taken}'{reader.readText()?.trim()}'")
}
"#;

/// A wait that its first poll ends asks whether the task was cancelled, as one
/// that slept does (language 11.15): a read leaves the line to the next one,
/// and a write that then found room makes none, while what the task wrote
/// before stays, once. In a cleanup, which takes what is there, the read goes on.
#[test]
fn what_comes_with_a_cancel_before_a_wait_asks_is_left() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-tried");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tried.to"), TRIED).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "tried.to", "--output", "tried"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut said = Vec::new();
    for mode in ["read", "cleanup", "write"] {
        said.push(format!("{mode}: {}", cancelled_while_held(&dir, "tried", mode, "tried")));
    }
    assert_eq!(said, ["read: done 0, then 'line'", "cleanup: done 1, then ''", "write: done 1, then 4 bytes and ''"]);
}

/// The first `accept` or `receive` of a program that listens at a Unix socket
/// is held as it builds the runtime of the host's futures (`stalls::Point::Build`),
/// while what it waits for comes, and a cancel.
const BUILDS: &str = r#"import std.console
import std.env
import std.fs
import std.net
import std.sync
import std.time

fn accepts(listener: net.Listener, done: sync.Atomic[Int]) {
    if listener.accept().isOk() {
        done.store(1)
    }
}

fn receives(socket: net.Socket, done: sync.Atomic[Int]) {
    if socket.receive().isOk() {
        done.store(1)
    }
}

fn stop(job: Join[Unit]) {
    job.cancel()
}

/// Asks each millisecond whether the file `path` is there.
fn until(path: String) {
    for not fs.exists(path) {
        time.sleep(time.milliseconds(1))
    }
}

/// Cancels `job` once it is held.
fn cancels(job: Join[Unit], notes: String): Join[Unit] {
    until("{notes}/build")
    spawn stop(job)
}

fn main(): !(net.NetError | fs.FsError) {
    let notes = env.args().get(1) ?? ""
    let done = sync.Atomic(0)
    let wait = time.seconds(1)
    var next = false
    if env.args().get(0) == "accept" {
        let listener = net.listenUnix("accept.sock")?
        let stopper = cancels(spawn accepts(listener, done), notes)
        let client = net.connectUnix("accept.sock")?
        fs.writeText("{notes}/acted", "")?
        stopper.wait()
        next = listener.accept(timeout: wait).isOk()
        client.close()?
    } else {
        let socket = net.bindUnix("receive.sock")?
        let stopper = cancels(spawn receives(socket, done), notes)
        net.bindUnix()?.sendTo("here".bytes(), net.unixAddress("receive.sock"))?
        fs.writeText("{notes}/acted", "")?
        stopper.wait()
        next = socket.receive(timeout: wait).isOk()
    }
    console.println("done {done.load()}, the next has it: {next}")
}
"#;

/// A call that brings something asks whether its task was cancelled once what
/// it needs is built, not before (language 11.15): the connection and the
/// datagram that came meanwhile are the next call's.
#[test]
fn what_comes_with_a_cancel_as_the_runtime_is_built_is_left() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-builds");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("builds.to"), BUILDS).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "builds.to", "--output", "builds"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut said = Vec::new();
    for mode in ["accept", "receive"] {
        said.push(format!("{mode}: {}", cancelled_while_held(&dir, "builds", mode, "build")));
    }
    assert_eq!(said, ["accept: done 0, the next has it: true", "receive: done 0, the next has it: true"]);
}

/// What the program of `dir` prints, run with its task held at the first pass
/// of `point` until it wrote `acted` and a cancel waits for that task.
fn cancelled_while_held(dir: &Path, program: &str, mode: &str, point: &str) -> String {
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let notes = dir.join(mode);
    std::fs::create_dir_all(&notes).unwrap();
    let program = common::command(dir.join(program))
        .arg(mode)
        .arg(&notes)
        .current_dir(dir)
        .env("TONDO_CHECK_SCHEDULER", "1")
        .env("TONDO_RT_STALLS_HOLD", format!("{point} 1"))
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_DUMP", "off")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let program = common::Started::new(program);
    let pid = program.id().to_string();
    // Its cancel waits for the task that is held, which so has its mark.
    common::until("the cancel of the task held", || {
        let output = common::command(tondo).args(["blocked", &pid]).current_dir(dir).output().unwrap();
        let blocked = String::from_utf8_lossy(&output.stdout).into_owned();
        let cancels = |line: &str| line.contains(" in stop has waited ") && line.ends_with(" to end");
        (notes.join("acted").exists() && blocked.lines().any(cancels)).then_some(())
    });
    std::fs::remove_file(notes.join(point)).unwrap();
    let run = common::ended(program.take(), "a program whose task was held");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    String::from_utf8_lossy(&run.stdout).trim().to_string()
}

/// A task that has its own `Join` and never leaves the process's first thread, as
/// it computes, or waits below C, with one worker given, while another runs `main`
/// to its end; and a handler of `exit` that needs more stack than a worker has, and
/// may leave with a status of its own.
const LAST: &str = r#"import std.console
import std.env
import std.ffi
import std.process
import std.sync

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

extern fn putchar(char: ffi.CInt): ffi.CInt

extern fn __cxa_atexit(
    handler: extern fn(Pointer[ffi.Void]),
    argument: Pointer[ffi.Void],
    image: Pointer[ffi.Void]?,
): ffi.CInt

// Each call has its own room on the stack.
fn deep(n: Int): Int {
    if n == 0 {
        return 0
    }
    let below = deep(n - 1)
    below + n % 2
}

fn six(): Int {
    6
}

// Needs a thread with more stack than a worker's, and a worker for its task.
unsafe fn handler(_: Pointer[ffi.Void]) {
    if env.args()[1] == "leaves" {
        console.eprintln("the handler: {deep(40000)}, {six()}")
        process.exit(4)
    }
    let job = spawn six()
    console.eprintln("the handler: {deep(40000)}, {job.wait()}")
}

unsafe fn stuck(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    let (_open, never) = channel[Int]()
    _ = never.receive()
    0
}

// Never leaves its thread, which with one worker is the process's first.
fn keeps(how: String, began: Sender[Unit], place: sync.Mutex[Array[Join[Unit]]]) {
    let _mine = place
    began.send(())
    if how == "below" {
        unsafe {
            let values = ffi.allocate[Int](2)
            qsort(values, 2u64, 8u64, stuck)
            ffi.free(values)
        }
        return
    }
    var x = 1
    for {
        x = (x * 31 + 7) % 1_000_003
    }
}

fn main(): !String {
    let args = env.args()
    unsafe {
        let nothing = ffi.allocate[Int](1)
        _ = __cxa_atexit(handler, nothing, none)
        _ = putchar(67)
    }
    let (began, begun) = channel[Unit]()
    let place: sync.Mutex[Array[Join[Unit]]] = sync.Mutex([])
    let job = spawn keeps(args[0], began, place)
    place.set([job])
    _ = begun.receive()
    console.println("main ends")
    if args[1] == "fails" {
        fail "as it was told"
    }
}
"#;

/// The program ends once `main` did, though its first thread never leaves a task
/// that the end does not wait for (language 11.11): another ends it, once, with the
/// handlers of `exit`, what C keeps written and `main`'s status, or that of a handler
/// that leaves. In a recorded run too, and in its replay, where C holds the thread.
#[test]
fn a_program_ends_with_its_first_thread_in_a_task() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-last");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("last.to"), LAST).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    // Only a debug build records.
    for (output, debug) in [("last", &[][..]), ("last-debug", &["--debug"][..])] {
        let build = ["build", "last.to", "--output", output];
        let built = common::command(tondo).args(build).args(debug).current_dir(&dir).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    }
    let calls = dir.join("calls");
    let runs =
        [("computes", None), ("below", None), ("below", Some("TONDO_RT_RECORD")), ("below", Some("TONDO_RT_REPLAY"))];
    for (how, kept) in runs {
        for (end, code, said) in [("well", 0, ""), ("fails", 1, "error: as it was told\n"), ("leaves", 4, "")] {
            let mut program = common::command(dir.join(if kept.is_some() { "last-debug" } else { "last" }));
            program.args([how, end]).env("TONDO_WORKERS", "1").env("TONDO_DUMP", "off");
            if let Some(variable) = kept {
                program.env(variable, calls.with_extension(end));
            }
            let program =
                program.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
            let what = format!("the program that {how} and ends {end}, with {kept:?}");
            let run = common::ended_in(std::time::Duration::from_secs(60), program, &what);
            let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
            assert_eq!(run.status.code(), Some(code), "{what}: {stdout}{stderr}");
            assert_eq!(stderr, format!("{said}the handler: 20000, 6\n"), "{what}");
            assert_eq!(stdout, "main ends\nC", "{what}");
        }
    }
}

/// The process's first thread has a task that comes back from the host and never leaves
/// it, as `main` computes with the turn: a call of a thread of C waits, for which the
/// program works in the meantime.
const BACK: &str = r#"import std.console
import std.env
import std.ffi
import std.fs
import std.sync

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    starts: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

// A call of a thread of C that waits, for which the program works meanwhile.
unsafe fn waits(context: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    match context {
        some(data) => ffi.fromContext[sync.Barrier](data).wait()
        none => {}
    }
    let (_open, never) = channel[Int]()
    _ = never.receive()
    none
}

fn keeps(began: Sender[Unit], place: sync.Mutex[Array[Join[Unit]]]) {
    let _mine = place
    began.send(())
    _ = fs.open(env.args()[0], fs.OpenMode.Read)
    var x = 1
    for {
        x = (x * 31 + 7) % 1_000_003
    }
}

fn main() {
    let barrier = sync.Barrier(2)
    unsafe {
        let thread = ffi.allocate[UInt64](1)
        _ = pthread_create(thread, none, waits, some(ffi.context(barrier)))
    }
    _ = barrier.wait()
    let (began, begun) = channel[Unit]()
    let place: sync.Mutex[Array[Join[Unit]]] = sync.Mutex([])
    let job = spawn keeps(began, place)
    place.set([job])
    _ = begun.receive()
    // Whoever reads this opens the other end, and the task waits for its turn while
    // this computes.
    console.eprintln("computes")
    var x = 1
    for _ in 0..50_000_000 {
        x = (x * 31 + 7) % 1_000_003
    }
    console.println(if x > 0 { "main ends" } else { "" })
}
"#;

/// The program ends as `main` does in an order given too, where the first thread is back
/// from the host with its task and waits for its turn. How late the pipe opens decides
/// only whether it is back by then, which 12 of 16 orders without the mend were.
#[test]
fn a_program_ends_with_its_first_thread_back_from_the_host() {
    use std::io::BufRead;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler-back");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("back.to"), BACK).unwrap();
    let build = ["build", "back.to", "--output", "back"];
    let built = common::command(env!("CARGO_BIN_EXE_tondo")).args(build).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for seed in 1..=8 {
        let pipe = dir.join(format!("pipe-{seed}"));
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0, "{}", std::io::Error::last_os_error());
        let mut program = common::command(dir.join("back"));
        program.arg(&pipe).env("TONDO_RT_SCHEDULE", seed.to_string()).env("TONDO_DUMP", "off");
        program.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut program = common::Started::new(program.spawn().unwrap());
        let mut said = String::new();
        std::io::BufReader::new(program.stderr.take().unwrap()).read_line(&mut said).unwrap();
        assert_eq!(said, "computes\n");
        // Both ends, so that it waits for nobody here.
        let _opened = std::fs::OpenOptions::new().read(true).write(true).open(&pipe).unwrap();
        let run = common::ended_in(std::time::Duration::from_secs(60), program.take(), &format!("order {seed}"));
        assert!(run.status.success(), "order {seed}: {:?}", run.status);
        assert_eq!(String::from_utf8_lossy(&run.stdout), "main ends\n", "order {seed}");
    }
}

/// The two ends of a channel that discards go at once, on two threads: the one that is
/// not the last touches nothing of the channel once the other may free it. Under the
/// heap's check, where the first touch of what was freed ends the program.
#[test]
fn both_ends_of_a_channel_that_discards_go_at_once() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scheduler_discarding_ends");
    std::fs::create_dir_all(&dir).unwrap();
    let program = r#"import std.console

fn gives(done: Sender[Int]) {
    done.send(1)
}

fn main() {
    for turn in 0..100000 {
        let (done, outcome) = channel[Int](capacity: 1, discardWhenAbandoned: true)
        spawn detached gives(done)
        if turn % 2 == 0 {
            _ = outcome.receive()
        }
    }
    console.println("done")
}
"#;
    std::fs::write(dir.join("ends.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "ends.to", "--output", "ends"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut program = common::command(dir.join("ends"));
    program.env("TONDO_HEAP_CHECK", "1").env("TONDO_DUMP", "off");
    let program = program.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let run = common::ended(program, "the program whose channels both ends let go of");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "done\n", "{:?} {stderr}", run.status);
    assert!(run.status.success() && stderr.is_empty(), "{:?} {stderr}", run.status);
}
