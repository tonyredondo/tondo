# Tasks

Any function can wait: there is no `async`/`await`. `spawn call()` starts a
task and gives a `Join`; waiting stops the task, not the thread, and tasks run
on all cores.

```tondo
import std.console
import std.time

fn fetch(id: Int): Int {
    time.sleep(time.milliseconds(10))
    id * 10
}

fn main() {
    let job = spawn fetch(1)
    console.println("{job.wait()}")

    // An array of tasks: one for each element, every result in its order.
    let pages = [1, 2, 3].map(id => spawn fetch(id)).wait()
    console.println("{pages}")

    // A group: many tasks, results in order of adding.
    var group = Group[Int]()
    for id in 0..5 {
        group.add(spawn fetch(id))
    }
    console.println("{group.wait()}")

    // Fire and forget.
    spawn detached fetch(9)
}
```

- A `Join` nobody waits for is waited at the end of its block, so no task is
  left behind by accident. In a loop that means one task at a time, which
  warns (`W1013`): `spawn detached` launches a task nobody waits for, as a
  server does for each connection, and a loop that gives its tasks,
  `let jobs = for x in xs { spawn f(x) }`, has them all to wait for at once.
- A task whose `Join` only a cycle of values that nothing uses any more still
  holds goes on with nobody waiting, and is cancelled as `main` ends, as a
  detached one; a panic that only that `Join` holds ends the program.
- An array of tasks is waited for whole: `ids.map(id => spawn fetch(id))`
  starts one for each element, and `wait()` on it gives every result in the
  array's order and cancels nothing, each keeping its own error; `cancel()`
  tells them all to stop and waits. Each uses the array up (`E1401` after).
- `waitOrCancel()`, on an array of tasks or a `Group` whose tasks can fail,
  gives `Array[T] ! E`: all the values, or the first error to happen, which
  cancels the others. `ids.map(id => spawn load(id)).waitOrCancel()?`
  passes that error on.
- Tasks of different types go in a tuple, waited for the same three ways:
  `let (page, user) = (spawn fetch(url), spawn load(id)).waitOrCancel()?`
  gives the values or the first error, which fails with the union of the
  tasks' errors, `! (HttpError | DbError)`; a task that cannot fail may sit
  beside those that can. `wait()` gives each result with its own type.
- `within tasks.limit(64) { ... }` (`import std.tasks`) bounds how many of
  the tasks a block starts are alive at once: a `spawn` in it waits for a
  place before its task exists. The tasks those tasks start are not counted,
  `spawn detached` takes no place, a limit kept in a value is shared by
  every `within` of it, and a `spawn` under nested `within`s of one limit
  takes one place of it. With a deadline:
  `within time.seconds(5), tasks.limit(64) { ... }`.
- A `Group` is for tasks added as the work goes and results taken as they
  finish: `group.next()`, or `for value in group { ... }`, which leaves the
  tasks still running in the group after a `break`.
- `job.cancel()` stops a task at its next wait and runs its `defer`s, which
  still do what needs no wait, as taking a free lock or sending to a channel
  with room, so shared state stays right. A wait a `defer` needs ends at once,
  and ends that `defer`. A call that brings something or takes a turn, as a
  read, a receive, a send to a channel, an accept or a lock, stops the task
  before the call if it was cancelled or its deadline passed. The line or
  message stays for the next caller. The task keeps what a finished call gave,
  so `let server = app.start()?` gets the `defer server.stop()` of the next
  line: write it there, as after some twenty calls more of a function value, or
  of a function that may wait, the task stops even so, and at the first of them
  while the program ends. One that only writes outward, as a print, a log line,
  a write, a `flush` or a `close`, stops it only when it had to wait and the
  cancel cut that wait, so a loop that only writes needs a
  `tasks.checkpoint()`. When `gzip.writer`, `zstd.writer` or `io.multiWriter`
  passes bytes to a child's input, cancellation and deadlines wait for that
  write or flush to finish. If the child never reads or closes its input,
  this can wait until the program ends. Keep the child reading while you
  cancel the writer, for example by draining its output in another task.
  A block that ends waits for its own tasks and processes, and there too the
  cancel cuts the wait, ends them and stops the task.
