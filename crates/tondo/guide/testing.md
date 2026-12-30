# Testing

`tondo test` runs the tests of a project in parallel worker processes.
`tondo guide runbook-testing` goes through every kind of test on one change,
and says when each is worth it.

```text
src/parse.to           the code
src/parse_test.to      unit tests: they see what the module keeps private
tests/api.to           an integration test: it sees only what is public
```

An integration test imports the package and writes its names whole, those of
`src/main.to` too: `import app`, and `app.parse("42")`. E1001 gives the missing
import, and `tondo fix` writes it.

```text
// src/parse_test.to
import std.testing

test parsesNumbers {
    assert(parse("42") == ok(42))
}

test rejectsText {
    match parse("x") {
        err(_) => {}
        ok(value) => testing.failNow("parsed {value}")
    }
}

test usesAnError {
    let value = parse("7")?          // a test may fail with an error
    assert(value == 7, "got {value}")
}

suite slow {
    let data = load()                // setup, once per worker
    defer cleanup()                  // teardown

    test readsData {
        assert(data.length() > 0)
    }
}
```

When several tests need the same resource, as an app or a database, put
them in a suite: its setup makes the resource once per worker, `defer`
releases it, and every test of the suite uses it. Each test still passes
alone, as `--exact` runs it: give it data of its own, or undo what it
changes, as with a transaction it rolls back.

```tondo test
import std.http
import std.sql

fn openInventory(): sql.Database ! sql.SqlError {
    let db = sql.open("sqlite::memory:", connections: 1)?
    _ = db.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")?
    _ = db.execute("INSERT INTO items (id, name) VALUES (1, 'Notebook')")?
    db
}

suite inventory {
    let db = openInventory()?        // once per worker, not once per test
    defer db.close()

    test readsAnItem {
        assert(db.queryOne[String]("SELECT name FROM items WHERE id = 1")? == "Notebook")
    }

    test findsNoMissingItem {
        assert(db.queryOne[String?]("SELECT name FROM items WHERE id = 999")?.isNone())
    }
}

suite api {
    var app = http.App()
    app.get("/items/:id", (id: Int) { if id == 1 { some("Notebook") } else { none } })
    let client = app.client()        // answers in this process, no port

    test answersAnItem {
        assert(client.get("/items/1")?.text()? == "Notebook")
    }

    test answers404ForAMissingItem {
        match client.get("/items/9") {
            err(http.HttpError.Status(response)) => assert(response.status() == 404)
            other => assert(other.isErr(), "it answered")
        }
    }
}
```

- `assert(condition)` and `assert(condition, "message")` fail a test.
- `recover { ... }` tests that code panics, and how:
  `assert(recover { parse(bad) }.isErr())`, or `match` its `err(p)` to read
  `p.code` and `p.data`. It does not stop `testing.skip` or `failNow`.
- `std.testing`: `log`, `tags`, `skip(reason)`, `failNow(message)`,
  `attach(name, mediaType, bytes)`, `snapshot(name, value)` (compares the
  value's JSON with a file; `tondo test --update-snapshots` writes it, in a
  run whose tests all pass), and
  `withVirtualTime` for code that sleeps. A task waiting to read or write an
  `io.pipe` lets virtual time advance while only the program's tasks have its
  ends. This also applies to a write through `io.multiWriter`, `gzip.writer`
  or `zstd.writer`. Giving an end to a process or the network holds the
  clock during the wait until the last such end comes back.
  A skip counts once the cleanups
  are over: a panic, a deadlock, a crash or `process.exit` in one, or the
  test's time running out, fails the test.
- `tondo test --watch` runs the tests again as files change: those the
  change can affect, through the imports.
- `tondo test --coverage` says how much of the project's code the tests
  ran: lines, functions, and the ways of `if`, `match`, `and` and `or`;
  `--report coverage=<path>` writes it as JSON and `--report lcov=<path>`
  as LCOV.
