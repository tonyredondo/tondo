//! `tondo test` on the project of `tests/testing/sample`: what it runs
//! and reports, what it selects, and the errors a test file can have.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;

fn sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/testing/sample")
}

/// Runs `tondo` in `dir`: stdout, stderr and the exit status.
/// `tondo`, with the memory of each region that ends made unreadable in
/// the programs it runs, so that a value put in a region it outlives
/// faults: the tests, providers and generators the cases cannot run. Not a
/// benchmark's, which measures release code as it runs: the check, which
/// makes the end of a region a call to the system, would measure itself,
/// and leave a memory profile too few turns to sample.
fn tondo(dir: &Path, args: &[&str]) -> (String, String, i32) {
    tondo_on(dir, args, false)
}

/// As `tondo`, and, when `uncounted`, as on a system that refuses the
/// processor's counters (`common::uncounted`).
fn tondo_on(dir: &Path, args: &[&str], uncounted: bool) -> (String, String, i32) {
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(args).current_dir(dir);
    if uncounted {
        common::uncounted(&mut command);
    }
    if !args.contains(&"--bench") {
        command.env("TONDO_CHECK_LIFETIMES", "1");
    }
    said(&mut command)
}

/// What a command says and its exit status.
fn said(command: &mut std::process::Command) -> (String, String, i32) {
    let output = command.output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.code().unwrap_or(-1))
}

/// The report without the time the run took.
fn untimed(report: &str) -> String {
    // Where a task that spins was is only known if it stops in time.
    let lines = report.lines().filter(|line| !line.contains(" task(s) ") && !line.starts_with("    src/"));
    // Nor is where its threads were.
    let lines = lines.filter(|line| !line.starts_with("its threads: ") && !line.starts_with("the machine: "));
    let report = lines.collect::<Vec<_>>().join("\n") + "\n";
    match report.rsplit_once("; ") {
        Some((head, time)) if time.trim_end().ends_with('s') => format!("{head}\n"),
        _ => report,
    }
}

const REPORT: &str = "\
test sample::integration::api::parsesThroughThePublicApi ... ok
test sample::integration::api::rejectsEmptyText ... ok
test sample::unit::sample::brokenSetup::isBlocked ... BLOCKED: its suite sample::unit::sample::brokenSetup failed
test sample::unit::sample::doublesPrivately ... ok
test sample::unit::sample::failsAnAssertion ... FAILED
test sample::unit::sample::logsAndTags ... ok
test sample::unit::sample::returnsAnError ... FAILED
test sample::unit::sample::shared::addsToBase ... ok
test sample::unit::sample::shared::nested::seesBoth ... ok
test sample::unit::sample::skipped::isSkipped ... skipped: its suite sample::unit::sample::skipped skipped
test sample::unit::sample::skipsWithAReason ... skipped: needs a database
test sample::unit::sample::spinsForever ... TIMEOUT

--- suite sample::unit::sample::brokenSetup (setup)
error: ParseError.Empty
 --> src/main_test.to:56:17

--- sample::unit::sample::failsAnAssertion
panic[P0007]: assertion-failed: twice(2) is 4
  condition: twice(2) == 5
  left:  4
  right: 5
 --> src/main_test.to:11:5
stack:
  test failsAnAssertion  src/main_test.to:11:5
stdout:
about to fail

--- sample::unit::sample::returnsAnError
error: ParseError.Empty
 --> src/main_test.to:15:18

--- suite sample::unit::sample::skipped (setup)
skipped: no network
 --> src/main_test.to:64:5

--- sample::unit::sample::spinsForever
timed out after 1s

FAILED. 6 passed; 3 failed; 2 skipped; 1 blocked
";

#[test]
fn runs_and_reports() {
    let (stdout, stderr, status) = tondo(&sample(), &["test", "--timeout", "1"]);
    assert_eq!(untimed(&stdout), REPORT, "stderr:\n{stderr}");
    assert_eq!(status, 1);
}

#[test]
fn shows_what_passing_tests_wrote() {
    let (stdout, _, status) = tondo(&sample(), &["test", "--show-output", "--filter", "logsAndTags"]);
    let expected = "test sample::unit::sample::logsAndTags ... ok\n\n--- sample::unit::sample::logsAndTags\nstdout:\nlogged\nlogs:\nfirst\ntags: area=parse\n\nok. 1 passed; 0 failed; 0 skipped; 0 blocked\n";
    assert_eq!(untimed(&stdout), expected);
    assert_eq!(status, 0);
}

#[test]
fn selects_and_lists() {
    let (stdout, _, status) = tondo(&sample(), &["test", "--list", "--exact", "sample::unit::sample::shared"]);
    let listed = "sample::unit::sample::shared (suite)\nsample::unit::sample::shared::addsToBase\nsample::unit::sample::shared::nested (suite)\nsample::unit::sample::shared::nested::seesBoth\n";
    assert_eq!((stdout.as_str(), status), (listed, 0));
    let (stdout, _, status) = tondo(&sample(), &["test", "--filter", "nested"]);
    let report =
        "test sample::unit::sample::shared::nested::seesBoth ... ok\nok. 1 passed; 0 failed; 0 skipped; 0 blocked\n";
    assert_eq!((untimed(&stdout).as_str(), status), (report, 0));
    let (_, stderr, status) = tondo(&sample(), &["test", "--filter", "missing"]);
    // After the warnings of the sample's code, which a build from the cache says again.
    let said = (stderr.lines().last(), status);
    assert_eq!(said, (Some("tondo: no test matches --filter \"missing\""), 1), "{stderr}");
    let (_, _, status) = tondo(&sample(), &["test", "--filter", "missing", "--allow-empty"]);
    assert_eq!(status, 0);
    let (_, _, status) = tondo(&sample(), &["test", "--filter", "skipsWithAReason", "--deny-skips"]);
    assert_eq!(status, 1);
    // `--exact` again chooses more, in one run; each must name something.
    let (stdout, _, status) = tondo(
        &sample(),
        &[
            "test",
            "--exact",
            "sample::unit::sample::doublesPrivately",
            "--exact",
            "sample::unit::sample::shared::nested",
        ],
    );
    let report = "test sample::unit::sample::doublesPrivately ... ok\ntest sample::unit::sample::shared::nested::seesBoth ... ok\nok. 2 passed; 0 failed; 0 skipped; 0 blocked\n";
    assert_eq!((untimed(&stdout).as_str(), status), (report, 0));
    let (stdout, _, _) = tondo(
        &sample(),
        &[
            "test",
            "--list",
            "--test-format",
            "json",
            "--exact",
            "sample::unit::sample::doublesPrivately",
            "--exact",
            "sample::unit::sample::logsAndTags",
        ],
    );
    let list: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        list["selection"],
        serde_json::json!({ "kind": "exact", "value": ["sample::unit::sample::doublesPrivately", "sample::unit::sample::logsAndTags"] })
    );
    let (_, stderr, status) =
        tondo(&sample(), &["test", "--exact", "sample::unit::sample::doublesPrivately", "--exact", "nothing"]);
    let said = (stderr.lines().last(), status);
    assert_eq!(said, (Some("tondo: no suite or test is \"nothing\"; `tondo test --list` lists them"), 1), "{stderr}");
    let (_, stderr, status) = tondo(&sample(), &["test", "--exact", "a", "--filter", "b"]);
    assert_eq!(status, 2, "{stderr}");
}

/// Listing analyzes the tests without building them: a library that
/// cannot be linked does not keep the list from coming.
#[test]
fn lists_without_building() {
    let dir = project("list-unlinked", "test works {\n    assert(1 == 1)\n}\n");
    std::fs::write(
        dir.join("tondo.toml"),
        "[package]\nname = \"app\"\n\n[native]\nlibraries = [\"tondo_missing_library\"]\n",
    )
    .unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test", "--list"]);
    assert_eq!((stdout.as_str(), status), ("app::unit::app::works\n", 0), "{stderr}");
    // Running them fails: on Linux at the link, and on macOS, whose
    // libraries are not files to look for, when the tests start.
    let (_, _, status) = tondo(&dir, &["test"]);
    assert_ne!(status, 0);
}

/// A panic in a task a test started still runs the test's cleanups and its
/// suite's teardown; the next test runs in a new worker.
#[test]
fn tears_down_after_a_panic_in_a_task() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("testing-task-panic");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"tasks\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    let tests = "\
import std.console

fn boom() {
    panic(\"in a task\")
}

suite service {
    defer console.println(\"stop service\")

    test panicsInATask {
        defer console.println(\"test cleanup\")
        let job = spawn boom()
        job.wait()
    }

    test runsAfter {}
}
";
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test"]);
    let expected = "\
test tasks::unit::tasks::service::panicsInATask ... FAILED
test tasks::unit::tasks::service::runsAfter ... ok

--- tasks::unit::tasks::service::panicsInATask
panic[P0008]: explicit-panic: in a task
 --> src/main_test.to:4:5
stack:
  boom  src/main_test.to:4:5
in a task spawned at:
  test panicsInATask  src/main_test.to:12:19
stdout:
test cleanup
stop service

FAILED. 1 passed; 1 failed; 0 skipped; 0 blocked
";
    assert_eq!((untimed(&stdout).as_str(), status), (expected, 1));
}

/// A `recover` in a test stops a panic, but not `testing.failNow` or
/// `testing.skip`: they end the test.
#[test]
fn recover_lets_fail_now_and_skip_end_the_test() {
    let tests = "\
import std.testing

test recovers {
    let caught = recover { panic(\"stopped\") }
    assert(caught.isErr())
}

test failsNow {
    let _ = recover { testing.failNow(\"given up\") }
    assert(false, \"not reached\")
}

test skips {
    let _ = recover { testing.skip(\"later\") }
    assert(false, \"not reached\")
}
";
    let dir = project("recover", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    for line in [
        "app::unit::app::failsNow ... FAILED",
        "app::unit::app::recovers ... ok",
        "app::unit::app::skips ... skipped: later",
        "given up",
    ] {
        assert!(stdout.contains(line), "missing {line:?} in {stdout}");
    }
    assert!(!stdout.contains("not reached"), "{stdout}");
}

/// A skip hides no panic of the cleanups that run after it, wherever the
/// `recover` that it left is: around the cleanup or inside it, of the task
/// that skips or of the one that started it. One that a cleanup recovers is
/// no failure, also of another task or with a panic suppressed inside.
#[test]
fn a_skip_hides_no_panic_of_a_cleanup() {
    let tests = "\
import std.testing

fn cleans() {
    panic(\"the cleanup fails\")
}

fn skips() {
    defer cleans()
    testing.skip(\"later\")
}

fn failsWhenTold(told: Receiver[Bool]): Int {
    _ = told.receive()
    panic(\"of a job\")
}

fn handles(job: Join[Int], tell: Sender[Bool]) {
    tell.send(true)
    _ = recover { job.wait() }
}

fn failsTwice() {
    defer cleans()
    panic(\"the first of two\")
}

test noRecover {
    skips()
}

test cleanupAround {
    defer cleans()
    _ = recover { testing.skip(\"later\") }
}

test cleanupInside {
    _ = recover { skips() }
}

test inATask {
    _ =
        recover {
            let job = spawn skips()
            job.wait()
        }
}

test failsNow {
    defer cleans()
    _ = recover { testing.failNow(\"given up\") }
}

test handled {
    defer {
        _ = recover { cleans() }
    }
    _ = recover { testing.skip(\"later\") }
}

test handledWithTwo {
    defer {
        _ = recover { failsTwice() }
    }
    testing.skip(\"later\")
}

test handledOfAJob {
    _ =
        recover {
            let (tell, told) = channel[Bool](1)
            let job = spawn failsWhenTold(told)
            defer handles(job, tell)
            testing.skip(\"later\")
        }
}

test handledOfAJobGivenOut {
    let (tell, told) = channel[Bool](1)
    match recover { spawn failsWhenTold(told) } {
        ok(job) => {
            defer handles(job, tell)
            testing.skip(\"later\")
        }
        err(_) => {}
    }
}
";
    let dir = project("skip-cleanups", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    for name in ["noRecover", "cleanupAround", "cleanupInside", "inATask", "failsNow"] {
        let line = format!("app::unit::app::{name} ... FAILED");
        assert!(stdout.contains(&line), "missing {line:?} in {stdout}");
    }
    for name in ["handled", "handledWithTwo", "handledOfAJob", "handledOfAJobGivenOut"] {
        let line = format!("app::unit::app::{name} ... skipped: later");
        assert!(stdout.contains(&line), "missing {line:?} in {stdout}");
    }
    let told = "panic[P0008]: explicit-panic: the cleanup fails";
    assert_eq!(stdout.matches(told).count(), 5, "one of each that fails, in {stdout}");
    let suppressed = stdout.matches(&format!("suppressed while unwinding: {told}")).count();
    assert_eq!(suppressed, 1, "the one after `failNow`, and none after a skip, in {stdout}");
    assert!(stdout.contains("given up"), "{stdout}");
}

/// As a program or a test ends with another panic, that of a job is left to
/// whoever waits for the job: one that a cleanup recovers from its `Join` is
/// not told, and one that goes on from a child to its parent, for which nobody
/// waits, is not told of each.
#[test]
fn a_panic_is_not_told_for_whoever_waits_for_it() {
    let main = "\
import std.console

fn failsWhenTold(told: Receiver[Bool]): Int {
    _ = told.receive()
    panic(\"of a job\")
}

fn handles(job: Join[Int], tell: Sender[Bool]) {
    tell.send(true)
    let got = recover { job.wait() }
    console.println(\"recovered: {got.isErr()}\")
}

fn main() {
    let (tell, told) = channel[Bool](1)
    match recover { spawn failsWhenTold(told) } {
        ok(job) => {
            defer handles(job, tell)
            panic(\"the last\")
        }
        err(_) => {}
    }
}
";
    let tests = "\
import std.testing
import std.time

fn cleans() {
    panic(\"of a child\")
}

fn waits(ready: Sender[Bool]) {
    defer cleans()
    ready.send(true)
    time.sleep(time.hours(1))
}

fn parent(ready: Sender[Bool]) {
    let _job = spawn waits(ready)
    time.sleep(time.hours(1))
}

test failsNow {
    let (ready, told) = channel[Bool](1)
    _ =
        recover {
            let _parent = spawn parent(ready)
            _ = told.receive()
            testing.failNow(\"given up\")
        }
}
";
    let dir = project("told-once", tests);
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["run"]);
    assert_eq!((stdout.as_str(), status), ("recovered: true\n", 101), "{stderr}");
    assert!(stderr.contains("explicit-panic: the last") && !stderr.contains("of a job"), "{stderr}");
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    assert!(stdout.contains("given up") && stdout.matches("explicit-panic: of a child").count() <= 1, "{stdout}");
}

/// A job of the `recover` that a skip leaves panics just before the skip or
/// after it, and is treated the same: a cleanup that waits for it recovers the
/// panic, and the test is skipped, or ends with it, and the test fails.
#[test]
fn a_skip_treats_the_panic_of_a_job_the_same_before_and_after() {
    let tests = "\
import std.sync
import std.testing
import std.time

fn failsWhenTold(told: sync.Atomic[Bool]): Int {
    for not told.load() {
        time.sleep(time.milliseconds(1))
    }
    panic(\"of a job\")
}

fn waitsFor(job: Join[Int], told: sync.Atomic[Bool], recovers: Bool) {
    told.store(true)
    if recovers {
        _ = recover { job.wait() }
    } else {
        _ = job.wait()
    }
}

fn body(before: Bool, recovers: Bool) {
    _ =
        recover {
            let told = sync.Atomic(false)
            let job = spawn failsWhenTold(told)
            defer waitsFor(job, told, recovers)
            // Neither this nor what follows waits or calls, which could take
            // the panic: the job has this long to end. One that needs longer
            // panics after the skip.
            if before {
                told.store(true)
            }
            var turns = 0
            for n in 0..60_000_000 {
                turns = (turns + n) % 1_000_003
            }
            if turns >= 0 {
                testing.skip(\"later\")
            }
        }
}

test recoveredBefore {
    body(true, true)
}

test recoveredAfter {
    body(false, true)
}

test goesOnBefore {
    body(true, false)
}

test goesOnAfter {
    body(false, false)
}
";
    let dir = project("skip-and-job", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    for part in [
        "app::unit::app::recoveredBefore ... skipped: later",
        "app::unit::app::recoveredAfter ... skipped: later",
        "app::unit::app::goesOnBefore ... FAILED",
        "app::unit::app::goesOnAfter ... FAILED",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    let told = stdout.matches("panic[P0008]: explicit-panic: of a job").count();
    assert_eq!(told, 2, "one of each that fails, in {stdout}");
}

/// `testing.failNow` in a cleanup of a panic that a `recover` was to stop
/// ends the test, and that `recover` never has the panic: both are told, and
/// the cleanups that are left run as those of any panic that ends a program,
/// so a task that one starts is waited for.
#[test]
fn fail_now_in_a_cleanup_tells_the_panic_it_ends() {
    let tests = "\
import std.console
import std.testing
import std.time

fn part() {
    // Time is what is under test: a wait that a cancellation would end.
    time.sleep(time.milliseconds(200))
    console.println(\"the task of the cleanup ended its work\")
}

fn givesUp() {
    testing.failNow(\"given up\")
}

test failsNow {
    defer { let _job = spawn part() }
    _ =
        recover {
            defer givesUp()
            panic(\"the first\")
        }
}
";
    let dir = project("fail-now-cleanup", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    for part in [
        "app::unit::app::failsNow ... FAILED",
        "panic[P0007]: assertion-failed: given up",
        "suppressed while unwinding: panic[P0008]: explicit-panic: the first",
        "the task of the cleanup ended its work",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
}

/// A skip ends no cleanup: in a function that a `defer` calls it is a panic,
/// `P2001`, as in the `defer` itself, as a test ends, as the deadline of a
/// `within` unwinds and as a suite tears down (testing 7.4), and in a task
/// that a `defer` starts, or that such a task does. In the body of a test,
/// whose `defer` only cleans, and in a task it starts, it skips.
#[test]
fn a_skip_in_a_cleanup_is_a_panic() {
    let tests = "\
import std.console
import std.testing
import std.time

fn skips() {
    testing.skip(\"late\")
}

test direct {
    defer { testing.skip(\"late\") }
}

test called {
    defer skips()
    console.println(\"the body ended\")
}

test unwinding {
    _ =
        within time.milliseconds(20) {
            defer skips()
            time.sleep(time.hours(1))
        }
}

test started {
    defer { (spawn skips()).wait() }
}

fn starts() {
    (spawn skips()).wait()
}

test startedByAnother {
    defer { (spawn starts()).wait() }
}

test body {
    defer console.println(\"cleaned\")
    skips()
}

test bodysTask {
    defer { (spawn cleans()).wait() }
    (spawn skips()).wait()
}

fn cleans() {
    console.println(\"cleaned\")
}

suite torn {
    defer skips()

    test inside {}
}
";
    let dir = project("skip-in-cleanup", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stderr}");
    for part in [
        "app::unit::app::direct ... FAILED",
        "app::unit::app::called ... FAILED",
        "app::unit::app::unwinding ... FAILED",
        "app::unit::app::started ... FAILED",
        "app::unit::app::startedByAnother ... FAILED",
        "app::unit::app::body ... skipped: late",
        "app::unit::app::bodysTask ... skipped: late",
        "app::unit::app::torn::inside ... ok",
        "app::unit::app::torn (teardown)",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    let panics = stdout.matches("panic[P2001]: test-skip-during-cleanup: late").count();
    assert_eq!(panics, 6, "one of each that skips in a cleanup, in {stdout}");
}

/// Of two tasks of a test that skip, the one that started first gives the
/// reason, whichever skips first (testing 7.4), and the test's own task before
/// any other. The second skips while the first cleans up, which is no cleanup
/// of its own, and its cleanups run. Nor is it a failure of its own once
/// another task panicked, which fails the test.
#[test]
fn of_two_skips_the_first_task_gives_the_reason() {
    let tests = "\
import std.console
import std.testing

fn meets(says: Sender[Bool], hears: Receiver[Bool]) {
    says.send(true)
    _ = hears.receive()
}

fn first(reason: String, says: Sender[Bool], hears: Receiver[Bool]) {
    defer meets(says, hears)
    testing.skip(reason)
}

fn panics(says: Sender[Bool], hears: Receiver[Bool]) {
    defer meets(says, hears)
    panic(\"of a task\")
}

fn second(reason: String, says: Sender[Bool], hears: Receiver[Bool]) {
    _ = hears.receive()
    defer {
        console.println(\"{reason} cleaned\")
        says.send(true)
    }
    testing.skip(reason)
}

test inOrder {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let one = spawn first(\"one\", go, ended)
    let two = spawn second(\"two\", end, going)
    one.wait()
    two.wait()
}

test theOtherWay {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let one = spawn second(\"one\", end, going)
    let two = spawn first(\"two\", go, ended)
    one.wait()
    two.wait()
}

test ownFirst {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let _job = spawn second(\"job\", end, going)
    first(\"own\", go, ended)
}

test ownSecond {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let _job = spawn first(\"job\", go, ended)
    second(\"own\", end, going)
}

test afterAPanic {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let one = spawn panics(go, ended)
    let two = spawn second(\"two\", end, going)
    one.wait()
    two.wait()
}
";
    let dir = project("two-skips", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--show-output"]);
    assert_eq!(status, 1, "{stderr}");
    for part in [
        "app::unit::app::inOrder ... skipped: one",
        "app::unit::app::theOtherWay ... skipped: one",
        "app::unit::app::ownFirst ... skipped: own",
        "app::unit::app::ownSecond ... skipped: own",
        "app::unit::app::afterAPanic ... FAILED",
        "explicit-panic: of a task",
        "0 passed; 1 failed; 4 skipped",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    assert!(!stdout.contains("P2001"), "{stdout}");
    assert_eq!(stdout.matches(" cleaned").count(), 5, "one of each second task, in {stdout}");
}

/// A panic of another task that comes after a skip is what fails the test: it
/// is told as any other, and its code and what it compared are in the report.
#[test]
fn a_panic_after_a_skip_is_told_as_any_other() {
    let tests = "\
import std.testing

fn skips(says: Sender[Bool], hears: Receiver[Bool]) {
    defer {
        says.send(true)
        _ = hears.receive()
    }
    testing.skip(\"later\")
}

fn compares(one: Int, says: Sender[Bool], hears: Receiver[Bool]) {
    defer says.send(true)
    _ = hears.receive()
    assert(one == 2)
}

test bothAtOnce {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let one = spawn skips(go, ended)
    let two = spawn compares(1, end, going)
    one.wait()
    two.wait()
}
";
    let dir = project("panic-after-skip", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--report", "json=report.json"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("panic[P0007]") && !stdout.contains("suppressed"), "{stdout}");
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
    let failure = &report["tests"][0]["attempts"][0]["failure"];
    assert_eq!(failure["code"], "P0007", "{report}");
    assert_eq!(failure["data"]["left"], "1", "{report}");
}

/// A skip hides no panic of another task that nobody recovered, where a
/// `recover` is around both: of a task that the skip cancels, in its cleanup;
/// of a job that ended before the skip, whose panic the `recover` had and had
/// not taken; and of a child of the task that skips, which the `recover` of
/// the test has as the test is cancelled (testing 7.4).
#[test]
fn a_skip_hides_no_panic_of_another_task() {
    let tests = "\
import std.testing
import std.time

fn cleans() {
    panic(\"of another task\")
}

fn waits(ready: Sender[Bool]) {
    defer cleans()
    ready.send(true)
    time.sleep(time.hours(1))
}

fn parent() {
    let (ready, told) = channel[Bool](1)
    let _child = spawn waits(ready)
    _ = told.receive()
    testing.skip(\"later\")
}

test ofACancelledTask {
    _ = recover { parent() }
}

test ofAJobThatEnded {
    _ =
        recover {
            let _job = spawn cleans()
            // Neither this nor what follows waits or calls, which would take
            // the panic: the job has this long to end.
            var turns = 0
            for n in 0..60_000_000 {
                turns = (turns + n) % 1_000_003
            }
            if turns >= 0 {
                testing.skip(\"later\")
            }
        }
}

test ofAChild {
    _ =
        recover {
            let job = spawn parent()
            job.wait()
        }
}

fn goesOn(ready: Sender[Bool]) {
    ready.send(true)
    var n = 0
    for true {
        n = (n + 1) % 1_000
    }
}

/// The five seconds of the cleanups end the program.
test ofACancelledTaskWithOneThatGoesOn {
    _ =
        recover {
            let (ready, told) = channel[Bool](1)
            let _other = spawn goesOn(ready)
            _ = told.receive()
            parent()
        }
}

test after {}
";
    let dir = project("skip-and-others", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    for name in ["ofACancelledTask", "ofAJobThatEnded", "ofAChild", "ofACancelledTaskWithOneThatGoesOn"] {
        let line = format!("app::unit::app::{name} ... FAILED");
        assert!(stdout.contains(&line), "missing {line:?} in {stdout}");
    }
    for part in ["app::unit::app::after ... ok", "1 passed; 4 failed; 0 skipped"] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    let told = stdout.matches("panic[P0008]: explicit-panic: of another task").count();
    assert_eq!(told, 4, "once for each, in {stdout}");
}

/// A panic that nobody reads once a skip ended the test is told as what the test failed
/// by, and not as suppressed as well: that of a job of the `recover` that the skip
/// cancels, and those of two. So it is where no end of the test comes to tell it: a
/// cleanup ends the process, every task waits, or the task that skipped is left running.
#[test]
fn a_panic_after_a_skip_is_told_once() {
    let tests = "\
import std.process
import std.testing
import std.time

fn cleans(text: String) {
    panic(text)
}

fn waits(ready: Sender[Bool], text: String) {
    defer cleans(text)
    ready.send(true)
    time.sleep(time.hours(1))
}

fn skips(go: Receiver[Bool]) {
    _ = go.receive()
    testing.skip(\"later\")
}

test ofAJob {
    let (go, going) = channel[Bool](1)
    let _skips = spawn skips(going)
    _ =
        recover {
            let (ready, told) = channel[Bool](1)
            let _job = spawn waits(ready, \"alone\")
            _ = told.receive()
            go.send(true)
            time.sleep(time.hours(1))
        }
}

test ofTwoJobs {
    let (go, going) = channel[Bool](1)
    let _skips = spawn skips(going)
    _ =
        recover {
            let (ready, told) = channel[Bool](2)
            let _one = spawn waits(ready.copy(), \"one of two\")
            let _two = spawn waits(ready, \"two of two\")
            _ = told.receive()
            _ = told.receive()
            go.send(true)
            time.sleep(time.hours(1))
        }
}

/// The `recover` has a job that panics as it is cancelled.
fn holds(go: Sender[Bool], text: String) {
    _ =
        recover {
            let (ready, told) = channel[Bool](1)
            let _job = spawn waits(ready, text)
            _ = told.receive()
            go.send(true)
            time.sleep(time.hours(1))
        }
}

fn exits() {
    process.exit(0)
}

test beforeAnExit {
    let (go, going) = channel[Bool](1)
    let _skips = spawn skips(going)
    defer exits()
    holds(go, \"before an exit\")
}

/// Its cleanup says that it skipped, and ends once it is told.
fn skipsAndWaits(go: Receiver[Bool], skipped: Sender[Bool], end: Receiver[Bool]) {
    _ = go.receive()
    defer {
        skipped.send(true)
        _ = end.receive()
    }
    testing.skip(\"later\")
}

test beforeADeadlock {
    let (go, going) = channel[Bool](1)
    let (skipped, told) = channel[Bool](1)
    let (_keep, end) = channel[Bool](1)
    let _skips = spawn skipsAndWaits(going, skipped, end)
    let job = spawn holds(go, \"before a deadlock\")
    _ = told.receive()
    job.cancel()
}

test beforeATaskIsLeft {
    let (go, going) = channel[Bool](1)
    let (skipped, told) = channel[Bool](1)
    let (_keep, end) = channel[Bool](1)
    (spawn skipsAndWaits(going, skipped, end)).detach()
    let job = spawn holds(go, \"before a task is left\")
    _ = told.receive()
    job.cancel()
}
";
    let dir = project("skip-and-once", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("0 passed; 5 failed; 0 skipped"), "{stdout}");
    let ends = ["before an exit", "before a deadlock", "before a task is left"];
    for text in ["alone", "one of two", "two of two"].into_iter().chain(ends) {
        let told = stdout.matches(&format!("panic[P0008]: explicit-panic: {text}\n")).count();
        assert_eq!(told, 1, "of {text:?}, in {stdout}");
    }
}

/// So is the panic of a test of a suite whose setup has a task that skipped and still
/// cleans up, though another test of it starts next.
#[test]
fn a_panic_in_a_suite_that_skipped_is_told_once() {
    let tests = "\
import std.sync
import std.testing
import std.time

fn cleans(text: String) {
    panic(text)
}

fn waits(ready: Sender[Bool], text: String) {
    defer cleans(text)
    ready.send(true)
    time.sleep(time.hours(1))
}

/// The `recover` has a job that panics as it is cancelled.
fn holds(ready: Sender[Bool], text: String) {
    _ =
        recover {
            let _job = spawn waits(ready, text)
            time.sleep(time.hours(1))
        }
}

/// Its cleanup says that it skipped, and ends once it is told.
fn skipsAndWaits(skipped: sync.Barrier, end: sync.Barrier) {
    defer {
        _ = skipped.wait()
        _ = end.wait()
    }
    testing.skip(\"later\")
}

suite whole {
    let skipped = sync.Barrier(2)
    let end = sync.Barrier(2)
    let _skips = spawn skipsAndWaits(skipped, end)

    test first {
        _ = skipped.wait()
        let (ready, runs) = channel[Bool](1)
        let job = spawn holds(ready, \"of a member\")
        _ = runs.receive()
        job.cancel()
    }

    test second {
        _ = end.wait()
        time.sleep(time.hours(1))
    }
}
";
    let dir = project("skip-and-suite", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("app::unit::app::whole::first ... FAILED"), "{stdout}");
    let told = stdout.matches("panic[P0008]: explicit-panic: of a member\n").count();
    assert_eq!(told, 1, "{stdout}");
}

/// A panic of another task is not told for a skip where somebody had it, by a
/// wait or as its `recover`, also after the skip and with another suppressed
/// or going on from it; nor is the deadline of a `within`, nor what an earlier
/// test of the worker left.
#[test]
fn a_skip_tells_no_panic_that_somebody_had() {
    let tests = "\
import std.testing
import std.time

fn fails(text: String): Int {
    panic(text)
}

fn failsWhenTold(told: Receiver[Bool]): Int {
    _ = told.receive()
    panic(\"once told\")
}

fn resumes(): Int {
    match recover { (spawn fails(\"first\")).wait() } {
        ok(n) => n
        err(p) => p.resume()
    }
}

fn reads(job: Join[Int]) {
    assert((recover { job.wait() }).isErr())
}

/// Two jobs panic: the `recover` gives one, and the other is suppressed.
fn both(): Array[Join[Int]] {
    let jobs = [spawn fails(\"one\"), spawn fails(\"two\")]
    let given =
        recover {
            let three = spawn fails(\"three\")
            let four = spawn fails(\"four\")
            three.wait() + four.wait()
        }
    assert(given.isErr())
    jobs
}

test earlier {
    let outer = recover { both().length() }
    assert(outer.isErr())
}

test ofAnEarlierTest {
    testing.skip(\"later\")
}

test ofTheSameTest {
    let outer = recover { both().length() }
    assert(outer.isErr())
    testing.skip(\"later\")
}

test theDeadline {
    let cut =
        within time.milliseconds(5) {
            let job = spawn time.sleep(time.hours(1))
            job.wait()
        }
    assert(cut.isErr())
    testing.skip(\"later\")
}

test resumed {
    assert((recover { (spawn resumes()).wait() }).isErr())
    testing.skip(\"later\")
}

test resumedInACleanup {
    defer {
        assert((recover { (spawn resumes()).wait() }).isErr())
    }
    testing.skip(\"later\")
}

test readInACleanup {
    _ =
        recover {
            let (tell, told) = channel[Bool](1)
            let job = spawn failsWhenTold(told)
            defer {
                tell.send(true)
                assert((recover { job.wait() }).isErr())
            }
            testing.skip(\"later\")
        }
}

test readByItsCopy {
    _ =
        recover {
            let job = spawn fails(\"a copy\")
            defer reads(job)
            testing.skip(\"later\")
        }
}

/// Two jobs panic in a `recover` that nothing else ends.
fn two(): Bool {
    let given =
        recover {
            let three = spawn fails(\"three\")
            let four = spawn fails(\"four\")
            three.wait() + four.wait()
        }
    given.isErr()
}

test twoInACleanup {
    defer {
        assert(two())
    }
    testing.skip(\"later\")
}

fn skips(says: Sender[Bool], hears: Receiver[Bool]) {
    defer {
        says.send(true)
        _ = hears.receive()
    }
    testing.skip(\"later\")
}

test twoInATaskNotYetCancelled {
    let (go, going) = channel[Bool](1)
    let (end, ended) = channel[Bool](1)
    let one = spawn skips(go, ended)
    _ = going.receive()
    assert(two())
    end.send(true)
    one.wait()
}

/// Those of a group let go of on the way to the `recover` are suppressed.
fn waitsForFour() {
    var group = Group[Int]()
    for n in 0..4 {
        group.add(spawn fails(\"of a group {n}\"))
    }
    group.wait()
}

test aGroupInACleanup {
    defer {
        assert((recover { waitsForFour() }).isErr())
    }
    testing.skip(\"later\")
}

/// The task has no `recover`: whoever waits for it has its panic.
test aGroupInATaskOfACleanup {
    defer {
        assert((recover { (spawn waitsForFour()).wait() }).isErr())
    }
    testing.skip(\"later\")
}

fn waitsInItsCleanup() {
    defer {
        _ = (spawn fails(\"of a job\")).wait()
    }
    panic(\"the first\")
}

/// A wait gives the panic in the cleanup of another, which it ends.
test aWaitInTheCleanupOfAPanic {
    defer {
        assert((recover { waitsInItsCleanup() }).isErr())
    }
    testing.skip(\"later\")
}
";
    let dir = project("skip-and-heard", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("1 passed; 0 failed; 12 skipped"), "{stdout}");
}

/// A skip counts once the cleanups after it are over (testing 7.4). Where the process
/// ends before, by itself, by a deadlock or by an overflow of the stack, the test fails as
/// it does with no skip; and with it the panic of a job that the
/// `recover` it skipped in holds, which no task of the program is left to tell.
#[test]
fn a_skip_whose_cleanups_do_not_end_is_none() {
    let tests = "\
import std.process
import std.testing
import std.time

fn exits() {
    process.exit(0)
}

fn waitsForEver() {
    let (_keep, end) = channel[Bool](1)
    _ = end.receive()
}

fn deep(n: Int): Int {
    if n < 0 {
        return 0
    }
    deep(n + 1) + 1
}

fn overflows() {
    _ = deep(0)
}

fn fails(text: String): Int {
    panic(text)
}

fn holdsAndSkips(text: String) {
    _ =
        recover {
            let _job = spawn fails(text)
            // Neither this nor what follows waits or calls, which would take
            // the panic: the job has this long to end.
            var turns = 0
            for n in 0..60_000_000 {
                turns = (turns + n) % 1_000_003
            }
            if turns >= 0 {
                testing.skip(\"later\")
            }
        }
}

test exit {
    defer exits()
    testing.skip(\"later\")
}

test deadlock {
    defer waitsForEver()
    testing.skip(\"later\")
}

test overflow {
    defer overflows()
    testing.skip(\"later\")
}

test heldAtAnExit {
    defer exits()
    holdsAndSkips(\"held at an exit\")
}

test heldAtADeadlock {
    defer waitsForEver()
    holdsAndSkips(\"held at a deadlock\")
}

test heldAtAnOverflow {
    defer overflows()
    holdsAndSkips(\"held at an overflow\")
}
";
    let dir = project("skip-and-forced-end", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("0 passed; 6 failed; 0 skipped"), "{stdout}");
    for name in ["exit", "deadlock", "overflow"] {
        let line = format!("app::unit::app::{name} ... CRASHED");
        assert!(stdout.contains(&line), "missing {line:?} in {stdout}");
    }
    let skipped = stdout.matches("\nthe test had skipped, and its cleanups were not over\n").count();
    assert_eq!(skipped, 3, "one of each that no panic fails, in {stdout}");
    for text in ["held at an exit", "held at a deadlock", "held at an overflow"] {
        let told = stdout.matches(&format!("panic[P0008]: explicit-panic: {text}\n")).count();
        assert_eq!(told, 1, "of {text:?}, in {stdout}");
    }
}

/// So does one that the runner's limit ends as it cleans up, which has no way to tell
/// anything: the panic that its `recover` holds is what it failed with.
#[test]
fn a_skip_whose_cleanups_the_limit_ends_is_none() {
    let tests = "\
import std.testing
import std.time

fn sleeps() {
    _ = within time.hours(2) { time.sleep(time.hours(1)) }
}

fn fails(): Int {
    panic(\"held at the limit\")
}

test alone {
    defer sleeps()
    testing.skip(\"later\")
}

test held {
    defer sleeps()
    _ =
        recover {
            let _job = spawn fails()
            // Neither this nor what follows waits or calls, which would take
            // the panic: the job has this long to end.
            var turns = 0
            for n in 0..60_000_000 {
                turns = (turns + n) % 1_000_003
            }
            if turns >= 0 {
                testing.skip(\"later\")
            }
        }
}
";
    let dir = project("skip-and-limit", tests);
    // Time is what is under test: the limit, which leaves a slow machine the time to
    // skip first. In one order, as each other one would run into it too.
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "30", "--schedules", "1", "--jobs", "2"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    for part in [
        "app::unit::app::alone ... TIMEOUT",
        "\nthe test had skipped, and its cleanups were not over\n",
        "app::unit::app::held ... FAILED",
        "0 passed; 2 failed; 0 skipped",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    let told = stdout.matches("panic[P0008]: explicit-panic: held at the limit\n").count();
    assert_eq!(told, 1, "{stdout}");
}

/// Nor is a panic lost that the task of a suite holds, which skipped and still cleans
/// up, where another test of the suite starts meanwhile.
#[test]
fn a_panic_that_a_suite_holds_outlives_its_tests() {
    let tests = "\
import std.sync
import std.testing

fn fails(): Int {
    panic(\"held by a suite\")
}

fn holds(skipped: sync.Barrier, end: sync.Barrier) {
    defer {
        _ = skipped.wait()
        _ = end.wait()
    }
    _ =
        recover {
            let _job = spawn fails()
            // Neither this nor what follows waits or calls, which would take
            // the panic: the job has this long to end.
            var turns = 0
            for n in 0..60_000_000 {
                turns = (turns + n) % 1_000_003
            }
            if turns >= 0 {
                testing.skip(\"later\")
            }
        }
}

suite whole {
    let skipped = sync.Barrier(2)
    let end = sync.Barrier(2)
    let _holds = spawn holds(skipped, end)
    _ = skipped.wait()

    test first {}

    test second {
        _ = end.wait()
    }
}
";
    let dir = project("skip-and-suite-holds", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let told = stdout.matches("panic[P0008]: explicit-panic: held by a suite\n").count();
    assert_eq!(told, 1, "{stdout}");
}

/// A test run alone under the debugger, or in the editor, whose suite fails says so with
/// the panic, in the suite's setup, where the test never starts, and in its teardown.
#[test]
fn a_debugged_test_tells_the_panic_of_its_suite() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let tests = "\
fn fails(where: String) {
    panic(\"in the {where}\")
}

suite before {
    fails(\"setup\")

    test never {}
}

suite after {
    defer fails(\"teardown\")

    test passes {}
}
";
    let dir = project("debugs-suite-panics", tests);
    let debugged = |test: &str| {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--test", test])
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // It stops as the panic is raised.
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\ncontinue\n").unwrap();
        let run = child.wait_with_output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr))
    };
    let said = debugged("app::unit::app::before::never");
    let failed = "a suite around the test failed: panic[P0008]: explicit-panic: in the";
    assert_eq!(said.matches(&format!("{failed} setup")).count(), 1, "{said}");
    assert!(!said.contains("the test passed") && !said.contains('\x1e'), "{said}");
    let said = debugged("app::unit::app::after::passes");
    assert_eq!(said.matches(&format!("{failed} teardown")).count(), 1, "{said}");
    assert!(said.contains("the test passed") && !said.contains('\x1e'), "{said}");
}

/// The panic of a job of a suite, which ended in the suite's setup, ends the program in
/// the test that runs as somebody waits for the job, and fails that one. Where a skip
/// cancels who has it and nobody reads it, it fails the suite, whose setup was done.
/// Neither blocks the tests that are left (testing 7.3).
#[test]
fn a_panic_of_a_suite_blocks_none_of_its_tests() {
    let tests = "\
import std.diagnostics
import std.sync
import std.testing
import std.time

fn alive(): Int {
    for metric in diagnostics.metrics() {
        if metric.name == \"tasks.live\" {
            return metric.value
        }
    }
    panic(\"no count of the tasks\")
}

fn fails(left: sync.Barrier): Int {
    _ = left.wait()
    panic(\"of the suite\")
}

/// Its job ends with a panic once it left the `recover`, and this waits for it once it
/// is `asked`; or once it is cancelled, in a `recover` that nobody reads then.
fn serves(ends: sync.Barrier, asked: sync.Barrier, cancelled: Bool) {
    let left = sync.Barrier(2)
    match recover { spawn fails(left) } {
        ok(job) => {
            _ = left.wait()
            if cancelled {
                _ =
                    recover {
                        defer {
                            _ = job.wait()
                        }
                        _ = ends.wait()
                        time.sleep(time.hours(1))
                    }
            } else {
                _ = ends.wait()
                _ = asked.wait()
                _ = job.wait()
            }
        }
        err(_) => {}
    }
}

/// Starts it, and goes on once its job ended.
fn serve(asked: sync.Barrier, cancelled: Bool) {
    let before = alive()
    let ends = sync.Barrier(2)
    (spawn serves(ends, asked, cancelled)).detach()
    _ = ends.wait()
    for alive() > before + 1 {
        time.sleep(time.milliseconds(1))
    }
}

suite waited {
    let asked = sync.Barrier(2)
    serve(asked, false)

    test first {}

    test second {
        _ = asked.wait()
        time.sleep(time.hours(1))
    }

    test third {}
}

suite skipped {
    serve(sync.Barrier(2), true)

    test first {}

    test second {
        testing.skip(\"later\")
    }

    test third {}
}
";
    let dir = project("panic-of-a-suite", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "1"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    for part in [
        "waited::first ... ok",
        "waited::second ... FAILED",
        "waited::third ... ok",
        "skipped::first ... ok",
        "skipped::second ... skipped: later",
        "skipped::third ... ok",
        "0 blocked",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}{stderr}");
    }
    let panic = "panic[P0008]: explicit-panic: of the suite\n";
    let of = |entry: &str| stdout.split(entry).nth(1).and_then(|rest| rest.split("\n--- ").next()).unwrap_or_default();
    let second = of("--- app::unit::app::waited::second\n");
    assert!(second.starts_with(panic), "{stdout}");
    // Its setup ran again for the third test, and nothing failed then (9.1).
    let suite = of("--- suite app::unit::app::skipped (flaky: it passed after failing)\n");
    assert!(suite.contains(panic) && !stdout.contains("(setup)"), "{stdout}");
}

/// A test that a skip ended fails once by one panic: where a cleanup waits for a job
/// behind another panic of its task, which is written as suppressed as it comes, before
/// anyone knows whether somebody reads it; and where the `recover` of a job let go of its
/// panic, and a cleanup with none waits for that job.
#[test]
fn a_test_that_skipped_fails_once_by_one_panic() {
    let tests = "\
import std.testing
import std.time

fn cleans(text: String) {
    panic(text)
}

fn waits(ready: Sender[Bool], text: String) {
    defer cleans(text)
    ready.send(true)
    time.sleep(time.hours(1))
}

fn skips(go: Receiver[Bool]) {
    _ = go.receive()
    testing.skip(\"later\")
}

/// The first cleanup panics, and the second waits for a job that did, behind it.
/// Nobody reads what the `recover` has, as the skip cancels its task.
fn waitsBehindAnother(ready: Sender[Bool]) {
    _ =
        recover {
            let (runs, running) = channel[Bool](1)
            let job = spawn waits(runs, \"of a job\")
            _ = running.receive()
            defer {
                // The skip cancels the job too, which has this long to panic. One
                // that needs longer panics as it is waited for.
                var turns = 0
                for n in 0..60_000_000 {
                    turns = (turns + n) % 1_000_003
                }
                if turns >= 0 {
                    job.wait()
                }
            }
            defer cleans(\"the first\")
            ready.send(true)
            time.sleep(time.hours(1))
        }
}

test behindAnother {
    _ =
        recover {
            let (ready, told) = channel[Bool](1)
            let _task = spawn waitsBehindAnother(ready)
            _ = told.receive()
            testing.skip(\"later\")
        }
}

test ofItsRecover {
    let (go, going) = channel[Bool](1)
    let (gives, given) = channel[Join[Unit]](1)
    let _skips = spawn skips(going)
    defer {
        match given.receive() {
            some(job) => job.wait()
            none => {}
        }
    }
    _ =
        recover {
            let (ready, told) = channel[Bool](1)
            gives.send(spawn waits(ready, \"let go of\"))
            _ = told.receive()
            go.send(true)
            time.sleep(time.hours(1))
        }
}
";
    let dir = project("skip-and-one-panic", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    for text in ["of a job", "let go of"] {
        let told = stdout.matches(&format!("explicit-panic: {text}\n")).count();
        assert_eq!(told, 1, "of {text:?}, in {stdout}");
    }
}

#[test]
fn rejects_wrong_tests() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("testing-errors");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"wrong\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    let tests = "\
test same {}

test same {}

suite empty {}

suite captures {
    var counter = 0
    let fine = 1

    test usesVar {
        assert(counter + fine == 1)
    }
}

suite returns {
    return

    test unreachable {}
}
";
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    let (_, stderr, status) = tondo(&dir, &["test"]);
    let codes: Vec<&str> = stderr.lines().filter_map(|l| l.strip_prefix("error[")?.split(']').next()).collect();
    assert_eq!(codes, ["E2002", "E2004", "E2005", "E1205"], "{stderr}");
    assert_eq!(status, 1);
    // A test in a production file, and `std.testing` there.
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n\ntest misplaced {}\n").unwrap();
    let (_, stderr, _) = tondo(&dir, &["test"]);
    assert!(stderr.contains("error[E2001]"), "{stderr}");
    std::fs::write(dir.join("src/main.to"), "import std.testing\n\nfn main() {}\n").unwrap();
    let (_, stderr, _) = tondo(&dir, &["check"]);
    assert!(stderr.contains("error[E2003]"), "{stderr}");
}

/// `testing.fuzz` (testing 10.6) without `--fuzz`: each seed, then each
/// input of the fuzz store, as a test of regression.
#[test]
fn fuzz_tests_run_their_seeds_and_stored_inputs() {
    let tests = "\
import std.testing

fn middle(values: Array[Int]): Int {
    values[values.length() / 2]
}

test findsTheMiddle {
    testing.fuzz(\"middle\", [[1, 2, 3], [4]], (values: Array[Int]) {
        _ = middle(values)
    })
}

test parsesNumbers {
    testing.fuzz(\"parse\", [\"12\", \"x\"], (text: String) {
        _ = Int.parse(text)?
    })?
}

test namesTwice {
    testing.fuzz(\"same\", [1], (n: Int) { assert(n > 0) })
    testing.fuzz(\"same\", [2], (n: Int) { assert(n > 0) })
}

test plain {}
";
    let dir = project("fuzz-regression", tests);
    let (stdout, _, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}");
    for part in [
        "test app::unit::app::findsTheMiddle ... ok\n",
        "fuzz `parse` failed with seed 1:\n  \"x\"\n",
        "panic[P2010]: test-fuzz-conflict: this test already calls `testing.fuzz` with the name \"same\"",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    // An input that failed before is in the store, and runs every time.
    let store = dir.join("fuzz/unit/app/findsTheMiddle/middle");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("0123456789abcdef.json"), "[]").unwrap();
    let exact = ["test", "--exact", "app::unit::app::findsTheMiddle"];
    let (stdout, _, status) = tondo(&dir, &exact);
    assert_eq!(status, 1, "{stdout}");
    let file = "fuzz/unit/app/findsTheMiddle/middle/0123456789abcdef.json";
    assert!(stdout.contains("index 0 is out of bounds"), "{stdout}");
    assert!(stdout.contains(&format!("fuzz `middle` failed with its input in {file}:\n  []\n")), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &[&exact[..], &["--test-format", "json"]].concat());
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["fuzz"], serde_json::Value::Null);
    let calls = &report["tests"][0]["attempts"][0]["fuzz"];
    assert_eq!(calls[0]["name"], "middle", "{calls}");
    assert_eq!(calls[0]["inputs"], 3, "{calls}");
    assert_eq!(calls[0]["input"]["json"], "[]", "{calls}");
    assert_eq!(calls[0]["input"]["file"], file, "{calls}");
    // One that no longer reads as the input says so, and where it is.
    std::fs::write(store.join("0123456789abcdef.json"), "\"text\"").unwrap();
    let (stdout, _, _) = tondo(&dir, &exact);
    assert!(stdout.contains(&format!("panic[P2011]: test-fuzz-input-invalid: {file} does not read")), "{stdout}");
    // The list says which tests fuzz.
    let (stdout, _, _) = tondo(&dir, &["test", "--list", "--test-format", "json"]);
    let list: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let marked: Vec<(&str, bool)> = list["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["fuzz"].as_bool().unwrap()))
        .collect();
    assert_eq!(marked, [("findsTheMiddle", true), ("namesTwice", true), ("parsesNumbers", true), ("plain", false)]);
    // Only a test's own body fuzzes.
    std::fs::write(
        dir.join("src/main_test.to"),
        "import std.testing\n\nfn helper() {\n    testing.fuzz(\"x\", [1], (n: Int) {})\n}\n\ntest uses {\n    helper()\n}\n",
    )
    .unwrap();
    let (_, stderr, _) = tondo(&dir, &["test"]);
    assert!(stderr.contains("error[E2007]"), "{stderr}");
}

/// `tondo test --fuzz` (testing 10.6): the search finds an input that only
/// counting what runs leads to, keeps it in the store, and `tondo test`
/// fails with it from then on; a search that finds none ends in time.
#[test]
fn fuzz_search_changes_bytes() {
    let code = "\
pub fn header(data: Array[Byte]): Int {
    if data.length() > 1 and data[0] == Byte(255u8) and data[1] == Byte(128u8) {
        let empty: Array[Int] = []
        return empty[0]
    }
    data.length()
}

fn main() {}
";
    let tests = "\
import std.testing

test readsHeaders {
    testing.fuzz(\"header\", [[Byte(1u8)]], (data: Array[Byte]) {
        assert(header(data) >= 0)
    })
}
";
    let dir = project("fuzz-bytes", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--fuzz", "--fuzz-time", "60"]);
    assert_eq!(status, 1, "{stdout}");
    let store = dir.join("fuzz/unit/app/readsHeaders/header");
    let saved: Vec<_> = std::fs::read_dir(&store).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(std::fs::read_to_string(&saved[0]).unwrap(), "[255,128]", "{stdout}");
}

/// A project named from another directory keeps its corpus in its own
/// target, as one tested from its directory does.
#[test]
fn fuzz_search_keeps_its_corpus_where_the_project_is() {
    let tests = "\
import std.testing

test grows {
    testing.fuzz(\"sizes\", [0], (n: Int) {
        if n > 10 {
            assert(n > 0)
        } else if n < -10 {
            assert(n < 0)
        }
    })
}
";
    let dir = project("fuzz-elsewhere", tests);
    let (stdout, _, status) = tondo(dir.parent().unwrap(), &["test", "fuzz-elsewhere", "--fuzz", "--fuzz-time", "1"]);
    assert_eq!(status, 0, "{stdout}");
    assert!(dir.join("target/fuzz").is_dir(), "{stdout}");
    assert!(!dir.join("fuzz-elsewhere").exists(), "the corpus went to fuzz-elsewhere/fuzz-elsewhere: {stdout}");
}

/// A function that fails on a text with more than three `[`, and the test
/// that searches it from two seeds that do not.
const DEPTH: &str = "\
pub fn depth(text: String): Int {
    var open = 0
    for c in text.chars() {
        if c == '[' {
            open += 1
        }
    }
    if open > 3 {
        let empty: Array[Int] = []
        return empty[0]
    }
    open
}

fn main() {}
";

const DEPTH_TESTS: &str = "\
import std.testing

test measuresDepth {
    testing.fuzz(\"depth\", [\"[a]\", \"b\"], (text: String) {
        assert(depth(text) >= 0)
    })
}

test plain {}
";

#[test]
fn fuzz_search_finds_inputs_that_fail() {
    // The code it tries is the project's, whose runs count.
    let (code, tests) = (DEPTH, DEPTH_TESTS);
    let dir = project("fuzz-search", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--fuzz", "--fuzz-time", "60"]);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.starts_with("fuzzing 1 call on 1 worker for 1:00\n"), "{stdout}");
    assert!(stdout.contains("test app::unit::app::measuresDepth ... FAILED\n  depth  "), "{stdout}");
    assert!(stdout.contains("index 0 is out of bounds"), "{stdout}");
    assert!(!stdout.contains("app::plain"), "only the tests that fuzz search: {stdout}");
    let store = dir.join("fuzz/unit/app/measuresDepth/depth");
    let saved: Vec<_> = std::fs::read_dir(&store).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(saved.len(), 1, "{saved:?}\n{stdout}");
    // Reduced, as json.encode writes it, with how to run it again; the
    // report says how far the reduction went. Where workers start slowly,
    // its 30 seconds may end first, and the report says so: what it saved
    // then still fails, and is shorter than what the search found.
    let input = std::fs::read_to_string(&saved[0]).unwrap();
    if stdout.contains(" bytes before its 30 seconds ended:\n") {
        assert!(input.matches('[').count() > 3 && stdout.contains(", reduced from "), "{stdout}");
    } else {
        assert_eq!(input, "\"[[[[\"", "{stdout}");
    }
    assert!(stdout.contains(&format!(":\n  {input}\nsaved in fuzz/unit/app/measuresDepth/depth/")), "{stdout}");
    assert!(stdout.contains("reproduce: tondo test --exact app::unit::app::measuresDepth\n"), "{stdout}");
    assert!(stdout.contains("debug:     tondo debug --test app::unit::app::measuresDepth\n"), "{stdout}");
    assert!(dir.join("target/fuzz/unit/app/measuresDepth/depth").is_dir(), "{stdout}");
    // The debugger runs the test alone, with the input, and stops where it
    // panics.
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--test", "app::unit::app::measuresDepth"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), b"continue\nquit\n").unwrap();
    let output = debugger.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("stopped at src/main.to:10 in depth (panic[P0001]"), "{said}");
    // From now on, the input that failed fails the test.
    let (stdout, _, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("fuzz `depth` failed with its input in fuzz/unit/app/measuresDepth/depth/"), "{stdout}");
    // Fixed, a search that finds nothing ends when its time does.
    std::fs::remove_dir_all(dir.join("fuzz")).unwrap();
    std::fs::write(dir.join("src/main.to"), code.replace("open > 3", "open > 1000000")).unwrap();
    let args = ["test", "--fuzz", "--fuzz-time", "1", "--jobs", "2", "--test-format", "json"];
    let (stdout, _, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["fuzz"]["time_ms"], 1000, "{report}");
    let call = &report["tests"][0]["attempts"][0]["fuzz"][0];
    assert!(call["search"]["corpus"].as_u64().unwrap() > 0, "{call}");
    assert!(call["search"]["coverage"]["reached"].as_u64().unwrap() > 0, "{call}");
    assert_eq!(call["input"], serde_json::Value::Null, "{call}");
    // Its flags go with --fuzz, and --fuzz goes alone.
    let (_, stderr, _) = tondo(&dir, &["test", "--fuzz-time", "1"]);
    assert!(stderr.contains("--fuzz-time is about the search of fuzz tests: it goes with --fuzz"), "{stderr}");
    let (_, stderr, _) = tondo(&dir, &["test", "--fuzz", "--bench"]);
    assert!(stderr.contains("--fuzz searches for inputs that fail; it does not go with --bench"), "{stderr}");
}

/// A worker that searches looks at the clock every 64 inputs, and a timed
/// search goes on past that first look until its time ends, by the clock
/// `tondo test` and its workers share (testing 10.6). The body counts its
/// calls instead of reading its input: it holds the search's clock, not
/// how far the search reaches, and fails at its 199th input on any machine.
/// A worker that took its time as already past stops at the look, at 64
/// inputs, with nothing found. A failure that is no timeout is taken as
/// the worker found it, and its reduction keeps it when no fresh worker,
/// whose count starts again, fails with it.
#[test]
fn a_timed_search_goes_on_past_its_first_look_of_the_clock() {
    let tests = "\
import std.sync
import std.testing

test counts {
    let calls = sync.Atomic(0)
    testing.fuzz(\"count\", [\"a\"], (_: String) {
        assert(calls.add(1) < 199)
    })
}
";
    let dir = project("fuzz-past-a-look", tests);
    let args = ["test", "--fuzz", "--fuzz-time", "60", "--test-format", "json"];
    let (stdout, _, status) = tondo(&dir, &args);
    assert_eq!(status, 1, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let call = &report["tests"][0]["attempts"][0]["fuzz"][0];
    assert!(call["input"]["json"].is_string(), "{call}");
    assert!(call["inputs"].as_u64().unwrap() > 64, "{call}");
}

/// A reduction takes out runs of a text, halves before single characters,
/// so that its rounds, each a worker started, grow with the logarithm of
/// the text's length (testing 10.6). The input of 31 characters that
/// failed on a runner whose workers start slowly, three brackets at its
/// start and one near its end, took 27 rounds one character at a time,
/// and the 30 seconds ended first. Put in the corpus, the search fails at
/// once with a variant of it. A search that met the four brackets alone, as
/// one did once, would leave nothing to reduce, so while it searches only a
/// long text fails. The case counts the workers that replay candidates, which
/// `TONDO_FUZZ_REPLAY` marks, and no clock: where the 30 seconds end first, by
/// what the rounds there were took out.
#[test]
fn a_reduction_takes_out_runs_in_few_rounds() {
    let tests = "\
import std.env
import std.testing

test measuresDepth {
    let reduces = env.get(\"TONDO_FUZZ_REPLAY\").isSome()
    testing.fuzz(\"depth\", [\"[a]\", \"b\"], (text: String) {
        if reduces or text.length() >= 20 {
            assert(depth(text) >= 0)
        }
    })
}
";
    let dir = project("fuzz-runs", tests);
    std::fs::write(dir.join("src/main.to"), DEPTH).unwrap();
    let corpus = dir.join("target/fuzz/unit/app/measuresDepth/depth");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("found.json"), "\"[[[askrnd of the ar asray&e[B1 \"").unwrap();
    let starts = dir.join("starts");
    let wrapper = dir.join("wrapper");
    let script = format!("#!/bin/sh\n[ -n \"$TONDO_FUZZ_REPLAY\" ] && echo >> {}\nexec \"$@\"\n", starts.display());
    common::script(&wrapper, &script);
    let args = ["test", "--fuzz", "--fuzz-time", "60", "--exec", wrapper.to_str().unwrap()];
    let (stdout, _, status) = tondo(&dir, &args);
    assert_eq!(status, 1, "{stdout}");
    let rounds = std::fs::read_to_string(&starts).unwrap().lines().count();
    // Where the 30 seconds ended first: the first round replays the input as
    // found, and one character a round takes out fewer bytes than there were
    // rounds. A machine that ran that round alone shows nothing of the rest.
    if let Some((before, _)) = stdout.split_once(" before its 30 seconds ended:\n") {
        let sizes = before.rsplit_once(", reduced from ").and_then(|(_, sizes)| sizes.strip_suffix(" bytes"));
        let sizes: Vec<usize> = sizes.map_or(Vec::new(), |s| s.split(" to ").map(|n| n.parse().unwrap()).collect());
        let taken = if let [from, to] = sizes[..] { from - to } else { 0 };
        assert!(taken > rounds || rounds < 2, "{taken} bytes in {rounds} rounds\n{stdout}");
        return;
    }
    assert!(stdout.contains(" to 6 bytes:\n  \"[[[[\"\n"), "{stdout}");
    // The search finds a variant of it, never the same twice; by runs, each
    // takes at most 11 rounds with the first, which replays it as found,
    // where one character a round took 28 for most of them.
    assert!(rounds < 16, "{rounds} rounds\n{stdout}");
}

/// The search takes values from the code: its literals, and what its
/// comparisons meet, as a number no literal holds (testing 10.6).
#[test]
fn fuzz_search_takes_values_from_the_code() {
    let code = "\
fn secret(): Int {
    3001 * 17
}

pub fn version(n: Int): Int {
    if n == secret() {
        let empty: Array[Int] = []
        return empty[1]
    }
    n
}

pub fn command(text: String): Int {
    if text == \"deploy-now\" {
        let empty: Array[Int] = []
        return empty[0]
    }
    0
}

fn main() {}
";
    let tests = "\
import std.testing

test versions {
    testing.fuzz(\"version\", [1], (n: Int) { _ = version(n) })
}

test commands {
    testing.fuzz(\"command\", [\"stop\"], (text: String) { _ = command(text) })
}
";
    let dir = project("fuzz-values", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--fuzz", "--fuzz-time", "60", "--jobs", "2"]);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("saved in fuzz/unit/app/versions/version/"), "{stdout}");
    assert!(stdout.contains(":\n  51017\n"), "{stdout}");
    assert!(stdout.contains(":\n  \"deploy-now\"\n"), "{stdout}");
}

/// An input that runs too long, holds too much or crashes the worker
/// fails as such, and is kept as any other (testing 10.6).
#[test]
fn fuzz_search_ends_inputs_past_their_limits() {
    let code = "\
pub fn spin(n: Int): Int {
    if n == 777 {
        var i = 0
        for {
            i = (i + 1) % 1000
        }
    }
    n
}

pub fn grow(n: Int): Int {
    if n == 4242 {
        var big: Array[Int] = []
        for {
            big.push(1)
        }
    }
    n
}

extern fn abort(): Never

pub fn deep(n: Int): Int {
    if n == 99 {
        unsafe { abort() }
    }
    n
}

fn main() {}
";
    let tests = "\
import std.testing

test spins {
    testing.fuzz(\"spin\", [1], (n: Int) { _ = spin(n) })
}

test grows {
    testing.fuzz(\"grow\", [1], (n: Int) { _ = grow(n) })
}

test deepens {
    testing.fuzz(\"deep\", [1], (n: Int) { _ = deep(n) })
}
";
    let dir = project("fuzz-limits", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    // An input that hangs, alone, with a short limit.
    let spins = ["test", "--fuzz", "--fuzz-time", "120", "--fuzz-timeout", "0.5", "--exact", "app::unit::app::spins"];
    let (stdout, _, status) = tondo(&dir, &spins);
    assert_eq!(status, 1, "{stdout}");
    for part in [
        "test app::unit::app::spins ... TIMEOUT\n",
        "an input ran longer than --fuzz-timeout, 0.5s\nfuzz `spin` failed after ",
        "saved in fuzz/unit/app/spins/spin/",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    // Those that hold too much or crash, with time for it even under
    // emulation.
    let args = ["test", "--fuzz", "--fuzz-time", "120", "--fuzz-timeout", "60", "--fuzz-memory", "200", "--jobs", "2"];
    let (stdout, _, status) = tondo(&dir, &[&args[..], &["--exact", "app::unit::app::grows"]].concat());
    assert_eq!(status, 1, "{stdout}");
    let (crashed, _, status) = tondo(&dir, &[&args[..], &["--exact", "app::unit::app::deepens"]].concat());
    assert_eq!(status, 1, "{crashed}");
    let stdout = stdout + &crashed;
    for part in [
        "test app::unit::app::grows ... RESOURCE LIMIT\n",
        "more than --fuzz-memory 200\nfuzz `grow` failed after ",
        "saved in fuzz/unit/app/grows/grow/",
        "test app::unit::app::deepens ... CRASHED\n",
        "saved in fuzz/unit/app/deepens/deep/",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
}

/// The inputs that the process that asks is given to try, for the test of a
/// project: several where a reduction tries simpler ones, one that runs again
/// alone, or none in a search. What an input is to do is decided with them before
/// any runs, as a slow disk can take the whole second that an input has only to
/// make a file.
///
/// A reduction looks at its 30 seconds before each process it starts. So what a
/// test asks of one happens in its first process, which tries what the search
/// found and then the simpler ones, or in one that runs an input again alone:
/// those start however slow the machine is. What the search found does not hang in
/// that first process, or none simpler would be tried there.
const TO_TRY: &str = "
fn toTry(): Array[String] {
    let told = env.get(\"TONDO_FUZZ_REPLAY\") ?? \"\"
    if told == \"\" {
        return []
    }
    (fs.readText(told.split(\"\\t\")[2]) ?? \"\").lines()
}
";

/// A search that finds 4242, which hangs, while the simplest input that its
/// reduction tries runs what `late`, the body of a function, gave before any
/// input ran, and which makes the file `last` as it is late for the last time:
/// what the search says hangs, how many inputs it found late that then were
/// not, and its report.
fn found_beside_a_late_input(name: &str, late: &str) -> (String, u64, serde_json::Value) {
    let code = "\
pub fn tried(n: Int): Int {
    if n == 4242 {
        var i = 0
        for {
            i = (i + 1) % 1000
        }
    }
    n
}

fn main() {}
";
    let tests = format!(
        "\
import std.env
import std.fs
import std.process
import std.testing
import std.time

test hangs {{
    let inputs = toTry()
    let first = inputs.length() > 1 and inputs[0] == \"4242\"
    let lose = if first or inputs == [\"0\"] {{ late() }} else {{ () {{}} }}
    testing.fuzz(\"hang\", [1], (n: Int) {{
        if n == 0 {{
            lose()
        }}
        if not first {{
            _ = tried(n)
        }}
    }})
}}

fn late(): fn() {{
{late}
}}
{TO_TRY}"
    );
    let dir = project(name, &tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    // The cap only bounds a hang: the search ends as it finds 4242.
    let args = ["test", "--fuzz", "--fuzz-time", "120", "--fuzz-timeout", "1", "--jobs", "1", "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}{stderr}"));
    let attempt = &report["tests"][0]["attempts"][0];
    assert_eq!((status, attempt["status"].as_str()), (1, Some("timeout")), "{report}{stderr}");
    assert!(dir.join("last").exists(), "no input was late as it was to be: {report}");
    let call = &attempt["fuzz"][0];
    let input = call["input"]["json"].as_str().unwrap_or_else(|| panic!("{report}")).to_string();
    (input, call["search"]["timeouts_not_repeated"].as_u64().unwrap(), report)
}

/// An input that a busy machine made late twice, in the reduction and as it
/// ran again alone, is not what the search says hangs: the last one of a
/// reduction is asked once more, and one that ends in time gives its place to
/// the one before it (testing 10.6).
#[test]
fn a_fuzz_input_late_twice_is_not_what_hangs() {
    // Time is what is under test: past the second that an input has, however
    // slowly it is counted.
    let late = "\
    for mark in [\"first\", \"last\"] {
        if not fs.exists(mark) {
            assert(fs.writeText(mark, \"\").isOk())
            return () { time.sleep(time.hours(1)) }
        }
    }
    () {}";
    let (input, in_time, report) = found_beside_a_late_input("fuzz-late-twice", late);
    assert_eq!((input.as_str(), in_time), ("4242", 1), "{report}");
}

/// Nor is one whose process stood still, as on a machine that gives it no
/// processor: that time is not the input's, however often it happens. The
/// shell that stops it waits already as the input runs, which goes on for a few
/// looks of the thread that watches it, tells the shell, reads that it was stopped
/// and goes on for a few more: what it stands still is counted only between two
/// looks that find it. A busy machine may make it late once all the same, which is
/// asked again, so how many were in time then is not asked here.
#[cfg(unix)]
#[test]
fn a_fuzz_input_whose_process_stood_still_is_not_late() {
    // Time is what is under test: longer than the second that an input has.
    let late = "\
    let script = \"while read go; do kill -STOP $PPID; sleep 1.5; : > last; kill -CONT $PPID; echo went; done\"
    let shell =
        process.command(\"sh\", \"-c\", script).stdin(process.Input.Pipe).stdout(process.Output.Pipe).start() ??
            panic(\"no shell\")
    () {
        time.sleep(time.milliseconds(100))
        shell.stdin().writeLine(\"go\") ?? panic(\"the shell does not read\")
        assert(shell.stdout().readLine() == ok(\"went\"))
        time.sleep(time.milliseconds(100))
    }";
    let (input, _, report) = found_beside_a_late_input("fuzz-stood-still", late);
    assert_eq!(input, "4242", "{report}");
}

/// A search that finds 4242, which panics, and whose reduction reaches 0, which
/// panics too, only as it runs alone: where several run, `hides`, the body of a
/// function given how many run, ends it otherwise, as a busy machine does. What
/// the search says fails is 0, or that the reduction's 30 seconds ended first.
fn reduced_though_a_machine_hides(name: &str, hides: &str) {
    let code = "\
pub fn tried(n: Int, reduces: Bool): Int {
    if n == 4242 or (reduces and n == 0) {
        let empty: Array[Int] = []
        return empty[1]
    }
    n
}

fn main() {}
";
    let tests = format!(
        "\
import std.env
import std.fs
import std.process
import std.testing
import std.time

test panics {{
    let given = toTry().length()
    testing.fuzz(\"panic\", [1], (n: Int) {{
        if n == 0 and given > 0 {{
            hides(given)
        }}
        if given < 2 {{
            _ = tried(n, given == 1)
        }}
    }})
}}

fn hides(given: Int) {{
{hides}
}}
{TO_TRY}"
    );
    let input = reduced_where_inputs_hide(name, code, &tests);
    assert!(input["json"] == "0" || input["reduction_timed_out"] == true, "{input}");
}

/// The input that a search ends with, reduced, in a project whose test makes the
/// file `hidden` as it hides one from the reduction.
fn reduced_where_inputs_hide(name: &str, code: &str, tests: &str) -> serde_json::Value {
    let dir = project(name, tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    // The cap only bounds a hang: the search ends as it finds 4242.
    let args = ["test", "--fuzz", "--fuzz-time", "120", "--fuzz-timeout", "1", "--jobs", "1", "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}{stderr}"));
    assert_eq!(status, 1, "{report}{stderr}");
    assert!(dir.join("hidden").exists(), "no input was hidden as it was to be: {report}");
    report["tests"][0]["attempts"][0]["fuzz"][0]["input"].clone()
}

/// A simpler input that a busy machine made late, where what the search found
/// panics, runs again alone before the reduction passes it over (testing 10.6).
#[test]
fn a_reduction_asks_again_an_input_that_was_late() {
    // Time is what is under test: past the second that an input has.
    let hides = "\
    if given > 1 {
        assert(fs.writeText(\"hidden\", \"\").isOk())
        time.sleep(time.hours(1))
    }";
    reduced_though_a_machine_hides("fuzz-late-simpler", hides);
}

/// Nor does a process that ended without a word of which input it ran, as one
/// that the system kills, end the reduction: its inputs run again by halves, and
/// one that ended its own again alone.
#[cfg(unix)]
#[test]
fn a_reduction_goes_on_past_a_process_that_told_nothing() {
    let hides = "\
    if given > 1 or not fs.exists(\"hidden\") {
        if given == 1 {
            assert(fs.writeText(\"hidden\", \"\").isOk())
        }
        _ = process.command(\"sh\", \"-c\", \"kill -9 $PPID\").run()
        time.sleep(time.hours(1))
    }";
    reduced_though_a_machine_hides("fuzz-told-nothing", hides);
}

/// What a reduction keeps of an input that ran again alone is what `json.encode`
/// writes of it, as of any other, not the text that the runner tried: a field with
/// nothing in it is there.
#[test]
fn a_reduction_keeps_what_an_input_encodes_to() {
    let code = "\
pub type Asked = {
    n: Int
    name: String? = none
}

pub fn asked(a: Asked) {
    assert(a.n != 4242)
}

fn main() {}
";
    // Time is what is under test: past the second that an input has.
    let tests = format!(
        "\
import std.env
import std.fs
import std.testing
import std.time

test names {{
    let given = toTry().length()
    testing.fuzz(\"names\", [Asked {{ n: 1, name: \"a\" }}], (a: Asked) {{
        if given > 1 and a.name.isNone() {{
            assert(fs.writeText(\"hidden\", \"\").isOk())
            time.sleep(time.hours(1))
        }}
        if given > 0 or a.name.isSome() {{
            asked(a)
        }}
    }})
}}
{TO_TRY}"
    );
    let input = reduced_where_inputs_hide("fuzz-encoded", code, &tests);
    assert!(input["json"] == "{\"n\":4242,\"name\":null}" || input["reduction_timed_out"] == true, "{input}");
}

/// An input of the search that runs past `--fuzz-timeout` runs again alone
/// before it fails: one that then ends in time, as after a stop of a busy
/// machine, is counted apart and the search goes on with the time left,
/// where it still finds what fails; the same while a timeout is reduced
/// (testing 10.6). The stops are held by files, not by the clock, and so is
/// the end of a search, but for the one whose end by the clock is under test.
#[test]
fn fuzz_search_runs_an_input_past_its_timeout_again_alone() {
    let code = "\
import std.time

// Fails at 4242 only in a process that starts once the stop has happened, so
// the search can only find it after.
pub fn check(n: Int, stalled: Bool): Int {
    if n == 4242 and stalled {
        let empty: Array[Int] = []
        return empty[0]
    }
    n
}

// The first input past the seed waits past the limit, in the process that
// stalls.
pub fn stall(n: Int, stalls: Bool) {
    if n != 1 and n != 4242 and stalls {
        time.sleep(time.hours(1))
    }
}

// Past 100 it hangs, but in the processes that reduce it: in the first of
// them, which stalls, an input under it waits past the limit.
pub fn hangs(n: Int, reduces: Bool, stalls: Bool): Int {
    if n > 100 and not reduces {
        var i = 0
        for {
            i = (i + 1) % 1000
        }
    }
    if n <= 100 and stalls {
        time.sleep(time.hours(1))
    }
    n
}

fn main() {}
";
    let tests = "\
import std.env
import std.fs
import std.testing

// Whether this process stalls, which the first that searches does.
fn isFirst(): Bool {
    env.get(\"TONDO_FUZZ\") != none and not fs.exists(\"stalled\") and fs.writeText(\"stalled\", \"\").isOk()
}

test stalls {
    let stalled = fs.exists(\"stalled\")
    let stalls = isFirst()
    testing.fuzz(\"stall\", [1], (n: Int) {
        stall(n, stalls)
        _ = check(n, stalled)
    })
}

test quiet {
    let stalls = isFirst()
    testing.fuzz(\"quiet\", [1], (n: Int) { stall(n, stalls) })
}

test hangsPastHundred {
    let reduces = toTry().length() > 1
    let stalls = reduces and isFirst()
    testing.fuzz(\"hang\", [1], (n: Int) { _ = hangs(n, reduces, stalls) })
}

// Searches until the runner said that the other call waits.
test steady {
    testing.fuzz(\"steady\", [1], (_: Int) { assert(not fs.exists(\"told\")) })
}
";
    let dir = project("fuzz-again", &format!("{tests}{TO_TRY}"));
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let run = |test: &str, time: &str| {
        let _ = std::fs::remove_file(dir.join("stalled"));
        let exact = format!("app::unit::app::{test}");
        let args = ["test", "--fuzz", "--fuzz-time", time, "--fuzz-timeout", "1", "--jobs", "1", "--exact", &exact];
        let (stdout, _, status) = tondo(&dir, &[&args[..], &["--test-format", "json"]].concat());
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
        (report["tests"][0]["attempts"][0].clone(), status)
    };
    // One worker stopped past the limit: the search starts again and still
    // finds the input that fails.
    let (attempt, status) = run("stalls", "120");
    assert_eq!(status, 1, "{attempt}");
    let call = &attempt["fuzz"][0];
    assert_eq!(call["input"]["json"], "4242", "{attempt}");
    assert!(call["search"]["timeouts_not_repeated"].as_u64().unwrap() >= 1, "{attempt}");
    assert!(call["search"]["searched_again"].as_u64().unwrap() >= 1, "{attempt}");
    // With nothing to find, the search goes on until its time is up: the
    // eight seconds of `--fuzz-time` are one end, fixed as fuzzing begins,
    // which every round searches until, so the run can end before them
    // only if the search stopped early. Whether they leave time to search
    // again depends on the machine, so it is not asked here.
    let started = std::time::Instant::now();
    let (attempt, status) = run("quiet", "8");
    let took = started.elapsed();
    assert_eq!(status, 0, "{attempt}");
    assert!(took >= std::time::Duration::from_secs(8), "{took:?}: {attempt}");
    let call = &attempt["fuzz"][0];
    assert_eq!(call["input"], serde_json::Value::Null, "{attempt}");
    assert!(call["search"]["timeouts_not_repeated"].as_u64().unwrap() >= 1, "{attempt}");
    assert!(call["search"]["elapsed_ms"].as_u64().unwrap() > 0, "{attempt}");
    // An input that hangs fails with the timeout; while it is reduced, the
    // one that stopped once is run again and left out.
    let (attempt, status) = run("hangsPastHundred", "120");
    assert_eq!(status, 1, "{attempt}");
    assert_eq!(attempt["status"], "timeout", "{attempt}");
    let call = &attempt["fuzz"][0];
    assert!(call["input"]["json"].as_str().unwrap().parse::<i64>().unwrap() > 100, "{attempt}");
    assert!(call["search"]["timeouts_not_repeated"].as_u64().unwrap() >= 1, "{attempt}");
    // The human report says both, of a search that ends at the input that
    // fails, found only once it searched again.
    let _ = std::fs::remove_file(dir.join("stalled"));
    let fuzz = ["test", "--fuzz", "--fuzz-time", "120"];
    let stalls = "app::unit::app::stalls";
    let (stdout, _, status) =
        tondo(&dir, &[&fuzz[..], &["--fuzz-timeout", "1", "--jobs", "1", "--exact", stalls]].concat());
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("past --fuzz-timeout ran in time alone, searched again "), "{stdout}");
    // Beside a call that searches on, the one whose only worker ended at
    // the stop waits for the round's end, and the search says so: the other
    // call goes on until it did, and fails then.
    let _ = std::fs::remove_file(dir.join("stalled"));
    let output = dir.join("both.txt");
    let child = common::Started::new(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(fuzz)
            .args(["--fuzz-timeout", "5", "--jobs", "2", "--exact", stalls, "--exact", "app::unit::app::steady"])
            .current_dir(&dir)
            .stdout(std::fs::File::create(&output).unwrap())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let said = || std::fs::read_to_string(&output).unwrap();
    let waits = "stalls \u{203a} stall: an input past --fuzz-timeout ran in time alone; its search starts again when the others end\n";
    common::until_showing("the line of a call that waits", || said().contains(waits).then_some(()), said);
    std::fs::write(dir.join("told"), "").unwrap();
    let ended = common::ended(child.take(), "the search of both calls");
    assert_eq!(ended.status.code(), Some(1), "{}{}", said(), String::from_utf8_lossy(&ended.stderr));
    assert!(said().contains("ran in time alone, searched again "), "{}", said());
}

/// A project in the target directory, a repository of its own, with the
/// given test file.
/// The workers of `--jobs` run at once: each of two tests waits for the
/// other to start.
#[test]
fn workers_run_their_tests_at_once() {
    let tests = "import std.fs\nimport std.time\n\nfn meet(mine: String, theirs: String): Bool {\n    _ = fs.writeText(mine, \"here\")\n    for _ in 0..1000 {\n        if fs.exists(theirs) {\n            return true\n        }\n        time.sleep(time.milliseconds(10))\n    }\n    false\n}\n\ntest first {\n    assert(meet(\"first.txt\", \"second.txt\"))\n}\n\ntest second {\n    assert(meet(\"second.txt\", \"first.txt\"))\n}\n";
    let dir = project("workers-at-once", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--jobs", "2"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("2 passed"), "{stdout}");
}

/// A test that asserts as another language's tests do is told what to
/// write: `assert(condition)`, which needs no import.
#[test]
fn assertions_of_other_languages_say_what_to_write() {
    let dir = project(
        "foreign-asserts",
        "import std.testing\n\ntest checked {\n    testing.check(1 > 0)\n    testing.assertEqual(1, 1)\n}\n",
    );
    let (_, stderr, status) = tondo(&dir, &["check"]);
    assert_ne!(status, 0, "{stderr}");
    for name in ["check", "assertEqual"] {
        let told =
            format!("module `testing` has no function `{name}`: a test checks a condition with `assert(condition)`");
        assert!(stderr.contains(&told), "{stderr}");
    }
}

/// A test calls the private operations of its own file, as it calls its
/// private functions: in a file next to the code and in one under `tests/`.
#[test]
fn a_test_calls_the_private_operations_of_its_file() {
    let helper =
        "type Client = {\n    base: Int\n}\n\nfn Client.ask(self, more: Int): Int {\n    self.base + more\n}\n\n";
    let dir = project(
        "private-operations",
        &format!("{helper}test asks {{\n    assert(Client {{ base: 1 }}.ask(2) == 3)\n}}\n"),
    );
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/server.to"),
        format!("{helper}test asksTheServer {{\n    assert(Client {{ base: 2 }}.ask(2) == 4)\n}}\n"),
    )
    .unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("2 passed"), "{stdout}");
}

/// A test asks an app through `App.client()`, as the guide of `std.http`
/// says, and leaves no task of its own: the client's server is the
/// standard library's, as the connections it serves are.
#[test]
fn a_test_asks_an_app_through_its_client() {
    let tests = "import std.http\n\nfn routes(): http.App {\n    var app = http.App()\n    \
        app.get(\"/hello/:name\", (name: String) { \"hello, {name}\" })\n    app\n}\n\n\
        test greets {\n    let client = routes().client()\n    \
        assert(client.get(\"/hello/ada\")?.text()? == \"hello, ada\")\n    \
        assert(client.get(\"/hello/leo\")?.text()? == \"hello, leo\")\n}\n";
    let dir = project("app-client", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}

/// A test names a function of its package by the package (7.11), whatever
/// the test calls its own values: `let next = app.next(1)` is the everyday
/// one, and a parameter called `next` is not `app.next`, which was called
/// in silence. The package's name written alone is not in sight, and `tondo
/// fix` writes it whole, with its import.
#[test]
fn a_tests_own_names_are_not_its_packages() {
    let dir = project("own-names", "test inside {\n    assert(next(1) == 2)\n}\n");
    let main = "pub const Limit: Int = 5\n\npub type Item = { n: Int }\n\n\
        pub fn next(n: Int): Int {\n    n + 1\n}\n\nfn main() {\n    _ = next(1)\n}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let outside = "import app\n\nfn through(next: fn(Int): Int): Int {\n    app.next(1) + next(1)\n}\n\n\
        fn captured(next: fn(Int): Int): Int {\n    let both = () => app.next(1) + next(1)\n    both()\n}\n\n\
        test values {\n    let next = app.next(1)\n    let limit = app.Limit + 1\n    \
        assert(app.next(next) == 3)\n    assert(limit == 6 and app.Limit == 5)\n}\n\n\
        test functions {\n    assert(through(n => n * 1000) == 1002)\n    \
        assert(captured(n => n * 1000) == 1002)\n}\n";
    std::fs::write(dir.join("tests/outside_test.to"), outside).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("3 passed"), "{stdout}");

    let alone =
        "test alone {\n    let six = next(Limit)\n    let item: Item = Item { n: six }\n    assert(item.n == 6)\n}\n";
    std::fs::write(dir.join("tests/outside_test.to"), alone).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_ne!(status, 0, "{stdout}{stderr}");
    for (what, name) in [("type", "Item"), ("name", "next"), ("name", "Limit")] {
        let said =
            format!("unknown {what} `{name}`; `{name}` is declared by `app`: write `app.{name}`, after `import app`");
        assert!(stderr.contains(&said), "{said}\n{stdout}{stderr}");
    }
    let (stdout, stderr, status) = tondo(&dir, &["fix"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let fixed = std::fs::read_to_string(dir.join("tests/outside_test.to")).unwrap();
    assert!(fixed.matches("import app\n").count() == 1, "{fixed}");
    assert!(fixed.contains("let six = app.next(app.Limit)\n    let item: app.Item = app.Item {"), "{fixed}");
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A package called as a module of the library, `regex`, has its own `Regex`,
/// which its tests reach by that name and the library's checks leave alone.
/// And one called `root`, the word that sets a type of the root's apart from
/// one of the prelude's, as `Command` and `Key` are.
#[test]
fn a_package_called_as_a_name_of_the_toolchains() {
    let regex = "pub type Regex = { text: String }\n\npub fn Regex.compile(pattern: String): Regex {\n    \
        Regex { text: pattern }\n}\n\nfn main() {\n    _ = Regex.compile(\"b(\")\n}\n";
    let regex_test = "import regex\n\ntest one {\n    assert(regex.Regex.compile(\"a(\").text == \"a(\")\n}\n";
    let root = "pub type Command = { n: Int }\n\npub type Key = Int\n\nfn main() {}\n";
    let root_test = "import root\n\ntest one {\n    let command = root.Command { n: 1 }\n    \
        assert(command.n == 1 and root.Key(4) == root.Key(4))\n}\n";
    for (name, main, test) in [("regex", regex, regex_test), ("root", root, root_test)] {
        let dir = project(&format!("package-{name}"), "");
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tondo.toml"), format!("[package]\nname = \"{name}\"\n")).unwrap();
        std::fs::write(dir.join("src/main.to"), main).unwrap();
        std::fs::write(dir.join("tests/out_test.to"), test).unwrap();
        let (stdout, stderr, status) = tondo(&dir, &["test"]);
        assert_eq!(status, 0, "{name}: {stdout}{stderr}");
        assert!(stdout.contains("1 passed"), "{name}: {stdout}");
    }
}

/// An import of a standard module is its file's alone (6.2): a file that used
/// one of another file's gets its own from `tondo fix`, once, in its place,
/// and under the name the other gave it.
#[test]
fn fix_writes_the_import_another_file_has() {
    let dir = project("own-imports", "");
    let main = "import app.work\nimport std.console\nimport std.sync as cells\nimport std.time\n\nfn main() {\n    \
        console.println(\"{work.spent(time.milliseconds(1))} {cells.Atomic(1).load()}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    std::fs::create_dir_all(dir.join("src/work")).unwrap();
    let body = "pub fn spent(limit: time.Duration): String {\n    \
        \"{time.milliseconds(7)} {limit} {cells.Atomic(2).load()} {cells.Set[1, 2].length()}\"\n}\n";
    let work = dir.join("src/work/work.to");
    std::fs::write(&work, body).unwrap();
    let (_, stderr, status) = tondo(&dir, &["check"]);
    assert_ne!(status, 0, "{stderr}");
    assert!(stderr.contains("add `import std.time` at the top of the file"), "{stderr}");
    assert!(stderr.contains("add `import std.sync as cells` at the top of this one"), "{stderr}");
    let (stdout, stderr, status) = tondo(&dir, &["fix"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let fixed = std::fs::read_to_string(&work).unwrap();
    assert!(fixed.contains("import std.sync as cells\nimport std.time\n"), "{fixed}");
    assert!(fixed.ends_with(body) && fixed.matches("import ").count() == 2, "{fixed}");
    let (stdout, stderr, status) = tondo(&dir, &["run"]);
    assert_eq!((stdout.as_str(), status), ("7ms 1ms 2 2 1\n", 0), "{stderr}");
}

/// A script's first import goes under its `#!` line, which is the first or is
/// none.
#[test]
fn fix_writes_the_first_import_of_a_script() {
    let dir = project("script-imports", "");
    let script = dir.join("hello.to");
    std::fs::write(&script, "#!/usr/bin/env tondo\nconsole.println(\"hi\")\n").unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["fix", "hello.to"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let fixed = std::fs::read_to_string(&script).unwrap();
    assert_eq!(fixed, "#!/usr/bin/env tondo\nimport std.console\nconsole.println(\"hi\")\n");
    let (stdout, stderr, status) = tondo(&dir, &["run", "hello.to"]);
    assert_eq!((stdout.as_str(), status), ("hi\n", 0), "{stderr}");
}

/// A module that a file imports twice by one name loses its second import.
#[test]
fn fix_takes_out_a_second_import() {
    let dir = project("second-import", "");
    let script = dir.join("hello.to");
    let imports = "import std.console\nimport std.json\nimport std.time\n";
    let body = "\nconsole.println(\"{time.seconds(1)} {json.encode(1)}\")\n";
    std::fs::write(&script, format!("{imports}import std.time\nimport std.json\n{body}")).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["fix", "hello.to"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(std::fs::read_to_string(&script).unwrap(), format!("{imports}{body}"));
}

/// A module of the package comes before the standard one of its name, for a
/// type as for a value, so that a file never gets both; and a name that is
/// only another file's `as` is no import where the module has not what
/// follows it.
#[test]
fn fix_imports_the_packages_own_module_first() {
    let dir = project("own-first", "");
    let write = |path: &str, text: &str| {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), text).unwrap();
    };
    let own = "pub type Value = { n: Int }\n\npub fn make(n: Int): Value {\n    Value { n }\n}\n";
    write("src/json/json.to", own);
    write("src/time/time.to", own);
    write("src/typed/typed.to", "pub fn shown(v: time.Value): String {\n    \"{v.n}\"\n}\n");
    let both = "pub fn shown(v: json.Value): String {\n    \"{v.n + json.make(1).n}\"\n}\n";
    write("src/work/work.to", both);
    let main = "import app.json\nimport app.time\nimport app.typed\nimport app.work\nimport std.console\n\n\
                fn main() {\n    console.println(\"{work.shown(json.make(3))} {typed.shown(time.make(5))}\")\n}\n";
    write("src/main.to", main);
    let (_, stderr, _) = tondo(&dir, &["check"]);
    assert!(
        stderr.contains("unknown type `time.Value`; `time` is the module `app.time`: add `import app.time`"),
        "{stderr}"
    );
    let (stdout, stderr, status) = tondo(&dir, &["fix"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let fixed = std::fs::read_to_string(dir.join("src/work/work.to")).unwrap();
    assert_eq!(fixed.matches("import ").count(), 1, "{fixed}");
    let (stdout, stderr, status) = tondo(&dir, &["run"]);
    assert_eq!((stdout.as_str(), status), ("4 5\n", 0), "{stderr}");

    write("src/work/work.to", "pub fn next(text: String): Int {\n    s.length()\n}\n");
    let main = "import app.work\nimport std.console\nimport std.sync as s\n\nfn main() {\n    \
                console.println(\"{s.Atomic(work.next(\"abc\")).load()}\")\n}\n";
    write("src/main.to", main);
    let (_, stderr, status) = tondo(&dir, &["fix"]);
    assert_ne!(status, 0, "{stderr}");
    let kept = std::fs::read_to_string(dir.join("src/work/work.to")).unwrap();
    assert!(!kept.contains("import"), "{kept}");
}

/// What a package declares is reached by its name whatever kind it is, a
/// type called as one of the prelude's too.
#[test]
fn a_test_reaches_every_kind_of_declaration() {
    let dir = project("declared-kinds", "");
    let main = r#"pub type Command = { n: Int }

pub enum Outcome { Fine }

pub trait Sized {
    fn size(self): Int
}

pub alias Alias = Array[Command]

pub const Command.Default: Command = Command { n: 7 }

pub context Tuning = { step: Int = 100 }

pub fn Command.twice(self): Int { self.n * 2 }

pub fn boxed[T: Sized](value: T): Int { value.size() }

fn main() {
    _ = Command { n: 1 }
}
"#;
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let outside = r#"import app

type Mine = { n: Int }

impl app.Sized for Mine {
    fn size(self): Int { self.n }
}

test all {
    let command = app.Command { n: 3 }
    let many: app.Alias = [command, app.Command.Default]
    assert(many.length() == 2 and many[1].n == 7)
    assert(command.twice() == 6 and app.Command.twice(command) == 6)
    assert(app.boxed(Mine { n: 4 }) == 4 and app.boxed[Mine](Mine { n: 5 }) == 5)
    assert(app.Tuning.step == 100)
    with app.Tuning { step: 5 }
    assert(app.Tuning.step == 5)
    match app.Outcome.Fine {
        app.Outcome.Fine => assert(true)
    }
}
"#;
    std::fs::write(dir.join("tests/outside_test.to"), outside).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}

fn project(name: &str, tests: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    dir
}

/// An array a counted loop pushes to in every turn, as `map`, `zip` and
/// `enumerate` build theirs and as a program's own loop does, over a range
/// from any start or an inclusive one, takes room for every turn when the
/// loop starts: one allocation for 10,000 elements, in a region here, where
/// growing to them takes 13; `filter`, which pushes in some turns only,
/// still grows, on the heap when its result outlives the turn, as it does
/// here. Counted by benchmarks, which build optimized and count every
/// allocation of their bodies, on the heap and in regions.
#[test]
fn arrays_a_loop_fills_allocate_once() {
    let tests = "import std.testing\n\n\
        test built {\n    var values: Array[Int] = []\n    for i in 0..10_000 {\n        values.push(i)\n    }\n    \
        testing.bench(\"map\", () { values.map((x) { x * 2 }).length() })\n    \
        testing.bench(\"zip\", () { values.zip(values).length() })\n    \
        testing.bench(\"enumerate\", () { values.enumerate().length() })\n    \
        testing.bench(\"loop\", () {\n        var out: Array[Int] = []\n        \
        for i in 0..values.length() {\n            out.push(values[i] + 1)\n        }\n        out.length()\n    })\n    \
        testing.bench(\"inclusive\", () {\n        var out: Array[Int] = []\n        \
        for i in 1..=values.length() {\n            out.push(i * i)\n        }\n        out.length()\n    })\n    \
        testing.bench(\"from\", () {\n        var out: Array[Int] = []\n        \
        for i in 5..values.length() {\n            out.push(values[i])\n        }\n        out.length()\n    })\n    \
        var kept: Array[Int] = []\n    \
        testing.bench(\"filter\", () {\n        kept = values.filter((x) { x % 3 == 0 })\n        kept.length()\n    })\n}\n";
    let dir = project("reserved", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.1", "--test-format", "json"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let benchmarks = report["tests"][0]["attempts"][0]["benchmarks"].as_array().unwrap().clone();
    let count = |b: &serde_json::Value, key: &str| b[key].as_f64().unwrap();
    let allocations: Vec<(&str, f64)> = benchmarks
        .iter()
        .map(|b| (b["name"].as_str().unwrap(), count(b, "allocations_per_op") + count(b, "region_allocations_per_op")))
        .collect();
    let once: Vec<(&str, f64)> =
        ["map", "zip", "enumerate", "loop", "inclusive", "from"].map(|name| (name, 1.0)).to_vec();
    assert_eq!(allocations[..6], once[..], "{report}");
    assert!(allocations[6].1 > 1.0, "{report}");
}

/// `--compiler` measures the same benchmarks with another tondo and compares
/// with what it measured, as with a baseline it saved.
#[test]
fn compares_benchmarks_with_another_compiler() {
    let tests = "import std.testing\n\nfn fib(n: Int): Int {\n    if n < 2 {\n        return n\n    }\n    \
        fib(n - 1) + fib(n - 2)\n}\n\ntest fibonacci {\n    testing.bench(\"fib 15\", () { fib(15) })\n}\n";
    let dir = project("compiler-bench", tests);
    let other = env!("CARGO_BIN_EXE_tondo");
    // This tondo against itself, which `--same` lets through.
    let args = ["test", "--bench", "--bench-time", "0.05", "--compiler", other, "--same", "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["bench"]["baseline"]["kind"], "compiler", "{report}");
    let benchmark = &report["tests"][0]["attempts"][0]["benchmarks"][0];
    assert!(benchmark["baseline"].is_object(), "{benchmark}");
    assert!(stderr.contains("measuring the benchmarks with the tondo of"), "{stderr}");
    // Beside it a saved baseline is a second comparison, which must exist
    // before anything is measured.
    let (_, stderr, status) = tondo(&dir, &["test", "--bench", "--compiler", other, "--same", "--baseline", "main"]);
    assert!(status == 1 && stderr.contains("cannot read the baseline"), "{stderr}");
    assert!(!stderr.contains("measuring the benchmarks"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["test", "--compiler", other]);
    assert!(status == 2 && stderr.contains("it goes with --bench"), "{stderr}");
}

/// A benchmark checks its answer with what `testing.bench` gives, from a run
/// after the timed ones (testing 10.4): a plain run runs the body once, a
/// wrong answer fails with both sides, plain and under `--bench`, and with
/// another `tondo` whose side gives another answer the row is not compared
/// and the run fails, so no comparison is read from work that differs.
#[test]
fn a_benchmark_checks_its_answer() {
    let tests = "import std.env\nimport std.sync\nimport std.testing\n\nfn answer(): Int {\n    \
        let shift = Int.parse(env.get(\"TONDO_TEST_SHIFT\") ?? \"0\") ?? 0\n    (0..1_000).collect().sum() + shift\n}\n\n\
        test once {\n    let runs = sync.Atomic(0)\n    assert(testing.bench(\"counted\", () => runs.add(1)) == 1)\n    \
        assert(runs.load() == 1)\n}\n\ntest summed {\n    assert(testing.bench(\"sum\", () => answer()) == 499_500)\n}\n\n\
        test doubled {\n    assert(testing.bench(\"doubled\", () => answer() * 0 + 42) == 42)\n}\n\n\
        test last {\n    let runs = sync.Atomic(0)\n    assert(testing.bench(\"last\", () => runs.add(1)) == runs.load())\n}\n";
    let dir = project("checked-answer", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    // The run whose value it gives is the last, after the measured ones: a
    // body that counts its runs gives their whole count, so nothing of it
    // lives across the measured loop.
    let last = ["test", "--bench", "--bench-time", "0.05", "--exact", "app::unit::app::last"];
    let (stdout, stderr, status) = tondo(&dir, &last);
    assert_eq!(status, 0, "{stdout}{stderr}");
    // Another answer fails the test with both sides, plain and measured;
    // `once` counts the runs of a plain run, which `--bench` makes many.
    let measured = ["--exact", "app::unit::app::summed", "--exact", "app::unit::app::doubled"];
    for bench in [&[][..], &["--bench", "--bench-time", "0.05"]] {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        let args = [&["test"], &measured[..], bench].concat();
        let output = command.args(args).current_dir(&dir).env("TONDO_TEST_SHIFT", "1").output();
        let output = output.unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{stdout}");
        assert!(stdout.contains("left:  499501") && stdout.contains("right: 499500"), "{stdout}");
    }
    // The same `tondo`, whose tests see another answer: the comparison reads
    // no row of the test that failed there, and the run fails.
    let other = dir.join("other");
    let script = format!("#!/bin/sh\nTONDO_TEST_SHIFT=1 exec {} \"$@\"\n", env!("CARGO_BIN_EXE_tondo"));
    common::script(&other, &script);
    let args = [&["test", "--bench", "--bench-time", "0.05", "--compiler", other.to_str().unwrap()], &measured[..]];
    let (stdout, stderr, status) = tondo(&dir, &args.concat());
    assert_eq!(status, 1, "{stdout}{stderr}");
    let row = stdout.lines().find(|line| line.trim_start().starts_with("sum ")).unwrap_or_default();
    assert!(row.ends_with("not compared: the other tondo has no measure of it, as its test failed there"), "{stdout}");
    assert!(
        stdout.contains("benchmarks the other tondo has no measure of, as their tests failed there:\n  app::unit::"),
        "{stdout}"
    );
    let doubled = stdout.lines().find(|line| line.trim_start().starts_with("doubled ")).unwrap_or_default();
    assert!(doubled.contains("% same") || doubled.contains("% faster") || doubled.contains("% slower"), "{stdout}");
}

/// The two sides of a `--compiler` comparison run their tests in one
/// environment, which the programs a benchmark starts copy: what a wrapper
/// given by `--exec` finds is the same set of names under each `tondo`.
#[test]
fn both_sides_of_a_comparison_run_in_one_environment() {
    let tests = "import std.testing\n\ntest counting {\n    testing.bench(\"sum\", () { 1 + 2 })\n}\n";
    let dir = project("compiler-environment", tests);
    let names = dir.join("names");
    std::fs::create_dir(&names).unwrap();
    let wrapper = dir.join("wrapper");
    let script = format!("#!/bin/sh\nenv | cut -d= -f1 | sort > {}/$PPID-$$\nexec \"$@\"\n", names.display());
    common::script(&wrapper, &script);
    let other = env!("CARGO_BIN_EXE_tondo");
    let wrapper = wrapper.to_str().unwrap();
    let args = ["test", "--bench", "--bench-time", "0.05", "--compiler", other, "--same", "--exec", wrapper];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    // Each run of the tests, by the `tondo` that started it.
    let mut sides = std::collections::BTreeMap::<String, Vec<String>>::new();
    for entry in std::fs::read_dir(&names).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let parent = name.split('-').next().unwrap().to_string();
        sides.entry(parent).or_default().push(std::fs::read_to_string(&path).unwrap());
    }
    assert_eq!(sides.len(), 2, "{sides:#?}");
    let mut seen: Vec<&String> = sides.values().flatten().collect();
    assert!(seen.iter().all(|names| names.contains("TONDO_TEST_BENCH\n")), "{seen:#?}");
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 1, "{seen:#?}");
}

/// Under a row whose instructions moved, `--compiler` names the functions
/// its test reaches whose code the other tondo makes otherwise: here the
/// same tondo without regions, where the arrays `split` gives go on the heap.
#[test]
fn names_the_code_that_changed_under_a_row_that_moved() {
    let tests = "import std.testing\n\nfn words(): Int {\n    var total = 0\n    for i in 0..100 {\n        \
        let parts = \"a b {i}\".split(\" \")\n        total += parts.length()\n    }\n    total\n}\n\n\
        test counting {\n    testing.bench(\"words\", () { words() })\n}\n";
    let dir = project("changed-code", tests);
    let other = dir.join("without-regions");
    let script = format!(
        "#!/bin/sh\ncase \"$1 $2\" in\n  \"asm --runtime\"*) exec {tondo} \"$@\" ;;\n  test*|asm*) exec {tondo} \"$@\" --no-lifetimes ;;\n  *) exec {tondo} \"$@\" ;;\nesac\n",
        tondo = env!("CARGO_BIN_EXE_tondo")
    );
    common::script(&other, &script);
    let other = other.to_str().unwrap();
    let args = ["test", "--bench", "--bench-time", "0.05", "--compiler", other, "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let baseline = &report["tests"][0]["attempts"][0]["benchmarks"][0]["baseline"];
    // Where the processor counts no instructions, as on macOS, the code is
    // named under a row whose time moved, which regions alone may not move.
    if baseline["instructions_per_op"].is_null() {
        assert_eq!(baseline["code_changed"].is_null(), baseline["verdict"] == "same", "{baseline}");
        if baseline["verdict"] == "same" {
            return;
        }
    }
    let changed = &baseline["code_changed"];
    let names: Vec<&str> = changed.as_array().unwrap().iter().filter_map(|c| c["function"].as_str()).collect();
    assert!(names.contains(&"words"), "{changed}");
    if baseline["instructions_per_op"].is_null() {
        return;
    }
    let (stdout, stderr, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.05", "--compiler", other]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("code changed, in instructions:"), "{stdout}");
}

/// A change of the compiler that touches only code the program reaches,
/// an instance of the standard library and a piece of glue, is told apart
/// from the program's own: `tondo asm --all --compiler` gives it by module
/// and as glue, named by its type, and ends with how many of each changed;
/// the line under a row that moved names them; and a `tondo` from before
/// `--reached` is said once not to list them. The other tondo is this one,
/// whose listing of the two ends otherwise and whose run does more turns.
#[test]
fn names_the_library_and_glue_code_that_changed() {
    let tests = "import std.env\nimport std.testing\n\ntest ordering {\n    let rounds = match env.get(\"ROUNDS\") {\n        \
        some(text) => Int.parse(text) ?? 50\n        none => 50\n    }\n    \
        testing.bench(\"ordered\", () { ordered(rounds) })\n}\n";
    let dir = project("reached-code", tests);
    let main = "type Pair = { name: String, tags: Array[String] }\n\npub fn ordered(rounds: Int): Int {\n    \
        var total = 0\n    for round in 0..rounds {\n        let one = Pair { name: \"b{round}\", tags: [\"x{round}\"] }\n        \
        let other = Pair { name: \"b{round}\", tags: [\"x{round % 2}\"] }\n        \
        let numbers = [round, 3, 1, 2].sortedWith((a, b) { a - b })\n        \
        total += numbers[0] + if one == other { 1 } else { 0 }\n    }\n    total\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    let script = r#"#!/bin/sh
case "$1" in
  asm) "TONDO" "$@" | awk '{
    n = split($0, parts, /\{"constants":/)
    out = parts[1]
    for (i = 2; i <= n; i++) {
      p = parts[i]
      if (index(p, "\"function\":\"prelude.mergeSort[Int]\"") || index(p, "\"function\":\"equality of `String`\"")) {
        sub(/"instruction":"ret"/, "\"instruction\":\"nop\"", p)
      }
      out = out "{\"constants\":" p
    }
    print out
  }' ;;
  test) ROUNDS=60 exec "TONDO" "$@" ;;
  *) exec "TONDO" "$@" ;;
esac
"#;
    let write = |name: &str, script: &str| {
        let path = dir.join(name);
        common::script(&path, &script.replace("TONDO", env!("CARGO_BIN_EXE_tondo")));
        path.to_str().unwrap().to_string()
    };
    let other = write("other-tondo", script);
    // A listing has the program's own; with `--reached`, what it reaches,
    // and a piece of glue by its name alone.
    let (said, _, _) = tondo(&dir, &["asm", ".", "--tests", "--all"]);
    assert!(said.contains("\nordered (") && !said.contains("prelude.mergeSort[Int] ("), "{said}");
    let (said, _, _) = tondo(&dir, &["asm", ".", "--tests", "--all", "--reached"]);
    assert!(said.contains("prelude.mergeSort[Int] (") && said.contains("equality of `String` ("), "{said}");
    let (said, stderr, status) = tondo(&dir, &["asm", ".", "--tests", "equality of `String`"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.starts_with("equality of `String` (") && !said.contains("\nordered ("), "{said}");
    let (_, stderr, status) = tondo(&dir, &["asm", ".", "ordered", "--reached"]);
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("--reached goes with --all"), "{stderr}");
    let (said, stderr, status) = tondo(&dir, &["asm", ".", "--tests", "--all", "--compiler", &other]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("the standard library and the dependencies, against the tondo at "), "{said}");
    assert!(said.contains("  std.prelude: ") && said.contains("    prelude.mergeSort[Int]"), "{said}");
    assert!(said.contains("glue, against the tondo at ") && said.contains("    equality of `String`: "), "{said}");
    let last = said.lines().last().unwrap_or_default();
    assert!(last.starts_with("program: no function changed, "), "{said}");
    assert!(last.contains(" changed in 1 module, ") && last.contains("; glue: 1 piece changed, "), "{said}");
    let (stdout, stderr, status) = tondo(&dir, &["asm", ".", "--tests", "--all", "--compiler", &other, "--json"]);
    assert_eq!(status, 0, "{stderr}");
    let found: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let reached = found["reached"].as_array().cloned().unwrap_or_default();
    assert!(reached.iter().any(|r| r["origin"] == "library" && r["module"] == "std.prelude"), "{found}");
    assert!(reached.iter().any(|r| r["origin"] == "glue" && r["function"] == "equality of `String`"), "{found}");
    // A tondo from before `--reached` compares the program's alone.
    let older = "#!/bin/sh\ncase \"$*\" in\n  *--reached*) echo \"tondo: asm does not take --reached\" >&2; exit 2 ;;\nesac\nexec \"TONDO\" \"$@\"\n";
    let older = write("older-tondo", older);
    let (said, stderr, status) = tondo(&dir, &["asm", ".", "--tests", "--all", "--compiler", &older]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(said.matches("not compared").count(), 1, "{said}");
    assert!(said.contains(" lists only the program's own functions"), "{said}");
    // The row's run does a fifth more turns there, and the code it reaches
    // that changed is the instance and the glue, not the program's.
    let args = ["test", "--bench", "--bench-time", "0.05", "--compiler", &other, "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let baseline = &report["tests"][0]["attempts"][0]["benchmarks"][0]["baseline"];
    if baseline["code_changed"].is_null() && baseline["instructions_per_op"].is_null() {
        return;
    }
    let changed = &baseline["code_changed"];
    let names: Vec<&str> = changed.as_array().unwrap().iter().filter_map(|c| c["function"].as_str()).collect();
    assert!(names.contains(&"prelude.mergeSort[Int]") && names.contains(&"equality of `String`"), "{changed}");
    assert!(!names.contains(&"ordered"), "{changed}");
}

/// Beside `--compiler`, `--baseline <path>` holds each row to a saved
/// baseline too, as the last table against Go: a row the same as the other
/// tondo's but past the baseline by more than `--max-regression` in
/// instructions fails the run, its line saying how much since it; one
/// measured on another processor compares nothing, and says so.
#[test]
fn holds_rows_to_a_second_baseline() {
    let tests = "import std.env\nimport std.testing\n\nfn work(rounds: Int): Int {\n    var total = 0\n    \
        for i in 0..rounds {\n        total += \"a b {i}\".split(\" \").length()\n    }\n    total\n}\n\n\
        test counting {\n    let rounds = match env.get(\"ROUNDS\") {\n        some(text) => Int.parse(text) ?? 50\n        \
        none => 50\n    }\n    testing.bench(\"work\", () { work(rounds) })\n}\n";
    let dir = project("second-baseline", tests);
    let base = dir.join("table.json");
    let run = |rounds: &str, args: &[&str]| {
        let out = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(args)
            .env("ROUNDS", rounds)
            .current_dir(&dir)
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
            out.status.code(),
        )
    };
    let (stdout, stderr, status) =
        run("40", &["test", "--bench", "--bench-time", "0.05", "--save-baseline", base.to_str().unwrap()]);
    assert_eq!(status, Some(0), "{stdout}{stderr}");
    let saved = std::fs::read_to_string(&base).unwrap();
    if saved.contains("\"instructions_per_op\":null") {
        // Where the processor counts no instructions, as on macOS.
        return;
    }
    let other = dir.join("other-tondo");
    common::script(&other, &format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_tondo")));
    let judged = [
        "test",
        "--bench",
        "--bench-time",
        "0.05",
        "--compiler",
        other.to_str().unwrap(),
        "--baseline",
        base.to_str().unwrap(),
        "--regression-by",
        "instructions",
        "--max-regression",
        "2",
    ];
    let (stdout, stderr, status) = run("50", &judged);
    assert_eq!(status, Some(1), "{stdout}{stderr}");
    let line = stdout.lines().find(|l| l.trim_start().starts_with("work ")).unwrap_or_default();
    assert!(line.contains("ins since table, REGRESSED"), "{stdout}");
    assert!(stdout.contains("more instructions since table"), "{stdout}");
    // Measured elsewhere: said once, and nothing compared.
    let elsewhere = dir.join("elsewhere.json");
    let cpu = saved.split("\"cpu\":\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or_default();
    std::fs::write(&elsewhere, saved.replacen(&format!("\"cpu\":\"{cpu}\""), "\"cpu\":\"another processor\"", 1))
        .unwrap();
    let mut args = judged.to_vec();
    args[7] = elsewhere.to_str().unwrap();
    let (stdout, stderr, status) = run("50", &args);
    assert_eq!(status, Some(0), "{stdout}{stderr}");
    assert_eq!(stderr.matches("nothing is compared with it").count(), 1, "{stderr}");
    assert!(!stdout.contains("since elsewhere"), "{stdout}");
}

/// The rule's command runs as one: `--compiler` with `--layouts`, whose
/// other tondo measures its own orders of the code, and `--baseline` beside
/// them, judged by instructions; the row's line has the orders' range, the
/// verdict against the other tondo and the change since the baseline.
#[test]
fn layouts_beside_another_compiler_and_a_baseline() {
    for uncounted in [false, true] {
        layouts_beside_another_compiler(uncounted);
    }
}

/// The test above, on the machine as it is or, `uncounted`, as on one that
/// refuses the processor's counters.
fn layouts_beside_another_compiler(uncounted: bool) {
    let tondo = |dir: &Path, args: &[&str]| tondo_on(dir, args, uncounted);
    let tests = "import std.testing\n\nfn work(rounds: Int): Int {\n    var total = 0\n    \
        for i in 0..rounds {\n        total += \"a b {i}\".split(\" \").length()\n    }\n    total\n}\n\n\
        test counting {\n    testing.bench(\"work\", () { work(50) })\n}\n";
    let dir = project(&format!("layouts-compiler-{uncounted}"), tests);
    let base = dir.join("table.json");
    let (stdout, stderr, status) =
        tondo(&dir, &["test", "--bench", "--bench-time", "0.05", "--save-baseline", base.to_str().unwrap()]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let asked = dir.join("asked.txt");
    let other = dir.join("other-tondo");
    let script =
        format!("#!/bin/sh\necho \"$@\" >> '{}'\nexec '{}' \"$@\"\n", asked.display(), env!("CARGO_BIN_EXE_tondo"));
    common::script(&other, &script);
    let args = [
        "test",
        "--bench",
        "--bench-time",
        "0.05",
        "--compiler",
        other.to_str().unwrap(),
        "--baseline",
        base.to_str().unwrap(),
        "--layouts",
        "2",
        "--regression-by",
        "instructions",
        "--max-regression",
        "2",
    ];
    let (stdout, stderr, status) = tondo(&dir, &args);
    // Where the system counts no instructions, as on macOS or in a container
    // that refuses `perf_event_open`, they cannot judge, and the run says so.
    let counts = !uncounted && counts_itself();
    assert_eq!(status, if counts { 0 } else { 1 }, "{stdout}{stderr}");
    let asked = std::fs::read_to_string(&asked).unwrap();
    assert!(asked.lines().any(|line| line.starts_with("test ") && line.contains("--layouts 2")), "{asked}");
    let line = stdout.lines().find(|l| l.trim_start().starts_with("work ")).unwrap_or_default();
    assert!(line.contains("  2 layouts "), "{stdout}");
    assert!(["same", "faster", "slower"].iter().any(|verdict| line.contains(verdict)), "{stdout}");
    if !counts {
        assert!(stdout.contains("its instructions were not counted on both sides"), "{stdout}");
        return;
    }
    assert!(line.contains("ins since table"), "{stdout}");
}

/// Each benchmark says the regions a run sets up, which a build that counts
/// them measures, and those it used: a region on a branch the run does not
/// take is set up and never used.
#[test]
fn counts_the_regions_a_benchmark_sets_up_and_uses() {
    // `maybe` is too large to inline, so each run sets its region up; what
    // it is given is read each run, so no run is spared.
    let tests = "import std.env\nimport std.testing\n\nfn maybe(i: Int): Int {\n    if i < 0 {\n        \
        let parts = \"a b {i}\".split(\" \")\n        return parts.length()\n    }\n    var total = i\n    \
        for k in 0..i {\n        total += k * k + (k ^ i) - (k & 3) * (i | 5)\n    }\n    total\n}\n\n\
        fn unset(): Int {\n    (env.get(\"TONDO_NOT_SET\") ?? \"\").length()\n}\n\n\
        test counting {\n    testing.bench(\"unused\", () { maybe(1 - unset()) })\n    \
        testing.bench(\"used\", () { maybe(-1 - unset()) })\n}\n";
    let dir = project("counted-regions", tests);
    let args = ["test", "--bench", "--bench-time", "0.05", "--test-format", "json"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let benchmarks = report["tests"][0]["attempts"][0]["benchmarks"].as_array().unwrap().clone();
    let counted = |name: &str, key: &str| {
        let benchmark = benchmarks.iter().find(|b| b["name"] == name).unwrap();
        benchmark[key].as_f64().unwrap()
    };
    assert!(counted("unused", "regions_set_up_per_op") >= 1.0, "{benchmarks:?}");
    assert_eq!(counted("unused", "regions_used_per_op"), 0.0, "{benchmarks:?}");
    assert!(counted("used", "regions_used_per_op") >= 1.0, "{benchmarks:?}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.05"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("regions set up/op, 0 used"), "{stdout}");
    // Without regions, nothing is counted, and nothing said.
    let (stdout, _, _) = tondo(&dir, &["test", "--bench", "--bench-time", "0.05", "--no-lifetimes"]);
    assert!(!stdout.contains("regions set up"), "{stdout}");
}

/// `TONDO_CUTS=<file>` makes the build that counts regions count what each
/// slice, trim and split of a benchmark makes in a run: a line for each
/// benchmark and cut, with the texts of seven bytes or fewer, those longer
/// in a region and their bytes, and those longer on the heap and their
/// bytes. Without regions, there is no such build, and no line.
#[test]
fn counts_what_a_benchmarks_cuts_make() {
    // The texts cut are made in each run from one the run cannot know.
    let tests = "import std.env\nimport std.testing\n\ntest cuts {\n    \
        let tail = env.get(\"TONDO_NOT_SET\") ?? \"\"\n    \
        testing.bench(\"short pieces\", () => \"a bb ccc dddd eeeee{tail}\".split(\" \").length())\n    \
        testing.bench(\"long pieces\", () => \"alpha-bravo-charlie delta-echo-foxtrot{tail}\".split(\" \").length())\n    \
        testing.bench(\"slice\", () => \"alpha-bravo-charlie{tail}\"[0:11].length())\n    \
        testing.bench(\"trim\", () => \"  alpha-bravo  {tail}\".trim().length())\n}\n";
    let dir = project("counted-cuts", tests);
    let file = dir.join("cuts.tsv");
    let cuts = |args: &[&str]| {
        let _ = std::fs::remove_file(&file);
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        let output = command.args(args).current_dir(&dir).env("TONDO_CUTS", &file).output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        std::fs::read_to_string(&file).unwrap_or_default()
    };
    let lines = cuts(&["test", "--bench", "--bench-time", "0.05"]);
    let counted = |name: &str, kind: &str| -> Vec<f64> {
        let line =
            lines.lines().map(|line| line.split('\t').collect::<Vec<_>>()).find(|f| f[1] == name && f[2] == kind);
        line.unwrap_or_else(|| panic!("no {kind} in {name}:\n{lines}"))[3..]
            .iter()
            .map(|n| n.parse().unwrap())
            .collect()
    };
    assert!(lines.lines().all(|line| line.split('\t').count() == 8), "{lines}");
    assert_eq!(counted("short pieces", "split"), [5.0, 0.0, 0.0, 0.0, 0.0], "{lines}");
    assert_eq!(counted("long pieces", "split"), [0.0, 2.0, 37.0, 0.0, 0.0], "{lines}");
    assert_eq!(counted("slice", "slice"), [0.0, 1.0, 11.0, 0.0, 0.0], "{lines}");
    assert_eq!(counted("trim", "trim"), [0.0, 1.0, 11.0, 0.0, 0.0], "{lines}");
    assert_eq!(cuts(&["test", "--bench", "--bench-time", "0.05", "--no-lifetimes"]), "");
}

/// A benchmark that runs while a hook besides its own is on, which every
/// allocation pays for, says so with why and where, in the text and in the
/// JSON: here a test beside it reads the program's metrics, which makes the
/// program count them from its start, though that test does not run. A
/// program that reads none says nothing.
#[test]
fn says_the_hooks_on_besides_a_benchmarks_own() {
    let allocating = "test allocating {\n    \
        testing.bench(\"pieces\", () => \"a bb ccc dddd eeeee\".split(\" \").length())\n}\n";
    let reading = "\ntest metrics {\n    assert(diagnostics.metrics().length() > 0)\n}\n";
    let args = ["test", "--bench", "--bench-time", "0.05", "--exact", "app::unit::app::allocating"];
    let json = [&args[..], &["--test-format", "json"]].concat();
    let tests = format!("import std.diagnostics\nimport std.testing\n\n{allocating}{reading}");
    let dir = project("hooks-besides", &tests);
    let (stdout, stderr, status) = tondo(&dir, &json);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let hooks = report["bench"]["hooks"].as_array().unwrap_or_else(|| panic!("{report}")).clone();
    assert_eq!(hooks.len(), 1, "{hooks:?}");
    assert_eq!(hooks[0]["hook"], "tools", "{hooks:?}");
    assert_eq!(hooks[0]["why"], "the program reads its metrics (diagnostics.metrics)", "{hooks:?}");
    let at = hooks[0]["at"].as_str().unwrap_or_default();
    assert!(at.starts_with("src/main_test.to:9:") && at.ends_with(" in test metrics"), "{hooks:?}");
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let note = format!(
        "note: allocations were sampled and counted for the tools while the benchmarks ran, as the program reads \
         its metrics (diagnostics.metrics), at {at}: what allocates costs more than in a program without it"
    );
    assert!(stdout.contains(&note), "{stdout}");
    // Without the test that reads them.
    let dir = project("hooks-none", &format!("import std.testing\n\n{allocating}"));
    let (stdout, stderr, status) = tondo(&dir, &json);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["bench"]["hooks"], serde_json::json!([]), "{report}");
    let (stdout, _, _) = tondo(&dir, &args);
    assert!(!stdout.contains("for the tools"), "{stdout}");
}

/// `tondo test` of several projects tests each in turn under its name, and
/// fails if one fails; what writes one report takes one project at a time.
#[test]
fn tests_several_projects_in_turn() {
    let passes = project("several-passes", "test fine {\n    assert(1 + 1 == 2)\n}\n");
    let fails = project("several-fails", "test broken {\n    assert(1 + 1 == 3)\n}\n");
    let (first, second) = (passes.to_str().unwrap(), fails.to_str().unwrap());
    let (stdout, stderr, status) = tondo(&passes, &["test", first, first]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(stdout.matches(&format!("== {first}")).count(), 2, "{stdout}");
    let (stdout, stderr, status) = tondo(&passes, &["test", first, second]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains(&format!("== {second}")) && stdout.contains("broken"), "{stdout}");
    let (_, stderr, status) = tondo(&passes, &["test", first, second, "--report", "json=out.json"]);
    assert!(status == 2 && stderr.contains("takes one project at a time"), "{stderr}");
}

/// An update tasks lose is a warning of the test that shows it, in the report
/// of the tools and the editor, and a test that does it well has none.
#[test]
fn a_lost_update_warns_in_its_test() {
    let tests = "import std.sync\n\n\
        fn bump(cell: sync.Mutex[Int], ready: Sender[Unit], go: Receiver[Unit]) {\n    \
        let seen = cell.get()\n    ready.send(())\n    _ = go.receive()\n    \
        cell.update((value) { value = seen + 1 })\n}\n\n\
        fn bumpWell(cell: sync.Mutex[Int], ready: Sender[Unit], go: Receiver[Unit]) {\n    \
        ready.send(())\n    _ = go.receive()\n    cell.update((value) { value += 1 })\n}\n\n\
        test loses {\n    let cell = sync.Mutex(0)\n    let (ready, wait) = channel[Unit](1)\n    \
        let (go, gone) = channel[Unit](1)\n    let job = spawn bump(cell, ready, gone)\n    \
        _ = wait.receive()\n    cell.set(5)\n    go.send(())\n    job.wait()\n}\n\n\
        test keeps {\n    let cell = sync.Mutex(0)\n    let (ready, wait) = channel[Unit](1)\n    \
        let (go, gone) = channel[Unit](1)\n    let job = spawn bumpWell(cell, ready, gone)\n    \
        _ = wait.receive()\n    cell.set(5)\n    go.send(())\n    job.wait()\n    assert(cell.get() == 6)\n}\n";
    let dir = project("lost-update", tests);
    let ran =
        common::command(env!("CARGO_BIN_EXE_tondo")).args(["test", ".", "--json"]).current_dir(&dir).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let report: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let warnings = |name: &str| {
        let tests = report["tests"].as_array().unwrap();
        let test = tests.iter().find(|test| test["id"].as_str().unwrap().ends_with(name)).unwrap();
        test["attempts"][0]["warnings"].as_array().unwrap().clone()
    };
    assert_eq!(warnings("keeps"), Vec::<serde_json::Value>::new());
    let lost = warnings("loses");
    let text = lost[0].as_str().unwrap_or_else(|| panic!("{report}"));
    assert!(text.contains("src/main_test.to:4 in bump") && text.contains("wrote it at src/main_test.to:7"), "{text}");
    let human = common::command(env!("CARGO_BIN_EXE_tondo")).args(["test", "."]).current_dir(&dir).output().unwrap();
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.contains("warning: task "), "{human}");
}

/// Exploring orders brings the write of another task between a read and a
/// write, which a plain run on one core seldom shows.
#[test]
fn exploring_orders_finds_a_lost_update() {
    let tests = "import std.sync\n\nfn bump(cell: sync.Mutex[Int]) {\n    let seen = cell.get()\n    \
        cell.update((value) { value = seen + 1 })\n}\n\n\
        test loses {\n    let cell = sync.Mutex(0)\n    let one = spawn bump(cell)\n    \
        let two = spawn bump(cell)\n    one.wait()\n    two.wait()\n}\n";
    let dir = project("lost-update-orders", tests);
    let args = ["test", ".", "--schedules", "20", "--seed", "1"];
    let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("warning: task "), "{said}");
}

#[test]
fn retries_repeats_and_owners() {
    let tests = "\
import std.fs

// Fails while the file `flag` is missing, and makes it.
test flaky {
    if not fs.exists(\"flag\") {
        fs.writeText(\"flag\", \"\")?
        assert(false, \"first run\")
    }
}

test steady {}
";
    let dir = project("testing-retries", tests);
    std::fs::create_dir_all(dir.join(".github")).unwrap();
    std::fs::write(dir.join(".github/CODEOWNERS"), "# owners\n* @all\n*_test.to @testers\n").unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--retry", "1"]);
    let expected = "\
test app::unit::app::flaky ... FAILED
test app::unit::app::steady ... ok

retry round 1:
test app::unit::app::flaky ... ok

--- app::unit::app::flaky (flaky: it passed after failing)
owners: @testers
attempt 1: panic[P0007]: assertion-failed: first run
  condition: false
 --> src/main_test.to:7:9
stack:
  test flaky  src/main_test.to:7:9
attempt 2, retry round 1: passed

FAILED. 1 passed; 1 flaky; 0 failed; 0 skipped; 0 blocked
";
    assert_eq!((untimed(&stdout).as_str(), status), (expected, 1));
    std::fs::remove_file(dir.join("flag")).unwrap();
    let (_, _, status) = tondo(&dir, &["test", "--retry", "1", "--allow-flaky"]);
    assert_eq!(status, 0);
    // Repeating finds it too, and passes only when every run passes.
    std::fs::remove_file(dir.join("flag")).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--repeat", "2", "--filter", "flaky"]);
    assert!(stdout.contains("\niteration 2:\ntest app::unit::app::flaky ... ok\n"), "{stdout}");
    assert_eq!(status, 1);
    let (_, _, status) = tondo(&dir, &["test", "--repeat", "3", "--filter", "steady"]);
    assert_eq!(status, 0);
    let (stdout, _, _) = tondo(&dir, &["test", "--list", "--codeowners", "none"]);
    assert_eq!(stdout, "app::unit::app::flaky\napp::unit::app::steady\n");
    let (stdout, _, _) = tondo(&dir, &["test", "--list"]);
    assert_eq!(stdout, "app::unit::app::flaky  @testers\napp::unit::app::steady  @testers\n");
}

#[test]
fn shards_globs_and_orders() {
    let mut tests = String::new();
    for name in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"] {
        tests.push_str(&format!("test {name} {{}}\n\n"));
    }
    tests.push_str("suite group {\n    test inner {}\n}\n");
    let dir = project("testing-shards", &tests);
    let ran = |args: &[&str]| -> Vec<String> {
        let (stdout, _, _) = tondo(&dir, &[&["test"], args].concat());
        stdout
            .lines()
            .filter_map(|l| l.strip_prefix("test "))
            .map(|l| l.split(' ').next().unwrap().to_string())
            .collect()
    };
    // The shards split the tests between them.
    let mut all: Vec<String> = (1..=3).flat_map(|i| ran(&["--shard", &format!("{i}/3")])).collect();
    all.sort();
    assert_eq!(all, ran(&[]));
    assert_eq!(
        ran(&["--glob", "app::unit::app::*ta"]),
        ["app::unit::app::beta", "app::unit::app::delta", "app::unit::app::zeta"]
    );
    assert_eq!(ran(&["--glob", "**::group"]), ["app::unit::app::group::inner"]);
    // A seed gives its order every time; lines stay in canonical order.
    let (first, _, _) = tondo(&dir, &["test", "--order", "random", "--seed", "5eed"]);
    let (again, _, _) = tondo(&dir, &["test", "--order", "random", "--seed", "5eed"]);
    assert!(first.starts_with("seed 0000000000005eed\n"));
    assert_eq!(untimed(&first), untimed(&again));
    for (args, message) in [
        (&["--glob", "a::**::**"][..], "two `**` components follow each other"),
        (&["--shard", "0/3"], "--shard takes index/count"),
        (&["--seed", "5eed"], "--seed goes with --order random"),
        (&["--repeat", "2", "--retry", "1"], "it does not go with --retry"),
        (&["--filter", "a", "--exact", "b"], "give only one of"),
    ] {
        let (_, stderr, status) = tondo(&dir, &[&["test"], args].concat());
        assert!(stderr.contains(message) && status == 2, "{args:?}: {stderr}");
    }
}

#[test]
fn writes_json_and_junit_reports() {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("testing-reports");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let (json, xml) = (out.join("report.json"), out.join("report.xml"));
    let reports = [format!("json={}", json.display()), format!("junit={}", xml.display())];
    let args = ["test", "--timeout", "1", "--test-format", "json", "--report", &reports[0], "--report", &reports[1]];
    let (stdout, _, status) = tondo(&sample(), &args);
    assert_eq!(status, 1);
    // stdout and the file hold the same bytes.
    assert_eq!(std::fs::read_to_string(&json).unwrap(), stdout);
    for part in [
        "{\"format\":\"tondo-test-report-0.1/1\",\"edition\":\"0.1\",",
        "\"compiled\":true,\"selection\":{\"kind\":\"all\",\"value\":null},",
        "\"stack\":[{\"function\":\"test failsAnAssertion\",\"source\":{\"file\":\"src/main_test.to\",\"line\":11,\"column\":5},\"task\":0,\"times\":1}]",
        "\"failure\":{\"kind\":\"error\",\"code\":null,\"error_type\":\"ParseError\",\"message\":\"ParseError.Empty\",\"data\":null,\"source\":{\"file\":\"src/main_test.to\",\"line\":15,\"column\":18},\"comparison\":null,\"stack\":[]}",
        "\"comparison\":{\"left\":\"4\",\"right\":\"5\"},\"stack\":[{\"function\":\"test failsAnAssertion\"",
        "\"blocked_by\":{\"id\":\"sample::unit::sample::brokenSetup\",\"attempt\":1}",
        "\"skip\":{\"reason\":\"needs a database\",\"source\":{\"file\":\"src/main_test.to\",\"line\":20,\"column\":5}}",
        "\"tags\":{\"area\":\"parse\"}",
        "\"summary\":{\"selected\":12,\"executed\":10,\"passed\":6,\"flaky_passed\":0,\"skipped\":1,\"blocked_setup\":1,\"blocked_skip\":1,\"failed_error\":1,\"failed_panic\":1,\"resource_limit\":0,\"timeout\":1,\"crashed\":0,",
    ] {
        assert!(stdout.contains(part), "missing {part} in {stdout}");
    }
    assert!(stdout.ends_with("}\n") && !stdout.contains("\ntest "));
    let xml = std::fs::read_to_string(&xml).unwrap();
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites tests=\"13\" failures=\"3\" errors=\"1\" skipped=\"3\" time=\""));
    for part in [
        "<testsuite name=\"sample::unit::sample::brokenSetup\" tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"1\"",
        "<testcase name=\"@setup\" classname=\"sample::unit::sample::brokenSetup\"",
        "<failure type=\"P0007\" message=\"assertion-failed: twice(2) is 4\">",
        "<error type=\"timeout\" message=\"timed out after 1s\">",
        "<skipped message=\"needs a database\"/>",
        "<system-out>about to fail\n</system-out>",
    ] {
        assert!(xml.contains(part), "missing {part} in {xml}");
    }
    // The listing in JSON.
    let (stdout, _, _) = tondo(&sample(), &["test", "--list", "--test-format", "json", "--filter", "nested"]);
    assert!(stdout.starts_with("{\"format\":\"tondo-test-list-0.1/1\""));
    assert!(stdout.contains("\"execution_plan\":[\"sample::unit::sample::shared::nested::seesBoth\"]"));
}

#[test]
fn attaches_and_checks_snapshots() {
    let tests = "\
import std.testing

fn render(name: String): String {
    \"Hello, {name}!\\nBye.\"
}

test rendersGreeting {
    testing.attach(\"greeting.txt\", \"text/plain\", render(\"Ada\").bytes())
    testing.snapshot(\"greeting\", render(\"Ada\"))
}

test badMedia {
    testing.attach(\"x\", \"not a type\", [])
}
";
    let dir = project("testing-snapshots", tests);
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "rendersGreeting"]);
    assert!(stdout.contains("panic[P2007]: test-snapshot-mismatch: there is no snapshot \"greeting\""), "{stdout}");
    assert_eq!(status, 1);
    // Another test fails: nothing is recorded, and the run says so, with
    // the command that records these alone.
    let (stdout, _, status) = tondo(&dir, &["test", "--update-snapshots"]);
    assert_eq!(status, 1);
    assert!(!dir.join("snapshots").exists());
    let command = stdout.split("record these alone:\n  tondo ").nth(1).expect(&stdout).lines().next().unwrap();
    assert!(command.ends_with("rendersGreeting") && !command.contains("badMedia"), "{stdout}");
    let (_, _, status) = tondo(&dir, &command.split(' ').collect::<Vec<_>>());
    assert_eq!(status, 0);
    let (_, _, status) = tondo(&dir, &["test", "--filter", "rendersGreeting", "--update-snapshots"]);
    assert_eq!(status, 0);
    let store = std::fs::read_to_string(dir.join("snapshots/unit/app/rendersGreeting/greeting.snap")).unwrap();
    assert_eq!(store, "Hello, Ada!\nBye.");
    let (_, _, status) = tondo(&dir, &["test", "--filter", "rendersGreeting"]);
    assert_eq!(status, 0);
    let changed = tests.replace("Bye.", "Goodbye.");
    std::fs::write(dir.join("src/main_test.to"), changed).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "rendersGreeting", "--test-format", "json"]);
    assert_eq!(status, 1);
    assert!(stdout.contains("\"snapshots\":[{\"name\":\"greeting\",\"status\":\"mismatched\","), "{stdout}");
    assert!(
        stdout.contains("\"artifacts\":[{\"name\":\"greeting.txt\",\"media_type\":\"text/plain\",\"size\":\"20\",")
    );
    let (stdout, _, _) = tondo(&dir, &["test", "--filter", "rendersGreeting"]);
    assert!(stdout.contains("snapshot greeting: mismatched\n  line 2, expected: Bye.\n  line 2, found:    Goodbye.\n"));
    let manifest = std::fs::read_to_string(dir.join("target/test-artifacts/manifest.json")).unwrap();
    assert!(manifest.starts_with("{\"format\":\"tondo-test-artifacts-0.1/1\",\"objects\":[{\"sha256\":"));
    let (stdout, _, _) = tondo(&dir, &["test", "--filter", "badMedia"]);
    assert!(stdout.contains("panic[P2006]: test-artifact-conflict: \"not a type\" is not a media type"));
    let (stderr, status) = {
        let (_, stderr, status) = tondo(&dir, &["test", "--update-snapshots", "--jobs", "2"]);
        (stderr, status)
    };
    assert!(stderr.contains("--update-snapshots runs with --jobs 1") && status == 2);
}

#[test]
fn snapshots_values_as_json() {
    let tests = r#"
import std.testing

type Item = { name: String, price: Int }
type Order = { id: String, createdAt: String, items: Array[Item], total: Int }

fn order(id: String): Order {
    Order { id, createdAt: "2026-10-22T18:00:00Z", items: [Item { name: "book", price: 12 }], total: 12 }
}

test createsOrder {
    testing.snapshot("large", 9007199254740993)
    testing.snapshot("order", order("3fa85f64"), ignore: ["createdAt"], matches: ["id": r"[0-9a-f]{8}"])
    testing.snapshot("log", "took 12ms, then 3ms", replace: [r"\d+ms": "[time]"])
}

test badId {
    testing.snapshot("order", order("nope"), matches: ["id": r"[0-9a-f]{8}"])
}
"#;
    let dir = project("testing-json-snapshots", tests);
    let (_, _, status) = tondo(&dir, &["test", "--filter", "createsOrder", "--update-snapshots"]);
    assert_eq!(status, 0);
    let read = |name: &str| std::fs::read_to_string(dir.join("snapshots/unit/app/createsOrder").join(name)).unwrap();
    assert_eq!(
        read("order.snap"),
        "{\n  \"createdAt\": \"[ignored]\",\n  \"id\": \"[matches [0-9a-f]{8}]\",\n  \"items\": [\n    {\n      \"name\": \"book\",\n      \"price\": 12\n    }\n  ],\n  \"total\": 12\n}"
    );
    assert_eq!(read("log.snap"), "took [time], then [time]");
    assert_eq!(read("large.snap"), "9007199254740993");
    let (_, _, status) = tondo(&dir, &["test", "--filter", "createsOrder"]);
    assert_eq!(status, 0);
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "badId"]);
    assert_eq!(status, 1);
    let message = r#"panic[P2007]: test-snapshot-mismatch: in the snapshot "order", the value at "id" is "nope", which does not match the pattern "[0-9a-f]{8}""#;
    assert!(stdout.contains(message), "{stdout}");
    // `ignore` and `matches` look into JSON, which a `String` is not.
    std::fs::write(
        dir.join("src/main_test.to"),
        tests.replace(r#""took 12ms, then 3ms","#, r#""took 12ms", ignore: ["x"],"#),
    )
    .unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "createsOrder"]);
    assert!(stderr.contains("error[E1102]: `ignore` and `matches` look into the JSON of a value"), "{stdout}{stderr}");
    assert_eq!(status, 1);
}

/// `withVirtualTime` shows `F: Send`, as the task may change thread (testing
/// 11.2), and asks it of what the closure captures.
#[test]
fn a_virtual_clock_takes_a_closure_that_is_send() {
    let tests = "\
import std.ffi
import std.testing

fn on[T](value: T) {
    testing.withVirtualTime((_) { _ = value })
}

test keepsAPointer {
    let place = ffi.allocate[Int](1)
    testing.withVirtualTime(unsafe (_) { _ = place })
    on(1)
    on(place)
}
";
    let dir = project("testing-virtual-send", tests);
    let (_, stderr, status) = tondo(&dir, &["test"]);
    assert_ne!(status, 0, "{stderr}");
    assert!(stderr.contains("this closure captures `Pointer[Int]`, which is not `Send`"), "{stderr}");
    assert!(stderr.contains("`Pointer[Int]` does not implement `Send`, which `on` requires of `T`"), "{stderr}");
    assert_eq!(stderr.matches("error[").count(), 2, "{stderr}");
}

/// An empty pipe waits for the writer, a full one for the reader. Both
/// can sleep on the virtual clock while the other task waits for the pipe.
#[test]
fn the_virtual_clock_moves_while_a_task_waits_for_a_pipe() {
    let tests = r#"import std.gzip
import std.io
import std.testing
import std.time
import std.zstd

test waitsForTheWriter {
    testing.withVirtualTime(
        (_) {
            let (writer, reader) = io.pipe()
            let job =
                spawn (() {
                    time.sleep(time.seconds(3600))
                    _ = writer.write("done")
                    _ = writer.close()
                })()
            assert(reader.readText() == ok("done"))
            job.wait()
        },
    )
}

test waitsForTheReader {
    testing.withVirtualTime(
        (_) {
            let (writer, reader) = io.pipe(1)
            let job =
                spawn (() {
                    time.sleep(time.seconds(3600))
                    reader.readText()
                })()
            _ = writer.write("a")
            _ = writer.write("b")
            _ = writer.close()
            assert(job.wait() == ok("ab"))
        },
    )
}

test waitsThroughCompression {
    testing.withVirtualTime(
        (_) {
            for gzipFormat in [true, false] {
                let (pipe, reader) = io.pipe(1)
                let writer = if gzipFormat { gzip.writer(pipe) } else { zstd.writer(pipe) }
                let job =
                    spawn (() {
                        time.sleep(time.seconds(1800))
                        let input = if gzipFormat {
                            gzip.reader(reader)
                        } else {
                            zstd.reader(reader)
                        }
                        input.readText()
                    })()
                _ = writer.write("a")
                _ = writer.flush()
                _ = writer.write("b")
                _ = writer.close()
                _ = pipe.close()
                assert(job.wait() == ok("ab"))
            }
        },
    )
}

test waitsForAnotherWriter {
    testing.withVirtualTime(
        (_) {
            let (pipe, reader) = io.pipe(1)
            let writer = io.multiWriter(pipe)
            _ = pipe.write("a")
            let first = spawn io.multiWriter(writer).write("b")
            let second = spawn io.multiWriter(writer).write("b")
            time.sleep(time.seconds(3600))
            assert(reader.read(1) == ok("a".bytes()))
            assert(reader.read(1) == ok("b".bytes()))
            assert(reader.read(1) == ok("b".bytes()))
            _ = first.wait()
            _ = second.wait()
            _ = pipe.close()
        },
    )
}
"#;
    let dir = project("virtual-pipe", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--show-output", "--timeout", "10"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(stdout.matches("at 3600s of virtual time").count(), 4, "{stdout}");
}

/// Only the cancelled call gives up its place. The other callers run at
/// their own targets, or resume when the closure ends (testing 7.9).
#[test]
fn the_virtual_clock_keeps_each_call_and_each_remaining_deadline() {
    let tests = r#"
import std.testing
import std.time

test simultaneousSettles {
    testing.withVirtualTime(
        (clock) {
            let settle = () => clock.settle()
            let first = spawn settle()
            let second = spawn settle()
            first.wait()
            second.wait()
        },
    )
}

test simultaneousAdvances {
    testing.withVirtualTime(
        (clock) {
            let start = time.now()
            let move = (seconds: Int) {
                clock.advance(time.seconds(seconds))
                assert(start.elapsed() == time.seconds(seconds))
            }
            let far = spawn move(7)
            let near = spawn move(3)
            let same = spawn move(3)
            clock.settle()
            assert(start.elapsed() == time.seconds(0))
            near.wait()
            same.wait()
            far.wait()
        },
    )
}

test remainingAfterVirtualTime {
    let host = time.now()
    let (go, ready) = channel[Bool](1)
    let (report, received) = channel[Int](1)
    testing.withVirtualTime(
        (clock) {
            let check = () => match within time.seconds(3600) {
                _ = ready.receive()
                let left = time.remaining() ?? panic("missing deadline")
                left.nanoseconds()
            } {
                ok(left) => report.send(left)
                err(_) => report.send(0)
            }
            spawn detached check()
            clock.advance(time.seconds(3540))
        },
    )
    go.send(true)
    let left = received.receive() ?? panic("missing report")
    let limit = time.seconds(60).nanoseconds()
    // An order may advance the host clock by the whole minute before
    // the send. It cannot consume that minute before the domain ends.
    assert(left >= 0 and left <= limit)
    assert(left + host.elapsed().nanoseconds() >= limit)
}

test cancelOneAdvance {
    testing.withVirtualTime(
        (clock) {
            let start = time.now()
            let short = () {
                let result = within time.seconds(1) { clock.advance(time.seconds(7)) }
                assert(result.isErr())
                assert(start.elapsed() == time.seconds(1))
            }
            let job = spawn short()
            clock.advance(time.seconds(3))
            assert(start.elapsed() == time.seconds(3))
            job.wait()
        },
    )
}

test closingTheClockEndsEveryAdvance {
    let (done, ended) = channel[Bool](2)
    testing.withVirtualTime(
        (clock) {
            for seconds in [7, 9] {
                let copy = done.copy()
                let move = () {
                    clock.advance(time.seconds(seconds))
                    copy.send(true)
                }
                spawn detached move()
            }
            let start = time.now()
            clock.settle()
            assert(start.elapsed() == time.seconds(0))
        },
    )
    assert(ended.receive() ?? false)
    assert(ended.receive() ?? false)
}
"#;
    let dir = project("virtual-clock-callers", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "10", "--show-output"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("settled 2 times"), "{stdout}");
    assert!(stdout.contains("at 7s of virtual time, moved 0 times by itself and 3 by advance"), "{stdout}");
    assert!(stdout.contains("at 3s of virtual time, moved 0 times by itself and 1 by advance"), "{stdout}");
}

#[test]
fn runs_on_a_virtual_clock() {
    let tests = "\
import std.console
import std.testing
import std.time

fn retryAfter(delay: time.Duration): Int {
    time.sleep(delay)
    time.sleep(delay)
    2
}

// Ten seconds of backoff, without waiting for them.
test backsOff {
    let started = time.now()
    testing.withVirtualTime((clock) {
        let before = time.now()
        let job = spawn retryAfter(time.seconds(5))
        clock.settle()
        clock.advance(time.seconds(5))
        assert(job.wait() == 2)
        console.println(\"virtual {before.elapsed()}\")
    })
    assert(started.elapsed().isLessThan(time.seconds(1)), \"it waited\")
}

test waitsForNothing {
    let (sender, receiver) = channel[Int]()
    testing.withVirtualTime((clock) {
        let value = receiver.receive()
    })
}

test nests {
    testing.withVirtualTime((outer) {
        testing.withVirtualTime((inner) {})
    })
}
";
    let dir = project("testing-virtual", tests);
    let (stdout, _, status) = tondo(&dir, &["test", "--show-output", "--timeout", "10"]);
    assert_eq!(status, 1);
    for part in [
        "test app::unit::app::backsOff ... ok\n",
        "stdout:\nvirtual 10s\nvirtual clock 1: at 10s of virtual time, moved 1 times by itself and 1 by advance, settled 1 times\n",
        "panic[P2003]: test-virtual-time-deadlock",
        "panic[P2004]: overlapping-test-virtual-time",
    ] {
        assert!(stdout.contains(part), "missing {part} in {stdout}");
    }
    let (stdout, _, _) = tondo(&dir, &["test", "--filter", "backsOff", "--test-format", "json"]);
    let clock = "\"virtual_time\":[{\"index\":1,\"elapsed_ns\":\"10000000000\",\"automatic_advances\":1,\"explicit_advances\":1,\"settles\":1}]";
    assert!(stdout.contains(clock), "{stdout}");
}

/// A task that waits in a function that C called stays on its thread, and its
/// virtual clock moves on past it as past any other that waits: it sleeps an hour
/// of it, `settle` ends beside it, and with nothing left to come the clock says so.
/// It counted as one that runs, and the test ended with a deadlock of the program's.
/// What that task deferred runs as the clock ends the test. The same in an order
/// given.
#[test]
fn a_wait_below_c_lets_the_virtual_clock_move() {
    let tests = "\
import std.console
import std.ffi
import std.testing
import std.time

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

unsafe fn sleeps(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    time.sleep(time.hours(1))
    0
}

unsafe fn stuck(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    defer {
        console.eprintln(\"cleaned below C\")
    }
    let (sender, receiver) = channel[Int]()
    _ = receiver.receive()
    sender.close()
    0
}

// C calls it once, to compare the two.
fn throughC(called: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt) {
    unsafe {
        let values = ffi.allocate[Int](2)
        qsort(values, 2u64, 8u64, called)
        ffi.free(values)
    }
}

test aJobSleepsBelowC {
    testing.withVirtualTime((_) {
        let started = time.now()
        let job = spawn throughC(sleeps)
        job.wait()
        assert(started.elapsed() == time.hours(1), \"{started.elapsed()}\")
    })
}

test theClosureSleepsBelowC {
    testing.withVirtualTime((_) {
        let started = time.now()
        let job = spawn time.sleep(time.minutes(90))
        throughC(sleeps)
        assert(started.elapsed() == time.hours(1), \"{started.elapsed()}\")
        job.wait()
        assert(started.elapsed() == time.minutes(90), \"{started.elapsed()}\")
    })
}

test theClockSettlesBesideIt {
    testing.withVirtualTime((clock) {
        let started = time.now()
        let job = spawn throughC(sleeps)
        clock.settle()
        assert(started.elapsed() == time.seconds(0), \"{started.elapsed()}\")
        clock.advance(time.minutes(59))
        assert(started.elapsed() == time.minutes(59), \"{started.elapsed()}\")
        job.wait()
        assert(started.elapsed() == time.hours(1), \"{started.elapsed()}\")
    })
}

test nothingIsLeftToCome {
    testing.withVirtualTime((_) {
        defer {
            console.eprintln(\"cleaned the closure\")
        }
        throughC(stuck)
    })
}
";
    let dir = project("testing-virtual-below-c", tests);
    for order in [&[][..], &["--schedules", "3"]] {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--timeout", "60"], order].concat());
        assert_eq!(status, 1, "{stdout}{stderr}");
        for name in ["aJobSleepsBelowC", "theClosureSleepsBelowC", "theClockSettlesBesideIt"] {
            assert!(
                stdout.contains(&format!("test app::unit::app::{name} ... ok\n")),
                "{name}, {order:?}: {stdout}{stderr}"
            );
        }
        assert!(stdout.contains("panic[P2003]: test-virtual-time-deadlock"), "{order:?}: {stdout}{stderr}");
        assert!(!stdout.contains("P0013"), "{order:?}: {stdout}{stderr}");
        for said in ["cleaned below C", "cleaned the closure"] {
            assert!(stdout.contains(said), "{said}, {order:?}: {stdout}{stderr}");
        }
    }
}

/// The deadlines of the tasks on a virtual clock are its own: the real time
/// that a task computes for brings none nearer, and the virtual time that
/// passes does, in a wait, across several and for a task started inside. A
/// limit begun outside keeps there the time it had left, and the host's clock
/// has it again after.
#[test]
fn a_deadline_is_of_the_virtual_clock() {
    let tests = "\
import std.sync
import std.tasks
import std.testing
import std.time

// Real time passes, looking at the deadline: the calendar is not virtual.
fn computes() {
    let started = time.unixTime()
    for (time.unixTime() - started).isLessThan(time.milliseconds(20)) {
        tasks.checkpoint()
    }
}

fn waits(gate: sync.Semaphore, ended: sync.Atomic[Bool]): Bool {
    let waited = within time.seconds(5) {
        computes()
        _ = gate.acquire()
    }
    ended.store(true)
    waited.isErr()
}

test realTimeBringsNoDeadline {
    testing.withVirtualTime((clock) {
        let gate = sync.Semaphore(1)
        let _held = gate.acquire()
        let ended = sync.Atomic(false)
        let job = spawn waits(gate, ended)
        clock.settle()
        clock.advance(time.milliseconds(4999))
        assert(not ended.load(), \"the deadline came early\")
        clock.advance(time.milliseconds(1))
        assert(ended.load())
        assert(job.wait())
    })
}

test computingIsNoVirtualTime {
    testing.withVirtualTime((_) {
        let done = within time.milliseconds(1) { computes() }
        assert(done.isOk())
    })
}

test severalWaitsShareADeadline {
    testing.withVirtualTime((_) {
        let started = time.now()
        let done = within time.seconds(5) {
            time.sleep(time.seconds(3))
            time.sleep(time.seconds(3))
        }
        assert(done.isErr())
        assert(started.elapsed() == time.seconds(5))
    })
}

test aDeadlineBetweenTwoReadyCalls {
    testing.withVirtualTime((_) {
        let (to, from) = channel[Int](2)
        to.send(1)
        to.send(2)
        let took = sync.Atomic(0)
        let reached = sync.Atomic(false)
        let limit = time.seconds(5)
        let done = within limit {
            took.store(from.receive() ?? 0)
            time.sleep(limit)
            reached.store(true)
            _ = from.receive()
        }
        to.close()
        assert(took.load() == 1, \"the first call was in time\")
        assert(reached.load(), \"the wait ended exactly at the deadline\")
        assert(done.isErr(), \"the next call must not begin\")
        assert(from.receive() == 2, \"the second value was taken\")
    })
}

test aTaskStartedInsideHasTheDeadline {
    testing.withVirtualTime((_) {
        let started = time.now()
        let done = within time.seconds(5) {
            time.sleep(time.seconds(3))
            let slept = spawn time.sleep(time.seconds(3))
            slept.wait()
        }
        assert(done.isErr())
        assert(started.elapsed() == time.seconds(5))
    })
}

// A limit begun outside keeps inside the time it had left, on the virtual clock.
test aLimitFromOutsideCountsVirtualTime {
    let slept = sync.Atomic(0)
    let done = within time.minutes(60) {
        _ = testing.withVirtualTime((_) {
            time.sleep(time.minutes(50))
            slept.store(50)
            time.sleep(time.minutes(20))
            slept.store(70)
        })
    }
    assert(done.isErr())
    assert(slept.load() == 50)
}

// And after the block the host's clock has it again: the virtual time of one that ended is not counted.
test aLimitFromOutsideForgetsVirtualTime {
    let done = within time.minutes(60) {
        _ = testing.withVirtualTime((_) { time.sleep(time.minutes(50)) })
        _ = testing.withVirtualTime((_) { time.sleep(time.minutes(50)) })
        tasks.checkpoint()
    }
    assert(done.isOk())
}

// Real time that passes in the block ends nothing in it, and is counted after it.
test aLimitFromOutsideMeetsTheHostAfter {
    let (late, computed, went) = (sync.Atomic(false), sync.Atomic(false), sync.Atomic(false))
    let done = within time.seconds(3) {
        let started = time.unixTime()
        _ = testing.withVirtualTime((_) {
            // On a machine that stood still for the 3 s, it had none left.
            late.store(time.remaining() == time.seconds(0))
            // Time is what is under test: past the limit, which began before.
            for (time.unixTime() - started).isLessThan(time.milliseconds(3_100)) {
                tasks.checkpoint()
            }
            computed.store(true)
        })
        tasks.checkpoint()
        went.store(true)
    }
    assert(computed.load() or late.load(), \"real time ended the virtual block\")
    assert(done.isErr() and not went.load(), \"the limit was forgotten after the block\")
}
";
    let dir = project("testing-virtual-deadline", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "60"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A child has the time that its parent's `within` has left on the virtual
/// clock, though the clock began long before, by the host's, the first spawn
/// under a deadline of the program; and a gRPC call sends that as its timeout,
/// to a server that only notes it: gRPC's own would end the call by the host's.
/// One test, as the program's first such spawn is what is under test.
#[test]
fn a_child_has_the_time_left_on_the_virtual_clock() {
    let tests = "\
import std.grpc
import std.http
import std.protobuf
import std.tasks
import std.testing
import std.time

type Text = {
    @protobuf.Field(1)
    value: String = \"\"
}

fn left(): Int {
    (time.remaining() ?? time.hours(9)).milliseconds()
}

fn asks(client: grpc.Channel) {
    _ = client.unary[Text, Text](\"/demo.Left/Left\", Text {})
}

test aChildHasTheTimeLeft {
    let (told, tells) = channel[String](1)
    var app = http.App()
    app.post(\"/demo.Left/Left\", (request) {
        told.send(request.header(\"grpc-timeout\") ?? \"none\")
        http.Reply.text(\"\")
    })
    let server = app.start().expect(\"a server\")
    let client = grpc.connect(server.url()).expect(\"a channel\")
    testing.withVirtualTime((_) {
        // Time is what is under test: more of the host's than the limit.
        let started = time.unixTime()
        for (time.unixTime() - started).isLessThan(time.milliseconds(400)) {
            tasks.checkpoint()
        }
        let done = within time.milliseconds(100) {
            assert(left() == 100)
            let child = spawn left()
            assert(child.wait() == 100)
            let call = spawn asks(client)
            call.wait()
        }
        assert(done.isOk())
    })
    assert(tells.receive() == \"100000u\")
    server.stop()
}
";
    let dir = project("testing-virtual-child", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "60"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A task that was detached on a virtual clock goes on by the host's once that
/// one ended: what it waited for comes, its `settle` or `advance` is over, and
/// the next virtual clock, whose only task computes as this one starts to wait,
/// does not count it.
#[test]
fn a_task_outlives_its_virtual_clock() {
    let tests = "\
import std.sync
import std.tasks
import std.testing
import std.time

fn sleeps(slept: Sender[Bool]) {
    time.sleep(time.milliseconds(20))
    slept.send(true)
}

fn waits(go: sync.Atomic[Bool], end: Receiver[Int], ended: Sender[Int]) {
    for not go.load() {
        tasks.checkpoint()
    }
    ended.send(end.receive() ?? 0)
}

test itsSleepEnds {
    let (slept, sleeping) = channel[Bool](1)
    testing.withVirtualTime((clock) {
        let job = spawn sleeps(slept)
        clock.settle()
        job.detach()
    })
    assert(sleeping.receive() ?? false)
}

test theNextClockDoesNotCountIt {
    let go = sync.Atomic(false)
    let (end, ending) = channel[Int](1)
    let (ended, last) = channel[Int](1)
    testing.withVirtualTime((_) {
        let job = spawn waits(go, ending, ended)
        job.detach()
    })
    testing.withVirtualTime((clock) {
        go.store(true)
        // Time is what is under test: the other starts to wait meanwhile.
        let started = time.unixTime()
        for (time.unixTime() - started).isLessThan(time.milliseconds(50)) {
            tasks.checkpoint()
        }
        let before = time.now()
        clock.advance(time.seconds(1))
        assert(before.elapsed() == time.seconds(1))
    })
    end.send(7)
    assert(last.receive() == 7)
}

test itsSettleAndItsAdvanceEnd {
    for advances in [false, true] {
        let near = sync.Atomic(false)
        let (over, ending) = channel[Bool](1)
        testing.withVirtualTime((clock) {
            let moves = () {
                near.store(true)
                if advances {
                    clock.advance(time.seconds(1))
                } else {
                    clock.settle()
                }
                over.send(true)
            }
            let job = spawn moves()
            job.detach()
            for not near.load() {
                tasks.checkpoint()
            }
            // Time is what is under test: the other starts to wait meanwhile.
            let started = time.unixTime()
            for (time.unixTime() - started).isLessThan(time.milliseconds(50)) {
                tasks.checkpoint()
            }
        })
        assert(ending.receive() ?? false)
    }
}
";
    let dir = project("testing-virtual-outlived", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "60"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

#[test]
fn explores_orders_of_tasks() {
    let tests = "\
fn worker(id: Int, out: Sender[Int]) {
    out.send(id)
}

test firstArrivesFirst {
    let (out, inbox) = channel[Int]()
    spawn detached worker(1, out.copy())
    spawn detached worker(2, out.copy())
    assert(inbox.receive() == some(1))
}
";
    let dir = project("explores-orders", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "16", "--seed", "1"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.starts_with("16 orders of the tasks from seed 0000000000000001\n\norder 1, seed 1:\n"), "{stdout}");
    let again = stdout.lines().find_map(|line| line.strip_prefix("again in that order: tondo ")).expect(&stdout);
    let args: Vec<&str> = again.split(' ').collect();
    // The order that failed fails again, every time.
    for _ in 0..3 {
        let (stdout, _, status) = tondo(&dir, &args);
        assert_eq!(status, 1, "{stdout}");
    }
    // And under the debugger, which stops where the assertion fails.
    let debug = stdout.lines().find_map(|line| line.strip_prefix("debug it in that order: tondo ")).expect(&stdout);
    let mut args: Vec<&str> = debug.split(' ').collect();
    args.insert(1, "--json");
    let errors = common::Errors::of("tondo debug");
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(&args)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\ncontinue\n").unwrap();
    drop(child.stdin.take());
    let debugged = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    let stops: Vec<serde_json::Value> = debugged
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|l| l.get("stopped").cloned())
        .collect();
    assert!(stops.iter().any(|s| s["why"].as_str().is_some_and(|w| w.contains("panic"))), "{debugged}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "2", "--repeat", "2"]);
    assert_eq!(status, 2, "{stdout}{stderr}");
    assert!(stderr.contains("--schedules runs everything once per order; it does not go with --repeat"), "{stderr}");
}

/// `--record` keeps the runs of the tests that fail, which the debugger
/// replays the same: the random number that made it fail, again.
#[test]
fn records_the_tests_that_fail() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let tests = "\
import std.random

test passes {
    assert(1 + 1 == 2)
}

test fails {
    var dice = random.Random()
    let rolled = dice.int(0..1000000)
    assert(rolled < 0, \"rolled {rolled}\")
}
";
    let dir = project("records-failures", tests);
    let args = ["test", "--record", "target/recordings", "--report", "markdown=target/summary.md"];
    // Records them, and gives what the run and then its replay say it rolled.
    let recorded = || {
        let (stdout, stderr, status) = tondo(&dir, &args);
        assert_eq!(status, 1, "{stdout}{stderr}");
        let rolled = stdout.split("rolled ").nth(1).and_then(|r| r.split_whitespace().next()).expect(&stdout);
        let replay = "tondo debug --replay target/recordings/app.unit.app.fails";
        assert!(stdout.contains(replay), "{stdout}");
        // A report read in CI, as a job's summary, says it under the failure.
        let summary = std::fs::read_to_string(dir.join("target/summary.md")).unwrap();
        assert!(summary.contains(&format!("rolled {rolled}")) && summary.contains(replay), "{summary}");
        assert!(!dir.join("target/recordings/app.unit.app.passes").exists());
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--json", "--replay", "target/recordings/app.unit.app.fails"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\nprint rolled\ncontinue\n").unwrap();
        drop(child.stdin.take());
        let replayed = child.wait_with_output().unwrap();
        let value = String::from_utf8_lossy(&replayed.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find_map(|v| v.get("value").cloned());
        assert_eq!(value, Some(rolled.into()), "{replayed:?}");
    };
    recorded();
    // Again, where an older recording left the list of copies long gone.
    std::fs::write(dir.join("target/recordings/app.unit.app.fails/held"), "7 1\n").unwrap();
    recorded();
}

/// A test of a project given by its path is recorded, and replayed by the
/// recording's path, both from where `tondo` runs, which is not where the
/// test does. Only the user reads the recording, which holds the
/// environment of the run.
#[test]
fn a_recording_replays_from_outside_its_project() {
    use std::os::unix::fs::PermissionsExt;
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = project(
        "records-outside",
        "test fails {\n    let rolled = 3\n    assert(rolled < 0, \"rolled {rolled}\")\n}\n",
    );
    let (outside, name) = (dir.parent().unwrap(), dir.file_name().unwrap().to_str().unwrap());
    let recordings = format!("{name}/target/recordings");
    let (stdout, stderr, status) = tondo(outside, &["test", name, "--record", &recordings]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("rolled 3"), "{stdout}{stderr}");
    let recording = format!("{recordings}/app.unit.app.fails");
    assert!(stdout.contains(&format!("tondo debug --replay {recording}")), "{stdout}");
    let mode = std::fs::metadata(outside.join(&recording)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    let (shown, said, status) = tondo(outside, &["debug", "--replay", &recording]);
    assert!(status == 101 && said.contains("the test failed") && said.contains("rolled 3"), "{shown}{said}");
}

/// The debugger shows all that a test wrote before it ends itself, however
/// late who reads it does: here more than a pipe holds, read only once the
/// debugger ended, or had the time to since the test did.
#[test]
fn the_debugger_shows_all_that_a_test_said() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dashes = "-".repeat(50);
    let tests = format!(
        "import std.console\n\n\
        test fails {{\n    for i in 0..1500 {{\n        console.eprintln(\"{{i}} {dashes}\")\n    }}\n    \
        assert(1 > 2, \"the end\")\n}}\n"
    );
    let dir = project("debugger-says-all", &tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--record", "target/recordings"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", "target/recordings/app.unit.app.fails"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), b"catch none\ncontinue\n").unwrap();
    drop(debugger.stdin.take());
    let shown = std::io::BufReader::new(debugger.stdout.take().unwrap());
    assert!(std::io::BufRead::lines(shown).any(|line| line.unwrap() == "the program ended"));
    let since = std::time::Instant::now();
    common::until("the debugger's end, or the time for it", || {
        let waited = since.elapsed() > std::time::Duration::from_secs(3);
        (waited || debugger.try_wait().unwrap().is_some()).then_some(())
    });
    let output = debugger.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    let whole = said.contains(&format!("\n1499 {dashes}\n")) && said.contains("the end");
    assert!(whole && output.status.code() == Some(101), "{:?}, and {} bytes said", output.status, said.len());
}

/// A process that a test started and left keeps the test's streams open, and
/// goes on writing for as long as the debugger reads: the debugger ends all the
/// same. No clock is read, as what one would hold is mostly the build.
#[test]
fn the_debugger_ends_though_a_test_s_process_goes_on_writing() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let tests = "\
import std.process

test fails {
    process.shell(\"echo x; (while echo x; do sleep 0.1; done) &\").run()?
    assert(1 > 2, \"the end\")
}
";
    let dir = project("debugger-leaves", tests);
    let debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--test", "app::unit::app::fails"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = common::ended(debugger, "a debugger whose test left a process that writes");
    let (shown, said) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let whole = said.contains("the end") && shown.contains("x\n");
    assert!(whole && output.status.code() == Some(101), "{}: {shown}{said}", output.status);
}

/// A test is recorded where an older recording of it lies that a debugger
/// replays now, and the new one replays: its program is another file, not the
/// older one's written over.
#[test]
fn records_again_what_a_debugger_replays() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = project("records-again", "test fails {\n    assert(1 > 2, \"never\")\n}\n");
    let recording = "target/recordings/app.unit.app.fails";
    let record = || {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--record", "target/recordings"]);
        assert!(status == 1 && stdout.contains(&format!("tondo debug --replay {recording}")), "{stdout}{stderr}");
    };
    record();
    let errors = common::Errors::of("tondo debug");
    let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["debug", "--replay", recording])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let mut waits = String::new();
    let mut shown = std::io::BufReader::new(debugger.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut shown, &mut waits).unwrap();
    assert!(waits.contains("waits before main"), "{waits}");
    record();
    std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), b"quit\n").unwrap();
    debugger.wait().unwrap();
    let (shown, said, status) = tondo(&dir, &["debug", "--replay", recording]);
    assert!(status == 101 && said.contains("never"), "{shown}{said}");
}

#[test]
fn a_test_that_passes_and_fails_says_where_its_runs_part() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let tests = "\
import std.random

fn roll(): Int {
    var dice = random.Random()
    dice.int(0..2)
}

test sometimes {
    let rolled = roll()
    if rolled == 0 {
        assert(rolled == 1, \"rolled {rolled}\")
    }
}
";
    let dir = project("records-flaky", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--record", "target/recordings", "--repeat", "40"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("app::unit::app::sometimes passed and failed"), "{stdout}");
    assert!(stdout.contains("the runs part in task"), "{stdout}");
    assert!(stdout.contains("what that line reads differs"), "{stdout}");
    assert!(stdout.contains("rolled: 1 → 0"), "{stdout}");
    // Of the runs that passed, the one it compares with stays.
    let kept = std::fs::read_dir(dir.join("target/recordings")).unwrap().count();
    let failed = stdout.matches("  tondo debug --replay target/recordings").count();
    assert_eq!(kept, failed + 1, "{stdout}");
}

#[test]
fn fails_tests_that_leave_tasks_running() {
    let tests = "\
// It keeps a sender of its own channel, which so never closes.
fn listen(inbox: Receiver[Int], keep: Sender[Int]) {
    for request in inbox {
        _ = request
    }
    keep.close()
}

test leavesAListener {
    let (requests, inbox) = channel[Int]()
    spawn detached listen(inbox, requests.copy())
    requests.send(1)
}

test waitsForItsTasks {
    let (requests, inbox) = channel[Int]()
    let job = spawn listen(inbox, requests.copy())
    requests.close()
    job.wait()
}
";
    let dir = project("leaves-tasks", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let report = "\
--- app::unit::app::leavesAListener
error: the test left 1 task running; wait for it, cancel it, or close what it waits on
a task waits at:
  listen  src/main_test.to:3:20
in a task spawned at:
  test leavesAListener  src/main_test.to:11:5
";
    assert!(stdout.contains(report), "{stdout}");
    assert!(stdout.contains("test app::unit::app::waitsForItsTasks ... ok"), "{stdout}");
}

/// The closures that infer what they fail with may write it instead, and
/// then give the result they write, not that one inside another, whose
/// success nothing had written.
#[test]
fn a_closure_that_writes_its_error_gives_it() {
    let tests = "\
import std.testing

type Refused = { why: String }

fn refuse(refused: Bool): !Refused {
    if refused {
        fail Refused { why: \"asked to\" }
    }
}

test onAVirtualClock {
    let done: !Refused = testing.withVirtualTime((_): !Refused {
        refuse(false)?
    })
    let refused = testing.withVirtualTime((_): !Refused {
        refuse(true)?
    })
    assert(done.isOk())
    match refused {
        ok(_) => panic(\"the error was lost\")
        err(error) => assert(error.why == \"asked to\")
    }
}

test measured {
    let refused: !Refused = testing.bench(\"refuse\", (): !Refused {
        refuse(true)?
    })
    assert(refused.isErr())
}

test tried {
    testing.fuzz(\"refuse\", [1], (input: Int): !Refused {
        refuse(input == 1)?
    })?
}
";
    let dir = project("closures-write-errors", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    for line in ["onAVirtualClock ... ok", "measured ... ok", "tried ... FAILED", "error: Refused"] {
        assert!(stdout.contains(line), "{line}: {stdout}{stderr}");
    }
}

/// A task that stays is told whatever it does: one that waits for time or
/// for another task that waits too, one that waits for the host, and one
/// that runs for ever, with where it runs. The last two are told at a sixth
/// of the timeout, long before the test would time out.
#[test]
fn a_task_left_is_told_whatever_it_does() {
    let tests = "\
import std.net
import std.time

fn sleeper() {
    time.sleep(time.hours(1))
}

fn joiner(job: Join[Unit]) {
    job.wait()
}

fn listener(server: net.Listener) {
    _ = server.accept()
}

fn spinner(): Int {
    var turns = 0
    for {
        turns = (turns + 1) % 1000
        if turns < 0 {
            return turns
        }
    }
}

test sleeps {
    let job = spawn sleeper()
    spawn detached joiner(job)
}

test listens {
    let server = net.listen(\"127.0.0.1\", 0)?
    spawn detached listener(server)
}

test spins {
    spawn detached spinner()
}
";
    let dir = project("leaves-each-kind", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--timeout", "12"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let told = |test: &str, lines: &[&str]| {
        let report = stdout.split("--- ").find(|part| part.starts_with(&format!("app::unit::app::{test}\n")));
        let report = report.unwrap_or_else(|| panic!("{test}: {stdout}"));
        for line in lines {
            assert!(report.contains(line), "{test}, {line}: {stdout}");
        }
    };
    let (waits, runs) = ("a task waits at:\n", "a task still runs at:\n");
    told(
        "sleeps",
        &["the test left 2 tasks running", waits, "  sleeper  src/main_test.to:5:", "  joiner  src/main_test.to:9:"],
    );
    told("listens", &["the test left 1 task running", waits, "  listener             src/main_test.to:13:"]);
    told("spins", &["the test left 1 task running", runs, "  spinner  src/main_test.to:"]);
}

/// A task about to end as its test does is no task left, however long the
/// machine takes to run it, nor is one that waits for it. A worker stands
/// still with the task it took (`TONDO_RT_STALLS_HOLD`), at each of the
/// first takes of a run, as which of them has it differs.
#[test]
fn a_task_the_machine_runs_late_is_not_left() {
    let tests = "\
fn last(gate: Receiver[Unit]) {
    _ = gate.receive()
}

fn joiner(job: Join[Unit]) {
    job.wait()
}

test endsAsItsTasksDo {
    let (open, gate) = channel[Unit]()
    let job = spawn last(gate)
    spawn detached joiner(job)
    open.close()
}
";
    let dir = project("late-tasks", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let held = |pass: usize| {
        let notes = dir.join(format!("notes-{pass}"));
        std::fs::create_dir_all(&notes).unwrap();
        let file = notes.join("take");
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg("test")
            .current_dir(&dir)
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", format!("take {pass}"))
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stood = common::until("a worker held, or the run's end", || {
            file.exists().then_some(true).or_else(|| child.try_wait().unwrap().map(|_| false))
        });
        if stood {
            // Time is what is under test: the test ended meanwhile, and its
            // tasks are late by more than any short wait allows.
            std::thread::sleep(std::time::Duration::from_millis(400));
            let _ = std::fs::remove_file(&file);
        }
        let output = common::ended(child, "a run of the test");
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "held at take {pass}: {stdout}{stderr}");
        stood
    };
    let stood = std::thread::scope(|scope| {
        let held = &held;
        let runs: Vec<_> = (1..=8).map(|pass| scope.spawn(move || held(pass))).collect();
        runs.into_iter().map(|run| run.join().unwrap()).filter(|&stood| stood).count()
    });
    assert!(stood > 0, "no run stood still");
}

/// A task that panicked runs its cleanups while its test goes on, and may
/// not have ended when the test does: the panic is told, as why the test
/// fails (testing 7.4), with what the test then ended with after it.
#[test]
fn a_test_that_ends_before_the_cleanups_of_a_panic_tells_the_panic() {
    let tests = "\
// Its cleanup says that it began and never ends: it keeps a sender of the
// channel it reads.
fn panics(begun: Sender[Bool], keep: Sender[Bool], ends: Receiver[Bool]) {
    defer {
        begun.send(true)
        for _ in ends {}
        keep.close()
    }
    panic(\"in a task\", code: \"order.lost\", data: [\"id\": 7])
}

fn starts() {
    let (begun, begins) = channel[Bool]()
    let (keep, ends) = channel[Bool]()
    spawn detached panics(begun, keep, ends)
    _ = begins.receive()
}

test passes {
    starts()
}

test fails {
    starts()
    fail \"the test's own\"
}
";
    let dir = project("ends-before-a-panic", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--report", "json=report.json"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
    let ends = [
        ("passes", "error: the test left 1 task running; wait for it, cancel it, or close what it waits on"),
        ("fails", "error: the test's own"),
    ];
    for (name, end) in ends {
        let shown =
            stdout.split(&format!("--- app::unit::app::{name}\n")).nth(1).unwrap_or_else(|| panic!("{stdout}{stderr}"));
        let shown = shown.split("\n--- ").next().unwrap();
        assert!(shown.starts_with("panic[order.lost]: in a task\n  id: 7\n --> src/main_test.to:9:5\n"), "{stdout}");
        assert!(shown.contains(&format!("\n{end}\n")), "{stdout}");
        let id = format!("app::unit::app::{name}");
        let test = report["tests"].as_array().unwrap().iter().find(|test| test["id"] == id.as_str()).expect(&stdout);
        let failure = &test["attempts"][0]["failure"];
        assert_eq!(test["status"], "failed-panic", "{test}");
        assert_eq!(
            (&failure["code"], &failure["data"]["id"]),
            (&serde_json::json!("order.lost"), &serde_json::json!(7)),
            "{test}"
        );
        // The frames of the panic alone, not those of the task it left.
        let frames = failure["stack"].as_array().unwrap();
        assert!(frames.iter().filter(|frame| frame["function"] == "panics").count() == 1, "{test}");
    }
}

/// The error that ends a test, and the sides of an assertion, say of a
/// `@secret` type only that, for people and for tools.
#[test]
fn a_report_never_writes_a_secret_error() {
    let tests = "\
@secret
type Denied = String

enum Other {
    Down
}

fn refused(text: String): !(Denied | Other) {
    fail Denied(text)
}

test alone {
    let failed: Int ! Denied = err(Denied([\"hun\", \"ter2\"].join(\"\")))
    _ = failed?
}

test inAUnion {
    refused([\"hun\", \"ter2\"].join(\"\"))?
}

test compared {
    let denied = Denied([\"hun\", \"ter2\"].join(\"\"))
    assert([denied] == [Denied(\"\")])
}
";
    let dir = project("secret-errors", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--report", "json=report.json"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert_eq!(stdout.matches("\nerror: <secret>\n").count(), 2, "{stdout}");
    assert!(stdout.contains("\n  left:  [<secret>]\n  right: [<secret>]\n"), "{stdout}");
    let report = std::fs::read_to_string(dir.join("report.json")).unwrap();
    assert!(report.contains("<secret>") && !format!("{stdout}{stderr}{report}").contains("hunter2"), "{report}");
}

/// A panic whose message has a line that reads as the start of a stack keeps
/// its own frames in the report for tools, and gives none of its message.
#[test]
fn a_message_that_reads_as_a_stack_gives_no_frames() {
    let tests = "test fails {\n    panic(\"it said\\nstack:\\n  other  other.to:1:1\")\n}\n";
    let dir = project("testing-message-stack", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--report", "json=report.json"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
    let failure = &report["tests"][0]["attempts"][0]["failure"];
    let frames: Vec<&str> =
        failure["stack"].as_array().unwrap().iter().filter_map(|frame| frame["function"].as_str()).collect();
    assert!(!frames.is_empty() && !frames.contains(&"other"), "{failure}");
}

#[test]
fn dev_dependencies_are_for_tests() {
    let tests = "import helpers\n\ntest usesHelpers {\n    assert(helpers.twice(3) == 6)\n}\n";
    let dir = project("testing-dev-dependencies", tests);
    let helpers = dir.join("helpers");
    std::fs::create_dir_all(&helpers).unwrap();
    std::fs::write(helpers.join("main.to"), "pub fn twice(n: Int): Int {\n    n * 2\n}\n").unwrap();
    let manifest = "[package]\nname = \"app\"\n\n[dev-dependencies]\nhelpers = { path = \"helpers\" }\n";
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let (stdout, _, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}");
    assert!(stdout.contains("test app::unit::app::usesHelpers ... ok"), "{stdout}");
    // The program does not see it.
    std::fs::write(dir.join("src/main.to"), "import helpers\n\nfn main() {}\n").unwrap();
    let (_, stderr, status) = tondo(&dir, &["build"]);
    assert_ne!(status, 0);
    assert!(stderr.contains("error[E1008]: `helpers` is a dev-dependency, which only tests import"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn an_interrupted_run_cancels_its_tests() {
    let tests = "\
import std.fs
import std.time

test early {
    assert(true)
}

test waits {
    defer {
        _ = fs.writeText(\"cleaned\", \"yes\")
    }
    _ = fs.writeText(\"started\", \"yes\")
    time.sleep(time.seconds(60))
}
";
    let dir = project("interrupted", tests);
    let child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["test", "--jobs", "1", "--report", "json=report.json"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    common::until("the test's start", || dir.join("started").exists().then_some(()));
    common::command("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(4), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.starts_with("test app::unit::app::early ... ok\n"), "{stdout}");
    assert!(stdout.contains("interrupted: 1 of 2 tests ran; no report was written"), "{stdout}");
    assert!(dir.join("cleaned").exists(), "the test's defer did not run");
    assert!(!dir.join("report.json").exists());
}

/// A package with no `main`, as one that others depend on, is checked
/// and tested (testing 6.3); only running it needs an entry point.
#[test]
fn a_package_without_main() {
    let dir = project("no_main", "test doubles {\n    assert(twice(2) == 4)\n}\n");
    std::fs::write(dir.join("src/main.to"), "pub fn twice(n: Int): Int {\n    n * 2\n}\n").unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("app::unit::app::doubles ... ok"), "{stdout}");
    let (_, stderr, status) = tondo(&dir, &["check"]);
    assert_eq!((status, stderr.as_str()), (0, ""));
    let (_, stderr, status) = tondo(&dir, &["run"]);
    assert!(status != 0 && stderr.contains("error[E1806]: nothing to run"), "{stderr}");
}

/// `--test-format events`: a line of JSON as each pass begins and each
/// suite or test starts and ends, retries included, then the report.
#[test]
fn reports_events_as_tests_run() {
    let tests = "\
import std.console
import std.testing

test passes {
    console.println(\"said\")
}

test fails {
    assert(1 == 2, \"one is not two\")
}

suite group {
    test skips {
        testing.skip(\"later\")
    }
}
";
    let dir = project("events", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--test-format", "events", "--retry", "1"]);
    assert_eq!(status, 1, "{stderr}");
    let events: Vec<serde_json::Value> = stdout.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let short = |id: &serde_json::Value| id.as_str().map(|id| id.rsplit("::").next().unwrap().to_string());
    let seen: Vec<String> = events
        .iter()
        .map(|e| {
            let id = short(&e["id"]);
            let what = [e["event"].as_str(), id.as_deref(), e["status"].as_str()];
            format!("{} r{}", what.iter().flatten().copied().collect::<Vec<_>>().join(" "), e["round"])
        })
        .collect();
    assert_eq!(
        seen,
        [
            "pass r0",
            "start fails r0",
            "end fails failed-panic r0",
            "start group r0",
            "start skips r0",
            "end skips skipped r0",
            "end group passed r0",
            "start passes r0",
            "output passes r0",
            "end passes passed r0",
            "pass r1",
            "start fails r1",
            "end fails failed-panic r1",
            "report rnull",
        ]
    );
    // What a test writes comes as it writes it, and again with its end.
    assert_eq!(events[8]["stdout"]["data"], "said\n");
    assert_eq!(events[0]["format"], "tondo-test-events-0.1/1");
    assert_eq!(events[0]["tests"].as_array().unwrap().len(), 3);
    assert_eq!(
        events[2]["failure"]["message"],
        "assertion-failed: one is not two\n  condition: 1 == 2\n  left:  1\n  right: 2"
    );
    assert_eq!(events[2]["failure"]["source"]["line"], 9);
    assert_eq!(events[9]["stdout"]["data"], "said\n");
    // The two sides of the comparison, for a diff.
    assert_eq!(events[2]["failure"]["comparison"], serde_json::json!({ "left": "1", "right": "2" }));
    // And the panic's data.
    let data = serde_json::json!({ "condition": "1 == 2", "left": "1", "right": "2" });
    assert_eq!(events[2]["failure"]["data"], data);
    let report = &events.last().unwrap()["report"];
    assert_eq!((&report["format"], &report["summary"]["failed_panic"]), (&"tondo-test-report-0.1/1".into(), &1.into()));

    // What does not compile has only the report, which says so.
    std::fs::write(dir.join("src/main_test.to"), "test broken {\n    missing()\n}\n").unwrap();
    let (stdout, _, status) = tondo(&dir, &["test", "--test-format", "events"]);
    assert_eq!(status, 1);
    let event: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!((&event["event"], &event["report"]["compiled"]), (&"report".into(), &false.into()));
}

/// `--watch` runs the tests, then after each change those it may affect,
/// until it is interrupted: here, a change to a module runs the tests of
/// what imports it and not the others.
#[test]
fn watches_and_runs_what_a_change_affects() {
    use std::io::BufRead;
    let dir = project("watch", "test standsAlone {\n    assert(2 == 2)\n}\n");
    std::fs::create_dir_all(dir.join("src/shapes")).unwrap();
    std::fs::write(dir.join("src/shapes/shapes.to"), "pub fn sides(): Int {\n    3\n}\n").unwrap();
    std::fs::write(dir.join("src/shapes/shapes_test.to"), "test hasSides {\n    assert(sides() == 3)\n}\n").unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/api.to"),
        "import app.shapes\n\ntest usesShapes {\n    assert(shapes.sides() == 3)\n}\n",
    )
    .unwrap();
    let errors = common::Errors::of("tondo test --watch");
    let mut child = common::Group::start(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["test", "--watch", "--test-format", "events"])
            .current_dir(&dir)
            .stdout(std::process::Stdio::piped())
            .stderr(errors.file()),
    );
    let (sender, lines) = std::sync::mpsc::channel();
    let stdout = child.child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let _ = sender.send(line.unwrap());
        }
    });
    // The tests of each run, by the `pass` that starts it.
    let next_run = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut tests = Vec::new();
        loop {
            let line = lines.recv_timeout(deadline - std::time::Instant::now()).expect("an event");
            let event: serde_json::Value = serde_json::from_str(&line).unwrap();
            match event["event"].as_str().unwrap() {
                "pass" => {
                    tests = event["tests"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string()).collect()
                }
                "report" => return tests,
                _ => {}
            }
        }
    };
    let all = ["app::integration::api::usesShapes", "app::unit::app::standsAlone", "app::unit::shapes::hasSides"];
    assert_eq!(next_run(), all);
    // Stamps change only each second on some filesystems: each file is
    // stamped seconds after the last, rather than waiting for the clock to
    // move, and put in place at once, as an editor saves.
    let mut stamp = std::time::SystemTime::now();
    let mut write = |file: &str, text: &str| {
        let written = dir.join(".saving");
        std::fs::write(&written, text).unwrap();
        stamp += std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(&written).unwrap().set_modified(stamp).unwrap();
        std::fs::rename(&written, dir.join(file)).unwrap();
    };
    write("src/shapes/shapes.to", "pub fn sides(): Int {\n    1 + 2\n}\n");
    assert_eq!(next_run(), ["app::integration::api::usesShapes", "app::unit::shapes::hasSides"]);
    write("src/main_test.to", "test standsAlone {\n    assert(3 == 3)\n}\n");
    assert_eq!(next_run(), ["app::unit::app::standsAlone"]);
    // The manifest changed: everything runs.
    write("tondo.toml", "[package]\nname = \"app\"\n\n");
    assert_eq!(next_run(), all);
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(child.wait().unwrap().code(), Some(4));
}

const COVERED: &str = "import std.console

pub enum Shape {
    Circle(Float)
    Square(Float)
    Point
}

pub fn area(shape: Shape): Float {
    match shape {
        Shape.Circle(r) => 3.0 * r * r
        Shape.Square(s) => s * s
        Shape.Point => 0.0
    }
}

pub fn sign(n: Int): Int {
    if n > 0 {
        return 1
    } else {
        return -1
    }
}

pub fn both(a: Bool, b: Bool): Bool {
    a and b
}

pub fn unused(): Int {
    42
}

fn main() {
    console.println(\"{area(Shape.Point)}\")
}
";

/// `TONDO_COVERAGE_STD`, internal, counts the standard library's lines too:
/// a coverage build kept without it is not the one a run with it uses.
#[test]
fn coverage_of_the_library_is_a_build_of_its_own() {
    let dir = project("coverage-std", "test sums {\n    assert([1, 2, 3].sumBy(n => n) == 6)\n}\n");
    let json = dir.join("coverage.json");
    let report = format!("coverage={}", json.display());
    let files = |library: bool| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["test", "--coverage", "--report", &report]).current_dir(&dir);
        if library {
            command.env("TONDO_COVERAGE_STD", "1");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let covered: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        covered["files"].as_array().unwrap().len()
    };
    assert_eq!(files(false), 1);
    assert!(files(true) > 1);
}

/// Where the time of a directory cannot be set, `tondo` still knows its own: one
/// command has one, and leaves none.
#[cfg(target_os = "linux")]
#[test]
fn a_disk_that_sets_no_times_leaves_no_directory() {
    use std::os::unix::process::CommandExt;
    let dir = project("coverage-times", "test signs {\n    assert(sign(5) == 1)\n}\n");
    std::fs::write(dir.join("src/main.to"), COVERED).unwrap();
    let temporary = dir.join("temporary");
    std::fs::create_dir(&temporary).unwrap();
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["test", "--coverage"]).current_dir(&dir).env("TMPDIR", &temporary);
    unsafe { command.pre_exec(|| common::refuse_call(libc::SYS_utimensat, libc::EPERM)) };
    let output = match command.output() {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {
            eprintln!("skipped: no filter of system calls takes here: {error}");
            return;
        }
        output => output.unwrap(),
    };
    assert!(output.status.success(), "{output:?}");
    let there = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let left: Vec<_> = there.filter(|name| name.starts_with("tondo-work-")).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Coverage: the lines, functions and ways of branches of the project's
/// code that the tests ran, as JSON, LCOV and a summary; what no test
/// calls counts as not run, and the tests themselves do not count.
#[test]
fn measures_coverage() {
    let tests = "\
test areas {
    assert(area(Shape.Circle(1.0)) == 3.0)
    assert(area(Shape.Square(2.0)) == 4.0)
}

test signs {
    assert(sign(5) == 1)
}

test logic {
    assert(both(false, true) == false)
}
";
    let dir = project("coverage", tests);
    std::fs::write(dir.join("src/main.to"), COVERED).unwrap();
    let (json, lcov) = (dir.join("coverage.json"), dir.join("lcov.info"));
    let reports = [format!("coverage={}", json.display()), format!("lcov={}", lcov.display())];
    let (stdout, stderr, status) =
        tondo(&dir, &["test", "--coverage", "--jobs", "2", "--report", &reports[0], "--report", &reports[1]]);
    assert_eq!(status, 0, "{stderr}");
    assert!(
        stdout.ends_with(
            "\ncoverage:\n  src/main.to  lines 60.0% (6/10)      functions 60.0% (3/5)     branches 57.1% (4/7)\n  total        lines 60.0% (6/10)      functions 60.0% (3/5)     branches 57.1% (4/7)\n"
        ),
        "{stdout}"
    );
    let covered: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    assert_eq!(covered["format"], "tondo-coverage-0.1/1");
    assert_eq!(covered["files"].as_array().unwrap().len(), 1, "only the project's code counts: {covered}");
    let file = &covered["files"][0];
    assert_eq!(file["file"], "src/main.to");
    let lines: Vec<(u64, u64)> = file["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["line"].as_u64().unwrap(), l["count"].as_u64().unwrap()))
        .collect();
    // Each line counts the times a statement written on it started: the
    // `match` once a call, each arm once it ran.
    assert_eq!(lines, [(10, 2), (11, 1), (12, 1), (13, 0), (18, 1), (19, 1), (21, 0), (26, 1), (30, 0), (34, 0)]);
    let functions: Vec<(&str, u64, u64)> = file["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["name"].as_str().unwrap(), f["line"].as_u64().unwrap(), f["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(functions, [("area", 9, 2), ("sign", 17, 1), ("both", 25, 1), ("unused", 29, 0), ("main", 33, 0)]);
    let ways: Vec<(u64, &str, u64)> = file["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["branch"]["line"].as_u64().unwrap(), b["label"].as_str().unwrap(), b["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        ways,
        [
            (10, "Shape.Circle(r)", 1),
            (10, "Shape.Square(s)", 1),
            (10, "Shape.Point", 0),
            (18, "then", 1),
            (18, "else", 0),
            (26, "short-circuited", 1),
            (26, "evaluated", 0),
        ]
    );
    assert_eq!(covered["summary"]["branches"], serde_json::json!({ "found": 7, "hit": 4 }));
    let lcov = std::fs::read_to_string(&lcov).unwrap();
    for part in [
        "TN:\nSF:src/main.to\nFN:9,area\n",
        "FNDA:0,unused\n",
        "BRDA:10,0,2,0\n",
        "DA:13,0\n",
        "LF:10\nLH:6\nend_of_record\n",
    ] {
        assert!(lcov.contains(part), "missing {part:?} in {lcov}");
    }
    // A loop's head counts each check, its body each turn.
    let looping = project("coverage-loops", "test sums {\n    assert(total([1, 2, 3]) == 8)\n}\n");
    let source = "pub fn total(values: Array[Int]): Int {\n    var sum = 0\n    for value in values {\n        sum = sum + value\n    }\n    var n = 0\n    for n < 2 {\n        n = n + 1\n    }\n    sum + n\n}\n\nfn main() {}\n";
    std::fs::write(looping.join("src/main.to"), source).unwrap();
    let report = looping.join("coverage.json");
    let (_, stderr, status) = tondo(&looping, &["test", "--report", &format!("coverage={}", report.display())]);
    assert_eq!(status, 0, "{stderr}");
    let covered: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    let lines: Vec<(u64, u64)> = covered["files"][0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["line"].as_u64().unwrap(), l["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(lines, [(2, 1), (3, 4), (4, 3), (6, 1), (7, 3), (8, 2), (10, 1)]);
    // A `??` and a `?.` are branches of two ways: there was a value, or
    // there was none.
    let tests = "test one {\n    assert(first([4]) == 4)\n    assert(length(none) == none)\n}\n";
    let defaulted = project("coverage-default", tests);
    let source = "pub fn first(values: Array[Int]): Int {\n    values.first() ?? 0\n}\n\npub fn length(text: String?): Int? {\n    text?.length()\n}\n\nfn main() {}\n";
    std::fs::write(defaulted.join("src/main.to"), source).unwrap();
    let report = defaulted.join("coverage.json");
    let (_, stderr, status) = tondo(&defaulted, &["test", "--report", &format!("coverage={}", report.display())]);
    assert_eq!(status, 0, "{stderr}");
    let covered: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    let ways: Vec<(u64, &str, u64)> = covered["files"][0]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["branch"]["line"].as_u64().unwrap(), b["label"].as_str().unwrap(), b["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(ways, [(2, "none", 0), (2, "value", 1), (6, "none", 1), (6, "value", 0)], "{covered}");
    // Without coverage the build counts nothing, and says nothing of it.
    let (stdout, _, _) = tondo(&dir, &["test"]);
    assert!(!stdout.contains("coverage"), "{stdout}");
}

/// `--bench` measures a program as it runs outside the tests, without the
/// watches `tondo test` adds on its own (toolchain 8): a lock taken alone
/// allocates nothing, where the watch of lost updates keeps where each lock
/// was taken.
#[test]
fn benchmarks_measure_without_the_watches_of_tests() {
    let tests = "import std.sync\nimport std.testing\n\ntest locks {\n    let counter = sync.Mutex(0)\n    \
        testing.bench(\"lock 100\", () {\n        for _ in 0..100 {\n            counter.update((count) { count += 1 })\n        \
        }\n    })\n}\n";
    let dir = project("bench-watches", tests);
    let (stdout, _, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.1", "--test-format", "json"]);
    assert_eq!(status, 0, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let benchmark = &report["tests"][0]["attempts"][0]["benchmarks"][0];
    assert_eq!(benchmark["allocations_per_op"].as_f64(), Some(0.0), "{benchmark}");
}

#[test]
fn measures_benchmarks() {
    let tests = "\
import std.console
import std.testing

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

fn parse(text: String): Int ! String {
    if text == \"\" {
        fail \"empty\"
    }
    text.length()
}

test fibonacci {
    for n in [5, 15] {
        testing.bench(\"fib {n}\", () { fib(n) })
    }
}

test once {
    testing.bench(\"print\", () { console.println(\"ran\") })
}

test joins {
    testing.bench(\"join\", () { \"{[1, 2, 3]}\" })
}

test fails {
    testing.bench(\"parse\", () { parse(\"\")? })?
}

test twice {
    testing.bench(\"same\", () { 1 })
    testing.bench(\"same\", () { 2 })
}

test plain {
    assert(fib(3) == 2)
}
";
    let dir = project("benchmarks", tests);
    // A plain run runs each body once.
    let (stdout, _, status) = tondo(&dir, &["test", "--show-output"]);
    assert_eq!(status, 1, "{stdout}");
    for part in [
        "test app::unit::app::fibonacci ... ok\n",
        "test app::unit::app::once ... ok\n",
        "test app::unit::app::plain ... ok\n",
        "--- app::unit::app::fails\nerror: empty\n --> src/main_test.to:33:5\n",
        "panic[P2009]: test-bench-conflict: this test already has a benchmark named \"same\"",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in {stdout}");
    }
    assert_eq!(stdout.matches("ran\n").count(), 1, "{stdout}");
    // The list says which tests are benchmarks.
    let (stdout, _, _) = tondo(&dir, &["test", "--list", "--test-format", "json"]);
    let list: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let marked: Vec<(&str, bool)> = list["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["bench"].as_bool().unwrap()))
        .collect();
    assert_eq!(
        marked,
        [("fails", true), ("fibonacci", true), ("joins", true), ("once", true), ("plain", false), ("twice", true)]
    );
    // `--bench` measures the benchmarks alone.
    let exact = ["--exact", "app::unit::app::fibonacci", "--exact", "app::unit::app::joins", "--exact"];
    let mut args = vec!["test", "--bench", "--bench-time", "0.2"];
    args.extend(exact);
    args.push("app::unit::app::fails");
    let (stdout, _, status) = tondo(&dir, &args);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("test app::unit::app::fibonacci ... ok\n  fib 5 "), "{stdout}");
    assert!(stdout.contains("/op  ±") && stdout.contains(" allocs/op  "), "{stdout}");
    args.extend(["--test-format", "json"]);
    let (stdout, _, _) = tondo(&dir, &args);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["bench"]["time_ms"], 200, "{report}");
    assert!(report["bench"]["cpus"].as_u64().unwrap() >= 1);
    let measured = |name: &str| {
        let test = report["tests"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap().clone();
        test["attempts"][0]["benchmarks"].clone()
    };
    let fib = measured("fibonacci");
    let names: Vec<&str> = fib.as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["fib 5", "fib 15"]);
    let median = |b: &serde_json::Value| b["ns_per_op"]["median"].as_f64().unwrap();
    assert!(median(&fib[1]) > median(&fib[0]) * 10.0, "{fib}");
    for benchmark in fib.as_array().unwrap() {
        let samples = benchmark["samples"].as_u64().unwrap();
        assert!((5..=50).contains(&samples), "{benchmark}");
        assert_eq!(benchmark["samples_ns_per_op"].as_array().unwrap().len() as u64, samples);
        assert_eq!(benchmark["allocations_per_op"].as_f64(), Some(0.0), "{benchmark}");
    }
    // What a body makes counts, on the heap or in a region: the text the
    // join makes goes in the region of the benchmark's turn.
    let joins = &measured("joins")[0];
    let made = |field: &str| joins[field].as_f64().unwrap();
    assert!(made("allocations_per_op") + made("region_allocations_per_op") >= 1.0, "{joins}");
    assert_eq!(measured("fails"), serde_json::json!([]), "a body that fails measures nothing");
    // Benchmarks run alone, optimized and once.
    let (_, stderr, status) = tondo(&dir, &["test", "--bench", "--jobs", "2"]);
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("--bench measures each benchmark once, alone and optimized"), "{stderr}");
    let (_, stderr, _) = tondo(&dir, &["test", "--bench-time", "1"]);
    assert!(stderr.contains("it goes with --bench"), "{stderr}");
    // Only a test's own body measures.
    std::fs::write(
        dir.join("src/main_test.to"),
        "import std.testing\n\nfn helper() {\n    testing.bench(\"x\", () { 1 })\n}\n\ntest uses {\n    helper()\n}\n",
    )
    .unwrap();
    let (_, stderr, _) = tondo(&dir, &["test"]);
    assert!(stderr.contains("error[E2006]"), "{stderr}");
}

/// Whether the system lets a program count its own instructions as the
/// runtime asks it to, with `perf_event_open` on the calling thread, which
/// a container's filter of system calls may refuse whatever
/// `perf_event_paranoid` says.
fn counts_itself() -> bool {
    opens_a_counter(0)
}

/// Whether it does with counters that pass to the threads a thread starts,
/// and not to processes: `inherit` and `inherit_thread`, from Linux 5.13.
fn counts_its_threads() -> bool {
    opens_a_counter(1 << 1 | 1 << 35)
}

/// Whether the system opens a counter of the instructions the calling
/// thread runs outside the kernel, with those flags too.
fn opens_a_counter(flags: u64) -> bool {
    #[cfg(target_os = "linux")]
    {
        /// `perf_event_attr` as its first version lays it out.
        #[repr(C)]
        #[derive(Default)]
        struct Attr {
            kind: u32,
            size: u32,
            config: u64,
            sample: [u64; 3],
            flags: u64,
            wakeup: [u32; 2],
            config1: u64,
        }
        let flags = flags | 1 << 5 | 1 << 6;
        let attr = Attr { size: size_of::<Attr>() as u32, config: 1, flags, ..Attr::default() };
        let file = unsafe { libc::syscall(libc::SYS_perf_event_open, &attr as *const Attr, 0, -1i32, -1i32, 8u64) };
        if file >= 0 {
            unsafe { libc::close(file as i32) };
            return true;
        }
    }
    let _ = flags;
    false
}

/// A benchmark counts what the threads that start in its counted runs do,
/// ended before the count is read: here each run starts one from C, which
/// takes a million steps.
#[test]
fn counts_the_instructions_of_threads_that_start_in_a_run() {
    if !counts_its_threads() || common::command("cc").arg("--version").output().is_err() {
        return;
    }
    let tests = "import std.ffi\nimport std.testing\n\nextern fn steps_of_a_thread(times: ffi.CLong): ffi.CLong\n\n\
        test threads {\n    _ = testing.bench(\"a thread\", () => unsafe { steps_of_a_thread(1_000_000) })\n}\n";
    let dir = project("benchmark-threads", tests);
    let source = "#include <pthread.h>\n\nstatic void *run(void *argument) {\n    \
        for (volatile long i = 0; i < *(long *)argument; i++) {}\n    return 0;\n}\n\n\
        long steps_of_a_thread(long times) {\n    pthread_t thread;\n    \
        if (pthread_create(&thread, 0, run, &times)) return 1;\n    return pthread_join(thread, 0);\n}\n";
    std::fs::write(dir.join("steps.c"), source).unwrap();
    let tools: [(&str, &[&str]); 2] =
        [("cc", &["-c", "steps.c", "-o", "steps.o"]), ("ar", &["rc", "libsteps.a", "steps.o"])];
    for (tool, args) in tools {
        let made = common::command(tool).args(args).current_dir(&dir).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    }
    let manifest = "[package]\nname = \"app\"\n\n[native]\nlibraries = [\"libsteps.a\"]\n";
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.05", "--test-format", "json"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let row = &report["tests"][0]["attempts"][0]["benchmarks"][0];
    assert!(row["instructions_per_op"].as_f64().unwrap() > 1_000_000.0, "{row}");
}

/// Where the system lets a program count itself, a benchmark counts the
/// instructions and cycles of a run, and `--regression-by instructions`
/// judges them: the same code passes however its time moves, and three
/// times the work regresses. Where it cannot count, judging by them fails
/// with why.
#[test]
fn judges_benchmarks_by_their_instructions() {
    for uncounted in [false, true] {
        judges_by_instructions(uncounted);
    }
}

/// The test above, on the machine as it is or, `uncounted`, as on one that
/// refuses the processor's counters.
fn judges_by_instructions(uncounted: bool) {
    let tondo = |dir: &Path, args: &[&str]| tondo_on(dir, args, uncounted);
    let tests = "import std.testing\n\ntest fibonacci {\n    testing.bench(\"fib 15\", () { fib(15) })\n}\n";
    let dir = project(&format!("benchmark-instructions-{uncounted}"), tests);
    let source = |extra: &str| {
        format!(
            "pub fn fib(n: Int): Int {{\n    if n < 2 {{\n        return n\n    }}\n    fib(n - 1) + fib(n - 2){extra}\n}}\n\nfn main() {{}}\n"
        )
    };
    std::fs::write(dir.join("src/main.to"), source("")).unwrap();
    let bench = ["test", "--bench", "--bench-time", "0.2"];
    let (stdout, stderr, status) = tondo(&dir, &[&bench[..], &["--save-baseline", "main"]].concat());
    assert_eq!(status, 0, "{stderr}");
    // In two layouts of the code, each benchmark gives the time of each.
    let (laid, _, status) = tondo(&dir, &[&bench[..], &["--layouts", "2", "--test-format", "json"]].concat());
    assert_eq!(status, 0, "{laid}");
    let report: serde_json::Value = serde_json::from_str(&laid).unwrap();
    let layouts = &report["tests"][0]["attempts"][0]["benchmarks"][0]["layouts_ns_per_op"];
    assert_eq!(layouts.as_array().map(Vec::len), Some(2), "{report}");
    let (laid, _, _) = tondo(&dir, &[&bench[..], &["--layouts", "2"]].concat());
    assert!(laid.contains("  2 layouts "), "{laid}");
    let (_, stderr, status) = tondo(&dir, &[&bench[..], &["--layouts", "2", "--against", "HEAD"]].concat());
    assert_eq!(status, 2);
    assert!(stderr.contains("compare layouts with --compiler or with --baseline"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &[&bench[..], &["--layouts", "1"]].concat());
    assert_eq!(status, 2);
    assert!(stderr.contains("--layouts takes how many layouts"), "{stderr}");
    let counts = !uncounted && counts_itself();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("target/bench/main.json")).unwrap()).unwrap();
    // The load the baseline was measured under, which a comparison with one
    // measured on a busy machine says.
    assert!(saved["environment"]["load"].is_object(), "{saved}");
    let mut busy = saved.clone();
    busy["environment"]["load"] = serde_json::json!({ "start": 1000.0, "end": 1000.0 });
    std::fs::write(dir.join("target/bench/busy.json"), busy.to_string()).unwrap();
    let (compared, _, _) = tondo(&dir, &[&bench[..], &["--baseline", "busy"]].concat());
    assert!(compared.contains("note: the baseline was measured on a busy machine (load 1000.0 on "), "{compared}");
    assert!(compared.contains("its times are not to be compared, its instructions are"), "{compared}");
    let judged =
        [&bench[..], &["--baseline", "main", "--max-regression", "5", "--regression-by", "instructions"]].concat();
    if !counts {
        assert!(saved["benchmarks"][0]["instructions_per_op"].is_null(), "{saved}");
        let (stdout, _, status) = tondo(&dir, &judged);
        assert_eq!(status, 1, "{stdout}");
        assert!(stdout.contains("its instructions were not counted on both sides"), "{stdout}");
        return;
    }
    let instructions = saved["benchmarks"][0]["instructions_per_op"].as_f64().unwrap();
    assert!(instructions > 1000.0 && saved["benchmarks"][0]["cycles_per_op"].as_f64().unwrap() > 0.0, "{saved}");
    for counter in ["branch_misses_per_op", "l1d_misses_per_op", "l1i_misses_per_op"] {
        assert!(saved["benchmarks"][0].get(counter).is_some(), "{counter}: {saved}");
    }
    assert!(stdout.contains(" ins/op\n"), "{stdout}");
    let (stdout, _, status) = tondo(&dir, &judged);
    assert_eq!(status, 0, "{stdout}");
    assert!(stdout.contains("% ins\n") || stdout.contains("% ins, "), "{stdout}");
    std::fs::write(dir.join("src/main.to"), source(" + 0 * (fib(n - 1) + fib(n - 2))")).unwrap();
    let (stdout, _, status) = tondo(&dir, &[&judged[..], &["--test-format", "json"]].concat());
    assert_eq!(status, 1, "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["bench"]["regression_by"], "instructions");
    let compared = &report["tests"][0]["attempts"][0]["benchmarks"][0]["baseline"];
    assert!(compared["instructions_change_percent"].as_f64().unwrap() > 50.0, "{compared}");
    assert!(compared["counters_change_percent"]["cycles"].as_f64().unwrap() > 50.0, "{compared}");
    assert!(compared["regressed"].as_str().unwrap().ends_with("% more instructions"), "{compared}");
    // What goes with what.
    let (_, stderr, status) =
        tondo(&dir, &[&bench[..], &["--baseline", "main", "--regression-by", "instructions"]].concat());
    assert_eq!(status, 2);
    assert!(stderr.contains("--regression-by says what --max-regression judges"), "{stderr}");
}

#[test]
fn compares_benchmarks_with_baselines() {
    let tests = "\
import std.testing

test fibonacci {
    testing.bench(\"fib 15\", () { fib(15) })
}
";
    let dir = project("benchmark-baselines", tests);
    let source = |extra: &str| {
        format!(
            "pub fn fib(n: Int): Int {{\n    if n < 2 {{\n        return n\n    }}\n    fib(n - 1) + fib(n - 2){extra}\n}}\n\nfn main() {{}}\n"
        )
    };
    std::fs::write(dir.join("src/main.to"), source("")).unwrap();
    let bench = ["test", "--bench", "--bench-time", "0.2"];
    let (_, stderr, status) = tondo(&dir, &[&bench[..], &["--save-baseline", "main"]].concat());
    assert_eq!(status, 0, "{stderr}");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("target/bench/main.json")).unwrap()).unwrap();
    assert_eq!(saved["format"], "tondo-bench-baseline-0.1/1");
    assert_eq!(saved["benchmarks"][0]["test"], "app::unit::app::fibonacci");
    assert_eq!(saved["benchmarks"][0]["name"], "fib 15");
    // Three times the work is slower, beyond what is allowed.
    std::fs::write(dir.join("src/main.to"), source(" + 0 * (fib(n - 1) + fib(n - 2))")).unwrap();
    let compare = [&bench[..], &["--baseline", "main", "--max-regression", "5"]].concat();
    let (stdout, _, status) = tondo(&dir, &compare);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("% slower, ") && stdout.contains(", REGRESSED\n"), "{stdout}");
    assert!(stdout.contains("benchmarks that regressed beyond 5%:\n  app::unit::app::fibonacci fib 15: "), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &[&compare[..], &["--test-format", "json"]].concat());
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["bench"]["baseline"]["kind"], "saved");
    assert_eq!(report["bench"]["max_regression_percent"].as_f64(), Some(5.0));
    let compared = &report["tests"][0]["attempts"][0]["benchmarks"][0]["baseline"];
    assert_eq!(compared["verdict"], "slower", "{compared}");
    assert!(compared["change_percent"].as_f64().unwrap() > 50.0, "{compared}");
    assert!(compared["regressed"].as_str().unwrap().ends_with("% slower"), "{compared}");
    // Against a revision: the committed one, built and run alongside.
    let git = |args: &[&str]| {
        let status = common::command("git").args(args).current_dir(&dir).status().unwrap();
        assert!(status.success(), "git {args:?}");
    };
    std::fs::remove_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(dir.join("src/main.to"), source("")).unwrap();
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "fast"]);
    std::fs::write(dir.join("src/main.to"), source(" + 0 * (fib(n - 1) + fib(n - 2))")).unwrap();
    let against = [&bench[..], &["--against", "HEAD", "--max-regression", "5"]].concat();
    let (stdout, stderr, status) = tondo(&dir, &against);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stderr.contains("tondo: building the tests of HEAD ("), "{stderr}");
    assert!(stdout.contains("% slower, ") && stdout.contains(", REGRESSED\n"), "{stdout}");
    // The same code is not slower, even on a machine shared with others.
    std::fs::write(dir.join("src/main.to"), source("")).unwrap();
    let (stdout, _, status) = tondo(&dir, &[&bench[..], &["--against", "HEAD", "--max-regression", "1000"]].concat());
    assert_eq!(status, 0, "{stdout}");
    // What goes with what.
    for (args, said) in [
        (vec!["test", "--baseline", "main"], "--baseline is about benchmarks: it goes with --bench"),
        (vec!["test", "--bench", "--max-regression", "5"], "--max-regression compares with a baseline"),
        (vec!["test", "--bench", "--against", "HEAD", "--compiler", "tondo"], "choose one"),
        (vec!["test", "--bench", "--against", "nowhere"], "git knows no revision nowhere"),
        (vec!["test", "--series", "HEAD..HEAD"], "--series is about benchmarks: it goes with --bench"),
        (vec!["test", "--bench", "--fresh"], "--fresh measures a series again: it goes with --series"),
        (vec!["test", "--bench", "--series", "HEAD..HEAD", "--compiler", "tondo"], "it does not go with --compiler"),
        (vec!["test", "--bench", "--series", "HEAD"], "--series takes <base>..<head>"),
        (vec!["test", "--bench", "--series", "nowhere..HEAD"], "nowhere is no revision of"),
        // An id apart from its option, and in a series before anything is
        // built, in the same words.
        (vec!["test", ".", "--exact", "a", "b"], "--exact takes one id: write it again for each, as `--exact b`"),
        (vec!["test", "--exact", "a", "b"], "as `--exact b`"),
        (vec!["test", "--bench", "--series", "nowhere..HEAD", "--exact", "a", "b"], "as `--exact b`"),
        (vec!["test", "--bench", "--series", "nowhere..HEAD", "--jobs", "2"], "it does not go with --jobs"),
        (vec!["test", "--bench", "--series", "nowhere..HEAD", "--nothing"], "unknown option --nothing"),
        (vec!["test", "--bench", "--series", "nowhere..HEAD", "--baseline", "none"], "cannot read the baseline"),
    ] {
        let (_, stderr, status) = tondo(&dir, &args);
        assert_ne!(status, 0);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
    }
}

#[test]
fn writes_reports_for_people() {
    let tests = "\
import std.testing

test adds {
    assert(add(1, 2) == 3)
}

test breaks {
    assert(add(1, 1) == 3)
}

test waits {
    testing.skip(\"needs a database\")
}

test adding {
    testing.bench(\"add | sum\", () { add(2, 3) })
}
";
    let dir = project("reports", tests);
    std::fs::write(dir.join("src/main.to"), "pub fn add(a: Int, b: Int): Int {\n    a + b\n}\n\nfn main() {}\n")
        .unwrap();
    let (markdown, html) = (dir.join("report.md"), dir.join("report.html"));
    let reports = [format!("markdown={}", markdown.display()), format!("html={}", html.display())];
    let (_, stderr, status) = tondo(&dir, &["test", "--coverage", "--report", &reports[0], "--report", &reports[1]]);
    assert_eq!(status, 1, "{stderr}");
    let text = std::fs::read_to_string(&markdown).unwrap();
    for part in [
        "# Tests of app\n\n**FAILED: 2 passed, 1 failed, 1 skipped, 0 blocked, in ",
        "## Failures\n\n### `app::unit::app::breaks`\n\n```text\npanic[P0007]: assertion-failed",
        "## Skipped\n\n- `app::unit::app::waits`: needs a database\n",
        "## Coverage\n\n| File | Lines | Functions | Branches |\n|---|---:|---:|---:|\n| `src/main.to` | ",
        "| **Total** | ",
    ] {
        assert!(text.contains(part), "missing {part:?} in {text}");
    }
    let page = std::fs::read_to_string(&html).unwrap();
    assert!(page.starts_with("<!doctype html>") && !page.contains("<script"), "{page}");
    assert!(page.contains("<h2>Coverage</h2>") && page.contains("assertion-failed"), "{page}");
    // Benchmarks, with their table.
    let (_, stderr, _) =
        tondo(&dir, &["test", "--bench", "--bench-time", "0.1", "--report", &reports[0], "--report", &reports[1]]);
    let text = std::fs::read_to_string(&markdown).unwrap();
    assert!(text.contains("## Benchmarks\n\nMeasured for 0.1 s each on "), "{text}{stderr}");
    assert!(text.contains("| Test | Benchmark | Time/op | ± | Allocs/op | B/op | Ins/op |\n"), "{text}");
    assert!(text.contains("| `adding` | add \\| sum | "), "{text}");
    let page = std::fs::read_to_string(&html).unwrap();
    assert!(page.contains("<td>add | sum</td>") && page.contains("<svg"), "{page}");
}

/// `testing.allocations` counts what a closure allocates in its task, in
/// the optimized build of the tests: a text grown in place a few times, an
/// array given its room once, a sum none; and a test can hold a function
/// to that number.
#[test]
fn a_test_counts_what_a_call_allocates() {
    let tests = "\
import std.testing

fn receipt(lines: Array[Int]): String {
    var text = \"\"
    for line in lines {
        text = \"{text}{line}\\n\"
    }
    text
}

fn listed(count: Int): Array[Int] {
    var out: Array[Int] = []
    for i in 0..count {
        out.push(i * i)
    }
    out
}

test counts {
    let lines = [10, 20, 30, 40]
    let made = testing.allocations(() { receipt(lines) })
    let many = testing.allocations(() { listed(1000) })
    let sum = testing.allocations(() { lines[0] + lines[1] })
    testing.log(\"{made} {many} {sum}\")
    assert(made <= 3 and many == 1 and sum == 0)
}

test heldToIt {
    assert(testing.allocations(() { listed(10) }) <= 0)
}
";
    let dir = project("allocations", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--show-output"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("1 passed; 1 failed"), "{stdout}");
    assert!(stdout.contains("heldToIt") && stdout.contains("assert"), "{stdout}");
}

/// What a function makes in a region is counted beside the heap: a
/// benchmark's row says it after its `allocs/op`, and its report apart;
/// `testing.allocations` counts both, which are the row's two figures
/// added, and `testing.heapAllocations` the heap's alone; and a memory
/// profile gives the lines that allocate in regions as kinds of their own.
#[test]
fn what_regions_make_is_counted_beside_the_heap() {
    let tests = "\
import std.testing

fn squares(count: Int): Int {
    var values: Array[Int] = []
    for i in 0..count {
        values.push(i * i)
    }
    values.length()
}

test counted {
    let both = testing.allocations(() { squares(100) })
    let heap = testing.heapAllocations(() { squares(100) })
    testing.log(\"counted {both} {heap}\")
    testing.bench(\"squares\", () { squares(100) })
}
";
    let dir = project("in_regions", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--show-output"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("counted 1 0"), "{stdout}");
    let args = ["test", "--bench", "--bench-time", "0.1", "--profile", "memory"];
    let (stdout, stderr, status) = tondo(&dir, &args);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("  0 allocs/op +1 in regions  0 B/op +832 in regions"), "{stdout}");
    let profile = stdout
        .lines()
        .map(str::trim)
        .find(|line| line.ends_with(".memory.pprof"))
        .unwrap_or_else(|| panic!("{stdout}"));
    let (shown, stderr, status) =
        tondo(&dir, &["profile", "show", profile, "--sample", "region_objects", "--lines", "--json"]);
    assert_eq!(status, 0, "{shown}{stderr}");
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    let line = &shown["lines"][0];
    assert_eq!(
        (&line["file"], &line["line"]),
        (&serde_json::json!("src/main_test.to"), &serde_json::json!(6)),
        "{shown}"
    );
    let (report, stderr, status) = tondo(&dir, &["test", "--bench", "--bench-time", "0.1", "--test-format", "json"]);
    assert_eq!(status, 0, "{report}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    let measured = &report["tests"][0]["attempts"][0]["benchmarks"][0];
    let figures =
        ["allocations_per_op", "region_allocations_per_op", "region_bytes_per_op"].map(|key| measured[key].as_f64());
    assert_eq!(figures, [Some(0.0), Some(1.0), Some(832.0)], "{measured}");
}

/// A test is watched, for its dump, and a benchmark is not: a string that
/// grows makes as many allocations in both, which `testing.allocations`
/// counts, the heap's and the regions' together, as a benchmark's row's two
/// figures added say, and a memory profile's row too. With regions, where
/// the string grows in one, by the heap's steps, and without: the same
/// count either way, as a value the compiler moves to a region allocates
/// as often.
#[test]
fn a_test_and_its_benchmark_count_the_same_allocations() {
    let tests = "\
import std.console
import std.format
import std.testing

fn receipt(lines: Array[Int]): String {
    var text = format.Builder()
    for line in lines {
        text.addLine(\"thing {line}: {line * 5}\")
    }
    text.text()
}

test counted {
    let lines = (0..100).collect()
    console.println(\"allocations: {testing.allocations(() { receipt(lines) })}\")
    testing.bench(\"receipt\", () { receipt(lines) })
}
";
    let dir = project("same_allocations", tests);
    // The row's allocations, the heap's and those it says are in regions.
    let row = |stdout: &str| -> Option<u64> {
        let line = stdout.lines().find(|line| line.trim_start().starts_with("receipt"))?;
        let words: Vec<&str> = line.split_whitespace().collect();
        let at = words.iter().position(|&word| word == "allocs/op")?;
        let heap: u64 = words[at - 1].parse().ok()?;
        let regions = match words.get(at + 1..at + 4) {
            Some([more, "in", "regions"]) => more.strip_prefix('+')?.parse().ok()?,
            _ => 0,
        };
        Some(heap + regions)
    };
    let mut counts = Vec::new();
    for regions in [&[][..], &["--no-lifetimes"]] {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--show-output"], regions].concat());
        assert_eq!(status, 0, "{stdout}{stderr}");
        let counted = stdout.split("allocations: ").nth(1).and_then(|rest| rest.split_whitespace().next());
        let counted: u64 = counted.and_then(|counted| counted.parse().ok()).unwrap_or_else(|| panic!("{stdout}"));
        for profile in [&[][..], &["--profile", "memory"]] {
            let args = [&["test", "--bench", "--bench-time", "0.1"], regions, profile].concat();
            let (stdout, stderr, status) = tondo(&dir, &args);
            assert_eq!(status, 0, "{stdout}{stderr}");
            assert_eq!(row(&stdout), Some(counted), "{counted} counted by the test, {regions:?}:\n{stdout}");
        }
        counts.push(counted);
    }
    assert_eq!(counts[0], counts[1], "with regions and without");
}

/// The functions of a case of `tests/cases/run/regions`, called under
/// `testing.allocations` by a test after `setup`, count the same with
/// regions as without them: what a region takes is counted as the heap's
/// would be.
fn counted_alike(case: &str, setup: &str, calls: &[(&str, &str)]) -> Vec<String> {
    let source =
        std::fs::read_to_string(format!("{}/../../tests/cases/run/regions/{case}.to", env!("CARGO_MANIFEST_DIR")))
            .unwrap();
    let (before, after) = source.split_once("\nfn main(").unwrap();
    let after = after.split_once("\n}\n").unwrap().1;
    let shapes = format!("{before}\n{after}").replace("import std.console\n", "");
    let shapes = shapes.lines().filter(|line| !line.starts_with("// expect")).collect::<Vec<_>>().join("\n");
    let mut tests = format!("import std.console\nimport std.testing\n{shapes}\ntest counted {{\n{setup}");
    for (name, call) in calls {
        tests += &format!("    console.println(\"{name} {{testing.allocations(() {{ {call} }})}}\")\n");
    }
    tests += "}\n";
    let dir = project(&format!("{case}_counted"), &tests);
    let counts = |regions: &[&str]| -> Vec<String> {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--show-output"], regions].concat());
        assert_eq!(status, 0, "{stdout}{stderr}");
        let counts: Vec<String> = stdout
            .lines()
            .map(str::trim)
            .filter(|line| calls.iter().any(|(name, _)| line.starts_with(&format!("{name} "))))
            .map(String::from)
            .collect();
        assert_eq!(counts.len(), calls.len(), "{stdout}");
        counts
    };
    let counted = counts(&[]);
    assert_eq!(counted, counts(&["--no-lifetimes"]));
    counted
}

/// A text an append grows in place allocates as often in a region as on
/// the heap wherever it was made: one a loop extends, one an operation
/// gives, one a function appends to, one a caller appends to, and one in
/// a record's field; and the texts no append grows, which a region gives
/// the room they ask for (tests/cases/run/regions/texts_room.to).
#[test]
fn texts_an_append_grows_count_alike_in_regions() {
    counted_alike(
        "texts_room",
        "    let names = [\"  ada  \", \" bob\", \"eve  \", \"  ian \"].repeat(25)\n",
        &[
            ("receipt", "receipt(100)"),
            ("trimmed", "trimmed(names)"),
            ("given", "given(100)"),
            ("returned", "returned(100)"),
            ("fielded", "fielded(100)"),
            ("users", "users(100)"),
        ],
    );
}

/// A map or a set allocates as often in a region as on the heap: made by
/// its first insertion, grown room by room as a vector is, copied when it
/// is shared (tests/cases/run/regions/maps.to).
#[test]
fn maps_count_alike_in_regions() {
    counted_alike(
        "maps",
        "    let text = \"a b c a b a\"\n",
        &[
            ("counts", "counts(text)"),
            ("distinct", "distinct()"),
            ("squares", "squares(1000).length()"),
            ("shared", "shared()"),
            ("numbers", "numbers()"),
            ("tally", "tally(text)"),
        ],
    );
}

/// A closure a value holds allocates as often in a region as on the heap:
/// in a lazy chain, in each turn of a loop, in a record of handlers, and
/// one a lock's state keeps (tests/cases/run/regions/closures_held.to).
#[test]
fn closures_held_count_alike_in_regions() {
    counted_alike(
        "closures_held",
        // The first lock holding a closure starts the cycle collector. On
        // macOS either thread can allocate its mutex and condition variable.
        // Count a fresh lock once the collector has its own.
        "    assert(locked(3) == 6)\n    var amounts: Array[Int] = []\n    for i in 0..100 {\n        amounts.push(i)\n    }\n",
        &[
            ("chained", "chained(amounts)"),
            ("turns", "turns(amounts)"),
            ("ended", "ended(amounts)"),
            ("handled", "handled(5)"),
            ("locked", "locked(3)"),
        ],
    );
}

/// An object of the runtime allocates as often in a region as on the heap:
/// a reader over a text, a buffer and a regex a function makes and lets
/// go of, and readers an array would hold, which stay on the heap
/// (tests/cases/run/regions/objects.to). Its file is left out: what a
/// file's operations allocate on the runtime's threads moves with the
/// load of the machine, region or not.
#[test]
fn objects_count_alike_in_regions() {
    counted_alike(
        "objects",
        "",
        &[
            ("summed", "summed(\"1\\n2\\n3\\n\") ?? 0"),
            ("buffered", "buffered(5) ?? 0"),
            ("matched", "matched(\"a1 b22 c333\")"),
            ("kept", "kept([\"p\", \"q\"])"),
        ],
    );
}

/// The objects of the runtime that formats, hashes and archives make
/// allocate as often in a region as on the heap: the writers of YAML,
/// TOML, CBOR and MessagePack, a hasher, and what unpacks a compressed text
/// (tests/cases/run/regions/objects_formats.to).
#[test]
fn format_objects_count_alike_in_regions() {
    counted_alike(
        "objects_formats",
        "",
        &[
            ("yaml", "yamlLength(1)"),
            ("toml", "tomlLength(1)"),
            ("cbor", "cborLength(1)"),
            ("pack", "packLength(1)"),
            ("digest", "digested(\"abc\")"),
            ("unpacked", "unpacked(\"hello hello\")"),
        ],
    );
}

/// A deque allocates as often in a region as on the heap: a queue that
/// slides through its storage, one grown at both ends and written, one of
/// texts, and one cleared, which stays on the heap; and one that keeps a
/// window of a steady size slides in the room it took, as many
/// allocations after ten thousand turns as after a hundred, so that a
/// queue a server's loop keeps does not grow its region turn by turn
/// (tests/cases/run/regions/deques.to).
#[test]
fn deques_count_alike_in_regions() {
    let counts = counted_alike(
        "deques",
        "",
        &[
            ("slid", "slid(30)"),
            ("hundred", "steady(100)"),
            ("thousands", "steady(10000)"),
            ("ends", "ends(10)"),
            ("words", "words(12)"),
            ("cleared", "cleared(5)"),
        ],
    );
    let of =
        |name: &str| counts.iter().find(|line| line.starts_with(&format!("{name} "))).map(|line| &line[name.len()..]);
    assert_eq!(of("hundred"), of("thousands"), "{counts:?}");
}

/// An array changed in place allocates as often in a region as on the
/// heap: written by index, pushed and popped, sorted, reversed and written
/// by a slice, and the program's data copied by its first write
/// (tests/cases/run/regions/arrays_written.to).
#[test]
fn arrays_changed_count_alike_in_regions() {
    counted_alike(
        "arrays_written",
        "",
        &[
            ("squares", "squares()"),
            ("pushed", "pushed()"),
            ("sorted", "sorted()"),
            ("stack", "stack()"),
            ("ordered", "ordered()"),
            ("texts", "texts()"),
            ("sliced", "sliced()"),
            ("inserted", "inserted()"),
        ],
    );
}

/// The counts `testing.allocations` gives of each call of a test that
/// prints them as `<name> <count>`, with regions and without them, which
/// must be alike: what a region takes counts as the heap's would.
fn counts_of(name: &str, tests: &str) -> Counts {
    let (with, without) = counts_both(name, tests);
    assert_eq!(with, without);
    with
}

/// What `testing.allocations` counted of each call, by its name.
type Counts = Vec<(String, i64)>;

/// The counts of `counts_of`, with regions and without them.
fn counts_both(name: &str, tests: &str) -> (Counts, Counts) {
    let dir = project(name, tests);
    let counts = |regions: &[&str]| -> Counts {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--show-output"], regions].concat());
        assert_eq!(status, 0, "{stdout}{stderr}");
        stdout
            .lines()
            .filter_map(|line| {
                let (name, count) = line.trim().split_once(' ')?;
                Some((name.to_string(), count.parse().ok()?))
            })
            .collect()
    };
    (counts(&[]), counts(&["--no-lifetimes"]))
}

/// A text with nothing to trim comes back as it is, without a copy; one
/// with whitespace at an end is copied when what is left is read and is
/// longer than a short text (tests/cases/run/trim_ends.to), and not made
/// at all when it is only measured (tests/cases/run/trim_measured.to).
#[test]
fn trimming_nothing_allocates_nothing() {
    let tests = "\
import std.console
import std.testing

test counted {
    let words = (0..100).map((n) { \"a word {n}\" }).collect()
    let padded = (0..100).map((n) { \" a word {n} \" }).collect()
    console.println(\"same {testing.allocations(() { trimmed(words) })}\")
    console.println(\"padded {testing.allocations(() { trimmed(padded) })}\")
    console.println(\"measured {testing.allocations(() { trimmedBytes(padded) })}\")
}

fn trimmed(texts: Array[String]): Int {
    var total = 0
    for text in texts {
        total += text.trim().length() + text.trimStart().length() + text.trimEnd().length()
    }
    total
}

fn trimmedBytes(texts: Array[String]): Int {
    var total = 0
    for text in texts {
        total += text.trim().byteLength() + text.trimStart().byteLength() + text.trimEnd().byteLength()
    }
    total
}
";
    let counts = counts_of("trimmed_counted", tests);
    assert_eq!(counts, [("same".to_string(), 0), ("padded".to_string(), 300), ("measured".to_string(), 0)]);
}

/// A text of up to seven bytes is held in its word and allocates nothing,
/// however it is made: a slice, a trim, an integer's digits, an
/// interpolation, a change of case, a replacement, and the pieces of a
/// split, whose block and array are its only allocation; with regions as
/// without them.
#[test]
fn short_texts_allocate_nothing() {
    let tests = "\
import std.console
import std.testing

test counted {
    let texts = (0..100).map((n) { \" key {n} and more\" }).collect()
    // The first replacement, which may take room a thread keeps.
    _ = texts[0].replace(\"key\", \"k\")
    console.println(\"sliced {testing.allocations(() { lengths(texts, (t) { t.slice(1, 6) ?? \"\" }) })}\")
    console.println(\"trimmed {testing.allocations(() { lengths(texts, (t) { (t.slice(0, 5) ?? \"\").trim() }) })}\")
    console.println(\"digits {testing.allocations(() { lengths(texts, (t) { \"{t.byteLength() * 1000}\" }) })}\")
    console.println(\"made {testing.allocations(() { lengths(texts, (t) { \"k={t.byteLength()}\" }) })}\")
    console.println(\"shouted {testing.allocations(() { lengths(texts, (t) { (t.slice(1, 4) ?? \"\").toUpperAscii() }) })}\")
    console.println(\"swapped {testing.allocations(() { lengths(texts, (t) { (t.slice(1, 6) ?? \"\").replace(\"key\", \"k\") }) })}\")
    console.println(\"split {testing.allocations(() { pieces(texts) })}\")
}

fn lengths(texts: Array[String], made: fn(String): String): Int {
    var total = 0
    for text in texts {
        total += made(text).byteLength()
    }
    total
}

fn pieces(texts: Array[String]): Int {
    var total = 0
    for text in texts {
        for piece in text.split(\" \") {
            total += piece.byteLength()
        }
    }
    total
}
";
    let counts = counts_of("short_texts_counted", tests);
    let names = ["sliced", "trimmed", "digits", "made", "shouted", "swapped"];
    let mut expected: Vec<(String, i64)> = names.iter().map(|name| (name.to_string(), 0)).collect();
    expected.push(("split".to_string(), 100));
    assert_eq!(counts, expected);
}

/// A short text with a number, a character or a flag in it allocates
/// nothing, though the room its interpolation asks for counts a digit more
/// than a number may have: two digits from 64 to 99 after four bytes,
/// which asked a byte for a sign they do not have, a single digit after
/// five, and a character beside a flag, which asked 16 bytes each.
#[test]
fn short_texts_of_numbers_allocate_nothing() {
    let tests = "\
import std.console
import std.testing

test counted {
    let texts = (0..100).map((n) { \" key {n} and more\" }).collect()
    console.println(\"numbered {testing.allocations(() { lengths(texts, (t) { \"SKU-{t.byteLength() * 5}\" }) })}\")
    console.println(\"digit {testing.allocations(() { lengths(texts, (t) { \"ITEM-{t.byteLength() - 7}\" }) })}\")
    console.println(\"flagged {testing.allocations(() { lengths(texts, (t) { \"{t.isEmpty()}{if t.isEmpty() { 'a' } else { 'é' }}\" }) })}\")
}

fn lengths(texts: Array[String], made: fn(String): String): Int {
    var total = 0
    for text in texts {
        total += made(text).byteLength()
    }
    total
}
";
    let counts = counts_of("short_numbers_counted", tests);
    let expected = [("numbered", 0), ("digit", 0), ("flagged", 0)];
    assert_eq!(counts, expected.map(|(name, count)| (name.to_string(), count)));
}

/// The runtime's operations on texts allocate what they give and none of
/// their own on the way: `words` and `lines` as `split` does, one block of
/// pieces and their array, and a slice, an ASCII text's change of case,
/// `toUpperAscii`, a replacement of plain text and `replace` one text each.
#[test]
fn text_operations_allocate_only_what_they_give() {
    let tests = "\
import std.console
import std.regex
import std.testing

test counted {
    let lines = (0..100).map((n) { \"GET /users/{n} 200 {n}ms\" }).collect()
    let text = lines.join(\"\\n\")
    let digits = regex.Regex.compile(r\"\\d+\") ?? panic(\"a pattern\")
    // The first of each, which may take room a thread keeps.
    _ = (text.lines().length(), lines[0].words().length(), digits.replaceAll(lines[0], \"N\") ?? \"\")
    _ = lines[99].replace(\"users\", \"u\")
    console.println(\"split {testing.allocations(() { lines.map((line) { line.split(\" \").length() }).sum() })}\")
    console.println(\"words {testing.allocations(() { lines.map((line) { line.words().length() }).sum() })}\")
    console.println(\"splitLines {testing.allocations(() { text.split(\"\\n\").length() })}\")
    console.println(\"lines {testing.allocations(() { text.lines().length() })}\")
    console.println(\"sliced {testing.allocations(() { lines.map((line) { (line.slice(4, 14) ?? \"\").byteLength() }).sum() })}\")
    console.println(\"lowered {testing.allocations(() { lines.map((line) { line.toLower().byteLength() }).sum() })}\")
    console.println(
        \"replaced {testing.allocations(() { lines.map((line) { (digits.replaceAll(line, \"N\") ?? \"\").byteLength() }).sum() })}\",
    )
    console.println(\"swapped {testing.allocations(() { lines.map((line) { line.replace(\"users\", \"u\").byteLength() }).sum() })}\")
    console.println(\"shouted {testing.allocations(() { lines.map((line) { line.toUpperAscii().byteLength() }).sum() })}\")
}
";
    let counts = counts_of("text_operations_counted", tests);
    let of = |name: &str| counts.iter().find(|(n, _)| n == name).map(|&(_, count)| count).unwrap();
    assert_eq!(of("words"), of("split"), "{counts:?}");
    assert_eq!(of("lines"), of("splitLines"), "{counts:?}");
    // The array `map` makes, and one text for each line.
    let mapped = of("split") - 100;
    for name in ["sliced", "lowered", "replaced", "swapped", "shouted"] {
        assert_eq!(of(name), mapped + 100, "{name}: {counts:?}");
    }
}

/// A normalization allocates the text it gives and none of its own: one
/// already in the form, as ASCII is, its bytes again, and one that changes
/// its characters as it builds them; so does the decoding of a URL's text
/// with nothing percent-encoded; and a character's change of case, a
/// character, allocates nothing, ASCII or not.
#[test]
fn normalizing_decoding_and_a_characters_case_allocate_only_what_they_give() {
    let tests = "\
import std.console
import std.encoding
import std.testing
import std.text

test counted {
    let lines = (0..100).map((n) { \"GET /users/{n} 200 {n}ms\" }).collect()
    let accented = lines.map((line) { \"café {line}\" })
    let letters = \"QuéÉß\".chars().collect().repeat(40)
    // The first of each, which may take room a thread keeps.
    _ = (text.normalize(lines[0], text.Normalization.Nfd), text.normalize(accented[0], text.Normalization.Nfd))
    console.println(\"lengths {testing.allocations(() { lines.map((line) { line.byteLength() }).sum() })}\")
    console.println(\"normalized {testing.allocations(() { lines.map((line) { text.normalize(line, text.Normalization.Nfd).byteLength() }).sum() })}\")
    console.println(\"decomposed {testing.allocations(() { accented.map((line) { text.normalize(line, text.Normalization.Nfd).byteLength() }).sum() })}\")
    console.println(\"cased {testing.allocations(() { cased(letters) })}\")
    console.println(\"unescaped {testing.allocations(() { lines.map((line) { (encoding.urlDecode(line) ?? \"\").byteLength() }).sum() })}\")
}

fn cased(letters: Array[Char]): Int {
    var changed = 0
    for letter in letters {
        if letter.toLower() != letter or letter.toUpper() != letter {
            changed += 1
        }
    }
    changed
}
";
    let counts = counts_of("normalizing_counted", tests);
    let of = |name: &str| counts.iter().find(|(n, _)| n == name).map(|&(_, count)| count).unwrap();
    // The array `map` makes, and one text for each line.
    let mapped = of("lengths");
    let each = (of("normalized"), of("decomposed"), of("cased"), of("unescaped"));
    assert_eq!(each, (mapped + 100, mapped + 100, 0, mapped + 100), "{counts:?}");
}

/// `x = []` on an array a loop fills again keeps its room: a hundred words
/// of eight letters, each emptied and filled again, allocate the room of
/// one; where the array was pushed to another, it starts from nothing each
/// time, as a new one does, and so does `clear()`, which takes `[]` rather
/// than a new empty array; and room past 64 KiB is given back, but in a
/// region, a deque's as an array's (tests/cases/run/arrays_emptied.to,
/// regions/emptied.to, regions/cleared.to).
#[test]
fn an_array_emptied_and_filled_again_keeps_its_room() {
    let tests = "\
import std.console
import std.testing

test counted {
    let words = (1000..1100).map((n) { \"word{n}\" }).collect()
    console.println(\"fresh {testing.allocations(() { fresh(words) })}\")
    console.println(\"kept {testing.allocations(() { kept(words) })}\")
    console.println(\"given {testing.allocations(() { given(words, false) })}\")
    console.println(\"pushed {testing.allocations(() { pushed(words) })}\")
    console.println(\"cleared {testing.allocations(() { given(words, true) })}\")
    console.println(\"small {testing.allocations(() { rounds(4000) })}\")
    console.println(\"large {testing.allocations(() { rounds(10000) })}\")
    console.println(\"clearing {testing.allocations(() { clearedRounds(10000) })}\")
    console.println(\"queueSmallOnce {testing.allocations(() { queued(4000, 1) })}\")
    console.println(\"queueSmall {testing.allocations(() { queued(4000, 3) })}\")
    console.println(\"queueLargeOnce {testing.allocations(() { queued(10000, 1) })}\")
    console.println(\"queueLarge {testing.allocations(() { queued(10000, 3) })}\")
    console.println(\"mapOnce {testing.allocations(() { mapped(1, false) })}\")
    console.println(\"map {testing.allocations(() { mapped(10, false) })}\")
    console.println(\"mapLiteral {testing.allocations(() { mapped(10, true) })}\")
    console.println(\"setOnce {testing.allocations(() { setted(1, false) })}\")
    console.println(\"set {testing.allocations(() { setted(10, false) })}\")
    console.println(\"setLiteral {testing.allocations(() { setted(10, true) })}\")
    console.println(\"bigMapOnce {testing.allocations(() { bigMap(1) })}\")
    console.println(\"bigMap {testing.allocations(() { bigMap(3) })}\")
}

fn bigMap(turns: Int): Int {
    var total = 0
    var seen: Map[Int, Int] = [:]
    for _ in 0..turns {
        for n in 0..5000 {
            seen[n] = n
        }
        total += seen.length()
        seen = [:]
    }
    total
}

fn mapped(turns: Int, literal: Bool): Int {
    var total = 0
    var seen: Map[Int, Int] = [:]
    for turn in 0..turns {
        for n in 0..100 {
            seen[n] = n + turn
        }
        total += seen.length()
        if literal {
            seen = [:]
        } else {
            seen.clear()
        }
    }
    total
}

fn setted(turns: Int, literal: Bool): Int {
    var total = 0
    var seen = Set[Int]()
    for _ in 0..turns {
        for n in 0..100 {
            seen.insert(n)
        }
        total += seen.length()
        if literal {
            seen = Set[Int]()
        } else {
            seen.clear()
        }
    }
    total
}

fn clearedRounds(length: Int): Int {
    var total = 0
    var numbers: Array[Int] = []
    for _ in 0..3 {
        for n in 0..length {
            numbers.push(n)
        }
        total += numbers.length()
        numbers.clear()
    }
    total
}

fn queued(length: Int, turns: Int): Int {
    var total = 0
    var queue = Deque[Int]()
    for _ in 0..turns {
        for n in 0..length {
            queue.push(n)
        }
        total += queue.length()
        queue = Deque[Int]()
    }
    total
}

fn fresh(words: Array[String]): Int {
    var count = 0
    for each in words {
        var word: Array[Char] = []
        for letter in each.chars() {
            word.push(letter)
        }
        count += word.length()
    }
    count
}

fn kept(words: Array[String]): Int {
    var count = 0
    var word: Array[Char] = []
    for each in words {
        for letter in each.chars() {
            word.push(letter)
        }
        count += word.length()
        word = []
    }
    count
}

fn pushed(words: Array[String]): Int {
    var all: Array[Array[Char]] = []
    for each in words {
        var word: Array[Char] = []
        for letter in each.chars() {
            word.push(letter)
        }
        all.push(word)
    }
    all.length()
}

fn given(words: Array[String], clearing: Bool): Int {
    var all: Array[Array[Char]] = []
    var word: Array[Char] = []
    for each in words {
        for letter in each.chars() {
            word.push(letter)
        }
        all.push(word)
        if clearing {
            word.clear()
        } else {
            word = []
        }
    }
    all.length()
}

fn rounds(length: Int): Int {
    var count = 0
    var numbers: Array[Int] = []
    for _ in 0..3 {
        for n in 0..length {
            numbers.push(n)
        }
        count += numbers.length()
        numbers = []
    }
    count
}
";
    // Before, `kept` was `fresh`, `cleared` one more for each word, and
    // `small` one for each round. Room past the bound is given back on the
    // heap, one allocation a round, and kept in a region, which would keep
    // a room given back to its end.
    // `clear()` keeps any room, in a region and on the heap; a deque
    // emptied by `Deque[T]()` grows as it is pushed to, in its first round
    // only while its room is under the bound. Before, a cleared map grew its
    // table again from the smallest each time it was filled.
    let (regions, heap) = counts_both("emptied_counted", tests);
    for (counts, rounds) in [(regions, 1), (heap, 3)] {
        let of = |name: &str| counts.iter().find(|(n, _)| n == name).map(|&(_, count)| count).unwrap();
        assert_eq!(of("kept") * 100, of("fresh"), "{counts:?}");
        assert_eq!((of("given"), of("cleared")), (of("pushed"), of("pushed")), "{counts:?}");
        assert_eq!((of("small"), of("large"), of("clearing")), (1, rounds, 1), "{counts:?}");
        assert_eq!(of("queueSmall"), of("queueSmallOnce"), "{counts:?}");
        assert_eq!(of("queueLarge"), of("queueLargeOnce") * rounds, "{counts:?}");
        // A map or a set cleared, or emptied by `[:]` or `Set[T]()`, keeps
        // its entries' room and its table's size: past 64 KiB, but in a
        // region, `[:]` gives it back.
        assert_eq!((of("map"), of("mapLiteral")), (of("mapOnce"), of("mapOnce")), "{counts:?}");
        assert_eq!((of("set"), of("setLiteral")), (of("setOnce"), of("setOnce")), "{counts:?}");
        assert_eq!(of("bigMap"), of("bigMapOnce") * rounds, "{counts:?}");
    }
}

/// Slices, of arrays and of texts, allocate as often in a region as on the
/// heap: read within a turn, returned to a caller, kept past their turn,
/// and of texts the region did not make (tests/cases/run/regions/slices.to).
#[test]
fn slices_count_alike_in_regions() {
    counted_alike(
        "slices",
        "    let numbers = (0..50).collect()\n    let words = [\"alpha\", \"bravo\", \"charlie\"].repeat(2)\n",
        &[
            ("windows", "windows(numbers)"),
            ("prefixes", "prefixes(words)"),
            ("middle", "middle(words).length()"),
            ("heads", "heads(words).length()"),
            ("pairs", "pairs(20)"),
            ("afterFirst", "afterFirst(numbers.map((n) { \"number {n}\" }))"),
        ],
    );
}

/// A function that returns a part of a collection it made copies it out at
/// its return: with regions, each call allocates one text more than
/// without them, the copy, while its pieces and its map count as the
/// heap's would (tests/cases/run/regions/copied_out.to). The part is
/// longer than a short text, which is copied in its word.
#[test]
fn a_part_copied_out_costs_one_text() {
    let tests = "\
import std.console
import std.testing

test counted {
    let text = \"tomorrow and tomorrow and tomorrow creeps in this petty pace\"
    let counted = testing.allocations(() {
        var total = 0
        for _ in 0..10 {
            total += commonest(text).byteLength()
        }
        total
    })
    console.println(\"commonest {counted}\")
}

fn commonest(text: String): String {
    var counts: Map[String, Int] = [:]
    for word in text.split(\" \") {
        counts[word, default: 0] += 1
    }
    var best = \"\"
    var most = 0
    for (word, count) in counts {
        if count > most {
            best = word
            most = count
        }
    }
    best
}
";
    let dir = project("copied_out_counted", tests);
    let count = |regions: &[&str]| -> i64 {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--show-output"], regions].concat());
        assert_eq!(status, 0, "{stdout}{stderr}");
        let line = stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("commonest "))
            .unwrap_or_else(|| panic!("{stdout}"));
        line.parse().unwrap()
    };
    assert_eq!(count(&[]), count(&["--no-lifetimes"]) + 10);
}

/// `tondo test` given a file of tests, as one is often given, says the
/// directory of its project to give instead.
#[test]
fn a_test_file_given_says_its_project() {
    let dir = project("given_file", "test sums {\n    assert(1 + 1 == 2)\n}\n");
    let (stdout, stderr, status) = tondo(&dir, &["test", "src/main_test.to"]);
    assert_ne!(status, 0, "{stdout}{stderr}");
    assert!(stderr.contains("src/main_test.to is a file") && stderr.contains("`tondo test .`"), "{stderr}");
    let (stdout, stderr, status) = tondo(&dir.join("src"), &["test", "main_test.to", "--filter", "sums"]);
    assert_ne!(status, 0, "{stdout}{stderr}");
    let whole = std::fs::canonicalize(&dir).unwrap();
    assert!(stderr.contains(&format!("`tondo test {}`", whole.display())), "{stderr}");
}

#[test]
fn profiles_tests_and_benchmarks() {
    let tests = "\
import std.testing

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

test slow {
    assert(fib(35) == 9227465)
}

test joining {
    testing.bench(\"join\", () { \"{[1, 2, 3]}\".repeat(64) })
}
";
    let dir = project("profiles", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--profile", "cpu"]);
    assert_eq!(status, 0, "{stderr}");
    // A test as short as `joining` has one only when it was sampled, as
    // under emulation.
    assert!(
        stdout.contains("profiles, for `tondo profile show <file>`:\n")
            && stdout.contains("  target/profiles/app.unit.app.slow.cpu.pprof\n"),
        "{stdout}"
    );
    let (shown, stderr, _) = tondo(&dir, &["profile", "show", "target/profiles/app.unit.app.slow.cpu.pprof", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap_or_else(|_| panic!("{stderr}"));
    assert_eq!(shown["functions"][0]["function"], "fib", "{shown}");
    assert_eq!(shown["lines"][0]["file"], "src/main_test.to", "{shown}");
    // Each line with what a release build made of it, as `tondo
    // optimizations` says it.
    let recursive = shown["lines"].as_array().unwrap().iter().find(|l| l["source"] == "fib(n - 1) + fib(n - 2)");
    let said = recursive.map(|line| line["remarks"].clone()).unwrap_or_default();
    let calls_itself = |said: &serde_json::Value| {
        said.as_array().is_some_and(|said| {
            said.iter().any(|r| r["kind"] == "call" && r["text"] == "stays a call of `fib`: the function calls itself")
        })
    };
    assert!(calls_itself(&said) && shown["no_remarks"].is_null(), "{shown}");
    let (lines, _, _) = tondo(&dir, &["profile", "show", "target/profiles/app.unit.app.slow.cpu.pprof", "--lines"]);
    assert!(
        lines.contains("fib(n - 2)\n                                     `fib(n - 1)` stays a call of `fib`"),
        "{lines}"
    );
    // Its instructions, each with what it took, the function's own whole.
    let slow = "target/profiles/app.unit.app.slow.cpu.pprof";
    let (asm, stderr, status) = tondo(&dir, &["profile", "show", slow, "--asm"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(asm.starts_with("fib, "), "{asm}");
    let (data, _, _) = tondo(&dir, &["profile", "show", slow, "--asm", "fib", "--json"]);
    let data: serde_json::Value = serde_json::from_str(&data).unwrap();
    let instructions = data["asm"]["instructions"].as_array().unwrap();
    let took: i64 = instructions.iter().map(|i| i["value"].as_i64().unwrap()).sum();
    assert!(took > 0 && took == data["asm"]["value"].as_i64().unwrap(), "{data}");
    assert!(instructions.iter().any(|i| i["value"].as_i64().unwrap() > 0 && i["file"] == "src/main_test.to"), "{data}");
    // A benchmark's profile covers what it measures.
    let args = ["test", "--bench", "--bench-time", "0.2", "--profile", "memory", "--test-format", "json"];
    let (stdout, _, _) = tondo(&dir, &args);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let profile = &report["profiles"][0];
    assert_eq!(
        (&profile["test"], &profile["bench"]),
        (&serde_json::json!("app::unit::app::joining"), &serde_json::json!("join"))
    );
    assert_eq!(profile["profile"], "target/profiles/app.unit.app.joining--join.memory.pprof");
    // The text the join makes goes in the region of the benchmark's turn,
    // which the profile samples as it samples the heap: long enough to be
    // sampled in the few turns the check of regions leaves 0.2 s.
    let (shown, _, _) =
        tondo(&dir, &["profile", "show", profile["profile"].as_str().unwrap(), "--sample", "region_space", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert!(shown["total"].as_i64().unwrap() > 0, "{shown}");
    assert_eq!(
        (&shown["lines"][0]["file"], &shown["lines"][0]["line"]),
        (&serde_json::json!("src/main_test.to"), &serde_json::json!(15)),
        "{shown}"
    );
    // None when the sources changed since, or of a debug build, which the
    // optimizer leaves as written.
    let test_file = dir.join("src/main_test.to");
    std::fs::write(&test_file, format!("{tests}// changed\n")).unwrap();
    let (shown, _, _) = tondo(&dir, &["profile", "show", "target/profiles/app.unit.app.slow.cpu.pprof", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(shown["no_remarks"], "src/main_test.to changed since its build: profile it again to see them");
    std::fs::write(&test_file, tests).unwrap();
    assert_eq!(tondo(&dir, &["test", "--debug", "--profile", "cpu", "--filter", "slow"]).2, 0);
    let (shown, _, _) = tondo(&dir, &["profile", "show", "target/profiles/app.unit.app.slow.cpu.pprof", "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert!(shown["no_remarks"].as_str().unwrap().starts_with("it is of a debug build"), "{shown}");
    let (_, stderr, status) = tondo(&dir, &["test", "--profile", "time"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("--profile is cpu, instructions or memory, not time"), "{stderr}");
    // By the instructions each runs, where the system lets it count them.
    let (stdout, stderr, status) = tondo(&dir, &["test", "--profile", "instructions", "--filter", "slow"]);
    if stderr.contains("profile by time with --profile cpu") {
        assert_ne!(status, 0, "{stderr}");
    } else {
        assert_eq!(status, 0, "{stderr}");
        assert!(stdout.contains("  target/profiles/app.unit.app.slow.instructions.pprof\n"), "{stdout}");
        let slow = "target/profiles/app.unit.app.slow.instructions.pprof";
        let (shown, stderr, _) = tondo(&dir, &["profile", "show", slow, "--json"]);
        let shown: serde_json::Value = serde_json::from_str(&shown).unwrap_or_else(|_| panic!("{stderr}"));
        assert_eq!(
            (&shown["type"], &shown["functions"][0]["function"]),
            (&serde_json::json!("instructions"), &serde_json::json!("fib")),
            "{shown}"
        );
    }
}

/// A project without `tondo.toml`, its `main.to` beside its tests, has
/// what the compiler made of each line of its profiles too.
#[test]
fn a_profile_of_a_project_without_a_manifest_says_what_was_made() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bare_profile");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let main = "fn words(n: Int): Array[String] {\n    (0..n).map((i) { \"word {i}\" }).collect()\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("main.to"), main).unwrap();
    std::fs::write(dir.join("main_test.to"), "test many {\n    assert(words(100000)[99999] == \"word 99999\")\n}\n")
        .unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test", "--profile", "memory"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let profile = "target/profiles/bare_profile.unit.bare_profile.many.memory.pprof";
    let (shown, stderr, _) = tondo(&dir, &["profile", "show", profile, "--json"]);
    let shown: serde_json::Value = serde_json::from_str(&shown).unwrap_or_else(|_| panic!("{stderr}"));
    assert!(shown["no_remarks"].is_null(), "{shown}");
}

/// The benchmarks (bench/) keep compiling: those against Go and the
/// runtime's own run once as tests, with the memory of each region that ends
/// made unreadable, so that a value put in a region it outlives faults; and
/// the programs that compare and that measure compiling check.
#[test]
fn the_comparison_with_go_builds() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for project in ["bench/tondo", "bench/workers"] {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["test", project])
            .current_dir(&root)
            .env("TONDO_CHECK_LIFETIMES", "1")
            .env("TONDO_DUMP", "off")
            .output()
            .unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{project}: {stdout}{stderr}");
    }
    for program in ["bench/compare.to", "bench/compile.to", "bench/compile/generate.to", "bench/latency/latency.to"] {
        let (stdout, stderr, status) = tondo(&root, &["check", program]);
        assert_eq!(status, 0, "{program}: {stdout}{stderr}");
    }
}

/// `--affected` runs the tests that reach what changed since a commit: through
/// what they call, in other files too.
#[test]
fn runs_the_tests_a_change_reaches() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("affected");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"reach\"\nversion = \"0.1.0\"\n").unwrap();
    let main = "pub fn inner(value: Int): Int {\n    value + 1\n}\n\npub fn outer(value: Int): Int {\n    inner(value) * 2\n}\n\n\
        pub fn alone(value: Int): Int {\n    value - 1\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    let tests = "test viaOuter {\n    assert(outer(1) == 4)\n}\n\ntest onAlone {\n    assert(alone(1) == 0)\n}\n";
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "one"]);
    let (out, _, code) = tondo(&dir, &["test", "--affected", "HEAD"]);
    assert_eq!(code, 0);
    assert!(out.contains("no test reaches"), "{out}");
    // A change two calls away from the test.
    std::fs::write(dir.join("src/main.to"), main.replace("value + 1", "value + 2")).unwrap();
    let (out, err, code) = tondo(&dir, &["test", "--affected", "HEAD", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("viaOuter") && !out.contains("onAlone"), "{out}");
}

/// `--bisect` finds the commit that broke a test written today, without
/// touching what is being edited.
#[test]
fn finds_the_commit_that_broke_a_test() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bisect");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"found\"\nversion = \"0.1.0\"\n").unwrap();
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    let write = |body: &str| {
        std::fs::write(
            dir.join("src/main.to"),
            format!("pub fn twice(n: Int): Int {{\n    {body}\n}}\n\nfn main() {{}}\n"),
        )
        .unwrap();
    };
    git(&["init", "--quiet"]);
    let mut commits = Vec::new();
    for (index, body) in ["n * 2", "n + n", "n * 2 + 0", "n * 3", "n * 3 + 0", "n * 3 + 1"].iter().enumerate() {
        write(body);
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", &format!("step {index}")]);
        let head = common::command("git").args(["rev-parse", "HEAD"]).current_dir(&dir).output().unwrap();
        commits.push(String::from_utf8_lossy(&head.stdout).trim().to_string());
    }
    // A test no commit has, and a change being made.
    std::fs::write(dir.join("src/main_test.to"), "test doubles {\n    assert(twice(2) == 4)\n}\n").unwrap();
    let (out, err, code) = tondo(&dir, &["test", "--bisect", &commits[0], "--filter", "doubles", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["commit"], commits[3].as_str(), "{found}");
    assert_eq!(found["title"], "step 3", "{found}");
    assert!(dir.join("src/main_test.to").exists());
    let worktrees = common::command("git").args(["worktree", "list"]).current_dir(&dir).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&worktrees.stdout).lines().count(), 1);
    // Where another user made the directory of its worktree first, by its process,
    // `git worktree add` would take it: then what is built and run there is theirs to
    // write. Neither this nor the API's difference does.
    let temporary = dir.join("target/temporary");
    let bisect = ["test", "--bisect", &commits[0], "--filter", "doubles", "--json"];
    for (args, name) in [(&bisect[..], "tondo-bisect-"), (&["api", "--diff", &commits[0]], "tondo-worktree-")] {
        let _ = std::fs::remove_dir_all(&temporary);
        let mut planted = PathBuf::new();
        let output = common::known_before(
            env!("CARGO_BIN_EXE_tondo"),
            args,
            |command| _ = command.current_dir(&dir).env("TMPDIR", &temporary),
            |process| {
                planted = temporary.join(format!("{name}{process}"));
                std::fs::create_dir_all(&planted).unwrap();
            },
        );
        assert!(output.status.success(), "{args:?}: {output:?}");
        // As it was left, with nothing beside it.
        assert!(planted.is_dir() && std::fs::read_dir(&planted).unwrap().next().is_none(), "{args:?}: {output:?}");
        let there = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().path());
        assert!(!there.into_iter().any(|path| path.to_string_lossy().contains("tondo-work-")), "{args:?}");
    }
}

/// A signal that ends a bisection ends what runs in its worktree, a test or
/// what `--bisect-with` builds, and then the worktree goes.
#[test]
fn a_signal_ends_a_bisection_and_what_it_runs() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bisect-signal");
    let _ = std::fs::remove_dir_all(&dir);
    let (project, temporary) = (dir.join("project"), dir.join("tmp"));
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(&temporary).unwrap();
    std::fs::write(project.join("tondo.toml"), "[package]\nname = \"ended\"\nversion = \"0.1.0\"\n").unwrap();
    let git = |args: &[&str]| {
        let ran = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{args:?}");
        String::from_utf8_lossy(&ran.stdout).into_owned()
    };
    git(&["init", "--quiet"]);
    for n in 0..2 {
        std::fs::write(project.join("src/main.to"), format!("fn main() {{\n    _ = {n}\n}}\n")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "step"]);
    }
    let good = git(&["rev-parse", "HEAD~1"]);
    let there = dir.join("there");
    // Each says who it is and waits for ever.
    let waits = format!(
        "import std.env\nimport std.fs\nimport std.time\n\ntest waits {{\n    fs.writeText(\"{}\", \"{{env.processId()}}\").expect(\"a file\")\n    time.sleep(time.hours(1))\n}}\n",
        there.display()
    );
    std::fs::write(project.join("src/main_test.to"), waits).unwrap();
    let builds = format!("echo $$ > '{0}.part' && mv '{0}.part' '{0}'; sleep 1000 & wait", there.display());
    for with in [None, Some(&builds)] {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let _ = std::fs::remove_file(&there);
            let errors = common::Errors::of("tondo test --bisect");
            let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
            command.args(["test", "--bisect", good.trim(), "--filter", "waits"]).current_dir(&project);
            command.args(with.iter().flat_map(|with| ["--bisect-with", with.as_str()]));
            command.env("TMPDIR", &temporary).stdout(Stdio::null()).stderr(errors.file());
            common::ends_by_signals(&mut command);
            let mut child = command.spawn().unwrap();
            let named = || std::fs::read_to_string(&there).ok()?.trim().parse::<i32>().ok();
            let runs = common::until("what runs in the worktree", named);
            // It has no terminal, where one that asked something would stop.
            assert_ne!(unsafe { libc::getsid(runs) }, unsafe { libc::getsid(0) }, "{with:?}");
            assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
            let status = child.wait().unwrap();
            assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(signal), "{with:?}: {status}");
            let left = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().path());
            let left: Vec<PathBuf> = left.filter(|path| path.to_string_lossy().contains("tondo-work-")).collect();
            assert!(left.is_empty(), "{with:?}, {signal}: {left:?}");
            assert_eq!(git(&["worktree", "list"]).lines().count(), 1, "{with:?}, {signal}");
            // Whoever adopts it may take a while to read how it ended.
            let gone = || (unsafe { libc::kill(runs, 0) } == -1).then_some(());
            common::until("the end of what it ran", gone);
        }
    }
    // Under `nohup` the end of the terminal does not end it.
    let _ = std::fs::remove_file(&there);
    let (go, over) = (dir.join("go"), dir.join("over"));
    assert!(common::command("mkfifo").arg(&go).status().unwrap().success());
    let builds = format!(
        "[ -e '{1}' ] && exit 1; echo $$ > '{0}.part' && mv '{0}.part' '{0}'; read _ < '{2}'; exit 1",
        there.display(),
        over.display(),
        go.display()
    );
    let mut command = common::command("sh");
    command.args(["-c", "trap '' HUP; exec \"$@\"", "sh", env!("CARGO_BIN_EXE_tondo")]);
    command.args(["test", "--bisect", good.trim(), "--filter", "waits", "--bisect-with", &builds]);
    command.current_dir(&project).env("TMPDIR", &temporary).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    common::until("the build", || there.is_file().then_some(()));
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGHUP) }, 0);
    std::fs::write(&over, "").unwrap();
    // Open both ways it waits for no reader: there is none if the hangup ended
    // the build, and what is written stays while this holds it.
    let mut way = std::fs::File::options().read(true).write(true).open(&go).unwrap();
    std::io::Write::write_all(&mut way, b"go\n").unwrap();
    assert!(child.wait().unwrap().code().is_some(), "a hangup that it ignores ended it");
}

/// `--bisect` with `--bench` finds the commit where a benchmark started to
/// do more work than at the good commit, measured by this tondo or by the
/// one `--bisect-with` names in each commit.
#[test]
fn finds_the_commit_that_slowed_a_benchmark() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bisect-bench");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"slowed\"\nversion = \"0.1.0\"\n").unwrap();
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    let write = |extra: &str| {
        let source = format!(
            "pub fn fib(n: Int): Int {{\n    if n < 2 {{\n        return n\n    }}\n    fib(n - 1) + fib(n - 2){extra}\n}}\n\nfn main() {{}}\n"
        );
        std::fs::write(dir.join("src/main.to"), source).unwrap();
    };
    git(&["init", "--quiet"]);
    let mut commits = Vec::new();
    let steps = ["", " + 0", " + 0 * (fib(n - 1) + fib(n - 2))", " + 0 * (fib(n - 1) + fib(n - 2)) + 0"];
    for (index, extra) in steps.iter().enumerate() {
        write(extra);
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", &format!("step {index}")]);
        let head = common::command("git").args(["rev-parse", "HEAD"]).current_dir(&dir).output().unwrap();
        commits.push(String::from_utf8_lossy(&head.stdout).trim().to_string());
    }
    std::fs::write(
        dir.join("src/main_test.to"),
        "import std.testing\n\ntest fibonacci {\n    testing.bench(\"fib 15\", () { fib(15) })\n}\n",
    )
    .unwrap();
    let by = if counts_itself() { "instructions" } else { "time" };
    let bisect = ["test", "--bisect", &commits[0], "--filter", "fibonacci", "--bench", "--bench-time", "0.1"];
    // Step 2 does thousands of times the work of step 1, which is step 0's:
    // a margin of 1000%, as a busy runner's time has moved by more than 200%
    // between two runs of the same work.
    let judged = [&bisect[..], &["--max-regression", "1000", "--regression-by", by, "--json"]].concat();
    let (out, err, code) = tondo(&dir, &judged);
    assert_eq!(code, 0, "{out}{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["title"], "step 2", "{found}");
    // Each commit measured by the tondo a command names.
    let this = env!("CARGO_BIN_EXE_tondo");
    let builds = format!("echo '{this}'");
    let with = [&judged[..], &["--bisect-with", &builds]].concat();
    let (out, err, code) = tondo(&dir, &with);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["title"], "step 2", "{out}");
    let (_, err, code) = tondo(&dir, &bisect);
    assert_eq!(code, 2);
    assert!(err.contains("say by how much, as --max-regression 5"), "{err}");
}

/// `check --unreached` and `api --diff`, which read what the code names.
#[test]
fn says_what_nothing_reaches_and_what_breaks_the_api() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unreached");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"reach\"\nversion = \"0.1.0\"\n").unwrap();
    let main = "pub fn used(n: Int): Int {\n    helper(n) + 1\n}\n\nfn helper(n: Int): Int {\n    n\n}\n\n\
        pub fn tested(n: Int): Int {\n    n\n}\n\npub fn lost(n: Int): Int {\n    deeper(n)\n}\n\n\
        fn deeper(n: Int): Int {\n    n\n}\n\nfn main() {\n    _ = used(1)\n}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test works {\n    assert(tested(1) == 1)\n}\n").unwrap();
    let (out, err, code) = tondo(&dir, &["check", "--unreached", "--json"]);
    assert_eq!(code, 0, "{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    let names: Vec<&str> = found["unreached"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["lost", "deeper"], "{out}");

    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "one"]);
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("as it was"), "{out}");
    // One changed, one gone, one new.
    let changed = main
        .replace("pub fn used(n: Int): Int", "pub fn used(n: Int, m: Int): Int")
        .replace("_ = used(1)", "_ = used(1, 2)")
        .replace("pub fn lost(n: Int): Int {\n    deeper(n)\n}\n\n", "pub fn fresh(): Int {\n    deeper(1)\n}\n\n");
    std::fs::write(dir.join("src/main.to"), changed).unwrap();
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD", "--json"]);
    assert_eq!(code, 1, "{out}{err}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["breaks"], true);
    assert_eq!(found["removed"][0]["name"], "reach.lost", "{out}");
    assert_eq!(found["changed"][0]["name"], "reach.used", "{out}");
    assert_eq!(found["changed"][0]["line"], 1, "{out}");
    assert_eq!(found["added"][0]["name"], "reach.fresh", "{out}");
}

/// `run --watch --tests`: a change reloads the program and runs what it reaches.
#[test]
fn a_change_runs_the_tests_it_reaches() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("watch-tests");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"watched\"\nversion = \"0.1.0\"\n").unwrap();
    let main = "import std.console\nimport std.time\n\npub fn twice(n: Int): Int {\n    n * 2\n}\n\n\
        fn main() {\n    console.println(\"ready\")\n    let _ = console.flush()\n    time.sleep(time.seconds(60))\n}\n";
    std::fs::write(dir.join("src/main.to"), main).unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test doubles {\n    assert(twice(2) == 4)\n}\n").unwrap();
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "one"]);
    // Its group ends with the test: `tondo` and the program it runs.
    let mut child = common::Group::start(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", ".", "--watch", "--tests"])
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let stderr = child.child.stderr.take().unwrap();
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stderr)).map_while(Result::ok) {
            let _ = said.send(line);
        }
    });
    // Once it runs, the change breaks the test.
    let mut ready = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.child.stdout.take().unwrap()), &mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    std::fs::write(dir.join("src/main.to"), main.replace("n * 2", "n * 3")).unwrap();
    let mut lines = Vec::new();
    while let Ok(line) = heard.recv_timeout(std::time::Duration::from_secs(120)) {
        let done = line.starts_with("tondo: tests:");
        lines.push(line);
        if done {
            break;
        }
    }
    drop(child);
    assert!(lines.iter().any(|l| l.starts_with("tondo: tests:")), "{lines:?}");
}

/// A task may run before the next line of who spawned it, and between two
/// locks taken with nobody waiting: no order needs a wait to happen.
#[test]
fn explores_the_orders_no_wait_makes() {
    let tests = "import std.console
import std.sync

fn child(log: sync.Mutex[Array[String]]) {
    log.update((items) { items.push(\"c\") })
}

test orders {
    let log = sync.Mutex(Array[String]())
    let job = spawn child(log)
    log.update((items) { items.push(\"p1\") })
    log.update((items) { items.push(\"p2\") })
    job.wait()
    log.update((items) { console.println(\"{items}\") })
}
";
    let dir = project("orders-without-waits", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "300", "--seed", "1", "--show-output"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    for order in ["[c, p1, p2]", "[p1, c, p2]", "[p1, p2, c]"] {
        assert!(stdout.contains(order), "{order} never came: {stdout}");
    }
}

/// Two tasks wait for a record of one stream, its first line comes, and both are
/// cancelled: in every order the record is there whole for who reads next, also where
/// the other looked at the stream between the read of that line and its being kept.
/// And tasks that share a stream of records of one line have each whole, with the
/// line of what is wrong a real one, and no word of a lost write in the library.
#[test]
fn a_record_that_two_tasks_wait_for_is_left_whole() {
    let tests = "import std.csv
import std.io

fn waits(rows: csv.Rows) {
    var mine = rows
    _ = mine.next()
}

test twoWaitAndBothAreCut {
    let (out, input) = io.pipe()
    let rows = csv.rows(input)
    let one = spawn waits(rows)
    let two = spawn waits(rows)
    out.write(\"1,\\\"a\\n\")?
    out.flush()?
    one.cancel()
    two.cancel()
    out.write(\"b\\\"\\n2,c\\n\")?
    out.close()?
    var last = rows
    assert(\"{last.next()}\" == \"some(ok([1, a\\nb]))\")
}

fn work(records: csv.Records): (Int, String) {
    var mine = records
    var whole = 0
    var said = \"\"
    for {
        match mine.next() {
            some(ok(_)) => whole += 1
            some(err(error)) => said = \"{error}\"
            none => return (whole, said)
        }
    }
}

test aPoolOverRecords {
    var records = csv.records(io.reader(\"a,b\\n1,2\\n3,4\\n5\\n\"))
    assert(records.next().isSome())
    let one = spawn work(records)
    let two = spawn work(records)
    let (here, first) = one.wait()
    let (there, second) = two.wait()
    assert(here + there == 1)
    let said = \"{first}{second}\"
    assert(said.endsWith(\": 1 fields where the header has 2\"))
    assert(said.startsWith(\"line 3\") or said.startsWith(\"line 4\"))
}
";
    let dir = project("two-tasks-one-record", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "100", "--seed", "1"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(!format!("{stdout}{stderr}").contains("csv.to"), "{stdout}{stderr}");
}

/// A task that asks with `tasks.checkpoint()` may go on past it while
/// another could run, as the runtime lets it until an interval passes, and
/// no order takes it more than a thousand steps in a row while another can
/// go (testing 8.10). The reader of three values written one checkpoint
/// apart sees each of them, which a test that asserts it never sees one
/// finds by failing: under `all`, 1, 2 and 3, every value the runtime lets
/// it see beside the 0 before them; under seeds, the same across the seeds
/// tried. A rule by which a task that asks always gives way would show it 0
/// and 1 only. And a loop that asks until another task stops it ends in
/// every order, where seeded orders once kept it ahead for ever.
#[test]
fn a_task_that_asks_runs_ahead_and_gives_way() {
    let tests = "import std.sync
import std.tasks

fn writer(x: sync.Atomic[Int]) {
    x.store(1)
    tasks.checkpoint()
    x.store(2)
    tasks.checkpoint()
    x.store(3)
}

/// The value the reader sees beside the writer.
fn seen(): Int {
    let x = sync.Atomic(0)
    let job = spawn writer(x)
    let value = x.load()
    job.wait()
    value
}

fn spin(stop: sync.Atomic[Bool]) {
    for not stop.load() {
        tasks.checkpoint()
    }
}

test neverOne {
    assert(seen() != 1)
}

test neverTwo {
    assert(seen() != 2)
}

test neverThree {
    assert(seen() != 3)
}

test stops {
    let stop = sync.Atomic(false)
    let job = spawn spin(stop)
    tasks.checkpoint()
    stop.store(true)
    job.wait()
}
";
    let dir = project("asks-and-gives-way", tests);
    for value in ["One", "Two", "Three"] {
        let filter = format!("never{value}");
        for orders in [&["--schedules", "all"][..], &["--schedules", "200", "--seed", "1"]] {
            let args: Vec<&str> =
                ["test", "--filter", filter.as_str()].iter().copied().chain(orders.iter().copied()).collect();
            let (stdout, stderr, status) = tondo(&dir, &args);
            assert_eq!(status, 1, "{args:?} never showed the reader the value: {stdout}{stderr}");
        }
    }
    // Every iteration of the loop reads the flag another task writes, so
    // the orders that differ are as many as the turns it can take: two
    // hundred of them say that each ends.
    for orders in [&["--schedules", "all:200"][..], &["--schedules", "200", "--seed", "1"]] {
        let args: Vec<&str> = ["test", "--filter", "stops"].iter().copied().chain(orders.iter().copied()).collect();
        let (stdout, stderr, status) = tondo(&dir, &args);
        assert_eq!(status, 0, "{args:?}: {stdout}{stderr}");
    }
}

/// A deadline waits for a statement of SQLite in an order of the tasks: the
/// clock of the order does not go on to it while SQLite works.
#[test]
fn an_order_ends_the_statements_of_sqlite() {
    let tests = "import std.sql
import std.time

test inTime {
    let db = sql.open(\"sqlite::memory:\")?
    defer db.close()
    let done = within time.seconds(3600) {
        let count = db.queryOne[Int](\"WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 20000) SELECT count(*) FROM n\")?
        assert(count == 20000)
    }
    assert(done.isOk())
}
";
    let dir = project("sqlite-in-an-order", tests);
    for orders in ["all", "20"] {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", orders]);
        assert_eq!(status, 0, "{orders}: {stdout}{stderr}");
    }
}

/// `--schedules` widens the windows the system leaves between two steps
/// another task sees: a client that calls a Unix socket once its file is
/// there, which happens a moment before the server listens, is refused in
/// some seeds, and the seed that shows it shows it again. In real time the
/// window lasts microseconds, as main's musl job once met.
#[test]
fn orders_widen_the_windows_the_system_leaves() {
    let tests = "import std.fs
import std.http
import std.time

fn ask(socket: String, began: Receiver[Unit]): Bool {
    for not fs.exists(socket) {
        time.sleep(time.milliseconds(5))
    }
    let web = http.Client(baseUrl: \"http://app\", socket: socket)
    let slow = spawn web.get(\"/slow\")
    match began.receive(timeout: time.milliseconds(500)) {
        some(_) => {
            _ = slow.wait()
            true
        }
        none => false
    }
}

test listens {
    let socket = \"{fs.createTemporaryDirectory()?}/app.socket\"
    let (started, began) = channel[Unit](1)
    var app = http.App()
    app.get(\"/slow\", (_) {
        started.send(())
        http.Reply.text(\"finished\")
    })
    let asker = spawn ask(socket, began)
    let server = app.start(socket: socket)?
    let answered = asker.wait()
    server.stop()
    assert(answered, \"refused\")
}
";
    let dir = project("orders-windows", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "20", "--seed", "1"]);
    assert_eq!(status, 1, "no seed showed the window: {stdout}{stderr}");
    let again = stdout.lines().find_map(|line| line.strip_prefix("again in that order: tondo "));
    let again: Vec<&str> = again.unwrap_or_else(|| panic!("{stdout}")).split_whitespace().collect();
    let (stdout, stderr, status) = tondo(&dir, &again);
    assert_eq!(status, 1, "its seed did not show it again: {stdout}{stderr}");
}

/// A window of `--schedules` never falls in the middle of a poll: two
/// tasks that listen at once each give way between binding and listening,
/// and a poll left there had the next task's poll end inside it, and
/// tokio's context abort the program. The seed shows it in 3 orders of 100.
#[test]
fn a_window_never_falls_in_the_middle_of_a_poll() {
    let tests = "import std.net

fn listens(): Int ! net.NetError {
    let listener = net.listen(\"127.0.0.1\", 0)?
    let port = listener.address().port
    listener.close()
    port
}

test two_listens_at_once {
    let first = spawn listens()
    let second = spawn listens()
    assert(first.wait()? > 0 and second.wait()? > 0)
}
";
    let dir = project("listens-at-once", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "100", "--seed", "2"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// Of those that take the path of a Unix socket at once one has it, and its file is
/// there: a socket refuses until it listens, as one that a program left does, and who
/// asked then removed the file of who was about to. With one left there too, which both
/// ask, and for each of the kinds that take a path.
#[test]
fn one_of_two_takes_the_path_of_a_unix_socket() {
    let tests = "import std.fs
import std.http
import std.net

// A path, or one with a socket that nobody answers on any more.
fn place(left: Bool): String ! (fs.FsError | net.NetError) {
    let path = \"{fs.createTemporaryDirectory()?}/app.socket\"
    if left {
        let socket = net.bindUnix(path)?
        fs.rename(path, \"{path}.kept\")?
        socket.close()
        fs.rename(\"{path}.kept\", path)?
    }
    path
}

fn listens(path: String): net.Listener ! net.NetError {
    net.listenUnix(path)
}

fn receives(path: String): net.Socket ! net.NetError {
    net.bindUnix(path)
}

fn serves(path: String): http.Server ! http.HttpError {
    http.App().start(socket: path)
}

// Who has the path, while another was told that it is in use.
fn one[T](first: T ! net.NetError, second: T ! net.NetError): T {
    match (first, second) {
        (ok(taken), err(net.NetError.AddressInUse)) => taken
        (err(net.NetError.AddressInUse), ok(taken)) => taken
        _ => panic(\"both have it, or none\")
    }
}

fn listening(left: Bool): !(fs.FsError | net.NetError) {
    let path = place(left)?
    let (first, second) = (spawn listens(path), spawn listens(path))
    let listener = one(first.wait(), second.wait())
    net.connectUnix(path)?.close()?
    listener.close()
}

test listeners {
    listening(false)?
}

test listeners_where_one_was_left {
    listening(true)?
}

test sockets_of_datagrams {
    let path = place(true)?
    let (first, second) = (spawn receives(path), spawn receives(path))
    let socket = one(first.wait(), second.wait())
    net.bindUnix()?.sendTo(\"x\".bytes(), net.unixAddress(path))?
    socket.close()
}

test servers {
    let path = place(true)?
    let (first, second) = (spawn serves(path), spawn serves(path))
    let server = match (first.wait().ok(), second.wait().ok()) {
        (some(taken), none) => taken
        (none, some(taken)) => taken
        _ => panic(\"both have it, or none\")
    }
    net.connectUnix(path)?.close()?
    server.stop()
}
";
    let dir = project("one-path", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "100", "--seed", "1"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A `select` that sends the last `Sender` of the channel it receives from to a channel
/// that discards lets go of it with neither locked, in every order of the two ends: that
/// the receiver of the first goes before the `select`, or while it waits for room.
#[test]
fn explores_a_select_that_sends_the_other_end() {
    let tests = "
fn leaves(inbox: Receiver[Sender[Int]]) {
    _ = inbox
}

fn filled(): (Sender[Sender[Int]], Join[Unit]) {
    let (full, inbox) = channel[Sender[Int]](1, discardWhenAbandoned: true)
    let (first, _) = channel[Int](1)
    full.send(first)
    (full, spawn leaves(inbox))
}

test ends {
    let (full, job) = filled()
    let (reply, answers) = channel[Int](1)
    let said =
        select {
            full.send(reply) => \"sent\"
            let got = answers.receive() => \"received {got.isSome()}\"
        }
    assert(said == \"sent\" and answers.isClosed())
    job.wait()
}
";
    let dir = project("orders-of-a-select-that-sends", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all", "--timeout", "60"]);
    assert!(status == 0 && stdout.contains("orders, all that differ"), "{stdout}{stderr}");
}

/// Two tasks over a pipe have the orders of what each does with it, and one that waits
/// for nobody is told of its deadlock in each.
#[test]
fn explores_the_orders_of_a_pipe() {
    let tests = "import std.io

test two {
    let (writer, reader) = io.pipe(4)
    let job = spawn (() {
        for _ in 0..3 {
            _ = writer.write(\"four\")
        }
        _ = writer.close()
    })()
    assert(reader.readText() == ok(\"fourfourfour\"))
    job.wait()
}

test nobody {
    let (writer, reader) = io.pipe()
    _ = reader.readText()
    _ = writer.close()
}
";
    let dir = project("orders-of-a-pipe", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "two", "--schedules", "all"]);
    assert!(status == 0 && stdout.contains("::two: 6 orders, all that differ"), "{stdout}{stderr}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "nobody", "--schedules", "all"]);
    assert!(status == 1 && format!("{stdout}{stderr}").contains("P0013"), "{stdout}{stderr}");
}

/// `--schedules all` tries every order of a test, and one that fails is
/// repeated by its choices, every time.
#[test]
fn explores_every_order_of_a_test() {
    let tests = "import std.sync

fn add(total: sync.Mutex[Int]) {
    total.update((value) { value += 1 })
}

fn raced(flag: sync.Atomic[Int]) {
    if flag.load() == 0 {
        flag.store(1)
    }
}

test counts {
    let total = sync.Mutex(0)
    let job = spawn add(total)
    add(total)
    job.wait()
    total.update((value) { assert(value == 2) })
}

test loses {
    let flag = sync.Atomic(0)
    let job = spawn raced(flag)
    flag.store(2)
    job.wait()
    assert(flag.load() == 2)
}
";
    let dir = project("every-order", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "counts", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains(", all that differ"), "{stdout}");
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "counts", "--schedules", "all:2"]);
    assert_eq!(status, 0, "{stdout}");
    assert!(stdout.contains(", not all of them"), "{stdout}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "loses", "--schedules", "all"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    // It stopped at the order that fails, which is all it says of them.
    assert!(!stdout.contains("all that differ") && stdout.contains("loses: failed in order "), "{stdout}");
    let again = stdout.lines().find_map(|line| line.strip_prefix("again in that order: tondo ")).expect(&stdout);
    let args: Vec<&str> = again.split(' ').collect();
    for _ in 0..3 {
        let (stdout, _, status) = tondo(&dir, &args);
        assert_eq!(status, 1, "{stdout}");
    }
    // The debugger goes the same way, and stops at what failed.
    let debug = stdout.lines().find_map(|line| line.strip_prefix("debug it in that order: tondo ")).expect(&stdout);
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(debug.split(' ').chain(["--json"]))
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"continue\ncontinue\ncontinue\n").unwrap();
    drop(child.stdin.take());
    let said = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&said.stdout);
    assert!(said.contains("in test loses") && said.contains("P0007"), "{said}");
}

/// An order whose choices do not fit in a variable of the environment, which
/// Linux takes up to 128 KiB of, runs as any other.
#[test]
fn an_order_with_many_choices_starts() {
    let dir = project("order-long", RACED);
    let choices = "1.0.".repeat(131_056 / 4) + "1.0";
    let at = format!("at:{choices}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "ends", "--schedules", &at]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// Two tasks that race for an atomic: `stops` ends its process with `SIGKILL`
/// in the order where one loses, and `ends` does not mind.
const RACED: &str = "import std.ffi
import std.sync

extern fn getpid(): ffi.CInt

extern fn kill(process: ffi.CInt, signal: ffi.CInt): ffi.CInt

fn raced(flag: sync.Atomic[Int]) {
    if flag.load() == 0 {
        flag.store(1)
    }
}

fn both(): Int {
    let flag = sync.Atomic(0)
    let job = spawn raced(flag)
    flag.store(2)
    job.wait()
    flag.load()
}

test ends {
    assert(both() > 0)
}

test stops {
    if both() != 2 {
        _ = unsafe { kill(getpid(), 9) }
    }
}
";

/// What a run did is there though its process is killed, so that the order
/// it says to run again is that one.
#[test]
fn an_order_that_is_killed_runs_again() {
    let dir = project("order-killed", RACED);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "stops", "--schedules", "all"]);
    assert!(status == 1 && stdout.contains("stops: failed in order "), "{stdout}{stderr}");
    let again = stdout.lines().find_map(|line| line.strip_prefix("again in that order: tondo ")).expect(&stdout);
    let args: Vec<&str> = again.split(' ').collect();
    for _ in 0..3 {
        let (stdout, _, status) = tondo(&dir, &args);
        assert!(status == 1 && stdout.contains("CRASHED"), "{stdout}");
    }
}

/// An order that does not end in the time of a test fails `--schedules all`,
/// and not a plain run, in which the test passed: that says so, and how to run
/// the order again. One in which no task can go on fails both.
#[test]
fn an_order_with_no_end_is_a_note_of_a_plain_run() {
    let tests = "import std.sync
import std.time

/// Whether the task ran while this one slept, as it does by the clock.
fn ran(): Bool {
    let flag = sync.Atomic(false)
    let job = spawn flag.store(true)
    time.sleep(time.milliseconds(300))
    let seen = flag.load()
    job.wait()
    seen
}

test spins {
    let seen = ran()
    var turns = 0
    for not seen {
        turns += 1
    }
    assert(turns == 0)
}

test waits {
    let (out, input) = channel[Int](1)
    if not ran() {
        _ = input.receive()
    }
    out.send(1)
}
";
    let dir = project("order-unended", tests);
    // With no dump: an order that ends with no task that can go on writes one
    // within its 3 s, and where the disk makes the file wait it times out.
    let limited = |args: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["test", "--timeout", "3"]).args(args).current_dir(&dir);
        said(command.env("TONDO_CHECK_LIFETIMES", "1").env("TONDO_DUMP", "off"))
    };
    // A plain run gives the orders 2 s, and begins none after them: on a busy
    // machine they may end before the order this is about, the third, which
    // the run says and which is no fault of it. It is asked again then.
    let tried = |args: &[&str]| {
        let short = |said: &str| {
            let report = said.contains("\"complete\":false,\"failed_at\":null") && said.contains("\"warnings\":[]");
            report || said.contains("had more orders than a run tries")
        };
        let mut last = String::new();
        let mut runs = (0..30).map(|_| limited(args)).inspect(|(stdout, stderr, _)| last = format!("{stdout}{stderr}"));
        let found = runs.find(|(stdout, ..)| !short(stdout));
        drop(runs);
        found.unwrap_or_else(|| panic!("{args:?}: 30 runs had no time for it, the last one: {last}"))
    };
    let (stdout, stderr, status) = tried(&["--filter", "spins"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let note =
        "spins passed, but in another order of its tasks it did not end in the time of a test; again in that order: ";
    let again = stdout.lines().find_map(|line| line.split_once(note)?.1.strip_prefix("tondo test ")).expect(&stdout);
    for args in [again.split(' ').collect(), vec!["--filter", "spins", "--schedules", "all"]] {
        let (stdout, stderr, status) = limited(&args);
        assert!(status == 1 && stdout.contains("timed out after 3s"), "{args:?}: {stdout}{stderr}");
    }
    let (report, stderr, status) = tried(&["--filter", "spins", "--json"]);
    let report: serde_json::Value = serde_json::from_str(&report).unwrap_or_else(|e| panic!("{e}: {report}"));
    let warning = report["tests"][0]["attempts"][0]["warnings"][0].as_str().unwrap_or_default();
    assert!(status == 0 && warning.contains("--schedules at:"), "{report}{stderr}");
    for args in [vec!["--filter", "waits"], vec!["--filter", "waits", "--schedules", "all"]] {
        let (stdout, stderr, status) = tried(&args);
        assert!(status == 1 && stdout.contains("P0013"), "{args:?}: {stdout}{stderr}");
        assert!(stdout.contains("waits: failed in order "), "{args:?}: {stdout}{stderr}");
    }
}

/// An order whose process does not start has nothing to run again: not the
/// order before it, which passed.
#[test]
fn an_order_that_does_not_start_is_not_another() {
    let dir = project("order-unstarted", RACED);
    let once = dir.join("once.sh");
    let count =
        "[ -n \"$TONDO_RT_ORDER\" ] || exec \"$@\"\necho >>\"$0.count\"\n[ $(wc -l <\"$0.count\") -ne 2 ] || exit 3\n";
    std::fs::write(&once, format!("{count}exec \"$@\"\n")).unwrap();
    let exec = format!("sh {}", once.display());
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "ends", "--schedules", "all", "--exec", &exec]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("ends: failed, and in which order is not known: its process did not"), "{stdout}{stderr}");
    assert!(!stdout.contains("in that order"), "{stdout}");
}

/// An `--exec` that closes what it inherits, as many languages do to what
/// they start, gives the test its orders all the same. When the process does
/// not get one, what it ran is not known, so the test does not pass by it.
#[test]
fn an_order_that_its_process_did_not_take_does_not_pass() {
    let dir = project("order-untaken", LOSES);
    let closes = dir.join("closes.sh");
    let each = "for n in 3 4 5 6 7 8 9; do eval \"exec $n>&-\"; done\nexec \"$@\"\n";
    std::fs::write(&closes, each).unwrap();
    let exec = format!("sh {}", closes.display());
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all", "--exec", &exec]);
    assert!(status == 1 && stdout.contains("loses: failed in order "), "{stdout}{stderr}");

    let forgets = "env -u TONDO_RT_ORDER_OUT";
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all", "--exec", forgets]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("loses: failed, and in which order is not known"), "{stdout}{stderr}");
    assert!(stdout.contains("did not take the order it was given, so that it passes says nothing"), "{stdout}{stderr}");
    // By itself, the test passed before that, in the order of its own run.
    let dir = project("order-untried", RACED);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "ends", "--exec", forgets]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("1 test that starts tasks did not take the orders to try"), "{stdout}{stderr}");
}

/// A test that fails in some order, and passes in the first.
const LOSES: &str = "import std.sync

fn raced(flag: sync.Atomic[Int]) {
    if flag.load() == 0 {
        flag.store(1)
    }
}

test loses {
    let flag = sync.Atomic(0)
    let job = spawn raced(flag)
    flag.store(2)
    job.wait()
    let got = flag.load()
    assert(got == 1, \"got {got}\")
}
";

/// The recording of an order replays in that order, with no runner to give it,
/// also when its choices are more than a variable of the environment takes.
#[cfg(target_os = "linux")]
#[test]
fn a_recording_of_an_order_replays() {
    let dir = project("order-recorded", LOSES);
    let long = format!("at:1.1.{}1", "1.0.".repeat(131_056 / 4 - 2));
    for orders in ["all", &long] {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", orders, "--record", "rec"]);
        assert!(status == 1 && stdout.contains("got 2"), "{stdout}{stderr}");
        let mut debugger = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["debug", "--replay", "rec/app.unit.app.loses"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(debugger.stdin.as_mut().unwrap(), b"continue\nquit\n").unwrap();
        let output = debugger.wait_with_output().unwrap();
        let shown = String::from_utf8_lossy(&output.stdout);
        assert!(shown.contains("got 2"), "{shown}{}", String::from_utf8_lossy(&output.stderr));
    }
}

/// Tasks that write at once to a writer over a child's pipe: what the writer is over
/// was asked under its lock, which one of them holds while it waits for the pipe, by the
/// only thread that would find the pipe ready.
#[test]
fn tasks_that_share_a_writer_over_a_pipe_end_in_any_order_and_recorded() {
    let tests = "import std.gzip
import std.process

test shared {
    let unpacks =
        process
            .command(\"sh\", \"-c\", \"sleep 0.2; gunzip | wc -c\")
            .stdin(process.Input.Pipe)
            .stdout(process.Output.Pipe)
            .start()?
    let packs = gzip.writer(unpacks.stdin(), level: 0)
    let text = \"0\".repeat(500000)
    let writes = [spawn packs.write(text), spawn packs.write(text), spawn packs.write(text), spawn packs.write(text)]
    for each in writes {
        each.wait()?
    }
    packs.close()?
    unpacks.stdin().close()?
    assert(unpacks.stdout().readText()?.trim() == \"2000000\")
}
";
    let dir = project("writer-shared", tests);
    for args in [&["--record", "rec"][..], &["--schedules", "4"], &["--schedules", "1", "--record", "one"]] {
        let (stdout, stderr, status) = tondo(&dir, &[&["test", "--timeout", "60"], args].concat());
        assert_eq!(status, 0, "{args:?}: {stdout}{stderr}");
    }
}

/// So many tasks that can run at once that naming them is longer than a piece
/// of the memory: the process wrote past it and crashed, in a plain run too.
#[test]
fn an_order_with_thousands_of_tasks_that_can_run() {
    let dir = project("order-wide", WOKEN);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("note: 1 test that starts tasks did more in an order than a run may say"), "{stdout}");
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all:1"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// Tasks that all wait for the same channel, which closes, and then add to the
/// same atomic.
const WOKEN: &str = "import std.sync

fn waits(ready: Sender[Int], gate: Receiver[Int], total: sync.Atomic[Int]) {
    ready.send(1)
    _ = gate.receive()
    _ = total.add(1)
}

test allAtOnce {
    let total = sync.Atomic(0)
    let (ready, came) = channel[Int](1)
    let (open, gate) = channel[Int](1)
    let jobs = for _ in 0..14000 {
        let job = spawn waits(ready.copy(), gate, total)
        _ = came.receive()
        job
    }
    open.close()
    for job in jobs {
        job.wait()
    }
    assert(total.load() == 14000)
}
";

/// What `tondo` says and its status, and the most memory that it, or a
/// process it waited for, had, in MiB; and its errors, to show if the caller fails.
#[cfg(target_os = "linux")]
#[expect(clippy::zombie_processes, reason = "`wait4` waits for it")]
fn tondo_measured(dir: &Path, args: &[&str]) -> (String, i32, i64, common::Errors) {
    let said = dir.join("said.txt");
    let errors = common::Errors::of("tondo test");
    let child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(args)
        .current_dir(dir)
        .stdout(std::fs::File::create(&said).unwrap())
        .stderr(errors.file())
        .spawn()
        .unwrap();
    let (mut status, mut used) = (0, unsafe { std::mem::zeroed::<libc::rusage>() });
    assert_eq!(unsafe { libc::wait4(child.id() as i32, &mut status, 0, &mut used) }, child.id() as i32);
    (std::fs::read_to_string(said).unwrap(), libc::WEXITSTATUS(status), used.ru_maxrss / 1024, errors)
}

/// The orders found in a long run are kept by where they part from it, and no
/// more of them than may run: a copy of the choices for each took 1,300 MB of
/// this test.
#[cfg(target_os = "linux")]
#[test]
fn the_orders_of_a_long_test_take_little_memory() {
    let dir = project("order-memory", &format!("{ADDS}\ntest long {{\n    adds(5000)\n}}\n"));
    let (said, status, most, _errors) = tondo_measured(&dir, &["test", "--schedules", "all:10"]);
    assert_eq!(status, 0, "{said}");
    assert!(said.contains("long: 10 orders, not all of them: `--schedules all:<n>` tries more"), "{said}");
    assert!(most < 500, "{most} MiB");
}

/// An order takes no more memory than a run may say things in, and the report
/// says that what came after is not known.
#[cfg(target_os = "linux")]
#[test]
fn an_order_with_more_steps_than_a_run_may_say_is_told_of() {
    let ends = "test ends {\n    adds(400_000)\n}\n\ntest fails {\n    adds(400_000)\n    assert(1 > 2)\n}\n";
    let dir = project("order-endless", &format!("{ADDS}\n{ends}"));
    let (said, status, most, _errors) = tondo_measured(&dir, &["test", "--schedules", "all:1"]);
    assert_eq!(status, 1, "{said}");
    assert!(said.contains("ends: 1 order, not all of them: one did more than a run may say"), "{said}");
    assert!(said.contains("fails: failed in order 1\n"), "{said}");
    assert!(said.contains("it did more than a run may say, and those are its first "), "{said}");
    assert!(most < 700, "{most} MiB");
}

/// Two tasks that add to the same atomic, each time in some order.
#[cfg(target_os = "linux")]
const ADDS: &str = "import std.sync

fn addsTo(total: sync.Atomic[Int], times: Int) {
    for _ in 0..times {
        total.add(1)
    }
}

fn adds(times: Int) {
    let total = sync.Atomic(0)
    let job = spawn addsTo(total, times)
    addsTo(total, times)
    job.wait()
}
";

/// What a run does goes to the runner with no call of the system for each
/// step, which a disk with work to do would hold.
#[cfg(target_os = "linux")]
#[test]
fn the_steps_of_an_order_are_not_written_one_by_one() {
    let tests = "import std.fs
import std.sync

fn writes(): Int ! fs.FsError {
    let line = fs.readText(\"/proc/self/io\")?.lines().filter(l => l.startsWith(\"syscw: \")).first()
    Int.parse((line ?? \"\").replace(\"syscw: \", \"\")) ?? 0
}

fn counts(total: sync.Atomic[Int]) {
    for _ in 0..2000 {
        total.add(1)
    }
}

test countsMuch {
    let before = writes()?
    let total = sync.Atomic(0)
    let job = spawn counts(total)
    counts(total)
    job.wait()
    let made = writes()? - before
    assert(before > 0 and made < 200, \"{made} writes\")
}
";
    let dir = project("order-writes", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all:1"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A program that a test starts gets neither memory of the order it runs in.
#[cfg(target_os = "linux")]
#[test]
fn a_program_of_an_order_has_not_its_memory() {
    let tests = "import std.process
import std.sync

fn adds(total: sync.Atomic[Int]) {
    total.add(1)
}

test starts {
    let total = sync.Atomic(0)
    let job = spawn adds(total)
    let listed = process.shell(\"ls -l /proc/$PPID/fd; echo and; ls -l /proc/self/fd\").output()?.text()?
    job.wait()
    let own = listed.split(\"\\nand\\n\")
    assert(own.length() == 2 and own[0].contains(\"tondo-order\"), listed)
    assert(not own[1].contains(\"tondo-order\"), listed)
}
";
    let dir = project("order-child", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all:3"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// A program that a test starts gets its input and its output, and none of the
/// pipes of the runner nor of the runtime: by one of them it could interrupt
/// the run, and it would hold another open that a dump waits for.
#[cfg(unix)]
#[test]
fn a_program_of_a_test_gets_no_pipe_of_the_tools() {
    let tests = "import std.process

test starts {
    let look = \"n=3; while [ $n -lt 60 ]; do [ ! -e /dev/fd/$n ] || echo $n; n=$((n+1)); done\"
    assert(process.shell(look).output()?.text()? == \"\")
}
";
    let dir = project("test-descriptors", tests);
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.arg("test").current_dir(&dir);
    // Nor does it get those that this process has from others.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            (3..1024).for_each(|fd| _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC));
            Ok(())
        });
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

/// Whoever starts `tondo`, or a program of Tondo's, may ignore `SIGCHLD`, which
/// goes through `exec` and has the system give no status of a child: both hear
/// how theirs ended, and what they start does not ignore it.
#[cfg(unix)]
#[test]
fn a_program_started_with_sigchld_ignored_hears_how_its_children_ended() {
    let ignoring = |program: &mut std::process::Command| unsafe {
        std::os::unix::process::CommandExt::pre_exec(program, || {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    };
    let dir = project("test-sigchld", "test oneIsOne {\n    assert(1 == 1)\n}\n");
    let program = "import std.console
import std.fs
import std.process

fn main(): !process.ProcessError {
    let both = (process.command(\"echo\", \"hello\") | process.command(\"cat\")).output()?
    console.println(\"{both.text()?.trim()} {both.statuses.all(stage => stage.success)}\")
    if fs.exists(\"/proc/self/status\") {
        console.println(process.shell(\"grep SigIgn /proc/self/status\").text()?)
    }
}
";
    std::fs::write(dir.join("children.to"), program).unwrap();
    let mut tests = common::command(env!("CARGO_BIN_EXE_tondo"));
    tests.arg("test").current_dir(&dir);
    ignoring(&mut tests);
    let tests = tests.output().unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let build = build.args(["build", "children.to", "-o", "children"]).current_dir(&dir).output().unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let mut children = common::command(dir.join("children"));
    ignoring(&mut children);
    let children = children.output().unwrap();
    let said = String::from_utf8_lossy(&children.stdout);
    let mut lines = said.lines();
    let heard = lines.next() == Some("hello true");
    let ignored = lines.next().map(|line| u64::from_str_radix(line.trim_start_matches("SigIgn:").trim(), 16).unwrap());
    let passed_on = ignored.is_some_and(|ignored| ignored & (1 << (libc::SIGCHLD - 1)) != 0);
    let tested = String::from_utf8_lossy(&tests.stdout);
    assert!(
        tests.status.success() && heard && !passed_on,
        "tondo test:\n{tested}\nthe program:\n{said}{}",
        String::from_utf8_lossy(&children.stderr)
    );
}

/// A program that a test leaves running, and that has its output, does not
/// hold the run: not one that says nothing, nor one that writes for ever. The
/// test keeps its result, and what the program writes goes to no other.
#[cfg(unix)]
#[test]
fn a_program_that_a_test_leaves_running_does_not_hold_the_run() {
    let tests = "import std.console
import std.process

test leaves {
    process.shell(\"WHAT &\").run()?
    for n in 0..50_000 {
        console.println(\"line {n}\")
    }
}

test alone {
    assert(1 + 1 == 2)
}
";
    let other = "test later {\n    assert(1 > 2)\n}\n";
    for (name, what) in [("quiet", "sleep 30"), ("noisy", "while echo noise; do :; done")] {
        let dir = project(&format!("test-leaves-{name}"), &tests.replace("WHAT", what));
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("tests/later_test.to"), other).unwrap();
        let (stdout, stderr, status) = tondo(&dir, &["test", "--jobs", "1"]);
        assert_eq!(status, 1, "{stdout}{stderr}");
        assert!(stdout.contains("leaves ... ok") && stdout.contains("alone ... ok"), "{stdout}{stderr}");
        let note = "note: a program that app::unit::app::leaves started was still running 2s after the tests ended";
        assert!(stderr.contains(note), "{name}: {stdout}{stderr}");
        assert!(stdout.contains("2 passed; 1 failed") && !stdout.contains("noise"), "{name}: {stdout}{stderr}");
    }
}

/// The command of an `--exec` may end before the tests that it started, as
/// `setsid` does to lead a group of its own: they run to their end.
#[cfg(target_os = "linux")]
#[test]
fn the_command_of_an_exec_may_end_before_the_tests() {
    let tests = "import std.time

test first {
    time.sleep(time.seconds(3))
}

test second {
    time.sleep(time.seconds(1))
}
";
    let dir = project("test-exec-ends", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--exec", "setsid"]);
    assert!(status == 0 && stdout.contains("2 passed"), "{stdout}{stderr}");
}

/// A test past its time whose process answers nothing, as one stopped, says
/// so by what the system knows of it.
#[cfg(target_os = "linux")]
#[test]
fn a_test_that_times_out_says_where_its_threads_were() {
    let tests = RACED.replace("if both() != 2 {", "if both() > 0 {").replace("getpid(), 9)", "getpid(), 19)");
    let dir = project("timeout-stopped", &tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "stops", "--timeout", "1"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("timed out after 1s\nits threads: ") && stdout.contains(" stopped; "), "{stdout}{stderr}");
}

/// In `--schedules all` nothing waits for the clock, and a timer that comes
/// before an answer is one more order.
#[test]
fn every_order_has_a_clock_of_its_own() {
    let tests = "import std.time

test anHour {
    let start = time.now()
    time.sleep(time.seconds(3600))
    assert(start.elapsed() >= time.seconds(3600))
}

fn answers(out: Sender[Int]) {
    out.send(1)
}

test aDeadlinePasses {
    let (out, input) = channel[Int](1)
    let answer = within time.seconds(3600) {
        input.receive()
    }
    out.close()
    assert(answer.isErr())
}

test aTimeoutWins {
    let (out, input) = channel[Int](1)
    let job = spawn answers(out)
    let answered = select {
        let answer = input.receive() => answer.isSome()
        time.sleep(time.seconds(30)) => false
    }
    job.wait()
    assert(answered)
}
";
    let dir = project("every-order-clock", tests);
    // Each waits an hour, which a slow machine, as one emulated, never takes
    // to build and run it.
    for test in ["anHour", "aDeadlinePasses"] {
        let started = std::time::Instant::now();
        let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", test, "--schedules", "all"]);
        assert_eq!(status, 0, "{stdout}{stderr}");
        assert!(started.elapsed() < std::time::Duration::from_secs(600), "{stdout}");
    }
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "aTimeoutWins", "--schedules", "all"]);
    assert_eq!(status, 1, "the timeout never won: {stdout}");
    assert!(stdout.contains("again in that order"), "{stdout}");
}

/// While a task waits for what only the machine can give, the clock of an order does
/// not jump: a limit comes neither before an answer that is on its way nor after what
/// it is to end. What sleeps an hour here, and what is limited to ten minutes, would
/// come first or make the test run out of its time.
#[cfg(unix)]
#[test]
fn the_clock_of_an_order_waits_for_the_machine() {
    let tests = r#"import std.env
import std.ffi
import std.fs
import std.http
import std.io
import std.net
import std.process
import std.time

const Long: time.Duration = time.minutes(10)

fn served(): http.Server ! http.HttpError {
    var app = http.App()
    app.get("/now", _ => http.Reply.text("now"))
    app.get(
        "/never",
        (_) {
            time.sleep(time.hours(1))
            http.Reply.text("late")
        },
    )
    app.start()?
}

test eachAnswerInAWithin {
    let server = served()?
    let got = within Long { http.get("{server.url()}/now")?.text()? }
    server.stop()
    assert(got.isOk())
}

test eachLimitOfAClient {
    let server = served()?
    let got = http.get("{server.url()}/never", timeout: time.milliseconds(100))
    server.stop(grace: time.milliseconds(0))
    assert(got.isErr())
}

// The peer stays open and sends nothing. Set the order's long deadline on
// the read itself: a timer on a separate task can fire before the read starts.
test eachLimitOfARead {
    let listener = net.listen("127.0.0.1", 0)?
    let accepting = spawn listener.accept()
    let stream = net.connect("127.0.0.1", listener.address().port)?
    let timedOut =
        within Long {
            match stream.read(timeout: time.milliseconds(100)) {
                err(net.NetError.TimedOut) => true
                _ => false
            }
        }?
    let peer = accepting.wait()?
    peer.close()?
    assert(timedOut)
}

fn asks(url: String, out: Sender[Bool]) {
    out.send(http.get(url).isOk())
}

// The limit is of one task, and the wait of another, which has none. A limit that comes
// before that one has begun to wait is an order like any other, so only the first has it.
test firstLimitOfAnotherTask {
    let server = served()?
    let (out, answers) = channel[Bool](1)
    let asker = spawn asks("{server.url()}/now", out)
    let got = within Long { answers.receive() }
    asker.wait()
    server.stop()
    assert(got.isOk())
}

test eachProcessAndItsPipe {
    let done = within Long { process.command("true").run()? }
    assert(done.isOk())
    let child = process.command("echo", "hello").stdout(process.Output.Pipe).start()?
    let read = within Long { child.stdout().readLine()? }
    child.wait()?
    assert(read.isOk())
}

// The other end is the process's, from when it is given.
test eachPipeThatAProcessHas {
    let (writer, reader) = io.pipe(1)
    let child = process.command("echo", "hello").stdout(process.Output.Writer(writer)).start()?
    let read = within Long { reader.readLine()? }
    child.wait()?
    assert(read.isOk())
}

test eachSignals {
    let signals = process.signals(process.Signal.User1)
    let child = process.command("sh", "-c", "kill -USR1 {env.processId()}").start()?
    let first = within Long { signals.receive() }
    child.wait()?
    assert(first.isOk())
    process.signal(env.processId(), process.Signal.User1)?
    let second =
        within Long {
            select {
                let came = signals.receive() => came.isSome()
                time.sleep(time.hours(1)) => false
            }
        }
    assert(second.isOk())
}

// As above: a task of the library waits for the changes.
test firstChangeOfAFile {
    let directory = fs.createTemporaryDirectory()?
    let changes = fs.watch([directory])?
    fs.writeText("{directory}/one", "one")?
    let got = within Long { changes.receive() }
    fs.remove(directory, recursive: true)?
    assert(got.isOk())
}

extern fn pthread_create(
    thread: Pointer[UInt64],
    attributes: Pointer[ffi.Void]?,
    start: extern fn(Pointer[ffi.Void]?): Pointer[ffi.Void]?,
    argument: Pointer[ffi.Void]?,
): ffi.CInt

extern fn pthread_join(thread: UInt64, result: Pointer[Pointer[ffi.Void]?]?): ffi.CInt

extern fn clock_gettime(clock: ffi.CInt, at: Pointer[Int64]): ffi.CInt

/// The machine's clock, which no order moves.
fn milliseconds(): Int {
    unsafe {
        let at = ffi.allocate[Int64](2)
        _ = clock_gettime(0, at)
        let (seconds, nanoseconds) = (at.read(), at.offset(1).read())
        ffi.free(at)
        seconds * 1000 + nanoseconds / 1_000_000
    }
}

unsafe fn sleeps(_argument: Pointer[ffi.Void]?): Pointer[ffi.Void]? {
    time.sleep(time.milliseconds(50))
    none
}

// `main` is in C meanwhile, which may be waiting for anything.
test eachCallOfC {
    let start = milliseconds()
    unsafe {
        let thread = ffi.allocate[UInt64](1)
        _ = pthread_create(thread, none, sleeps, none)
        _ = pthread_join(thread.read(), none)
        ffi.free(thread)
    }
    assert(milliseconds() - start >= 49)
}

// Nobody waits for the machine: the server waits for who comes, and a channel of
// signals is only there.
test eachHourBesideAServerThatNobodyAsks {
    let server = served()?
    let _signals = process.signals(process.Signal.User2)
    let start = time.now()
    time.sleep(time.hours(1))
    assert(http.get("{server.url()}/now")?.text()? == "now")
    time.sleep(time.hours(1))
    server.stop()
    assert(start.elapsed() >= time.hours(2))
}
"#;
    let dir = project("every-order-machine", tests);
    for (filter, orders, passed) in [("::each", "all:20", 8), ("::first", "all:1", 2)] {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", filter, "--schedules", orders]);
        assert_eq!(status, 0, "{stdout}{stderr}");
        assert!(stdout.contains(&format!("{passed} passed")), "{stdout}{stderr}");
    }
}

/// A wait for another task of the program does not hold the clock of an order, though a
/// runtime's future is what is waited for: where both ends of a pipe are the tasks', also
/// through what writes on a thread otherwise, and where a call of gRPC waits for its
/// interceptors. With it held, each of these hours would pass, and no test has them.
#[test]
fn the_clock_of_an_order_does_not_wait_for_another_task() {
    let tests = r#"import std.grpc
import std.gzip
import std.io
import std.protobuf
import std.time

fn writes(out: io.Writer) {
    time.sleep(time.hours(1))
    _ = out.write("late")
    _ = out.close()
}

test eachRead {
    let (writer, reader) = io.pipe()
    let job = spawn writes(writer)
    assert(reader.readText()? == "late")
    job.wait()
}

fn packs(out: io.Writer) {
    writes(gzip.writer(out))
    _ = out.close()
}

test eachReadOfWhatIsUnpacked {
    let (writer, reader) = io.pipe()
    let job = spawn packs(writer)
    assert(gzip.reader(reader).readText()? == "late")
    job.wait()
}

fn reads(from: io.Reader): String ! io.IoError {
    time.sleep(time.hours(1))
    from.readText()?
}

test eachWrite {
    let (writer, reader) = io.pipe(1)
    let job = spawn reads(reader)
    writer.write("full")?
    writer.write(" once")?
    writer.close()?
    assert(job.wait()? == "full once")
}

test eachWriteToTwo {
    let (writer, reader) = io.pipe(1)
    let job = spawn reads(reader)
    let both = io.multiWriter(writer, io.discard())
    both.write("full")?
    both.write(" once")?
    both.close()?
    writer.close()?
    assert(job.wait()? == "full once")
}

type Line = {
    @protobuf.Field(1)
    text: String = ""
}

// The interceptor makes no call, so nothing goes to the network.
fn refused(): grpc.Channel ! grpc.Status {
    grpc.connect("http://127.0.0.1:1")?.onCall(
        (_, _) {
            time.sleep(time.hours(1))
            fail grpc.Status { code: grpc.Code.Unauthenticated, message: "no token" }
        },
    )
}

test eachCallThroughAnInterceptor {
    assert(refused()?.unary[Line, Line]("/demo.Log/Write", Line { text: "x" }).isErr())
}

test eachStreamThroughAnInterceptor {
    let upload = refused()?.clientStream[Line, Line]("/demo.Log/Write")
    assert(upload.finish().isErr())
}
"#;
    let dir = project("every-order-tasks", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all:20"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("6 passed"), "{stdout}{stderr}");
}

/// A limit that comes before what another task does, where the wait is for a future of
/// the runtime's, is an order that is tried, as at a channel: each of these tests fails
/// in it alone.
#[test]
fn a_limit_before_another_task_is_an_order_at_a_pipe_too() {
    let tests = r#"import std.grpc
import std.io
import std.protobuf
import std.time

const Long: time.Duration = time.minutes(10)

fn answers(out: io.Writer) {
    _ = out.write("answer\n")
    _ = out.close()
}

test aRead {
    let (writer, reader) = io.pipe()
    let job = spawn answers(writer)
    let got = within Long { reader.readLine()? }
    job.wait()
    assert(got.isOk(), "the limit came first")
}

fn reads(from: io.Reader) {
    _ = from.readText()
}

test aWrite {
    let (writer, reader) = io.pipe(1)
    writer.write("full")?
    let job = spawn reads(reader)
    let got = within Long { writer.write(" once")? }
    writer.close()?
    job.wait()
    assert(got.isOk(), "the limit came first")
}

type Line = {
    @protobuf.Field(1)
    text: String = ""
}

test aCallThroughAnInterceptor {
    let link =
        grpc.connect("http://127.0.0.1:1")?.onCall(
            (_, _) {
                fail grpc.Status { code: grpc.Code.Unauthenticated, message: "no token" }
            },
        )
    let got =
        within Long {
            let upload = link.clientStream[Line, Line]("/demo.Log/Write")
            upload.finish().isErr()
        }
    assert(got.isOk(), "the limit came first")
}
"#;
    let dir = project("every-order-limits", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("0 passed; 3 failed"), "{stdout}{stderr}");
    assert_eq!(stdout.matches("panic[P0007]: assertion-failed: the limit came first").count(), 3, "{stdout}{stderr}");
}

/// A `select` that finds a value and one that comes before it are two orders,
/// and both are tried, whichever is first: each of these tests holds in one of
/// them alone. A `select` that took the value without telling what it looked at
/// would come to the runner as one that nothing else touches.
#[test]
fn a_select_that_finds_a_value_is_a_step_of_an_order() {
    let tests = "fn gives(out: Sender[Int]) {
    out.send(1)
}

fn finds(): Bool {
    let (out, input) = channel[Int](1)
    let (_other, idle) = channel[Int](1)
    let job = spawn gives(out)
    let found = select {
        let value = input.receive() => value.isSome()
        let value = idle.receive() => value.isSome()
        else => false
    }
    job.wait()
    found
}

test itComesFirst {
    assert(finds())
}

test itComesLater {
    assert(not finds())
}
";
    let dir = project("every-order-select", tests);
    for test in ["itComesFirst", "itComesLater"] {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", test, "--schedules", "all"]);
        assert_eq!(status, 1, "{test} held in every order that was tried: {stdout}{stderr}");
        assert!(stdout.contains("again in that order"), "{stdout}{stderr}");
    }
}

/// An order takes the same task, or the same arm of a `select`, a thousand
/// times in a row at most while another can go, as a scheduler does: a
/// `select` that keeps finding a closed channel ends when the other has
/// its values, rather than spin until the test's time runs out.
#[test]
fn an_order_lets_every_task_and_arm_go() {
    let tests = "fn feed(out: Sender[Int], count: Int) {\n    for i in 0..count {\n        out.send(i)\n    }\n}\n\ntest selectsUntilBothEnd {\n    let (first, fromFirst) = channel[Int](4)\n    let (second, fromSecond) = channel[Int](4)\n    let a = spawn feed(first, 2)\n    let b = spawn feed(second, 2)\n    var received = 0\n    for received < 4 {\n        let value = select {\n            let value = fromFirst.receive() => value\n            let value = fromSecond.receive() => value\n        }\n        if value.isSome() {\n            received += 1\n        }\n    }\n    a.wait()\n    b.wait()\n}\n";
    let dir = project("every-order-fair", tests);
    for schedules in [None, Some("all:50")] {
        let mut args = vec!["test", "--timeout", "20"];
        args.extend(schedules.iter().flat_map(|given| ["--schedules", given]));
        let (stdout, stderr, status) = tondo(&dir, &args);
        assert_eq!(status, 0, "{schedules:?}: {stdout}{stderr}");
    }
}

/// What is left of an order when a test ends may still name the test's own task,
/// which looks for the tasks it left. They have their turns all the same: each
/// order here names it for good from one more step on, and one of them is the
/// step the test ends at. A task that would end is waited for, also one that
/// sleeps first, and one that never ends is told.
#[test]
fn the_tasks_a_test_left_have_turns_in_every_order() {
    let tests = "import std.tasks
import std.time

fn tells(told: Sender[Int]) {
    told.send(1)
}

fn sleeps(told: Sender[Int]) {
    told.send(1)
    time.sleep(time.milliseconds(20))
}

fn stays(told: Sender[Int]) {
    let (open, never) = channel[Int](1)
    told.send(1)
    let _ = never.receive()
    open.send(1)
}

fn computes(told: Sender[Int]) {
    told.send(1)
    for {
        tasks.checkpoint()
    }
}

fn leaves(run: fn(Sender[Int])) {
    let (told, heard) = channel[Int](1)
    let job = spawn run(told)
    job.detach()
    assert(heard.receive() == 1)
}

test leavesOneThatReturns {
    leaves(tells)
}

test leavesOneThatSleeps {
    leaves(sleeps)
}

test leavesOneThatWaits {
    leaves(stays)
}

test leavesOneThatComputes {
    leaves(computes)
}
";
    let dir = project("order-left", tests);
    let run = |test: &str, order: &str| {
        tondo(&dir, &["test", "--exact", &format!("app::unit::app::{test}"), "--schedules", order])
    };
    for steps in 1..=14 {
        let order = format!("at:0*{steps}.1*30000");
        for test in ["leavesOneThatReturns", "leavesOneThatSleeps"] {
            let (stdout, stderr, status) = run(test, &order);
            assert_eq!(status, 0, "{test} {order}: {stdout}{stderr}");
        }
        let (stdout, stderr, status) = run("leavesOneThatWaits", &order);
        assert_eq!(status, 1, "{order}: {stdout}{stderr}");
        assert!(format!("{stdout}{stderr}").contains("the test left 1 task running"), "{order}: {stdout}{stderr}");
    }
    let (stdout, stderr, status) = run("leavesOneThatComputes", "at:0*4.1*30000");
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(format!("{stdout}{stderr}").contains("the test left 1 task running"), "{stdout}{stderr}");
}

/// To add to an atomic is one step, so that three tasks that do have as many
/// orders as ways to come one after another. As a reading and a writing it had
/// 209, and thousands of tasks took the square of their number.
#[test]
fn an_atomic_is_added_to_in_one_step() {
    let tests = "import std.sync

test threeAdd {
    let total = sync.Atomic(0)
    let jobs = [spawn total.add(1), spawn total.add(1), spawn total.add(1)]
    let seen = for job in jobs { job.wait() }
    assert(seen.sorted() == [1, 2, 3])
}
";
    let dir = project("order-adds", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("threeAdd: 6 orders, all that differ"), "{stdout}");
}

/// Another task can come between any two things a task does that others can
/// see, as with several threads. Each of these fails in an order of those, and
/// ten of the sixteen passed, tried whole, when a task gave way only at some
/// of them: between a value written and another read, before it asks whether it
/// was cancelled or takes a lock, or as it ends. Time passes between them too,
/// and may end a wait that what comes later would have ended.
#[test]
fn another_task_comes_between_any_two_things_a_task_does() {
    let tests = "import std.sync
import std.tasks
import std.time

fn writesThenReads(own: sync.Atomic[Int], other: sync.Atomic[Int]): Int {
    own.store(1)
    other.load()
}

test eachReadsTheOther {
    let (x, y) = (sync.Atomic(0), sync.Atomic(0))
    let one = spawn writesThenReads(x, y)
    let two = spawn writesThenReads(y, x)
    assert(one.wait() + two.wait() != 2)
}

fn answers(asked: sync.Atomic[Int], act: fn(Unit)) {
    if asked.load() == 1 { act(()) }
}

// Whether what `act` does, once asked, is there when `look` comes right after.
fn seen(act: fn(Unit), look: fn(Unit): Bool): Bool {
    let asked = sync.Atomic(0)
    let other = spawn answers(asked, act)
    asked.store(1)
    let saw = look(())
    other.wait()
    saw
}

test aMutexIsRead {
    let cell = sync.Mutex(0)
    assert(not seen((_) { cell.set(1) }, (_) { cell.get() == 1 }))
}

test anRwLockIsRead {
    let cell = sync.RwLock(0)
    assert(not seen((_) { cell.set(1) }, (_) { cell.get() == 1 }))
}

test aOnceIsRead {
    let cell = sync.Once[Int]()
    assert(not seen((_) { _ = cell.getOrInit(() => 1) }, (_) { cell.get().isSome() }))
}

test aOnceIsAsked {
    let cell = sync.Once[Int]()
    assert(not seen((_) { _ = cell.getOrInit(() => 1) }, (_) { cell.isReady() }))
}

test aMapIsRead {
    let map = sync.Map[Int, Int]()
    assert(not seen((_) { _ = map.insert(1, 1) }, (_) { map.get(1).isSome() }))
}

test aChannelIsTried {
    let (out, input) = channel[Int](1)
    let look = (_: Unit) {
        select {
            let got = input.receive() => got.isSome()
            else => false
        }
    }
    assert(not seen((_) { out.send(1) }, look))
}

fn stores(cell: sync.Atomic[Int]): Int {
    cell.store(1)
    1
}

fn loads(cell: sync.Atomic[Int]): Int { 10 + cell.load() }

test aTaskEnds {
    let cell = sync.Atomic(0)
    var group = Group[Int]()
    group.add(spawn stores(cell))
    group.add(spawn loads(cell))
    assert(group.next() != some(11), \"the one that saw the store ended first\")
}

fn storesAtTheEnd(cell: sync.Atomic[Int], gate: Receiver[Int]) {
    defer { cell.store(1) }
    _ = gate.receive()
}

fn asksThenLoads(cell: sync.Atomic[Int], bad: sync.Atomic[Int]) {
    if not tasks.cancelled() and cell.load() == 1 { bad.store(1) }
}

test aTaskAsksWhetherItIsCancelled {
    let (cell, bad) = (sync.Atomic(0), sync.Atomic(0))
    let (sender, gate) = channel[Int](1)
    var group = Group[Unit]()
    group.add(spawn storesAtTheEnd(cell, gate))
    group.add(spawn asksThenLoads(cell, bad))
    group.cancel()
    assert(bad.load() == 0)
    sender.close()
}

fn setsAtTheEnd(cell: sync.Mutex[Int], gate: Receiver[Int]) {
    defer { cell.set(1) }
    _ = gate.receive()
}

fn getsAndTells(cell: sync.Mutex[Int], bad: sync.Atomic[Int]) {
    if cell.get() == 1 { bad.store(1) }
}

test aLockIsTakenAfterACancel {
    let (cell, bad) = (sync.Mutex(0), sync.Atomic(0))
    let (sender, gate) = channel[Int](1)
    var group = Group[Unit]()
    group.add(spawn setsAtTheEnd(cell, gate))
    group.add(spawn getsAndTells(cell, bad))
    group.cancel()
    assert(bad.load() == 0)
    sender.close()
}

fn waitsFor(cell: sync.Atomic[Int], got: sync.Atomic[Int]) {
    _ = (spawn loads(cell)).wait()
    got.store(1)
}

test aWaitIsCancelledAsItEnds {
    let (cell, got) = (sync.Atomic(0), sync.Atomic(0))
    var group = Group[Unit]()
    group.add(spawn waitsFor(cell, got))
    group.cancel()
    assert(got.load() == 0)
}

fn storesThenDrops(cell: sync.Atomic[Int], sender: Sender[Int]) {
    cell.store(1)
    _ = sender
}

fn loadsThenAsks(cell: sync.Atomic[Int], input: Receiver[Int]): Bool {
    cell.load() == 1 and not input.isClosed()
}

test aChannelCloses {
    let cell = sync.Atomic(0)
    let (sender, input) = channel[Int](1)
    let one = spawn storesThenDrops(cell, sender)
    let two = spawn loadsThenAsks(cell, input)
    one.wait()
    assert(not two.wait())
}

test timePassesBeforeATaskRuns {
    let cell = sync.Atomic(0)
    let other = spawn stores(cell)
    time.sleep(time.milliseconds(300))
    let saw = cell.load()
    _ = other.wait()
    assert(saw == 1)
}

test aDeadlineEndsTheWaitForALock {
    let cell = sync.Mutex(0)
    let other = spawn cell.update((v) { v += 1 })
    let got = within time.milliseconds(300) { cell.get() }
    other.wait()
    assert(got == ok(1) or got == ok(0))
}

test aDeadlineEndsTheWaitForATask {
    let job = spawn stores(sync.Atomic(0))
    assert(within time.milliseconds(300) { job.wait() } == ok(1))
}

fn sets(cell: sync.Mutex[Int]) { cell.set(1) }

fn tries(cell: sync.Mutex[Int]): Bool {
    cell.tryUpdate((value) { value += 1 }).isSome()
}

test aLockIsTried {
    let cell = sync.Mutex(0)
    let one = spawn sets(cell)
    let two = spawn tries(cell)
    one.wait()
    assert(two.wait())
}
";
    let dir = project("order-between", tests);
    let (stdout, stderr, _) = tondo(&dir, &["test", "--schedules", "all"]);
    let all = tests.matches("\ntest ").count();
    assert_eq!(stdout.matches(": failed in order ").count(), all, "{stdout}{stderr}");
}

/// What a task does is seen by the others through what is no lock, channel nor
/// collection too: a buffer, a counter, the console the program set, a value
/// computed once, or that nobody holds any more, which closes a channel or
/// empties a `WeakRef`. Each of these fails in an order, and said that it was
/// tried in all of them when the runtime did not say what the call touched.
#[test]
fn another_task_sees_all_that_a_call_changes() {
    let tests = "import std.console
import std.diagnostics
import std.io
import std.sync

fn answers(asked: sync.Atomic[Int], act: fn(Unit)) {
    if asked.load() == 1 { act(()) }
}

// Whether what `act` does, once asked, is there when `look` comes right after.
fn seen(act: fn(Unit), look: fn(Unit): Bool): Bool {
    let asked = sync.Atomic(0)
    let other = spawn answers(asked, act)
    asked.store(1)
    let saw = look(())
    other.wait()
    saw
}

test aBufferIsRead {
    let buffer = io.Buffer()
    let out = buffer.writer()
    assert(not seen((_) { _ = out.write(\"x\") }, (_) { buffer.length() == 1 }))
}

test aPipeIsClosed {
    let (out, input) = io.pipe()
    assert(not seen((_) { _ = input.close() }, (_) { out.write(\"x\").isErr() }))
}

test theConsoleIsABuffer {
    let buffer = io.Buffer()
    let before = console.stdout()
    console.setOutput(buffer.writer())
    let saw = seen((_) { console.println(\"x\") }, (_) { buffer.length() == 2 })
    console.setOutput(before)
    assert(not saw)
}

test theConsoleIsSet {
    let buffer = io.Buffer()
    let before = console.stdout()
    let look = (_: Unit) {
        console.println(\"x\")
        buffer.length() == 2
    }
    let saw = seen((_) { console.setOutput(buffer.writer()) }, look)
    console.setOutput(before)
    assert(not saw)
}

fn count(mine: diagnostics.Counter, theirs: diagnostics.Counter): Int {
    mine.add(1)
    theirs.value()
}

test eachReadsTheOthersCounter {
    let (a, b) = (diagnostics.counter(\"a\"), diagnostics.counter(\"b\"))
    let (one, two) = (spawn count(a, b), spawn count(b, a))
    let (x, y) = (one.wait(), two.wait())
    assert(not (x == 1 and y == 1))
}

fn dropsReceiver(_: Receiver[Int]) {}

fn leaves(inbox: Receiver[Int], gone: sync.Atomic[Int]) {
    gone.store(1)
    dropsReceiver(inbox)
}

fn asks(out: Sender[Int], gone: sync.Atomic[Int]): Int {
    let first = out.isAbandoned()
    let after = gone.load()
    if first { 10 + after } else { after }
}

fn abandons(gone: sync.Atomic[Int]): Join[Int] {
    let (out, inbox) = channel[Int](1)
    spawn detached leaves(inbox, gone)
    spawn asks(out, gone)
}

test theLastReceiverGoes { assert(abandons(sync.Atomic(0)).wait() != 11) }

fn dropsSender(_: Sender[Int]) {}

fn dropsThenStores(out: Sender[Int], y: sync.Atomic[Int]) {
    dropsSender(out)
    y.store(1)
}

fn looks(inbox: Receiver[Int], y: sync.Atomic[Int]): Int {
    let there = y.load()
    there * 10 + (if inbox.isClosed() { 1 } else { 0 })
}

test theLastSenderIsTheOther {
    let (out, inbox) = channel[Int](1)
    let y = sync.Atomic(0)
    let a = spawn dropsSender(out.copy())
    let b = spawn dropsThenStores(out, y)
    let c = spawn looks(inbox, y)
    a.wait()
    b.wait()
    assert(c.wait() != 10)
}

fn dropsHeld(_: Ref[Sender[Int]]) {}

fn dropsHeldThenStores(held: Ref[Sender[Int]], y: sync.Atomic[Int]) {
    dropsHeld(held)
    y.store(1)
}

fn sharesASender(y: sync.Atomic[Int]): Join[Int] {
    let (out, inbox) = channel[Int](1)
    let held = Ref(out)
    spawn detached dropsHeld(held)
    spawn detached dropsHeldThenStores(held, y)
    spawn looks(inbox, y)
}

test theLastThatHoldsASenderIsTheOther { assert(sharesASender(sync.Atomic(0)).wait() != 10) }

type Node = { n: Int }

fn dropsNode(_: Ref[Node]) {}

fn storesThenDrops(node: Ref[Node], a: sync.Atomic[Int]) {
    a.store(1)
    dropsNode(node)
}

fn watches(weak: WeakRef[Node], a: sync.Atomic[Int]): Int {
    let gone = if weak.get() == none { 10 } else { 0 }
    gone + a.load()
}

fn weakly(a: sync.Atomic[Int]): Join[Int] {
    let node = Ref(Node { n: 1 })
    let weak = WeakRef(node)
    spawn detached storesThenDrops(node, a)
    spawn watches(weak, a)
}

test theLastReferenceGoes { assert(weakly(sync.Atomic(0)).wait() != 1) }

fn takes(weak: WeakRef[Node]): Ref[Node]? { weak.get() }

fn finds(weak: WeakRef[Node]): Bool { weak.get() != none }

// What `takes` gives lives until both have ended, so no drop is the last once
// it has it.
fn twoDrop(): (Join[Ref[Node]?], Join[Unit], Join[Unit]) {
    let node = Ref(Node { n: 1 })
    let weak = WeakRef(node)
    let taken = spawn takes(weak)
    (taken, spawn dropsNode(node), spawn dropsNode(node))
}

test bothGoBeforeItIsTaken {
    let (a, b, c) = twoDrop()
    let taken = a.wait()
    b.wait()
    c.wait()
    assert(taken != none)
}

fn heldBefore(node: Ref[Node], weak: WeakRef[Node]): (Join[Ref[Node]?], Join[Unit]) {
    let taken = spawn takes(weak)
    (taken, spawn dropsNode(node))
}

fn dropsItsOwn(): (Join[Ref[Node]?], Join[Unit]) {
    let node = Ref(Node { n: 1 })
    let pair = heldBefore(node, WeakRef(node))
    dropsNode(node)
    pair
}

test theOtherGoesBeforeItIsTaken {
    let (a, b) = dropsItsOwn()
    let taken = a.wait()
    b.wait()
    assert(taken != none)
}

fn dropsFirst(): (Join[Unit], Join[Bool]) {
    let node = Ref(Node { n: 1 })
    let weak = WeakRef(node)
    let gone = spawn dropsNode(node)
    (gone, spawn finds(weak))
}

test theOnlyOneGoesAfterTheLook {
    let (a, b) = dropsFirst()
    a.wait()
    assert(not b.wait())
}

fn dropsAfterAWait(): Join[Bool] {
    let node = Ref(Node { n: 1 })
    let found = spawn finds(WeakRef(node))
    let other = spawn dropsNode(Ref(Node { n: 2 }))
    other.wait()
    found
}

test theOnlyOneGoesAfterTheWeakOne { assert(dropsAfterAWait().wait()) }

context Lazy = {
    shared: sync.Atomic[Int] = sync.Atomic(0)
    first: Int = Lazy.shared.load()
}

fn sets(): Int {
    Lazy.shared.store(1)
    Lazy.first
}

fn sees(): Int { Lazy.first }

test theOtherComputesTheValue {
    let (a, b) = (spawn sets(), spawn sees())
    let (x, _) = (a.wait(), b.wait())
    assert(x == 1)
}
";
    let dir = project("order-seen", tests);
    let (stdout, stderr, _) = tondo(&dir, &["test", "--schedules", "all"]);
    let all = tests.matches("\ntest ").count();
    assert_eq!(stdout.matches(": failed in order ").count(), all, "{stdout}{stderr}");
}

/// A block that ends waits for its tasks right after the last thing it did,
/// which comes before none of what they did for that: here another takes the
/// lock and reads before the task of the first adds. It was taken for granted
/// that it read later, and that three orders were all.
#[test]
fn what_a_block_did_does_not_come_after_the_tasks_it_waits_for() {
    let tests = "import std.sync

fn adds(x: sync.Atomic[Int]) { _ = x.add(1) }

fn first(x: sync.Atomic[Int], m: sync.Mutex[Int]): Int {
    spawn adds(x)
    m.get()
}

fn second(x: sync.Atomic[Int], m: sync.Mutex[Int]): Int {
    m.update((v) {
        v = 1
        x.load()
    })
}

test aBlockWaits {
    let (x, m) = (sync.Atomic(0), sync.Mutex(0))
    let (a, b) = (spawn first(x, m), spawn second(x, m))
    assert(a.wait() * 10 + b.wait() != 0)
}
";
    let dir = project("order-block-waits", tests);
    let (stdout, stderr, _) = tondo(&dir, &["test", "--schedules", "all"]);
    assert!(stdout.contains(": failed in order "), "{stdout}{stderr}");
}

/// What two tasks do in either order with the same end is one order: adding to
/// a counter, letting go of what another holds yet, and printing, which none of
/// them reads.
#[test]
fn what_comes_to_the_same_either_way_is_one_order() {
    let tests = "import std.console
import std.diagnostics

fn adds(counter: diagnostics.Counter) { counter.add(1) }

test bothAdd {
    let counter = diagnostics.counter(\"n\")
    let (one, two) = (spawn adds(counter), spawn adds(counter))
    one.wait()
    two.wait()
}

fn drops(_: Sender[Int]) {}

test noneIsTheLast {
    let (out, inbox) = channel[Int](1)
    let (one, two) = (spawn drops(out.copy()), spawn drops(out.copy()))
    one.wait()
    two.wait()
    assert(not inbox.isClosed())
    drops(out)
}

fn says(n: Int) { console.println(\"{n}\") }

test bothPrint {
    let one = spawn says(1)
    says(2)
    one.wait()
}
";
    let dir = project("order-same", tests);
    let (stdout, stderr, _) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(stdout.matches(": 1 order, all that differ").count(), 3, "{stdout}{stderr}");
}

/// A benchmark is a test, but none tries its orders: what it runs says nothing
/// of what its tasks share, which it would pay for.
#[test]
fn a_benchmark_pays_nothing_for_the_orders_of_tests() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let tests = "import std.testing

fn twice(act: fn(Int): Int, n: Int): Int { act(act(n)) }

test closures {
    let texts = [\"a\", \"b\"]
    testing.bench(\"closure\", () => twice((n) => n + texts.length(), 1))
}
";
    let dir = project("bench-orders", tests);
    let script = "#!/bin/sh\ngrep -c tondo_rt_goes \"$1\" >> \"$TOLD\"\nexec \"$@\"\n";
    std::fs::write(dir.join("told.sh"), script).unwrap();
    let told = |name: &str, args: &[&str]| {
        let file = dir.join(name);
        let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["test", "--exec", "sh told.sh"])
            .args(args)
            .env("TOLD", &file)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        std::fs::read_to_string(file).unwrap().lines().all(|line| line == "0")
    };
    assert!(!told("plain", &[]), "a build of tests tells what its tasks share");
    assert!(told("bench", &["--bench", "--bench-time", "0.01"]), "a build that measures tells nothing of it");
    let shown = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["asm", "--tests", "--all"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("closure") && !shown.contains("tondo_rt_goes"), "the code of a benchmark: {shown}");
}

/// The time that the machine takes is no part of an order: the same choices
/// give the same run however long its steps take, and a timer ends its wait
/// only where the order says that time passes. Here that is once the other task
/// ended; when a timer that was due fired by itself, it came in the middle.
#[test]
fn the_time_that_a_step_takes_ends_no_wait_of_an_order() {
    let tests = "import std.sync
import std.time

// Each of its steps takes the machine more than a millisecond.
fn works(cell: sync.Atomic[Int]): Int {
    var sum = 0
    for _ in 0..4 {
        for i in 0..1_000_000 { sum = (sum + i) % 1000 }
        _ = cell.add(1)
    }
    sum
}

test theWorkEndsFirst {
    let cell = sync.Atomic(0)
    let job = spawn works(cell)
    time.sleep(time.milliseconds(1))
    let done = cell.load()
    _ = job.wait()
    assert(done == 4)
}
";
    let dir = project("order-time-taken", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "at:0"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
}

/// Two tasks that ask for the same two places the other way around, one at a
/// time, could go on taking one and giving it back for ever, in step: a
/// `spawn` takes them all at once. There is an end to the orders of it, and of
/// each.
#[test]
fn tasks_that_nest_the_same_limits_the_other_way_around_end_in_every_order() {
    let tests = "import std.tasks

fn one(): Int { 1 }

fn within2(first: tasks.Limit, second: tasks.Limit): Int {
    within first { within second { (spawn one()).wait() } }
}

test bothEnd {
    let (a, b) = (tasks.limit(1), tasks.limit(1))
    let jobs = [spawn within2(a, b), spawn within2(b, a)]
    let ended = for job in jobs { job.wait() }
    assert(ended == [1, 1])
}
";
    let dir = project("order-limits", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all", "--timeout", "20"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains(", all that differ"), "{stdout}");
}

/// What a call does outside the program comes in one piece, with no other
/// task's inside, so a test that makes one is not said to have been tried in
/// every order, nor does its report say so.
#[test]
fn a_test_that_reaches_outside_is_not_said_to_be_tried_whole() {
    let tests = "import std.fs

fn reads(): Bool { fs.exists(\"none.txt\") }

test looksOutside {
    let jobs = [spawn reads(), spawn reads()]
    for job in jobs { assert(not job.wait()) }
}
";
    let dir = project("order-outside", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains(", not all of them: what comes inside a step that cannot be divided"), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["test", "--schedules", "all", "--test-format", "json"]);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    assert_eq!(report["tests"][0]["attempts"][0]["orders"]["complete"], false, "{report}");
}

/// A task that waits inside a call of C holds the thread it runs on, which goes
/// on with it once woken, without a choice of the order: a test of such tasks
/// ends in every order tried, and is not said to have been tried whole.
#[test]
fn tasks_that_wait_below_c_are_not_said_to_be_tried_whole() {
    let tests = "import std.ffi
import std.sync

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

context Meet = {
    a: sync.Barrier = sync.Barrier(2)
    b: sync.Barrier = sync.Barrier(2)
}

fn meets() { _ = Meet.a.wait() }

unsafe fn first(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    _ = Meet.a.wait()
    0
}

unsafe fn second(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    let job = spawn meets()
    _ = Meet.b.wait()
    job.wait()
    0
}

fn sorts(compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt) {
    unsafe {
        let values = ffi.allocate[Int](2)
        values.write(1)
        values.offset(1).write(2)
        qsort(values.cast[ffi.Void](), 2u64, 8u64, compare)
        ffi.free(values)
    }
}

fn other() { sorts(second) }

test twoWaitBelowC {
    let job = spawn other()
    sorts(first)
    _ = Meet.b.wait()
    job.wait()
}
";
    let dir = project("order-below-c", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains(", not all of them: what comes inside a step that cannot be divided"), "{stdout}");
}

/// A task woken below C goes on by itself, which takes no place among the tasks
/// that an order names: the order where one reads before another writes is the
/// one asked for with such a task between them too.
#[test]
fn a_task_that_goes_on_below_c_leaves_an_order_as_it_was_asked_for() {
    let tests = "import std.ffi
import std.sync

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

context S = {
    g: sync.Barrier = sync.Barrier(2)
    h: sync.Barrier = sync.Barrier(2)
    x: sync.Atomic[Int] = sync.Atomic(0)
    y: sync.Atomic[Int] = sync.Atomic(0)
    seen: sync.Atomic[Int] = sync.Atomic(0)
}

fn writes() {
    _ = S.g.wait()
    _ = S.h.wait()
    S.y.store(1)
    S.x.store(5)
}

fn reads() { S.seen.store(S.x.load()) }

unsafe fn below(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    _ = S.g.wait()
    _ = S.h.wait()
    0
}

fn sorts() {
    unsafe {
        let values = ffi.allocate[Int](2)
        values.write(1)
        values.offset(1).write(2)
        qsort(values.cast[ffi.Void](), 2u64, 8u64, below)
        ffi.free(values)
    }
}

test readsWhatIsWritten {
    let jobs = [spawn writes(), spawn reads(), spawn sorts()]
    for job in jobs { job.wait() }
    assert(S.seen.load() != 5)
}

test readsBefore {
    let jobs = [spawn writes(), spawn reads(), spawn sorts()]
    for job in jobs { job.wait() }
    assert(S.seen.load() != 0)
}
";
    let dir = project("order-goes-on-below-c", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--schedules", "all"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("0 passed; 2 failed"), "{stdout}{stderr}");
}

/// Only orders that turn around two steps that touch the same thing are
/// worth running: tasks that share nothing have one, and none of what comes
/// of the others goes missing, which `TONDO_ORDERS_EVERY` holds it to.
#[test]
fn every_order_that_differs_is_all_there_is_to_try() {
    let tests = "import std.fs
import std.io
import std.json
import std.messagepack
import std.sync

fn alone(own: sync.Atomic[Int]) {
    own.store(own.load() + 1)
    own.store(own.load() + 1)
}

test sharesNothing {
    let (a, b, c) = (sync.Atomic(0), sync.Atomic(0), sync.Atomic(0))
    let jobs = [spawn alone(a), spawn alone(b), spawn alone(c)]
    for job in jobs {
        job.wait()
    }
}

type Order = { id: Int, name: String }

fn decodes(id: Int): Int {
    (json.decode[Order](\"{{\\\"id\\\": {id}, \\\"name\\\": \\\"x\\\"}}\") ?? Order { id: 0, name: \"\" }).id
}

fn echoes(id: Int): Int {
    let text = json.encode(Order { id, name: \"x\" }) ?? \"\"
    (json.decode[Order](text) ?? Order { id: 0, name: \"\" }).id
}

fn packs(id: Int): Int {
    messagepack.encode(Order { id, name: \"x\" }).length()
}

fn streams(id: Int): Int {
    let buffer = io.Buffer()
    let writer = messagepack.writerTo(buffer.writer())
    writer.int(id)
    _ = writer.flush()
    buffer.bytes().length()
}

fn locks(id: Int): Int {
    let cell = sync.Mutex(id)
    cell.update((n) { n += 1 })
    cell.get()
}

fn collects(id: Int): Int {
    let (map, queue) = (sync.Map[Int, Int](), sync.Queue[Int]())
    let (stack, slots) = (sync.Stack[Int](), sync.Array([0]))
    _ = map.insert(id, id)
    queue.push(id)
    stack.push(id)
    _ = slots.set(0, id)
    map.length() + (queue.popFront() ?? 0) + (stack.pop() ?? 0)
}

fn meets(id: Int): Int {
    let (places, barrier) = (sync.Semaphore(1), sync.Barrier(1))
    places.acquire().release()
    _ = barrier.wait()
    id + 1
}

fn passes(id: Int): Int {
    let (out, input) = channel[Int](1)
    out.send(id + 1)
    input.receive() ?? 0
}

fn next(id: Int): Int {
    id + 1
}

fn starts(id: Int): Int {
    let inner = spawn next(id)
    inner.wait()
}

fn repeated(work: fn(Int): Int, id: Int): Int {
    var sum = 0
    for _ in 0..100 {
        sum += work(id)
    }
    sum
}

// Each task with objects of its own, and as many as it takes for the memory
// of one task's to serve another's: they have the same addresses.
fn apart(work: fn(Int): Int) {
    let jobs = for id in 1..6 { spawn repeated(work, id) }
    for job in jobs {
        assert(job.wait() > 0)
    }
}

test ownReaders { apart(decodes) }

test ownWriters { apart(echoes) }

test ownPacks { apart(packs) }

test ownStreams { apart(streams) }

test ownLocks { apart(locks) }

test ownCollections { apart(collects) }

test ownPlaces { apart(meets) }

test ownChannels { apart(passes) }

test ownTasks { apart(starts) }

fn sends(out: Sender[Int], value: Int) {
    out.send(value)
}

test whoComesFirst {
    let (out, input) = channel[Int](2)
    let first = spawn sends(out.copy(), 1)
    let second = spawn sends(out.copy(), 2)
    first.wait()
    second.wait()
    assert(input.receive() == some(1))
}

fn doubles(cell: sync.Atomic[Int]) {
    cell.store(cell.load() * 2)
}

fn sets(cell: sync.Atomic[Int], value: Int) {
    cell.store(value)
}

fn upTo(cell: sync.Atomic[Int], lock: sync.Mutex[Int], value: Int) {
    lock.update((seen) { seen = seen * 10 + value })
    cell.store(value)
}

test seenThroughAFile {
    let cell = sync.Atomic(1)
    let lock = sync.Mutex(0)
    let jobs = [spawn doubles(cell), spawn sets(cell, 5), spawn upTo(cell, lock, 3)]
    for job in jobs {
        job.wait()
    }
    let seen = lock.update((value) { value })
    _ = fs.appendText(\"seen.txt\", \"{seen} {cell.load()}\\n\")
}

fn writes(path: String) {
    _ = fs.writeText(path, \"written\")
}

fn reads(path: String, out: Sender[Bool]) {
    out.send(fs.exists(path))
}

test aFileIsShared {
    let (out, input) = channel[Bool](1)
    let writer = spawn writes(\"shared.txt\")
    let reader = spawn reads(\"shared.txt\", out)
    writer.wait()
    reader.wait()
    _ = fs.remove(\"shared.txt\")
    assert(input.receive() == some(true))
}

test jsonWriterIsShared {
    let buffer = io.Buffer()
    let writer = json.writerTo(buffer.writer())
    writer.beginArray()
    let one = spawn writer.string(\"a\")
    let other = spawn writer.string(\"b\")
    one.wait()
    other.wait()
    writer.endArray()
    writer.flush()?
    assert(buffer.text()? == \"[\\\"a\\\",\\\"b\\\"]\")
}

test messagePackWriterIsShared {
    let buffer = io.Buffer()
    let writer = messagepack.writerTo(buffer.writer())
    writer.beginArray(2)
    let one = spawn writer.string(\"a\")
    let other = spawn writer.string(\"b\")
    one.wait()
    other.wait()
    writer.flush()?
    assert(buffer.bytes() == [146, 161, 97, 161, 98])
}

test readerIsShared {
    let reader = json.reader(\"[true, false]\")
    _ = reader.next()?
    let one = spawn reader.next()
    let other = spawn reader.next()
    let first = one.wait()?
    _ = other.wait()?
    assert(first == json.Event.Bool(true))
}
";
    let dir = project("every-order-that-differs", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "sharesNothing", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("sharesNothing: 1 order, all that differ"), "{stdout}");
    // Nor do tasks whose objects have the same address, one after another.
    let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", "own", "--schedules", "all:20"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(stdout.matches(": 1 order, all that differ").count(), 9, "{stdout}");
    // What the channel takes first, and a file, are what tasks share too.
    let shared =
        ["whoComesFirst", "aFileIsShared", "jsonWriterIsShared", "messagePackWriterIsShared", "readerIsShared"];
    for test in shared {
        let (stdout, stderr, status) = tondo(&dir, &["test", "--filter", test, "--schedules", "all"]);
        assert_eq!(status, 1, "{test}: {stdout}{stderr}");
    }
    let outcomes = |every: bool| {
        let seen = dir.join("seen.txt");
        let _ = std::fs::remove_file(&seen);
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["test", "--filter", "seenThroughAFile", "--schedules", "all:3000"]).current_dir(&dir);
        if every {
            command.env("TONDO_ORDERS_EVERY", "1");
        }
        let run = command.output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stdout));
        let text = std::fs::read_to_string(&seen).unwrap();
        text.lines().map(String::from).collect::<std::collections::BTreeSet<_>>()
    };
    let reduced = outcomes(false);
    assert!(outcomes(true).is_subset(&reduced), "{reduced:?}");
    assert!(reduced.len() > 2, "{reduced:?}");
}

/// What comes of `--schedules all` is in the report, for what reads it, and
/// the debugger's adapter takes the order it names.
#[test]
fn the_report_names_the_order_a_test_failed_in() {
    let tests = "import std.sync

fn raced(flag: sync.Atomic[Int]) {
    if flag.load() == 0 {
        flag.store(1)
    }
}

test loses {
    let flag = sync.Atomic(0)
    let job = spawn raced(flag)
    flag.store(2)
    job.wait()
    assert(flag.load() == 2)
}

test holds {
    assert(1 == 1)
}
";
    let dir = project("every-order-report", tests);
    let orders = |test: &str| {
        let args = ["test", "--filter", test, "--schedules", "all", "--test-format", "json"];
        let (stdout, _, _) = tondo(&dir, &args);
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
        let attempts = report["tests"].as_array().unwrap().iter().find_map(|test| test["attempts"].as_array());
        attempts.unwrap()[0]["orders"].clone()
    };
    let holds = orders("holds");
    assert_eq!((&holds["complete"], &holds["failed_at"]), (&serde_json::json!(true), &serde_json::Value::Null));
    let loses = orders("loses");
    let at = loses["failed_at"].as_str().unwrap_or_else(|| panic!("{loses}"));
    assert!(at.starts_with("at:"), "{loses}");
    let (stdout, _, status) = tondo(&dir, &["test", "--filter", "loses", "--schedules", at]);
    assert_eq!(status, 1, "{stdout}");
}

/// A test that checks a model is one `--models` runs, and what the model came
/// to is in the report: a machine's events no state takes, the steps of a
/// model the code never took in any order, and the order in which the code
/// did what its model cannot.
#[test]
fn models_are_checked_and_reported() {
    let tests = "import std.model\nimport std.sync\n\ntype Lock = {\n    holder: Int?\n}\n\nfn steps(lock: Lock): Array[model.Step[Lock]] {\n    match lock.holder {\n        none => [model.Step { name: \"take\", state: Lock { holder: some(1) } }]\n        some(_) => [model.Step { name: \"give\", state: Lock { holder: none } }]\n    }\n}\n\nfn worker(lock: sync.Mutex[Int]) {\n    lock.update((value) {\n        model.mark(\"take\")\n        value += 1\n        model.mark(\"give\")\n    })\n}\n\n// Gives the lock up before it says so: another may take it in between.\nfn careless(lock: sync.Mutex[Int]) {\n    lock.update((value) {\n        model.mark(\"take\")\n        value += 1\n    })\n    model.mark(\"give\")\n}\n\nfn both(work: fn(sync.Mutex[Int])) {\n    let lock = sync.Mutex(0)\n    let a = spawn work(lock)\n    let b = spawn work(lock)\n    a.wait()\n    b.wait()\n}\n\ntest followsItsModel {\n    model.expect(model.follows(Lock { holder: none }, steps, () { both(worker) }))\n}\n\ntest strayFromItsModel {\n    model.expect(model.follows(Lock { holder: none }, steps, () { both(careless) }))\n}\n\nfn adds(count: sync.Atomic[Int]) {\n    let seen = count.load()\n    count.store(seen + 1)\n    model.mark(\"add\")\n}\n\ntest watchesTheCount {\n    let count = sync.Atomic(0)\n    let run = () {\n        let a = spawn adds(count)\n        let b = spawn adds(count)\n        a.wait()\n        b.wait()\n    }\n    model.expect(model.watch(() { count.load() }, [model.eventually((n: Int) { n == 2 }, name: \"both add\")], run))\n}\n\nfn timed(lock: Lock): Array[model.Step[Lock]] {\n    var next = steps(lock)\n    next.push(model.Step { name: \"timeout\", state: Lock { holder: none } })\n    next\n}\n\ntest neverTimesOut {\n    model.expect(model.follows(Lock { holder: none }, timed, () { both(worker) }))\n}\n\nenum Event {\n    Open\n    Close\n    Jam\n}\n\nfn apply(open: Bool, event: Event): Bool ! String {\n    match event {\n        Event.Open if open => fail \"already open\"\n        Event.Open => true\n        Event.Close => false\n        Event.Jam => fail \"it cannot jam\"\n    }\n}\n\ntest aDoor {\n    model.expect(model.machine(false, apply))\n}\n\nfn door(): model.Checked ! model.Violation {\n    model.machine(false, apply)\n}\n\n// Through a function of its own, as a test often does.\ntest aDoorAgain {\n    model.expect(door())\n}\n";
    let dir = project("models", tests);
    // All of them hold but `watchesTheCount` and `strayFromItsModel`, which
    // fail in some orders of their tasks: a plain run tries orders by itself,
    // within its budget, and may find one; `--schedules all` below does.
    let (stdout, stderr, _) = tondo(&dir, &["test", "--models"]);
    let failed = stdout.lines().filter(|line| {
        line.ends_with("... FAILED") && !line.contains("watchesTheCount") && !line.contains("strayFromItsModel")
    });
    assert_eq!(failed.count(), 0, "{stdout}{stderr}");
    for test in ["followsItsModel", "strayFromItsModel", "watchesTheCount", "neverTimesOut", "aDoor", "aDoorAgain"] {
        assert!(stdout.contains(test), "{test}: {stdout}");
    }
    assert!(stdout.contains("model: no state took `Jam`"), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["test", "--exact", "app::unit::app::neverTimesOut", "--schedules", "all"]);
    assert!(stdout.contains("model: the code never took `timeout`"), "{stdout}");
    let (stdout, _, status) =
        tondo(&dir, &["test", "--exact", "app::unit::app::followsItsModel", "--schedules", "all"]);
    assert_eq!(status, 0, "{stdout}");
    let (stdout, _, status) =
        tondo(&dir, &["test", "--exact", "app::unit::app::strayFromItsModel", "--schedules", "all"]);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("the code took `take` where the model cannot"), "{stdout}");
    let (stdout, _, status) =
        tondo(&dir, &["test", "--exact", "app::unit::app::watchesTheCount", "--schedules", "all"]);
    assert_eq!(status, 1, "{stdout}");
    assert!(stdout.contains("`both add` does not hold of this run"), "{stdout}");
    // The report says it as data.
    let (stdout, _, _) = tondo(&dir, &["test", "--exact", "app::unit::app::aDoor", "--test-format", "json"]);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    let test = report["tests"].as_array().unwrap().iter().find(|test| test["model"] == true).unwrap();
    assert_eq!(test["attempts"][0]["models"][0]["never"], serde_json::json!(["Jam"]), "{test}");
    assert_eq!(test["attempts"][0]["models"][0]["kind"], "machine", "{test}");
    // What broke names the property, for a tool to tell them apart.
    let (stdout, _, _) = tondo(
        &dir,
        &["test", "--exact", "app::unit::app::watchesTheCount", "--schedules", "all", "--test-format", "json"],
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    let broken = &report["tests"][0]["attempts"][0]["models"][0]["broken"];
    assert_eq!(broken["property"], "both add", "{report}");
    // A project with no models says how to write one.
    let none = project("no-models", "test plain {\n    assert(1 == 1)\n}\n");
    let (stdout, stderr, status) = tondo(&none, &["test", "--models"]);
    assert_ne!(status, 0);
    assert!(format!("{stdout}{stderr}").contains("checks no models"), "{stdout}{stderr}");
}

/// `tondo model` writes the test of a state machine of the program, with a
/// start state built from its type, runs it, and runs it again as the program
/// leaves it; a function of another shape says what a state machine is.
#[test]
fn a_state_machine_is_checked_with_no_model_to_write() {
    let dir = project("machine", "");
    let program = "pub enum Event {\n    Insert\n    Turn\n    Kick(Bool)\n}\n\npub type Gate = {\n    paid: Bool\n    turns: Int\n}\n\n\
pub fn apply(gate: Gate, event: Event): Gate ! String {\n    match event {\n        Event.Insert => gate with { paid: true }\n        \
Event.Turn if gate.paid => gate with { paid: false, turns: (gate.turns + 1) % 3 }\n        Event.Turn => fail \"not paid\"\n        \
Event.Kick(hard) => if hard and gate.turns == 2 { panic(\"broken\") } else { gate }\n    }\n}\n\npub fn twice(n: Int): Int {\n    n * 2\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    std::fs::remove_file(dir.join("src/main_test.to")).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["model", "apply"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    assert!(stdout.contains("wrote `test applyIsAStateMachine`"), "{stdout}");
    assert!(stdout.contains("`Kick(true)` panics: broken"), "{stdout}");
    let written = std::fs::read_to_string(dir.join("src/main_test.to")).unwrap();
    assert!(written.contains("let start = Gate { paid: false, turns: 0 }"), "{written}");
    // The program fixes it; the test runs as it is, now with a property.
    let fixed = written.replace(
        "model.machine(start, apply)",
        "model.machine(start, apply, events: (_) { [Event.Insert, Event.Turn] })",
    );
    std::fs::write(dir.join("src/main_test.to"), &fixed).unwrap();
    let (stdout, _, status) = tondo(&dir, &["model", "apply", "--json"]);
    assert_eq!(status, 0, "{stdout}");
    let said: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    assert_eq!(said["written"], false, "{said}");
    assert_eq!(said["models"][0]["states"], 6, "{said}");
    let (_, stderr, status) = tondo(&dir, &["model", "twice"]);
    assert_ne!(status, 0);
    assert!(stderr.contains("`twice` is not a state machine"), "{stderr}");
}

/// The models of the runtime's protocols in `testing/models`, in `std.model`:
/// each goes through as many states as TLC does with its `.tla` beside it, and
/// finds the bug its test puts back. Each test has ten minutes, not the
/// default one: the largest go through about a hundred thousand states, which
/// a debug `tondo` under an emulator, beside the other tests, does not explore
/// in a minute.
///
/// All of them run here without the check of lifetimes, which makes the end
/// of a region calls to the system: the models end some 25 million, and with
/// it took 160 s of the system's time where they take 4, which on CI's
/// runners put this binary past the half an hour it had. One of them runs with it
/// below, and all of them do in the Nightly, which
/// `the_nightly_checks_the_lifetimes_of_every_model` holds.
#[test]
fn the_models_of_the_runtime_hold() {
    let stdout = models("models-unchecked", &[], false);
    assert!(stdout.contains("lockAsTlcDoes ... ok"), "{stdout}");
}

/// One of the largest models with the memory of each region that ends made
/// unreadable: it goes through the explorer of `std.model`, as all do.
#[test]
fn a_model_of_the_runtime_holds_with_its_lifetimes_checked() {
    let stdout = models("models-checked", &["--exact", "models::integration::lock::lockAsTlcDoes"], true);
    assert!(stdout.contains("lockAsTlcDoes ... ok"), "{stdout}");
}

/// Runs the models of `testing/models` that `args` choose, with the check of
/// lifetimes or without, and gives the report. The programs that ran them say
/// which it was, by their own environment: a check lost on its way to them
/// would leave every test as green as before.
fn models(name: &str, args: &[&str], lifetimes: bool) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/models");
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let ran = scratch.join("ran");
    let wrapper = scratch.join("wrapper");
    let script =
        format!("#!/bin/sh\necho \"${{TONDO_CHECK_LIFETIMES:-unchecked}}\" >> '{}'\nexec \"$@\"\n", ran.display());
    common::script(&wrapper, &script);
    let args = [&["test", "--models", "--timeout", "600", "--exec", wrapper.to_str().unwrap()], args].concat();
    let (stdout, stderr, status) = if lifetimes {
        tondo(&dir, &args)
    } else {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        said(command.args(&args).current_dir(&dir).env_remove("TONDO_CHECK_LIFETIMES"))
    };
    assert_eq!(status, 0, "{stdout}{stderr}");
    let ran = std::fs::read_to_string(&ran).unwrap();
    let expected = if lifetimes { "1" } else { "unchecked" };
    assert!(ran.lines().all(|line| line == expected), "TONDO_CHECK_LIFETIMES was not {expected}: {ran}");
    stdout
}

/// The Nightly runs every model with the memory of each region that ends made
/// unreadable, in its job `heap`, and so does that job's twin on one's own
/// machine, `local.sh heap`: the workspace's tests run one so, and nothing
/// else would tell that the step is gone, or that it chooses fewer.
#[test]
fn the_nightly_checks_the_lifetimes_of_every_model() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
    let nightly = read(".github/workflows/nightly.yml");
    let job = nightly.split_once("\n  heap:\n").expect("the Nightly's job `heap`").1;
    // Up to the next job, whose name is indented as this one's.
    let job: Vec<&str> = job
        .lines()
        .take_while(|line| !line.starts_with("  ") || line.starts_with("   ") || line.starts_with("  #"))
        .collect();
    let job = job.join("\n");
    let step = [
        "if: ${{ !cancelled() }}",
        "working-directory: testing/models",
        "run: ../../target/debug/tondo test --models --timeout 600",
        "TONDO_CHECK_LIFETIMES: 1",
    ];
    let whole = |found: &str| step.iter().all(|part| found.lines().any(|line| line.trim() == *part));
    assert!(job.split("\n      - ").any(whole), "no step of the job `heap` has each of {step:#?}:\n{job}");
    let local = read(".github/scripts/local.sh");
    let command = "TONDO_CHECK_LIFETIMES=1 \"$CARGO_TARGET_DIR/debug/tondo\" test --models --timeout 600)";
    let runs = |line: &str| !line.trim_start().starts_with('#') && line.contains(command);
    assert!(local.lines().any(runs), "`local.sh heap` does not run `{command}`");
}

/// The fuzz tests of the standard library's parsers in `testing/fuzz`, with
/// their seeds and the inputs that failed before; the Nightly searches.
#[test]
fn the_parsers_of_the_standard_library_take_their_seeds() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fuzz");
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("xmlReadsBackWhatItWrites ... ok"), "{stdout}");
}

/// The random programs of `testing/programs` are the same for a seed, and one
/// that fails is made small; the Nightly runs them.
#[test]
fn the_random_programs_hold_to_their_seed() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/programs");
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("aSeedGivesTheSameProgram ... ok"), "{stdout}");
}

/// A model that holds with nothing to say says so: a property whose start
/// held in no state, and a model that never leaves its start.
#[test]
fn a_model_that_says_nothing_is_told() {
    let tests = "import std.model\n\nfn steps(n: Int): Array[model.Step[Int]] {\n    if n < 3 { [model.step(\"add\", n + 1)] } else { [] }\n}\n\ntest idle {\n    let never = model.leadsTo((n: Int) { n > 10 }, (n: Int) { n == 0 }, name: \"past ten comes back\")\n    let fine = model.leadsTo((n: Int) { n == 1 }, (n: Int) { n == 3 }, name: \"one goes to three\")\n    let checked = model.expect(model.check(0, steps, holds: [never, fine]))\n    assert(checked.vacuous == [\"past ten comes back\"])\n}\n\ntest stuck {\n    model.expect(model.check(0, (_: Int): Array[model.Step[Int]] { [] }))\n}\n";
    let dir = project("models-nothing", tests);
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("model: `past ten comes back` says nothing"), "{stdout}");
    assert!(!stdout.contains("`one goes to three` says nothing"), "{stdout}");
    assert!(stdout.contains("model: it never leaves its start state"), "{stdout}");
}

/// A test starts tasks as well when a trait's method does it for the test, by an
/// `impl` or as the trait's own, or an iterator, or the text of a value or of what
/// it holds, or a function it has as a value, of a constant or a default too, or
/// what its suite set up, or a context's initial value: each loses an update in
/// some order, which a plain run finds. Those that start none are not said to.
#[test]
fn a_plain_run_tries_the_orders_of_tasks_that_a_method_starts() {
    let code = "import std.sync

pub type Count = { cell: sync.Mutex[Int] }

pub fn record(cell: sync.Mutex[Int]) {
    let now = cell.get()
    // tondo: allow W1016: the bug these tests find
    cell.set(now + 1)
}

pub fn twice(count: Count) {
    let other = spawn record(count.cell)
    record(count.cell)
    other.wait()
}

pub trait Runs {
    fn count(self): Count

    fn byItself(self) { twice(self.count()) }

    fn byImpl(self)
}

impl Runs for Count {
    fn count(self): Count { self }

    fn byImpl(self) { twice(self) }
}

impl Display for Count {
    fn display(self): String {
        twice(self)
        \"counted\"
    }
}

pub type Turns = { count: Count, left: Int }

impl Iterator[Int] for Turns {
    fn next(mut self): Int? {
        if self.left == 0 { return none }
        self.left -= 1
        twice(self.count)
        self.left
    }
}

pub type Holds = { inner: Count }

pub type Box[T] = { item: T }

impl Display for Box[Int] {
    fn display(self): String { \"number\" }
}

pub fn shows[T: Display](item: T): String { \"{Box { item }}\" }

pub const Act: fn(Count) = twice

pub const Acts: Array[fn(Count)] = [twice]

pub type Doer = { act: fn(Count) = twice }

pub fn byDefault(count: Count, act: fn(Count) = twice) { act(count) }

pub context Shared = { count: Count = Count { cell: sync.Mutex(0) } }

pub fn startsShared(): Int {
    twice(Shared.count)
    1
}

pub context Computed = { one: Int = startsShared() }

pub context Acting = { act: fn(Count) = twice }

fn main() {}
";
    let tests = "import std.sync

fn made(): Count { Count { cell: sync.Mutex(0) } }

fn given(count: Count, act: fn(Count)) { act(count) }

test ownBody {
    let count = made()
    count.byItself()
    assert(count.cell.get() == 2)
}

test implBody {
    let count = made()
    count.byImpl()
    assert(count.cell.get() == 2)
}

test iterator {
    let count = made()
    for _ in (Turns { count, left: 1 }) {}
    assert(count.cell.get() == 2)
}

test shown {
    let count = made()
    _ = \"{count}\"
    assert(count.cell.get() == 2)
}

test functionValue {
    let count = made()
    given(count, twice)
    assert(count.cell.get() == 2)
}

test shownInArray {
    let count = made()
    _ = \"{[count]}\"
    assert(count.cell.get() == 2)
}

test shownInRecord {
    let count = made()
    _ = \"{Holds { inner: count }}\"
    assert(count.cell.get() == 2)
}

test shownInBox {
    let count = made()
    _ = \"{Box { item: count }}\"
    assert(count.cell.get() == 2)
}

test shownInGenericBox {
    let count = made()
    _ = shows(count)
    assert(count.cell.get() == 2)
}

test shownInUnion {
    let count = made()
    let either: Count | Int = count
    _ = \"{either}\"
    assert(count.cell.get() == 2)
}

test joined {
    let count = made()
    _ = [count].join(\",\")
    assert(count.cell.get() == 2)
}

test constant {
    let count = made()
    Act(count)
    assert(count.cell.get() == 2)
}

test constantArray {
    let count = made()
    for act in Acts { act(count) }
    assert(count.cell.get() == 2)
}

test parameterDefault {
    let count = made()
    byDefault(count)
    assert(count.cell.get() == 2)
}

test fieldDefault {
    let count = made()
    let doer = Doer {}
    doer.act(count)
    assert(count.cell.get() == 2)
}

test contextComputed {
    assert(Computed.one == 1)
    assert(Shared.count.cell.get() == 2)
}

test contextFunction {
    let count = made()
    Acting.act(count)
    assert(count.cell.get() == 2)
}

suite setUp {
    let count = made()
    let act = () => twice(count)
    test setUpClosure {
        act()
        assert(count.cell.get() == 2)
    }
}

suite started {
    let count = made()
    twice(count)
    test setUpStarts { assert(count.cell.get() == 2) }
}

suite quiet {
    let count = made()
    test startsNone {
        assert(count.cell.get() == 0)
        assert(\"{Box { item: 1 }}\" == \"number\")
    }
    test startsOne {
        twice(count)
        assert(count.cell.get() == 2)
    }
}
";
    let dir = project("orders-of-methods", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    let all: Vec<&str> =
        tests.lines().filter_map(|line| line.trim().strip_prefix("test ")?.split(' ').next()).collect();
    let (list, stderr, _) = tondo(&dir, &["test", "--list", "--json"]);
    let list: serde_json::Value = serde_json::from_str(&list).unwrap_or_else(|_| panic!("{list}{stderr}"));
    let listed = |name: &str| {
        let tests = list["tests"].as_array().unwrap();
        tests.iter().find(|test| test["id"].as_str().unwrap().ends_with(&format!("::{name}"))).unwrap()["tasks"].clone()
    };
    for name in all {
        // In another order, or already in the one the machine gave.
        let found = [format!("::{name}: failed in order"), format!("::{name} ... FAILED")];
        let found = found.iter().any(|said| stdout.contains(said));
        assert_eq!((found, &listed(name)), (name != "startsNone", &(name != "startsNone").into()), "{name}: {stdout}");
    }
}

/// A plain run tries by itself the orders of a test that starts tasks and
/// stays in the program, and fails it in the order that loses an update;
/// one that reaches files runs once, and says so; `--schedules 1` runs each
/// once.
#[test]
fn a_plain_run_tries_the_orders_of_tasks() {
    let code = "import std.fs\nimport std.sync\n\npub fn record(count: sync.Mutex[Int]) {\n    let now = count.get()\n    // tondo: allow W1016: the bug this test finds\n    count.set(now + 1)\n}\n\npub fn writes(count: sync.Mutex[Int], file: String) {\n    count.update((value) { value += 1 })\n    _ = fs.writeText(file, \"x\")\n}\n\nfn main() {}\n";
    let tests = "import std.sync\n\ntest countsBoth {\n    let count = sync.Mutex(0)\n    let a = spawn record(count)\n    let b = spawn record(count)\n    a.wait()\n    b.wait()\n    assert(count.get() == 2)\n}\n\ntest writesFiles {\n    let count = sync.Mutex(0)\n    let a = spawn writes(count, \"a.txt\")\n    let b = spawn writes(count, \"b.txt\")\n    a.wait()\n    b.wait()\n    assert(count.get() == 2)\n}\n";
    let dir = project("every-order-by-itself", tests);
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["test"]);
    assert_eq!(status, 1, "{stdout}{stderr}");
    // In another order, or already in the one the machine gave.
    let explored = stdout.contains("countsBoth: failed in order");
    assert!(explored || stdout.contains("countsBoth ... FAILED"), "{stdout}");
    assert!(!explored || stdout.contains("--schedules at:"), "{stdout}");
    assert!(stdout.contains("1 test that starts tasks and reached outside the program ran in one order"), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["test", "--test-format", "json"]);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("{stdout}"));
    let test = |name: &str| report["tests"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap().clone();
    assert_eq!(test("writesFiles")["attempts"][0]["outside"], true, "{report}");
    assert_eq!(test("countsBoth")["attempts"][0]["outside"], false, "{report}");
    let counted = test("countsBoth");
    assert_eq!(counted["status"], "failed-panic", "{report}");
    let orders = &counted["attempts"][0]["orders"];
    assert!(orders.is_null() || orders["failed_at"].as_str().unwrap().starts_with("at:"), "{report}");
    // One order each, when asked.
    let (stdout, _, _) = tondo(&dir, &["test", "--schedules", "1"]);
    assert!(!stdout.contains("failed in order") && !stdout.contains("ran in one order"), "{stdout}");
}

/// `--exec` runs the tests' executable under a command, which gets the
/// executable and its arguments after its own words, and the tests run as
/// without it; `--list` runs nothing to put under one.
#[test]
fn runs_the_tests_under_a_command() {
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR")).join("exec-wrapper");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let marker = scratch.join("ran");
    let wrapper = scratch.join("wrap.sh");
    common::script(&wrapper, &format!("#!/bin/sh\necho \"$1 $2\" >> {}\nshift\nexec \"$@\"\n", marker.display()));
    let command = format!("{} given", wrapper.display());
    let (stdout, stderr, status) =
        tondo(&sample(), &["test", "--exec", &command, "--exact", "sample::unit::sample::logsAndTags"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert!(stdout.contains("logsAndTags ... ok"), "{stdout}");
    let ran = std::fs::read_to_string(&marker).unwrap();
    assert!(ran.lines().all(|line| line.starts_with("given /")), "{ran}");
    let (_, stderr, status) = tondo(&sample(), &["test", "--list", "--exec", &command]);
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("--exec"), "{stderr}");
}

/// The tests that a process runs are of its own build until it ends, however
/// many others of the project are made meanwhile: a test that panics has the
/// next one start a new worker, from the executable that built them.
#[test]
fn a_run_keeps_its_build_while_others_are_made() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-build-kept");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"kept\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    // No build of an earlier run of this is one of these.
    let id = format!("{} {:?}", std::process::id(), std::time::SystemTime::now());
    let edit = |round: u32| {
        let tests = format!(
            "import std.console\nimport std.fs\nimport std.testing\nimport std.time\n\n// {round} of {id}\ntest first {{\n    \
             if fs.exists(\"waits\") {{\n        console.println(\"waits\")\n        for not fs.exists(\"go\") {{\n            \
             time.sleep(time.milliseconds(5))\n        }}\n        testing.failNow(\"over\")\n    }}\n}}\n\ntest second {{}}\n"
        );
        std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    };
    let run = || {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["test", "--timeout", "600", "--exec", "./begins"]).current_dir(&dir);
        common::Started::new(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())
    };
    common::script(&dir.join("begins"), "#!/bin/sh\necho >> began\nexec \"$@\"\n");
    std::fs::write(dir.join("waits"), "").unwrap();
    edit(1);
    let waits = run();
    common::until("the first run's test", || dir.join("began").exists().then_some(()));
    std::fs::remove_file(dir.join("began")).unwrap();
    // The one before the last is what a build lets go of.
    for round in [2, 3] {
        edit(round);
        let other = run();
        common::until("another run's test", || dir.join("began").exists().then_some(()));
        std::fs::remove_file(dir.join("began")).unwrap();
        drop(other);
    }
    std::fs::write(dir.join("go"), "").unwrap();
    let ran = common::ended(waits.take(), "the first run");
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(said.contains("kept::unit::kept::second ... ok"), "{said}{}", String::from_utf8_lossy(&ran.stderr));
}

/// A program of tests that stands still where no test runs, before its first
/// or once the last ended, ends too, and says where it was: `--timeout` bounds
/// each test, and thirty times that what is outside them. Recorded, each test has
/// a process of its own, and one that stands so is its own test's.
#[test]
fn a_program_that_stands_outside_its_tests_ends() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-stands");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"stands\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("src/main_test.to"), "suite both {\n    test first {}\n\n    test second {}\n}\n").unwrap();
    // It begins once: the worker that takes its place runs what is left.
    common::script(&dir.join("before"), "#!/bin/sh\n[ -e stood ] || { : > stood; exec sleep 900; }\nexec \"$@\"\n");
    common::script(&dir.join("after"), "#!/bin/sh\n\"$@\"\nexec sleep 900\n");
    let run = |wrapper: &str, more: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["test", "--exec", wrapper, "--timeout", "1"]).args(more).current_dir(&dir);
        let child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let ran = common::ended(child, wrapper);
        (String::from_utf8_lossy(&ran.stdout).into_owned(), ran.status.code())
    };
    // Time is what is under test: each waits for thirty times its timeout.
    let (before, after, recorded) = std::thread::scope(|scope| {
        let before = scope.spawn(|| run("./before", &[]));
        let recorded = scope.spawn(|| run("./after", &["--record", "recordings"]));
        (before.join().unwrap(), run("./after", &[]), recorded.join().unwrap())
    });
    let (said, status) = before;
    assert!(said.contains("test stands::unit::stands::both::first ... TIMEOUT"), "{said}");
    assert!(said.contains("test stands::unit::stands::both::second ... ok"), "{said}");
    assert!(said.contains("the test process stood still for 30 s before it began this test"), "{said}");
    assert_eq!(status, Some(1), "{said}");
    let (said, status) = after;
    assert!(said.contains("test stands::unit::stands::both::first ... ok"), "{said}");
    assert!(said.contains("test stands::unit::stands::both::second ... TIMEOUT"), "{said}");
    assert!(said.contains("the test process stood still for 30 s once this test had ended"), "{said}");
    assert_eq!(status, Some(1), "{said}");
    let (said, status) = recorded;
    assert_eq!(said.matches("the test process stood still for 30 s once this test had ended").count(), 2, "{said}");
    assert!(!said.contains("before it began"), "{said}");
    assert_eq!(status, Some(1), "{said}");
}