- A loop that computes without waiting is not interrupted, by a cancel or by
  the deadline of a `within`: call `tasks.checkpoint()` in it
  (`import std.tasks`), which stops the task there as a wait would and
  otherwise does nothing. In a loop of a few instructions a turn, call it
  every thousand turns: `if n % 1024 == 0 { tasks.checkpoint() }`.
  `tasks.cancelled()` asks without stopping, for a `defer` or to end with
  what there is.
- A checkpoint also lets the others run: when every worker is busy and tasks
  wait, the task that asks gives its worker away after about 10 ms on it and
  goes on at its next turn, so a loop that asks holds nobody up, with one
  worker either, and another task's cancel reaches it. Code that never asks
  gets a worker put beside it after about a tenth of a second, and cannot be
  cancelled before it ends: `workers added` in `tondo counters` counts those,
  and a loop that shows there wants a checkpoint.
- A panic in a task ends the program, unless the task was started in a
  `recover { ... }`, without `detached`: its panic stops that block, which
  cancels its other tasks (see `tondo guide errors`). The block's own task
  goes on until it can be stopped: at the latest its next wait or
  `tasks.checkpoint()`, sooner after a call the compiler kept as a call.
  Count on the wait and the checkpoint alone. A `defer` written right after a
  function of C, or after one of the library that gives something to close, is
  registered before it stops there, unless the task has made many such calls
  since that panic: it stops at one of them, so that a loop of them ends. A
  `recover` inside that ends gives its value alike. A function of yours that
  opens something and goes on working before it returns it makes a
  `sync.Atomic(false)` first, sets it last, and closes in a `defer` what it
  opened if that is still false.

A task that can fail is not dropped where it is made: nothing would read
its failure. Keep its `Join` and wait for it, `job.wait()?`, or handle the
failure in the task; `spawn detached` of such a call needs `_ =` before it,
to say the failure is dropped on purpose. `_ = spawn f()` is no way out, nor
is `let _ = spawn f()`: it drops the `Join` at once, so it waits for the task
right there (`W1026`). `let _job = spawn f()` does not drop the failure
either, and warns (`W1002`): `_ = job.wait()` does, where the work must be
done, and `job.detach()`, which lets the task go. A `Group` of tasks that can
fail is as their `Join`: read it, or write `_ = group.wait()`.

```tondo error E1303
type Order = {
    id: Int
}

fn save(order: Order): !String {
    if order.id == 2 {
        fail "order {order.id} could not be saved"
    }
}

fn main() {
    spawn save(Order { id: 2 })
}
```

`wait()` on tasks that can fail gives every outcome, each with its own
error, and cancels none: an array of results, not one result. For the
values or the first error, which cancels the rest, write `waitOrCancel()`.

```tondo error E1621
fn load(id: Int): Int ! String {
    if id == 2 {
        fail "item {id} is missing"
    }
    id
}

fn loadAll(ids: Array[Int]): Array[Int] ! String {
    let loaded = ids.map(id => spawn load(id)).wait()?
    loaded
}

fn main() {
    _ = loadAll([1, 2, 3])
}
```

`waitOrCancel()` stops at the first error, so it is for tasks that can
fail. On tasks that cannot, write `wait()`.

```tondo error E1620
fn double(n: Int): Int {
    n * 2
}

fn main() {
    let doubled = [1, 2, 3].map(n => spawn double(n)).waitOrCancel()
    _ = doubled
}
```

## Channels and select

```tondo
import std.console
import std.time

fn produce(out: Sender[Int]) {
    for n in 0..3 {
        out.send(n)
    }
}

fn main() {
    let (sender, receiver) = channel[Int](8)
    spawn produce(sender)
    for value in receiver {                     // until closed and empty
        console.println("{value}")
    }

    let (requests, inbox) = channel[String](1)
    let slow = spawn produce2()
    let event = select {
        let message = inbox.receive() => "message {message}"
        let n = slow.wait() => "done {n}"
        time.sleep(time.milliseconds(5)) => "timeout"
    }
    console.println(event)
    requests.close()
}

fn produce2(): Int {
    time.sleep(time.milliseconds(50))
    1
}
```