- `--report markdown=<path>` and `--report html=<path>` write what a run
  found for people: failures, skips, benchmarks and coverage; the Markdown
  fits a pull request or a CI summary, the HTML is one file with charts.
- `tondo test --filter text`, `--exact id` (again for more), `--list`, `--jobs n`,
  `--timeout s`, `--retry n`, `--lock-order`, `--heap-check`,
  `--order random --seed hex`, `--report junit=out.xml`; `--json` gives the
  report as data, and `--test-format events` a line of JSON for each result
  as it comes.
- `tondo test --checks`, or the tool `test` with `checks: true`, checks heap
  blocks, region lifetimes, scheduler rules and the order of locks, and
  keeps each task's recent waits and wakes. A cycle in the order of locks
  fails the test with `P0019`. An imposed order, recording or replay turns
  off the scheduler check alone. Leave the checks off when measuring speed.
- `tondo test --affected <rev>` runs only the tests that reach what changed since a
  commit, through what they call.
- `tondo test --bisect <commit> --filter text --bench --max-regression 5
  --regression-by instructions` finds the first commit where a benchmark
  started to do more work than at that one.
- `tondo test --bisect <commit> --filter text` finds the first commit after that one
  where a test fails, in a worktree of its own, with the tests as they are here: one
  written today, as `tondo dump test` writes, finds when the bug came.
- A test that calls `testing.bench` in its body is a benchmark (below).
- A test that ends with tasks still running fails, with where each waits or
  runs and where it was spawned: wait for them, cancel them, or close what they
  wait on. One about to end is waited for, so a test needs no sleep at its end.
- `tondo test --schedules 50` runs each test with its tasks in 50 orders, to
  find one that depends on which task runs first; a failure prints the
  command that runs that order again, `--schedules 1 --seed hex`, and the
  one that debugs the test in it, `tondo debug --test <id> --schedule hex`.
- No order takes the same task more than a thousand times in a row while
  another could go, so a loop that calls `tasks.checkpoint()` until another
  task stops it ends in every order.
- `tondo test --schedules all` tries every order that differs instead of some,
  fewest changes first, and says how many and whether that was all of them, up
  to 20 000 runs for each test, or `all:<n>`. Two orders differ only if two tasks
  touch the same thing the other way around: a lock, an `Atomic`, a channel, a
  collection of `std.sync`, a buffer or a pipe of `std.io`, a counter of
  `std.diagnostics`, the output that `console.setOutput` put, the initial value of
  a context, the last reference to what closes or empties something as it goes, or
  anything outside the program. So tasks that share nothing have one order however
  long they run, and what a test prints is not shared, as no task reads it.
  Another task can come between any two such things that a task does, as with
  several threads. What one call does to more than one of them comes in one
  piece, as outside the program or to a writer over another, so a test that makes
  such a call is told "not all of them", and never that those were all. A failure
  gives
  `--schedules at:0.2.1`, which repeats it, and
  `tondo debug --test <id> --schedule at:0.2.1`. It suits a small test of what
  tasks share. Memory shared through `unsafe` is not seen: use `--schedules 50`
  for that. In VS Code it is *Test in Every Order*, which offers to debug the
  order that failed; through `tondo mcp`, `test` with those flags gives it as
  `orders.failed_at`, for `debug_start` to take as `schedule`.
- While the tasks of these runs wait only for time or for one another, nothing waits
  for the clock: time jumps to the next timer, and that it comes before another task's
  answer is one more order, so a test with a timeout is tried both ways. While a task
  waits for what only the machine gives, as the network, a process, standard input, a
  signal or a call of C, time does not jump: it passes as it does outside, for every
  task, so a limit neither cuts an answer that is on its way nor comes late, and a
  `time.sleep` beside such a wait takes its time. A server that waits for who comes is
  no such wait; who asks it is. A watch of `fs.watch` and the keys of a `cli.Terminal`
  are one while they last. The limits of a server for a slow client, as `headTimeout`,
  are not tried: a jump passes over them.
