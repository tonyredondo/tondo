# Debugging

`tondo debug` is a debugger for Tondo programs that speaks Tondo: its
values are printed as the language writes them, its conditions are
expressions of the language, and it knows about tasks, channels and
results. It runs in a terminal, behind an editor, and for a coding agent,
and it can go backwards. The sessions on this page were run, on the small
program of [the daily loop](daily.md), and are shown as they went.

- [A session](#a-session)
- [The commands](#the-commands)
- [A test, in the order that fails](#a-test-in-the-order-that-fails)
- [Backwards: a recorded run](#backwards-a-recorded-run)
- [What a panic says](#what-a-panic-says)
- [A release build that gives another result](#a-release-build-that-gives-another-result)
- [A failure somewhere else: dumps](#a-failure-somewhere-else-dumps)
- [A program that is running](#a-program-that-is-running)

## A session

The program counts the words of a file. A breakpoint with a condition
stops it where a particular word is counted:

```text
$ tondo debug .
the program waits before main: set breakpoints, then `continue`
> break src/main.to:11 if word == "not"
breakpoint 1 at src/main.to:11
> continue
task 1 stopped at src/main.to:11 in count (breakpoint 1)
   11 |         counts[word, default: 0] += 1
> locals
text: String = "To be, or not to be: that is the question.\n"
counts: Map[String, Int] = ["to": 1, "be": 1, "or": 1]
each: String = "not"
word: String = "not"
> print counts.length()
counts.length(): Int = 3
> stack
#0 src/main.to:11 in count
#1 src/main.to:19 in main
> next
task 1 stopped at src/main.to:9 in count (step)
    9 |     for each in text.words() {
> print counts
counts: Map[String, Int] = ["to": 1, "be": 1, "or": 1, "not": 1]
```

- `tondo debug` takes a file, a project, an executable built with
  `--debug`, or a running debug build by its process ID or name. It builds
  what it needs.
- Values are shown with their types, as literals of the language. A map is
  a map, an option is `some(3)` or `none`, and a record is its fields: there
  are no pointers to follow and no internals of a collection to read.
- A condition is an expression: bindings and their parts, literals,
  arithmetic, comparisons, `and`, `or`, `not`, and methods that only read,
  as `length()`, `isEmpty()`, `contains()` and `startsWith()`. Conditions
  and `print` read values and never run the program's code.
  One of over 5,000 names, numbers and signs, or with over 50 parentheses,
  brackets, `not` or `-` one inside another, is refused with a message.
- Steps go over the standard library's code unless `steps all` says
  otherwise, and a step that leaves a function says what it returned.

## The commands

```text
break src/main.to:12 [if count > 3 and name != ""] [hits 5] [log at {i}: {total / i}]
break fn parse   watch total   delete <id>   catch panic bounds error ConfigError
continue   step   next   finish   steps all   pause   wait
record   back 3   forward   reverse   record off
locals   print items[i + 1].name   print total / count   children items 100 50
set count count + 1   set user.age = 37   context   stack   frame 1   task 2
tasks   blocked   cancel 2   reload   restart   goto 12   call total(items)
break on spawn|send|receive|lock|request|recover|wait 100
```

| | |
| --- | --- |
| `break <file>:<line>` | a breakpoint, with a condition (`if`), a count (`hits 5`), or a message instead of a stop (`log`) |
| `break fn <name>` | where a function begins |
| `break on spawn`, `send`, `receive`, `lock`, `request` | where the program does a kind of thing |
| `catch panic`, `catch error <Type>` | where a panic starts; where an error starts, a `fail` or a `?` |
| `watch <binding>` | stops when a value changes |
| `step`, `next`, `finish`, `until 30` | into, over, out, and to a line |
| `locals`, `print <expression>`, `children items 100 50` | what the line can use; one value; a page of a large one |
| `context` | the program's contexts, and the `with` that set each field |
| `stack`, `frame 1` | the calls, and looking at another one |
| `tasks`, `task 2`, `blocked` | every task, also those that wait or are inside a call of C; one of them; who waits for whom |
| `set count = 3` | changes a binding |
| `snapshot` | everything about a stop at once: why, every frame with its bindings, the other tasks, the last lines run |

`locals` gives more than the function's bindings: also what a closure
captured, and the bindings of the functions it is written in that are on
the stack.

`tasks` answers once the stop holds every task: each is at a line, waits,
or is inside a call of C, where it stands as still as one that waits until
the call returns. It is listed where it called C, and `stack` shows its
frames from there:

```text
> tasks
task 1 at napped.to:16 in main (breakpoint 1)
task 2 at napped.to:8 in napper (in a call of C)
> stack 2
#0 napped.to:8 in napper
   spawned at napped.to:14 in main
```

A task that has not got there after a second, as on a busy machine, is
listed as `on its way to a stop`: ask again. The tasks a stop holds keep their
workers, so when the program has more tasks than workers, some may not have
begun, and none does while the program stands. Such a task is listed with where
it was spawned, and starts once the program goes on:

```text
task 3 spawned at way.to:14 in main (not begun: it waits for a worker)
```

Tasks that come to a breakpoint together stop one after another: the others
show as `held` in `tasks`, and each `continue`, or a step, goes to the next.

A logpoint needs no stop and no rebuild. `tondo logpoint <name>
src/main.to:11 "{word}: {counts.length()}"` writes a line each time a
running program passes there.

## A test, in the order that fails

When `tondo test` finds an order of tasks in which a test fails, it prints
the command that debugs it in that order
([Testing](testing.md#tests-that-start-tasks)):

```text
debug it in that order: tondo debug --test bank::unit::bank::depositsAddUp --schedule at:0*15
```

The order is fixed, so the bug is there every time. `tasks` shows what
each task was doing, and `break on lock` or `break on send` stops where the
tasks meet.

`tondo debug --test <id>` on a fuzz test that failed stops where it fails,
with the input that broke it.

## Backwards: a recorded run

`tondo run --record` keeps a run: what the program read, the time it saw,
and the order of its tasks. The recording is a directory, to copy
anywhere. It holds the program's whole environment, with the tokens that are
in it, and so only your user can read it: look at what it has before you give
it to someone. Recording again into a directory replaces the recording there.

A file that the program maps, as SQLite does with a WAL, is kept as it was
when it was mapped. The replay does not see what another process, a `write`,
an `mremap`, or another map of the same file changes in it later. At a map of
a device, of shared memory or of more than 256 MB, or where the program lets
go of pages of a private one with `madvise`, the replay ends and says so. A run that a read past the end of the file ended goes past that read in
its replay, with a zero, and ends at the program's next call.

```text
$ tondo run --record run.rec
to 2
be 2
...
tondo: the run is recorded in run.rec: `tondo debug --replay run.rec` runs it again
```

`tondo debug --replay` runs it again, the same each time, and can ask the
questions that a debugger going forwards cannot. Here the map is looked at
when `count` returns, and then asked where it came from:

```text
$ tondo debug --replay run.rec
> break src/main.to:13
breakpoint 1 at src/main.to:13
> continue
task 1 stopped at src/main.to:13 in count (breakpoint 1)
   13 |     counts
> print counts
counts: Map[String, Int] = ["to": 2, "be": 2, "or": 1, "not": 1, "that": 1, "is": 1, "the": 1, "question": 1]
> why counts
task 1 stopped at src/main.to:11 in count (`counts` became ["to": 2, "be": 2, "or": 1, "not": 1, "that": 1, "is": 1, "the": 1, "question": 1] on this line)
  `counts` was ["to": 2, "be": 2, "or": 1, "not": 1, "that": 1, "is": 1, "the": 1], from src/main.to:11 in count (probe 1059)
  `word` was "question", from textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 1320)
   11 |         counts[word, default: 0] += 1
```

`why counts` went back to the line that gave `counts` its value, and its
causes say where each binding that line read got its own. `counts` got it
on this same line, a turn of the loop before. `word` came from a call, so
its cause is the line that computed it, inside the function that was
called. Asking `why` of one of them goes a step further back. The program
is as it was at that moment, so `locals` and `print` work there, and `back`
goes on from it:

```text
> locals
text: String = "To be, or not to be: that is the question.\n"
counts: Map[String, Int] = ["to": 2, "be": 2, "or": 1, "not": 1, "that": 1, "is": 1, "the": 1]
each: String = "question."
word: String = "question"
> timeline word
"to"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 74)
"be"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 202)
"or"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 295)
"not"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 423)
"to"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 523)
"be"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 649)
"that"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 796)
"is"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 896)
"the"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 1024)
"question"  at textutil/src/clean/clean.to:3 in closure in textutil.clean.word (probe 1320)
> back 1
task 1 stopped at src/main.to:10 in count (1 line back)
   10 |         let word = clean.word(each)
> first counts.length() > 2
task 1 stopped at src/main.to:11 in count (the first time `counts.length() > 2` holds, after this line)
   11 |         counts[word, default: 0] += 1
```

| | |
| --- | --- |
| `back 3`, `forward`, `reverse` | lines back, forward again, and running backwards to a breakpoint |
| `why <binding>` | the line that gave it its value, with where each thing that line read came from |
| `origins <binding>` | `why`, followed all the way back to what the program read |
| `timeline <binding>` | every value it took, and the line that gave each |
| `first <condition>`, `last <condition>` | the line after which it first, or last, held |
| `ran src/main.to:12 total` | each time a line ran, with a value |
| `seek <probe>` | goes to any of the moments the others named |
| `diff 120` | what changed since a probe, task by task |

A replay changes nothing outside itself: what the program did to files, to
other processes or over the network comes from the recording. A program
with C of its own replays too. What that C does before `main`, after it or
on threads of its own is in no recording, and it runs again: reading,
printing and working in memory go on, and anything else, as writing a
file or taking a port, ends the replay before it happens, with a line that
names the call. So does a call that a recording does not have, as
`shm_open`. What C reads of its standard input with `scanf` or `getchar` is
read again, so give the replay the input that the run had. A signal that C
sends its own program runs C's handler again, but one that came from another
process, or for the end of a child, does not come. Two things pass unseen: a
function that C finds by name with `dlsym`, and what a shared library calls.

`tondo run --record run.rec --last 5m` keeps only the end of a run, for a
server whose failure comes after hours. Once the program maps a file, or
memory that processes share, it keeps all that follows.

When a run recorded with `--last` fails, `report.txt` in the recording says
where it ended, what its frames held, and where up to five of the values that
its last line reads came from, an index first, or that this is not known.
There is none when what was kept took the processor for more than twice
`--last` and more than ten seconds, as writing it would take as long again: a
line says so, and how to replay it.

`tondo debug --compare a.rec b.rec` takes two recordings of the same build, as
one that passed and one that failed, and says where they part.

The replay of a run that ended in a panic or a deadlock says where the run
left its dump, and leaves no other.

In a session that is not a replay, `record` starts keeping each line the
tasks run, with its bindings, and `back` and `forward` go through them
while the program is stopped. Of a value whose text is longer than 4 KiB it
keeps the start: `why` and `timeline` find the lines that changed it, and
what asks for one of its parts, or for its length, says that a replay knows
it.

## What a panic says

A bug stops a program with a panic, and the report is meant to be enough
on its own: a code, the words, the place, and the calls that led there.

```text
$ ./orders
panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end
 --> orders.to:8:16
stack:
  total  orders.to:8:16
  main   orders.to:15:23
tondo runtime: a dump of the program is in dumps/orders-3573589.dump.json
```

`tondo explain P0001` says what the code means and what usually causes it.
A release build reports the same, with the same lines: the checks are not
a feature of debug builds. With `TONDO_PANIC_FORMAT=json` in
its environment a program writes the report as JSON, for a log pipeline.

A crash below the language has its report too, and ends the program by its
own signal: a stack overflow, a read of memory that is not there in
`unsafe` code, and the ways C ends a program on purpose, an abort or a
trap. A program that gives the same block back to C twice:

```tondo
import std.console
import std.ffi

fn main() {
    console.println("allocated")
    unsafe {
        let block = ffi.allocate[Byte](4096)
        ffi.free(block)
        ffi.free(block)
    }
}
```

```text
$ ./twice
double free or corruption (top)
allocated
fatal: SIGABRT: the program aborted, inside a function of C
stack:
  ffi.free  <std>/ffi.to:354:5
  main      twice.to:9:9
tondo runtime: a dump of the program is in dumps/twice-3160884.dump.json
tondo runtime: the fault is in ffi.free < tondo_main < tondo_runtime::tasks::trampoline
```

The first line is the C library's own. The second is the program's: it had
printed `allocated` and the line was still waiting to be written, so the
runtime writes it out before its report, and what a program said last is not
lost with it. Then what happened, the calls of the program that led there,
where the dump is, and the functions the fault was in, the program's by
their own names and the runtime's by theirs. The status is the signal's, 134
here, which is what a shell or a supervisor reads. On macOS the system's
allocator ends such a program with an abort or with a trap, by how it finds
the block, and the report names which: of a trap it says `SIGTRAP`, and that
C and the allocator use one to end a program on purpose.

The report waits for nothing. The thread that faulted may hold any lock, of
the C library, of the allocator or of the runtime, as it does when C's
`free` finds the block freed twice, or when a destructor faults as the
program exits; so what could meet a lock that is held, as reading the
values for the dump, is done by a copy of the process that ends at its
deadline, and the program ends with what could be written. A fault inside
the report itself ends the program at once, by the first fault's signal,
and a report that has not finished in thirty seconds ends it the same way
with the line `tondo runtime: the crash report did not finish in 30 s`. On
macOS, a fault outside the program's own code leaves the dump without the
values of the bindings, since reading them there could wait for a lock the
fault holds: the report says so in a line, and the dump in
`values_left_out`.

A lock held by another thread as the copy is made would stay held in the
copy for ever. So the runtime first takes the locks the copy needs, those of
the lists of tasks and threads it reads and those a free or an allocation
takes, and waits 50 ms for them at most, or 2 s after a fault: when a thread
keeps one that long, no copy is made, and `values_left_out` names the lock.
It says so too when the system could make no copy, with the system's error.
A copy that has not
ended at its deadline is ended: the dump keeps the values that came whole
and says in `values_cut` what the copy was doing then, which on Linux is
whether it ran or slept, the processor time it had, and the lock or the
system call it waited in; under an emulator the call is the emulator's, and
is not told.

After a fault the thread that faulted may hold a lock itself, and would
wait for itself. So before it reads the tasks the runtime asks for the
locks that guard them, the scheduler's queue and the lists of tasks and
threads, and waits 2 s for them at most: enough for one that other
threads take in turns to come, even on a busy machine. When one does
not come the dump is written without what they guard: `tasks`, `unread` and
`counters` are empty lists, `scheduler` is `null`, and `values_left_out`
names the lock. The summary of `tondo dump read` then says `tasks: not
read`. In a debug build it asks so for the locks of the objects too, and
without them `objects_missing` says why.

Every other lock that a dump reads under has the same 2 s, and only what it guards is
left out, each with its reason. A collection that has not ended by then goes
on beside the dump, which in a debug build leaves the objects out. Without
the list of the errors nobody read, `unread` is empty and `unread_missing`
says why. The counters of a lock that does not come are missing from
`counters`, and `counters_missing` names the lock: the program's own, the
processes it started, its sockets and files, or the memory kept for regions.

The contexts of the tasks are missing from the dump of a fault, as showing them
runs the program's code, and with `TONDO_DUMP_VALUES=off`: no task has the key
`contexts`, and `contexts_missing` says why. A dump made from a system core has
neither those nor the locks, with `contexts_missing` and `locks_missing`. An
empty list says that a task has none.
The results of the errors nobody read are shown by the copy that reads the
values, so a dump without that copy lists them with no `result`.

A signal may end a program as it writes an error. The report and the dump then go
to the error output all the same, after an error that another thread is writing
when that one ends in a moment.

`tondo dump read` gives either reason in a line that begins `no values:`,
or `values cut short:` when the dump kept some of them. `locals` and `print`
give it as well: as their answer when the dump has no values, and after
their own when a binding is not among those it kept.

## A release build that gives another result

A debug build and a release build are the same program: what one prints
the other prints, unless the program depends on the time or on the order
its tasks run in. When only the release build gives a wrong result, the
cause is the compiler, and one thing that only a release build has is
regions: the memory of a scope, let go of at once when the scope ends
([Performance](performance.md#what-a-region-takes)). A value that the
compiler put in a region it outlives does not fail. It reads what the next
region wrote in its place, which is often a value of the same shape, and
the program goes on with data that looks right.

`TONDO_CHECK_LIFETIMES=1` in the program's environment makes it fail. The
memory of each region that ends becomes unreadable and its addresses are
not used again, so the first read of such a value is a fault, and the
report says what it is and the line that read:

```text
$ TONDO_CHECK_LIFETIMES=1 ./slices
fatal: SIGSEGV: invalid memory access at 0x7e5839008238, in the memory of a region that ended: the compiler put a value in a region it outlives, a bug of tondo's
stack:
  main  slices.to:9:21
```

That report is of a bug mended since, in a loop that assigned to a slice
of an array. The check is the runtime's, so the release executable that
gave the wrong result takes it as it is, with nothing built again. `tondo
test` gives the variable to the tests it runs, as it gives them the rest
of its environment, and a build gives it to the programs it runs to
compile, the derive providers and the generators of
[Metaprogramming](../language/17-meta.md), which otherwise start with an
empty one.

Its price is by region that ends: a page of memory that is new, and two
calls to the system. A program that builds a tree of thousands of nodes in
each region ran twice as slow with it. A loop of three million turns that
makes an array of three numbers in each went from 0.02 s to 4 s. It is a
check for the run that shows the wrong result, not one to leave on.

`--no-lifetimes` builds the program without regions, every value on the
heap as a debug build has it, and `lifetimes = false` under `[build]` in
`tondo.toml` does so for every build of the project:

```text
$ tondo build --no-lifetimes
$ tondo test --no-lifetimes
```

A wrong result that goes away without them is the regions', whether or not
the check found the read. It is also the build to go on with meanwhile: it
is slower only where regions were faster
([Performance](performance.md#what-a-region-takes)). Either way the bug is
tondo's, to report with the program or the smallest piece of it that shows
the result.

## Memory touched after it was freed

A program of Tondo never touches memory it freed: each object goes when its
last reference lets go of it, and nothing that could reach it is left. When
it happens all the same, a bug of the runtime's or of C code the program
calls, the touch itself goes by unseen. What shows is a crash later and
elsewhere, often inside the allocator as the program ends, once in a few
hundred runs, and the report names whatever touched the memory last, not
the code that wrote to it after it was freed.

`TONDO_HEAP_CHECK=1` in the program's environment, or `tondo test
--heap-check` for the tests, makes the first touch the failure. Each block
the program allocates takes pages of its own, and no address is given
twice. A block that is freed becomes unreadable, and the stack that freed
it is kept. The first read or write of it after, as a count kept or let go
of an object that went, faults there, in every run that makes it, and the
report says how far into the block it was, the block's size, the stack
that touched it, and, under `freed at`, the stack that freed it:

```text
$ TONDO_HEAP_CHECK=1 ./tasks_wait_or_cancel_rounds
fatal: SIGSEGV: invalid memory access at 0x7b1a01f7f000, 0 bytes into a block of 640 bytes that was freed: a bug of tondo's, or of C code the program calls
stack:
  main  tasks_wait_or_cancel_rounds.to:16:22
freed at:
  prelude.waitOrCancelTasks[Int, String]  <std>/prelude.to:897:5
  main                                    tasks_wait_or_cancel_rounds.to:16:22
tondo runtime: the fault is in tondo_rt_join_release < tondo_glue_release_3 < tondo_rt_array_release < main < tondo_main < tondo_runtime::tasks::trampoline
tondo runtime: the block was freed in tondo_rt_group_release < prelude.waitOrCancelTasks[Int, String] < main < tondo_main < tondo_runtime::tasks::trampoline
```

That report is of a bug mended since, in which a group freed the tasks of an
array that `waitOrCancel()` gathered while the array still held them: the
array let go of a task already freed. Without the check the same program
crashed somewhere else, or not at all. The first word of a block is the
count of the object in it, so 0 bytes into it is a reference kept or let go
of. The lines that begin `tondo runtime:` name the functions of the runtime
on both stacks, where the program has none to show. With
`TONDO_PANIC_FORMAT=json` the report gives the same as `freed`, with
`offset`, `size` and `stack`.

The check is the runtime's, so the executable that crashed takes it as it
is. Without the variable it costs nothing: the allocator already reads a
word of flags at each call, and the check is one of its bits. With it, each
block alive holds a page of memory, 16 KiB on Apple's processors, and each
allocation and each free calls the system. So it checks up to 65,536 blocks
alive at once, and says once that the ones past it go unchecked;
`TONDO_HEAP_CHECK_BLOCKS` raises the bound, as far as the memory and the
system's count of mappings allow (`vm.max_map_count` on Linux). It covers
what the program allocates on the heap. Regions have their check of their
own, above.

## Every check at once

A crash or a hang whose cause is not yet known runs again, on the same
build, with `TONDO_CHECKS=1` in its environment, or its test with `tondo
test --checks`. That turns on together the checks of the runtime that need
no other build: the heap's and the regions' lifetimes, above, the
scheduler's, and the order in which tasks take locks, where a cycle fails
with `P0019` even under `TONDO_LOCK_ORDER=off`. Each task also keeps its
last waits and wakes, which a dump shows, and `tondo blocked` for the
tasks it lists ([What it waits for](observing.md#what-it-waits-for-blocked)).
`TONDO_HEAP_CHECK_BLOCKS` still bounds the heap's check, and a line on
standard error says when blocks or regions went unchecked. An order of
tasks chosen with `--schedules`, a recording or a replay leaves the
scheduler's check out and the others on. Leave it out when measuring.

## A failure somewhere else: dumps

The last line of that report matters when the program is not on the
developer's machine. A program that panics, faults or deadlocks leaves a
dump, with the values each task held when it ended. `TONDO_DUMP` says
where, a directory or `stderr` for the logs of a
[container](observing.md#in-a-container) or of CI; `~/.cache/tondo/dumps`
keeps the latest by default. The dump is a file to attach to an issue.

```text
$ tondo dump read dumps/orders-3573589.dump.json why
it stopped at a panic
  panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end
   --> orders.to:8:16
what came last:
     0 us ago  task 1 panicked: panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end at orders.to:8:16

$ tondo dump read dumps/orders-3573589.dump.json locals
orders.to:8 in total
order: Order = Order { id: 7, lines: [10, 20] }
```

The values are there, so the failure can be made into a test. `tondo dump
test` writes it:

```text
$ tondo dump test dumps/orders-3573589.dump.json
// From a dump: panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end
test failedInTotal {
    let order = Order { id: 7, lines: [10, 20] }
    _ = total(order)
}
```

That test fails as production did, on the developer's machine, before any
fix is written, and passes once the bug is gone. With `tondo test --bisect`
it also finds the commit that brought the bug.

What a dump holds depends on the build. One made with `--debug` keeps every
value of every frame. A Release build keeps none on purpose, and its dump
has what is still in place when the task stops: at a check that fails, of
bounds, of an overflow or of a division by zero, the values that the
function's code still held. This function fails in its third turn:

```tondo
import std.console

type Order = { id: Int, lines: Array[Int] }

/// What the order comes to, with a discount on each line.
fn total(order: Order, discount: Int): Int {
    var sum = 0
    let count = order.lines.length()
    for index in 0..=count {
        let line = order.lines[index]
        sum += line - discount
    }
    sum
}

fn main() {
    let order = Order { id: 7, lines: [10, 20] }
    console.println("{total(order, 1)}")
}
```

```text
$ tondo build bill.to -o bill
$ TONDO_DUMP=dumps ./bill
panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end
 --> bill.to:10:20
stack:
  total  bill.to:10:20
  main   bill.to:18:23
tondo runtime: a dump of the program is in dumps/bill-138607.dump.json
$ tondo dump read dumps/bill-138607.dump.json locals
bill.to:10 in total
order: Order = Order { id: 7, lines: [10, 20] }
discount: Int = 1
sum: Int = 28
index: Int = 2
```

`count` and `line` are not there: by that point the code had let go of
them. Which values it still holds is a matter of the machine code, so an
arm64 build of this program may keep others than this one, of x86-64; what
a dump shows is right on both. A value that is always the same constant,
as `discount` here, is shown though the code keeps it nowhere. Built with
`--debug`, the same failure leaves them all:

```text
$ tondo build bill.to --debug -o bill
$ TONDO_DUMP=dumps-debug ./bill
...
$ tondo dump read dumps-debug/bill-138655.dump.json locals
bill.to:10 in total
order: Order = Order { id: 7, lines: [10, 20] }
discount: Int = 1
sum: Int = 28
count: Int = 2
index: Int = 2
line: Int = 20
```

The values of the Release dump cost nothing while the program runs: its
code is the same, and the dump reads what is still where the code left it.
This one holds both arguments of `total`, so `tondo dump test` writes the
test from it too; a tool that needs a value the dump lacks says which, and
that a build with `--debug` keeps them all.

A service leaves many dumps, most of them of the same few failures:

```text
$ tondo dump group dumps
1 x 82a9ef60757d panic
  panic[P0001]: bounds: index 2 is out of bounds for an array of length 2: valid indices are 0 to 1, and -2 to -1 from the end
  at orders.to:8 in total
  the last: dumps/orders-3573589.dump.json
```

| | |
| --- | --- |
| `tondo dump read <dump> why` | what went wrong, as far as it can tell |
| `tondo dump read <dump> stacks` | the tasks, by the stack they share |
| `tondo dump read <dump> locals` | the bindings of a frame |
| `tondo dump test <dump>` | a test that fails as the dump did |
| `tondo dump test <dump> --bench` | a benchmark of the call a frame was in, with its values ([Performance](performance.md#is-it-slower-benchmarks)) |
| `tondo dump diff a.dump b.dump` | what changed between two dumps |
| `tondo dump group <dir>` | the dumps by the failure they are, the most frequent first |
| `tondo dump trend <dir>` | what keeps growing over dumps: a leak, by its line |
| `tondo dump issue <dir> <id>` | a failure written as an issue |
| `tondo dump <pid>` | a dump of a program that is running, without stopping it |

`why` and `tasks` also name a task that ended with an error nobody had
read, which is often what the tasks that wait were waiting for
([Deadlocks](../language/13-tasks.md#deadlocks)). `tasks` says of a ready
task where it waits for a worker, and `why` names as lost one that a dump
taken on demand saw ready in the same place through a hundred looks while a
worker slept or waited for the network's events: a wake the scheduler lost,
which is a defect of Tondo's to report with the dump
([Observing](observing.md#what-it-waits-for-blocked)).

A dump keeps the first 4 KiB of each value, and a hash of the whole.
`tondo dump diff` names a value that changed only after that start, and says
that the change is not in what it shows. Of a value too deep to be written
whole, and of a dump from an older `tondo`, which has no hash, it says that
the value may have changed.

A field marked `@secret` shows as `<secret>` in dumps and in the debugger.

A dump may come from a machine that is not yours, and it names the files of
its program. `tondo` uses those names only as a build writes them, relative
and with no `.` or `..`, and reads the files below the directory they belong
to, without following a link out of it. It does the same with a recording
and an executable. `tondo dump test` runs in the directory of the program's
sources and writes the test below it; it fails if the dump names a file
anywhere else.

## A program that is running

`tondo debug <pid>` attaches to a debug build that is running, and
`--via` reaches one on another machine or in a container, where `tondo` is
installed too:

```text
tondo debug --via "ssh api-3" api
tondo debug --via "docker exec -i box" 4721
```

The program goes on while you write a command, and what happens to it shows as
it comes: a stop at a breakpoint, a logged message, and its end, with which the
debugger ends too.

A program in a container whose image has no `tondo` is debugged from a
container beside it: [A running program](observing.md#in-a-container) has
the commands.

A live build, `tondo run --live`, goes one step further: at a stop,
`reload` changes the program's code to what is in the files now, and the
session goes on with its state. A breakpoint's condition there is compiled,
and may call the program's functions, also those that wait. One that waits
for good ends when its breakpoint is deleted, or the debugger leaves, and its
task goes on as if it did not hold; one that computes for good, with no wait,
does not end. While a run is
recorded or replayed, a condition fails that waits, prints, uses the
terminal, asks for signals, uses the network, or a file or a database that is
open, or starts or signals a task or a process: its calls are not of the
recording, and would leave the run another. `reload` compiles the condition for the new code,
which comes in with it, so that no task passes the breakpoint meanwhile; when
one no longer compiles, `reload` says so, and that breakpoint does not stop in
the new code.

For a program that should not be stopped at all, the next chapter:
[A running program](observing.md).