A `Sender` moves (the channel closes when its last sender goes); a
`Receiver` can be shared, and only senders close. A function given a
`Sender`, a `Join`, a `Group` or another value that is not `Copy` owns it: it
lets go of it as it ends, before its caller goes on, or where it gives it on;
one written `_` it lets go of before its body. `receive(timeout: d)`
gives `none` on time out. `sender.isAbandoned()` says no receiver is left,
for a producer to stop, and `channel[T](n, discardWhenAbandoned: true)`
makes `send` drop values nobody can receive instead of keeping or waiting.
`select` waits for the first ready arm; `else =>` makes it not wait.

## Shared state

`std.sync` has `Mutex`, `RwLock`, `Atomic`, `Semaphore`, `Once`, `Barrier`
and shared collections (`sync.Map`, `sync.Queue`…); `tondo api std.sync`.
A lock is let go when its closure returns, is cancelled or panics: a panic
that a `recover` stops leaves it free, never poisoned.

```tondo
import std.console
import std.sync

pub type Stats = { hits: Int }

fn main() {
    let stats = sync.Mutex(Stats { hits: 0 })
    let counter = sync.Atomic(0)
    let recording = for _ in 0..4 { spawn record(stats, counter) }
    recording.wait()
    console.println("{stats.get().hits} {counter.load()}")
}

fn record(stats: sync.Mutex[Stats], counter: sync.Atomic[Int]) {
    stats.update((s) { s.hits += 1 })
    _ = counter.add(1)
}
```

`sync.RateLimiter(100, per: time.seconds(1))` paces work: `allow()` says
whether one more may go now, `wait()` waits for its turn, and its copies
share it. `sync.retry(work, attempts: 5, when: e => e.isTransient())`
tries failing work again, waiting a random, doubling delay between tries.

## Pools and actors

`std.executor` bounds work: a pool runs at most `workers` jobs at a time
and keeps at most `capacity` waiting, so `submit` waits while it is full
(`trySubmit` fails instead). A job is an ordinary task: its `Join` is
waited for and cancelled as any. An actor owns state that one task changes,
a message at a time; `reference()` gives the handle to send to it, and the
end of the block that owns the actor stops it after its mailbox.

```tondo
import std.console
import std.executor

fn main(): !(executor.ExecutorError | executor.SubmitError | executor.SendError) {
    let pool = executor.pool(2, 8)?
    let squares = for n in 1..=5 { pool.submit(() => n * n)? }
    console.println("{squares.wait()}")
    pool.shutdown()

    let counter = executor.actor(0, 16, (total: var Int, amount: Int) {
        total += amount
        console.println("total {total}")
    })?
    let address = counter.reference()
    address.send(2)?
    address.send(3)?
    counter.stop()?
}
```

## Contexts

A value that belongs to the work that runs, as the request, the user or the
trace, is a `context`: any function reads it without a parameter.

```tondo
import std.console

context Request = {
    id: String = ""
    user: String? = none
}

fn greet(): String {
    let user = Request.user ?? "guest"
    "hello {user} ({Request.id})"
}

fn handle(id: String, user: String) {
    with Request { id, user: user }
    console.println(greet())
}

fn main() {
    handle("r1", "ada")
    console.println(greet())
}
```

- `with Request { field: value }` changes it from there to the end of the
  block, whichever way the block ends; several fields go in one `with`, and
  several contexts in lines one after another. A change never reaches the
  caller.
- A task takes the context of the point where it is spawned. A value set
  at the start of `main` is the whole program's, as a tracer or a
  configuration: there are no mutable globals.
- `Contexts.current()` captures every context as it is there, a `Copy` and
  `Send` value; `with captured` gives them back to the end of the block, in
  this task or another. A queue keeps them with each message, and its worker
  handles each with its sender's. A function cannot change its caller's
  contexts, but it can return the ones it would have, which the caller
  activates: `with tracer.startSpan("db.query")`.