- A `within` around the answer of another task, `within limit { answers.receive() }`,
  fails in one of these orders though that task asks the network: the limit comes before
  the task has begun to wait. Where that is not what the test is about, put the limit
  around the wait itself, in the task that asks: `within limit { http.get(url) }`.
- A statement of SQLite runs in these orders as a step of its task, and one that
  waits for a lock lets go on the task whose connection has it, so an order is the
  same twice. A deadline or cancellation can end the wait, even when opening
  a transaction with `BEGIN IMMEDIATE`. A replay gives the recorded outcome.
  The time it waits at most, five seconds or what `PRAGMA busy_timeout`
  says, is real time: two that wait for each other take that long in every order, so
  give them a short one. An order is not the same twice where that time runs out,
  where a connection shares its cache (`cache=shared`) or attaches a database in
  memory, nor where the lock is another program's.
  When a local transaction could also explain another program's lock,
  SQLite checks again every 100 ms. With `--schedules all` it does so only
  while the worker would otherwise wait. If a task stays ready, it can take
  the whole timeout to notice that the other program released the lock.
- A test that starts tasks, itself or through what it calls, and passes
  without reaching outside the program, `tondo test` runs again in every order
  of its tasks that differs, up to 200 orders or 2 seconds: a lost update
  shows in a plain run, with the order to repeat it. An order that does not end
  in the time of a test is a note there, with the command that runs it again,
  and a failure with `--schedules all`. A test that reaches files,
  the network, processes, a database or C runs once, as running it again
  would change them: `--schedules all` tries its orders when it leaves them as
  it found them. `--schedules 1` runs each test in one order.
- A run says what it did not try: those tests, and functions that give the
  next state for an event with no test of them in every state, for which
  `tondo model <function>` writes one.
- `tondo test --record target/recordings`, on Linux, records each test and
  keeps the runs of those that fail: `tondo debug --replay
  target/recordings/<id>` debugs one again, the same, with what it read
  then, as a test that fails once in CI.
- For a job of CI: `--report junit=<path>` or `markdown=<path>`, `--shard
  <i/n>` to split a suite between jobs, `--retry <n>`, after which a test
  that passes is flaky and still fails the run unless it says
  `--allow-flaky`, `--deny-skips`, `--allow-empty` for a selection that may
  match nothing, `--show-output`, `--artifacts <dir>` for what the tests
  attached with `testing.attach(name, mediaType, bytes)`, and `--codeowners
  auto`. `tondo guide runbook-ci` sets a job up and opens what it leaves.

## Benchmarks

```text
// src/parse_test.to
import std.json
import std.testing

test parsing {
    for size in [10, 1_000] {
        let text = document(size)
        let parsed = testing.bench("parse {size}", () => json.parse(text))?
        assert(json.encode(parsed)? == text)
    }
}
```

- A test that calls `testing.bench(name, closure)` in its own body is a
  benchmark; anywhere else, in a function, a closure or a suite's setup,
  the call is `E2006`.
- It gives what the closure gave, in a run made after the measured ones,
  so that nothing of it is alive while they run.
  Assert it: code that a change makes faster by no longer doing its work
  then fails, where an unchecked benchmark gives it a better row. A
  `String` that nothing checks is `W1018`.
- A closure that cannot fail gives its value as it is,
  `assert(testing.bench("sum", () => numbers.sum()) == 499_500)`, and a `?`
  after it is `E1301`. One that can fail gives `T ! E`: `?` passes its
  error on.
- `tondo test` runs each closure once, so a benchmark that breaks fails like
  any test.
- `tondo test --bench` runs only the benchmarks, one at a time and
  optimized, as the program runs outside the tests: without the watches of
  lost updates and lock orders that a plain run keeps. Each warms up, takes
  50 samples in `--bench-time` seconds (3 by default) and counts what a run
  allocates, then prints the time a run takes, its spread, its allocations
  and bytes, and on Linux the instructions the processor ran for it:
  `parse 10  1.973 µs/op  ±0.5%  51 allocs/op  1685 B/op  24.1k ins/op`.
  `--test-format json` gives every sample, and the machine.
