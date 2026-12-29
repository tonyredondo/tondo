# Testing

[The chapter on testing](../language/16-testing.md) is about writing tests:
`test`, `assert`, suites, snapshots, virtual time, benchmarks, fuzz tests
and models. This one is about the command that runs them: how it chooses,
what it prints, and what it does that a test runner usually does not. The
runs shown are of the [examples](../../examples/README.md), with what they
printed.

- [A run](#a-run)
- [A failure](#a-failure)
- [Choosing what runs](#choosing-what-runs)
- [Tests that start tasks](#tests-that-start-tasks)
- [Models](#models)
- [Coverage](#coverage)
- [Benchmarks](#benchmarks)
- [Fuzzing](#fuzzing)
- [Reports, for people and for CI](#reports-for-people-and-for-ci)
- [Finding the commit](#finding-the-commit)
- [Recording a run](#recording-a-run)

## A run

```text
$ tondo test examples/kvstore
test kvstore::integration::server::answersOverTcp ... ok
test kvstore::integration::server::connectionsShareTheStore ... ok
test kvstore::integration::server::noIncrementIsLost ... ok
test kvstore::unit::protocol::anyLineIsACommandOrAnError ... ok
test kvstore::unit::protocol::readsEachCommand ... ok
test kvstore::unit::protocol::repliesAreOneLineEach ... ok
test kvstore::unit::protocol::saysWhatIsWrongWithALine ... ok
test kvstore::unit::store::aThousandCommandsAreApplied ... ok
test kvstore::unit::store::counts ... ok
test kvstore::unit::store::deletes ... ok
test kvstore::unit::store::listsKeysInTheOrderTheyCame ... ok
test kvstore::unit::store::setsAndGets ... ok
test kvstore::unit::store::theCountOfNumbersIsAlwaysRight ... ok
ok. 13 passed; 0 failed; 0 skipped; 0 blocked; 0.05s
note: 3 tests that start tasks and reached outside the program ran in one order: `--schedules all` tries the others, if each leaves the outside as it found it
```

- A test's id is its package, `unit` or `integration`, its module and its
  name. Unit tests are in `name_test.to` files beside the code and see the
  module's private names; integration tests are in `tests/` and see only
  what is `pub`.
- Tests run in parallel worker processes (`--jobs <n>`), and are reported
  in the same order every run, by id. `--order random --seed <hex>`
  shuffles them, to find a test that depends on another.
- The status is 0 when everything passed and 1 otherwise. A selection that
  matches no test is an error unless the run says `--allow-empty`, and
  `--deny-skips` fails a run that skipped a test.
- Several projects run one after another, each under a line `== <project>`,
  and the run fails if one of them does: `tondo test examples/kvstore
  examples/logstat`.
- The last line, the `note`, says what the run did not try. More on it
  below.

## A failure

```text
$ tondo test
test words::unit::words::countingAPage ... ok
test words::unit::words::countsEachWord ... ok
test words::unit::words::ignoresCaseAndPunctuation ... FAILED

--- words::unit::words::ignoresCaseAndPunctuation
panic[P0007]: assertion-failed: count("To be, or not to be!") == ["to": 2, "be": 2, "or": 1]
  left:  [to: 2, be: 2, or: 1, not: 1]
  right: [to: 2, be: 2, or: 1]
 --> src/main_test.to:8:5
stack:
  test ignoresCaseAndPunctuation  src/main_test.to:8:5

FAILED. 2 passed; 1 failed; 0 skipped; 0 blocked; 0.03s
```

The assertion is one `assert(a == b)`. The runner prints the expression,
both sides as values, the place and the stack. There is no `assertEquals`
with its arguments in an order to remember, and no message to write for the
common case; `assert(condition, "why")` adds one when the values do not
tell the story.

- What a test printed is shown when it fails, and with `--show-output`
  also when it passes.
- `--timeout <seconds>` fails a test that runs longer. Outside its tests, as
  before the first or after the last, a process has thirty times
  `--timeout`, five minutes at most, or `--timeout` itself when that is
  longer.
- A test that ends with tasks still running fails, with where each waits
  or runs and where it was spawned. One about to end is waited for.
- `--heap-check` runs the tests under the heap's check: a test that
  touches memory after it was freed, in the runtime or in C code it calls,
  fails at that touch, with the stack that freed it
  ([Debugging](debugging.md#memory-touched-after-it-was-freed)).
- `--checks` runs the tests under every check of the runtime that needs
  no other build, at once: the heap's, the regions' lifetimes, the
  scheduler's and the order of locks, whose cycle then fails the test
  with `P0019` instead of a warning; and each task keeps its last waits
  and wakes for a dump ([Debugging](debugging.md#every-check-at-once)).

`--retry <n>` runs a failed test again, in a fresh worker. One that then
passes is not a pass: it is flaky, it is reported with every attempt, and
it still fails the run unless the run says `--allow-flaky`:

```text
$ tondo test --retry 1
--- flaky::unit::flaky::passesTheSecondTime (flaky: it passed after failing)
attempt 1: panic[P0007]: assertion-failed: seen
 --> src/main_test.to:8:5
stack:
  test passesTheSecondTime  src/main_test.to:8:5
stdout:
looking for the marker
attempt 2, retry round 1: passed
stdout:
looking for the marker

FAILED. 1 passed; 1 flaky; 0 failed; 0 skipped; 0 blocked; 0.01s
```

A program that a test starts and leaves running holds the test's output. The
run does not wait for it: 2 seconds after the tests ended it stops reading,
says which test started the program, and goes on.

## Choosing what runs

```text
$ tondo test --list
kvstore::integration::server::answersOverTcp
kvstore::integration::server::connectionsShareTheStore
kvstore::integration::server::noIncrementIsLost
kvstore::unit::protocol::anyLineIsACommandOrAnError
...
```

| | |
| --- | --- |
| `--filter <text>` | the tests whose id holds the text |
| `--glob <pattern>` | by a pattern, as `*::unit::store::*` |
| `--exact <id>` | one test, by its whole id; given again for more |
| `--affected <rev>` | only the tests that reach what changed since a commit, through what they call |
| `--shard <i/n>` | one part of `n`, for CI jobs that split a suite |
| `--watch` | runs again as files are saved: the tests the change can affect |
| `--models` | only the tests that check a model |
| `--bench`, `--fuzz` | the benchmarks, or the fuzz tests, as below |

`--affected` and `--watch` use the same knowledge: the compiler knows which
functions each test reaches, so a change to one module runs the tests that
could notice, and no others.

## Tests that start tasks

A bug between tasks shows in some orders of them and not in others, so a
test that passes once proves little. `tondo test` does not run such a test
once. When a test starts tasks and passes, it is run again in every order
of its tasks that differs, up to 200 orders or 2 seconds, and two orders
differ only when two tasks touch the same thing the other way around: a
lock, an `Atomic`, a channel, a shared collection.
[The toolchain](../toolchain.md#every-order-of-a-tests-tasks) shows the
lost update this finds in a plain run.

Time is part of the order. While tasks wait only for time or for one
another, nothing waits for the clock: it jumps to the next timer, and that
a timer comes before another task's answer is one more order to try. While
a task waits for what only the machine gives, as the network or a process,
time passes as it does outside. This test of the [`warehouse`](../../examples/warehouse)
example waited for a message with a timeout, to be safe:

```text
match changes.receive(timeout: time.seconds(5)) {
    some(change) => ...
    none => "nothing"
}
```

It passed every time it was run by hand, and the runner found what was
wrong with it:

```text
warehouse::unit::shelves::aWatcherIsSentWhatThereIsAndThenWhatChanges: failed in order 3
again in that order: tondo test --exact warehouse::unit::shelves::aWatcherIsSentWhatThereIsAndThenWhatChanges --schedules at:0*3.1.0*6
debug it in that order: tondo debug --test warehouse::unit::shelves::aWatcherIsSentWhatThereIsAndThenWhatChanges --schedule at:0*3.1.0*6

--- warehouse::unit::shelves::aWatcherIsSentWhatThereIsAndThenWhatChanges
panic[P0007]: assertion-failed: next(changes) == "TEA-001 5 0"
  left:  "nothing"
  right: "TEA-001 5 0"
```

Nothing says the task that sends runs within five seconds, and on a loaded
machine one day it would not. The failure comes with two commands: one
that runs that order again, and one that opens the debugger in it.

| | |
| --- | --- |
| a plain run | every order that differs, up to 200 orders or 2 seconds a test |
| `--schedules all` | all of them, fewest changes first, up to 20 000 runs a test |
| `--schedules all:<n>` | up to `n` runs |
| `--schedules <n>` | `n` orders at random, which also covers memory shared through `unsafe` |
| `--schedules 1` | one order: each test once |
| `--schedules at:<choices>` | the order a failure named |
| `--lock-order` | fails a test whose tasks take two locks in both orders: a deadlock that has not happened yet |

```text
$ tondo test --exact warehouse::unit::shelves::ordersForTheLastUnitsCannotAllGetThem --schedules all
warehouse::unit::shelves::ordersForTheLastUnitsCannotAllGetThem: 10074 orders, not all of them: `--schedules all:<n>` tries more
test warehouse::unit::shelves::ordersForTheLastUnitsCannotAllGetThem ... ok
```

An order is fair in the way a scheduler is: it does not take the same task
more than a thousand times in a row while another could go. A task that
turns in a loop until another stops it, asking with `tasks.checkpoint()` at
each turn, then ends in every order, as it does in a run, and every order
in which one task is fewer than a thousand steps ahead of another is still
tried.

An order may also not end, as that of a test that sleeps for another task to
run and then loops while it has not. A plain run says so in a note, and the
test passes, as it did in its own order; `--schedules all` fails it:

```text
note: waits::unit::waits::spins passed, but in another order of its tasks it did not end in the time of a test; again in that order: tondo test --exact waits::unit::waits::spins --schedules at:0.0.1*3.0
```

A test that reaches outside the program, to files, the network, a database
or C, runs in one order in a plain run, since running it again would
change what is outside. That is the `note` at the end of the first run on
this page. `--schedules all` tries the orders of such a test too, when the
test leaves the outside as it found it.

SQLite runs in these orders as the rest of the test does: a statement is a
step of its task, and one that waits for a lock lets the task that has it go
on. The time it waits at most, five seconds or what `PRAGMA busy_timeout`
says, is real time, so two tasks that wait for each other take that long in
every order. Give them a short one.

The system leaves moments open too, between two steps that another task
can see, and in a real run they last microseconds. Under `--schedules`,
some orders make them last. This test calls a service on a Unix socket
once the socket's file is there:

```text
/// Calls the service once its socket's file is there.
fn health(socket: String): String ! http.HttpError {
    for not fs.exists(socket) {
        time.sleep(time.milliseconds(5))
    }
    let web = http.Client(baseUrl: "http://gate", socket: socket)
    web.get("/health")?.text()
}

test answersOnItsSocket {
    let socket = "{fs.createTemporaryDirectory()?}/gate.socket"
    let asked = spawn health(socket)
    let server = routes().start(socket: socket)?
    defer server.stop()
    assert(asked.wait()? == "ok")
}
```

```text
$ tondo test
test gate::unit::gate::answersOnItsSocket ... ok
ok. 1 passed; 0 failed; 0 skipped; 0 blocked; 0.01s
note: 1 test that starts tasks and reached outside the program ran in one order: `--schedules all` tries the others, if each leaves the outside as it found it
$ tondo test --schedules 20 --seed 1
20 orders of the tasks from seed 0000000000000001

order 1, seed 1:
test gate::unit::gate::answersOnItsSocket ... ok

order 2, seed beeb8da1658eec67:
test gate::unit::gate::answersOnItsSocket ... FAILED
...
--- gate::unit::gate::answersOnItsSocket
attempt 1, seed 1: passed
attempt 2, seed beeb8da1658eec67: error: http.HttpError.Connect
 --> src/main_test.to:19:12
...
again in that order: tondo test --exact gate::unit::gate::answersOnItsSocket --schedules 1 --seed beeb8da1658eec67
debug it in that order: tondo debug --test gate::unit::gate::answersOnItsSocket --schedule beeb8da1658eec67

FAILED. 0 passed; 1 failed; 0 skipped; 0 blocked; 0.24s
```

Six of the twenty orders failed. The file of a socket is there from the
moment the socket has its address, a moment before the server listens,
and a call in between is refused: that moment is one of those made to
last, and the other is between a signal the program sends itself and its
arrival. The seed that shows the failure shows it again. Here the fix is
to start the server before asking, since `start` returns when it listens;
with that, the twenty orders pass.

`--schedules` tries the orders of tasks on one worker. Some failures are
about the cores instead: two tasks that really run at once, or a program
that runs on a runner of CI with two cores and is written on a machine
with thirty-two. `--workers <n>` runs the tests' tasks on that many
workers, from 1 to 1024, in place of one for each processor:

```text
tondo test --workers 1                 no two tasks run at once
tondo test --workers 2 --repeat 200    as a small runner has it, many times
```

It is `TONDO_WORKERS=<n>` in the tests' environment, which any program
reads ([A running program](observing.md#what-is-running-ps)), and it has
nothing to do with `--jobs`, which says how many tests run at once. It
does not go with `--schedules`, whose runs are on one worker already.

## Models

A test that checks a state machine with `std.model` explores every state
the machine can reach, not the few a test would think of. `--models` runs
those alone:

```text
$ tondo test examples/kvstore --models
test kvstore::unit::store::theCountOfNumbersIsAlwaysRight ... ok
ok. 1 passed; 0 failed; 0 skipped; 0 blocked; 0.01s
```

`tondo model <function>` writes such a test for a function of the program
that gives the next state for an event, `fn(state: S, event: E): S`, with
no model to write, and a run of `tondo test` names the functions of that
shape that have none. [Testing](../language/16-testing.md) has the models
themselves, and [`std.model`](../std/model.md) every part of them.

## Coverage

```text
$ tondo test examples/kvstore --coverage
...
coverage:
  src/main.to               lines 0.0% (0/4)        functions 0.0% (0/2)      branches 0.0% (0/2)
  src/protocol/protocol.to  lines 94.7% (36/38)     functions 100.0% (4/4)    branches 93.8% (30/32)
  src/server/server.to      lines 95.8% (23/24)     functions 100.0% (11/11)  branches 77.8% (7/9)
  src/store/store.to        lines 100.0% (31/31)    functions 100.0% (4/4)    branches 100.0% (20/20)
  total                     lines 92.8% (90/97)     functions 90.5% (19/21)   branches 90.5% (57/63)
```

Lines, functions, and branches: each way of an `if`, a `match`, an `and`
and an `or`, and the two of a `??` and of a `?.`, whose value was there or
was not. The counts are exact, since the compiler places the counters
where a sampler would guess. `--report lcov=<path>` writes LCOV for the
tools that read it, `--report coverage=<path>` JSON, and the editor shows
the lines in the margin.

## Benchmarks

A test that calls `testing.bench` in its body is a benchmark, and `--bench`
measures them:

```text
$ tondo test --bench
test words::unit::words::countingAPage ... ok
  count     696.2 µs/op  ±34.2%  9622 allocs/op  527160 B/op  6.67M ins/op
```

`testing.bench` gives the test what its closure gave, in a run made after
the measured ones, and the test asserts it: a benchmark that checks its
answer fails when a change makes the code faster by breaking it, and one
that checks nothing gives that change a better row
([Testing](../language/16-testing.md#benchmarks)). A comparison reads no
row of a test that failed, on either of its sides.

Time for each operation with its spread, allocations and bytes, and on
Linux the instructions the processor ran. The time is measured with nothing
counting: the instructions are counted in a round of their own after the
samples, and the allocations in another, so that neither slows what the
time measures. The spread here is wide because
the machine was busy with other work, which is the usual state of a
laptop and of CI. The instructions did not move, and that is what makes
them the measure to judge a change by:

```text
$ tondo test --bench --save-baseline before
$ tondo test --bench --baseline before --max-regression 10
test words::unit::words::countingAPage ... ok
  count     447.7 µs/op  ±1.7%  9622 allocs/op  527160 B/op  6.67M ins/op  -42.3% faster, +0.0% ins, cycles -27.5%, l1d misses -46.6%
```

Nothing changed between those two runs but the machine. By time, the
second is 42% faster; by instructions, it is the same program.

`--max-regression` fails the run for a benchmark that got slower by more
than the percentage, or that does that many more instructions with
`--regression-by instructions`, and for one whose allocations or bytes a
run grew by more than it. The line of a benchmark that is compared says
what it allocated before whenever that changed, whether it fails or not:

```text
  squares 100     1.430 µs/op  ±0.2%  99 allocs/op  4881 B/op  28.1k ins/op  +22.1% slower, +16.8% ins, cycles +21.9%, l1d misses +3780.9%, 99 allocs/op, was 92, 4881 B/op, was 3359, REGRESSED
```

Allocations count as worse only when they also grew by one in a hundred
runs, and bytes by eight a run. A benchmark that calls into C can show
`0.010 allocs/op` in one measure and `0.012` in the next with the same
code: what a few runs in a thousand allocate, as a thread of C that starts,
is not the code's, and no comparison fails for it.

A benchmark is run now and then. What it found is kept by a test, which
runs at every change: `testing.allocations` gives how many times a call
allocates, on the heap and in regions together, since the tests are built
optimized as the benchmarks are. It is the two figures of the benchmark's
row added, `allocs/op` and what it says `in regions`
([Performance](performance.md#what-a-region-takes)), so the number stays
the same when the compiler moves a value from the heap to a region. The
one exception is a text that a function copies out at its return so that a
collection it made stays in its region
([Performance](performance.md#a-part-that-is-returned)): the copy is one
allocation more. A text of up to seven bytes allocates nothing, however it
is made, so it is in neither count
([Performance](performance.md#a-text-of-a-few-bytes)).
`testing.heapAllocations` counts the heap's alone, which is `allocs/op`. A
row whose runs set regions up also says how many, and how many of them
ended holding something, as `1 regions set up/op, 1 used`.

```tondo test
import std.testing

/// The squares below a number.
fn squares(limit: Int): Array[Int] {
    for n in 0..limit {
        n * n
    }
}

test theSquaresTakeOneAllocation {
    assert(testing.allocations(() => squares(100)) <= 1)
}
```

The array is given its room before the loop, so the hundred squares cost
one allocation, and the test fails when a change makes them cost more.
Written with `<=`, it does not fail when the compiler gets better.

When the machine had more to do than it has processors, the run says so in
its last line, and a baseline kept under load says it again when it is
compared with:

```text
note: the machine was busy (load 32.9 on 32 processors): times are not to be compared, instructions are
```

A regression by time is still judged then, and marked `(measured under
load)`. The JSON of the report has the load when the benchmarks started and
when they ended, in `bench.load`.

| | |
| --- | --- |
| `--save-baseline <name>` | keeps this run's numbers |
| `--baseline <name>` | compares with them; beside `--against`, holds each benchmark to them as well |
| `--against <rev>` | builds and measures a git revision, and compares with it |
| `--max-regression <percent>` | fails the run when a benchmark got worse by more |
| `--regression-by instructions` | judges by instructions instead of time |
| `--bench-time <seconds>` | how long to measure each |
| `--layouts <n>` | measures in `n` orders of the program's functions and of the runtime's functions and data, and gives the range: how much of a difference is only where code and data lie |
| `--profile cpu`, `--profile memory` | writes a profile of the benchmark, for `tondo profile show` |
| `--profile instructions` | the same by the instructions it ran, which a busy machine does not move; on Linux |
| `--exec <command>` | runs the tests' executable under a command, as `perf stat` |

`tondo test --bench --against main --max-regression 5 --regression-by
instructions` is a CI job that fails a pull request for making a benchmark
do more work, and is not fooled by a noisy runner.

That job judges each change against the code before it, so changes that
each pass can add up to one that would not have. `--baseline` beside
`--against` holds every benchmark to a saved baseline as well, as one kept
when a version went out. This function counts the words of a page, and a
change before this one made it leave out the lines that are comments, for
1.8% more instructions, which passed. The change at hand adds one more kind
of comment:

```text
$ tondo test --bench --against HEAD --baseline release --max-regression 2 --regression-by instructions
tondo: building the tests of HEAD (084c8a1a8451) to compare with
test pages::unit::pages::aPage ... ok
  words of a page     73.12 µs/op  ±0.2%  0 allocs/op +225 in regions  0 B/op +139392 in regions  1 regions set up/op, 1 used  1.30M ins/op  +2.0% same, +0.7% ins, +2.5% ins since release, REGRESSED

benchmarks that regressed beyond 2%:
  pages::unit::pages::aPage words of a page: 2.5% more instructions since release
```

The change costs 0.7%, and with it the benchmark does 2.5% more than when
the baseline was saved, which is what fails the run. The baseline is saved
again when a cost is accepted, with the next version for one, and not with
each change, or it would follow the drift it is there to catch. A baseline
measured on another processor, system or architecture is not compared
with, since the same code runs other instructions there, and the run says
so once.

## Fuzzing

A test that calls `testing.fuzz` states a property of any input. A plain
run tries it on its seeds. `--fuzz` searches for an input that breaks it,
guided by the code each input reaches:

```text
$ tondo test examples/textkit --library --fuzz --fuzz-time 15
fuzzing 2 calls on 2 workers for 0:15
  aSlugOfASlugIsItself › slug  0:01  68k inputs  68k/s  corpus 39  coverage 19%  new 0:00 ago
  distanceIsTheSameBothWays › distance  0:01  24k inputs  24k/s  corpus 30  coverage 32%  new 0:00 ago
  distanceIsTheSameBothWays › distance  0:11  208k inputs  18k/s  corpus 33  coverage 32%  new 0:01 ago
  aSlugOfASlugIsItself › slug  0:11  663k inputs  60k/s  corpus 40  coverage 19%  new 0:09 ago

test textkit::unit::text::aSlugOfASlugIsItself ... ok
  slug  986k inputs in 0:14, corpus 40, coverage 19%
test textkit::unit::text::distanceIsTheSameBothWays ... ok
  distance  281k inputs in 0:14, corpus 33, coverage 32%
ok. 2 passed; 0 failed; 0 skipped; 0 blocked; 15.02s
```

The inputs are of the test's own type: a `String`, a record, a tuple of
two strings. When one fails, the runner reduces it while it still fails
the same way, taking out runs of its characters or its elements and then
single ones, for at most 30 seconds; saves it so that every later run
tries it as a regression test; and prints it. A reduction that its 30
seconds ended says so, `reduced from 33 to 8 bytes before its 30 seconds
ended`, and saves the simplest input it reached; the report as data has
`reduction_timed_out` for it.

| | |
| --- | --- |
| `--fuzz-time <seconds>` | how long to search |
| `--fuzz-timeout <seconds>` | an input that takes longer, and longer again when run alone, is a failure; one second by default |
| `--fuzz-memory <MiB>` | and so is one that holds more memory; 2048 by default |
| `--fuzz-corpus <dir>` | where the inputs worth keeping are kept, for the next search to start from; `target/fuzz/` by default |

A busy machine can hold a process for a second, so an input past the time
limit is run again alone before it counts. One that then ends in time is no
failure: the search goes on with the time it has left, and the report counts
such inputs apart.

## Reports, for people and for CI

| | |
| --- | --- |
| `--report junit=<path>` | JUnit XML, which every CI reads |
| `--report markdown=<path>` | failures, skips, benchmarks and coverage, for a pull request or a job summary |
| `--report html=<path>` | the same as one file, with charts |
| `--report json=<path>`, `--json` | the whole report as data |
| `--test-format events` | a line of JSON for each result as it comes |
| `--artifacts <dir>` | what tests attached with `testing.attach` |
| `--codeowners auto` | names the owners of each test in the report, from a CODEOWNERS file |

Several `--report` options can be given in one run. The JSON report says
everything about the run that produced it, so that a result can be
reproduced: the selection, the order and its seed, the retries, the state
of the snapshots.

```text
$ tondo test --filter ignores --test-format json
{"format":"tondo-test-report-0.1/1","edition":"0.1","target":{"name":"x86_64-linux","profile":"hosted"},"compiled":true,"selection":{"kind":"filter","value":"ignores"}, ...
```

## Finding the commit

`tondo test --bisect <commit> --filter <text>` finds the first commit after
that one where a test fails. It builds each candidate in a worktree of its
own, with the tests as they are now, so a test written today finds when an
old bug came in. Ctrl-C ends the test or the build that runs there, and takes
the worktree away; a second one ends `tondo` at once and may leave it.

With `--bench --max-regression 5 --regression-by instructions`, it finds
the commit where a benchmark started to do more work.

## Recording a run

On Linux, `tondo test --record <dir>` records each test as it runs, and
keeps the recordings of those that fail. A test that fails once in a
hundred runs in CI is then a file: `tondo debug --replay <dir>/<id>` runs
it again, the same, with what it read and when, and steps through it
backwards. [Debugging](debugging.md) goes on from there.

In a job of CI, two options and one step make a failure something to open
afterwards: the recordings are uploaded, and the job's summary says the
command for each. In GitHub Actions:

```yaml
- run: tondo test --record recorded --report markdown=$GITHUB_STEP_SUMMARY
- if: failure()
  uses: actions/upload-artifact@v4
  with:
    name: recorded
    path: recorded
```

The summary then has each failure with its report and how to run it again:

```text
### `job::unit::job::halves`

panic[P0007]: assertion-failed: half(7) == 4
  left:  3
  right: 4
 --> src/half_test.to:2:5
stack:
  test halves  src/half_test.to:2:5
recorded, to debug the same again:
  tondo debug --replay recorded/job.unit.job.halves
```

A program of the job that fails outside a test leaves a dump instead:
`TONDO_DUMP=<dir>` in the job's environment, and that directory uploaded
the same way; or `TONDO_DUMP=stderr`, which writes the dump into the job's
log, where `tondo dump read <log>` reads it
([A running program](observing.md#in-a-container)).

Next: [Debugging](debugging.md).