- An initial value that is not a constant, as a compiled pattern, a pool
  or a `sync.Map`, is computed once, when the program first reads it, and
  every task then shares it: `words: Regex = Regex.compile(r"\w+")?`. This
  is where a program's or a library's shared values go. A `?` that fails
  there panics at that read, and the next one tries again. Fields are
  `Send` and `Copy`.
- A field marked `@log("request_id")` goes in every event of `std.log` and
  in a panic's report while it is set; one marked `@label` is a label of
  profiles. `log.Context` holds the logger that `log.info(...)` and the other
  functions of `std.log` write with.

`within limit { ... }` gives a block a deadline. Once it passes, the block
stops at a wait or before the next read, receive, send to a channel, accept,
lock or spawn under a limit, even if ready. Its `defer`s run, its tasks are
cancelled and the result is `err(time.TimedOut)`. If your reader builds one
item from several reads, keep each piece in the reader before asking for
the next. Resume with that same reader.

In the `defer`s of a cancelled task, as on SIGTERM, a wait ends at once,
but one inside a `within` goes on until
its deadline, also when the cancel comes while it waits, or when a limit
around the `defer` is over. The panic of another task of the block does the
same in any `defer`: it lets the `defer` end first. A library's `stop()`
that sends what it has left wraps the send in `within time.seconds(5) { ...
}`, and `defer tracer.stop()` is all its caller writes. A lock that another
task holds is such a wait, and an `Atomic` takes one too unless it holds an
integer of up to 64 bits, a `Bool` or a `Char`: `W1017` says where.

A program ended by a panic or a signal gives its cleanups five seconds in
all, counted from there, also those of the task that panicked, and not while
a debugger holds the program. The other tasks are cancelled once those of the
task that panicked end or run out of time, and have a second at least; not
those that a panic of their own ends too, whose cleanups go on in that same
time. A cleanup that needs longer says so with a `within`, which it has
whole, also while it waits for a task it cancelled, as in
`within time.seconds(30) { job.cancel() }`; what is left of the cleanups
then has five seconds more. A job that a cleanup starts then has that
cleanup's time, whatever its own `within`s say: put the `within` around the
wait for it. A second signal ends the program at once.
If the time runs out, a line on stderr says how many tasks had not ended and
where one was: `the cleanups ran out of time with 2 tasks not ended`.

What starts while a program cleans up, once `main` returned or after a panic
or a signal, works as any other task: a cleanup can make a request, or
`spawn detached` what it needs. Once the tasks that there were have ended,
those are cancelled and waited for in turn, and so once more; a task
detached in that last round does not start, and a call of the library that
needs one, as `App.start` or `fs.watch`, ends the `defer` it is in there. So
a worker that starts itself again in its `defer` ends with the program. Do
not have a cleanup wait for such a chain to end: it goes on while the
cleanup does.

The end of the program cancels every task, also one that a cleanup waits
for. A task cut short so has no value to give, and a wait for it ends that
`defer`; one that gives `Unit` lacks none, so its wait goes on, and
`worker.wait()` followed by `flush()` does both.

```tondo
import std.console
import std.time

fn fetch(): String {
    time.sleep(time.seconds(10))
    "page"
}

fn main() {
    match within time.milliseconds(100) { fetch() } {
        ok(page) => console.println(page)
        err(timedOut) => console.println("{timedOut}")
    }
}
```

- A block of type `T` gives `T ! time.TimedOut`; one of `T ! E`, `T ! (E |
  time.TimedOut)`, which `?` passes on. A computation that does not wait is
  not stopped. In a function generic in `E`, whose result cannot be written
  so, `match` turns it into an enum: `err(time.TimedOut(_)) => fail
  Late.TimedOut` and `err(E(error)) => fail Late.Failed(error)`.
- Tasks the block starts see the deadline (`time.deadline()`,
  `time.remaining()`), and a detached task does not. A `recover` lets a
  deadline go through, and a `within` lets a panic go through.