- What the closure gives is kept, so the work that made it is not optimized
  away; `testing.keep(value)` keeps a value the closure does not give.
- `testing.allocations(() => receipt(lines))` runs the closure once and
  gives how many times it allocated, on the heap and in regions, in its
  task and in the optimized build of the tests: the two figures of a
  benchmark's row added, `allocs/op` and what it says `in regions`.
  `assert(testing.allocations(() => receipt(lines)) <= 7)` keeps a
  function at what it allocates now, wherever the optimizer puts it;
  `testing.heapAllocations` counts the heap alone.
- `--save-baseline main` keeps what was measured in
  `target/bench/main.json`, and `--baseline main` compares with it: each
  benchmark says how much it changed, and whether that is `slower`,
  `faster` or the `same` with 95% confidence.
- `--profile cpu` (or `memory`) writes a profile of each test, or with
  `--bench` of what each benchmark measured, to `target/profiles`, which
  `tondo profile show` reads (topic `stdlib`).
- `--exec "perf record -g"` runs the tests' executable under a command, as
  a profiler, `valgrind` or `strace -f`: the command's words, then the
  executable and its arguments. What the command writes goes to the files
  it names, as `perf stat -o stat.txt`; the runner keeps the tests' output.
- `--against main` builds the tests of a git revision and runs each next to
  these on the same machine; with `--max-regression 5`, a benchmark 5%
  slower, or allocating more, fails the run: a gate for CI. With
  `--regression-by instructions` it judges the instructions of a run
  rather than its time, which moves with where the code lies and with
  what else runs on the machine. A comparison also says which of cycles,
  mispredicted branches and first-cache misses moved, which explains a
  time that changed while the instructions did not. `--layouts 4` measures
  each benchmark in four orders of the code's functions, the runtime's and
  its data too, and gives the range of their times; compared with a baseline
  measured so too, a change within what the orders make is the `same`.

## Fuzzing

```text
// src/parse_test.to
import std.json
import std.testing

test parsesAnyDocument {
    testing.fuzz("parse", ["{{}}", "[1, 2]", "\"x\""], (text: String) {
        match json.parse(text) {
            ok(value) => assert(json.parse(json.encode(value).expect("valid JSON value")) == ok(value)),
            err(_) => {}
        }
    })
}
```

- A test that calls `testing.fuzz(name, seeds, closure)` in its own body
  tries inputs; anywhere else the call is `E2007`. The input is a value of
  any type with `Encode` and `Decode`, which records, enums and newtypes get
  by themselves: a `String`, an `Array[Byte]`, a `Request { ... }`.
- An input fails when the closure does: an `assert` or a panic ends the
  test, and an error ends the call, which gives it (`?` passes it on).
  Handle in the closure what the code must reject.
- `tondo test` runs the closure with each seed, then with each input that
  failed before, kept as JSON in
  `fuzz/<kind>/<module>/<suites...>/<test>/<name>/<hash>.json`: commit them,
  so that each stays a regression test. A failure says which input, and
  from which file; one that no longer reads as the type is `P2011`.
- `tondo test --fuzz` then searches: it changes inputs knowing their type,
  with values from the code's literals and from what its comparisons
  meet, keeps those that run code of the project or its dependencies no
  input ran before, and stops at Ctrl-C, after `--fuzz-time` seconds, or
  when an input fails, which it reduces while it fails the same way, for
  at most 30 seconds, and saves to the store; the report says when the
  time ended before the simplest input (`reduction_timed_out`). Put the
  code it tries in the project's sources, not in the test file: only
  theirs is counted. An input that runs longer than
  `--fuzz-timeout` (1 s) and again when run alone, holds more than
  `--fuzz-memory` MiB (2048) or crashes fails too. `tondo debug --test <id>`
  stops the test where it fails. Through `tondo mcp`, the `test` tool searches with `fuzz: seconds`. `--jobs` workers share the
  search; what it found is in `target/fuzz/`, or `--fuzz-corpus <dir>`,
  and the next search starts from it.
