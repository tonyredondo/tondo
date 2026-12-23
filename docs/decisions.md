# Design decisions

Short records of decisions that shape the implementation. Each entry states
the decision and why; the specification remains the authority on language
behavior.

## 2026-10-21 — Native-first restart

The implementation starts over from the specification. The previous one was
built around a bytecode VM, with native compilation as a later addition, and
did not produce native executables. This one compiles to native code from the
first milestone and grows in vertical slices.

## 2026-10-21 — Cranelift and `cc`

Code generation uses Cranelift (`cranelift-object`) for fast compilation and a
pure-Rust toolchain. The system C compiler links objects with the runtime. A
self-contained linker is future work (H12).

## 2026-10-21 — `run` compiles, like `go run`

There is no interpreter: `tondo run` builds a native executable, caches it by a
fingerprint of the compiler and the source, and executes it. One backend means
one semantics, so what runs is what ships.

## 2026-10-21 — Runtime in Rust, embedded in the compiler

The runtime is a dependency-free Rust crate compiled as a static library by the
compiler's build script and embedded with `include_bytes!`, so a single `tondo`
binary is enough to build programs. `unsafe` is allowed in the runtime crate:
it owns allocation, reference counts and the private ABI with generated code.
Executables link with `--gc-sections` and without debug info from the standard
library (a hello world is about 430 KB).

## 2026-10-21 — Reference counting with explicit MIR operations

Managed values (strings for now) are reference counted. Lowering inserts
`Retain`/`Release` into MIR: parameters are borrowed, call results are owned
temporaries released at the end of their statement, bindings release at scope
exit and on every early exit. Each conditionally evaluated region has its own
temporary frame, so cleanup only touches initialized values. Counts are atomic
because `spawn thread` will share values. Copy-on-write collections (H1) reuse
the same counts. Only types that can reach `Ref[T]` can form cycles, so the
cycle collector, when it comes, only needs to track those.

## 2026-10-21 — Stackful tasks for async

Tasks will run on their own small stacks (H5). Tondo's implicit waiting and
inferred `suspends` then need no state-machine transformation, loans stay valid
across suspension because stacks do not move, and stack traces stay ordinary.
The costs are per-task stack reservations and a small context switch per
architecture.

## 2026-10-21 — `ok`, `err` and `some` are contextual

They construct `Result`/`Option` only when followed by `(`, so `ok` and `err`
remain usable as variable names, which programmers and LLMs coming from Go use
constantly. `none` stays reserved because a binding named `none` in a pattern
would silently match everything. `Some`/`None`/`Ok`/`Err` produce errors that
name the canonical form. See language spec 5.5.

## 2026-10-21 — Aggregates live in memory

Tuples and records have a C-like layout in declaration order. Locals of
aggregate type get stack slots; aggregate parameters are passed as pointers to
the caller's memory (parameters are immutable and borrowed), and aggregate
results are written through a pointer the caller passes first. Newtypes share
the representation of their value. MIR addresses fields through places
(`local` plus a field path); retain and release recurse through the counted
components of a type. This keeps code generation direct; scalar replacement of
small aggregates is a possible later optimization.

## 2026-10-21 — Enums, boxes and glue functions

Enums store a tag (one byte up to 256 variants) followed by a payload area
shared by all variants; payload-free enums are plain scalars. Recursive types
need indirection (9.10): every cycle of inline storage passes through a
nominal type, so the edge into a nominal type of the same cycle is stored as
a box, a reference-counted heap cell. Copies share boxes and a write through a
box first makes it unique (copy-on-write), which preserves value semantics.
Retain and release of structs are emitted inline and stop at boxes and enums,
which use generated per-type glue functions; the runtime calls the release
glue when a box dies. Productivity is a least fixed point, so only recursive
types without any finite value are rejected (E1107).

## 2026-10-21 — Exhaustiveness with witnesses

`match` exhaustiveness and unreachable arms use Maranget's usefulness
algorithm. Errors name a value that is not covered, such as `Shape.Point` or
`(false, true)`, which gives the programmer (or an LLM) the exact arm to add.

## 2026-10-21 — Displaying floats

A displayed float is the shortest decimal that reads back as the same value
and is always distinguishable from an integer: `1.0`, `0.1`, `1e-7`, `1e21`,
`NaN`, `inf`, `-inf`. The standard library specification (10.6) now fixes this
together with the text of displayed collections.

## 2026-10-21 — Narrow arguments to the runtime are extended

Calls into the Rust runtime mark 8- and 16-bit integer parameters as
zero-extended. LLVM, which compiles the runtime, assumes the caller extended
them to 32 bits; without it a `Bool` with garbage high bits printed `fals`.

## 2026-10-21 — One vocabulary for collections

Collection methods are intrinsic and need no import. Each operation has one
name everywhere: `length` and `isEmpty` on every collection, `push`/`pop` at
the end of `Array` and `Deque`, `get` for positions (`get(0)` and `get(-1)`
observe the ends), `clear` on all of them. `push` cannot fail: running out of
memory is resource exhaustion, not a recoverable error. Queues use `Deque`,
whose `pushFront`/`popFront` are amortized constant time; arrays only offer
`insert(at, value)` and `removeAt(at)`. Names from other languages (`append`,
`size`, `peek`, `enqueue`, `put`, `containsKey`...) are rejected with the
canonical replacement in the message. See standard library spec 10.2.3.

A deque shares the array's representation: the header records where the
elements start, and the deque keeps them in the middle of storage at least
twice their size, so both ends have room. Arrays always start at 0, so their
generated code never reads that field.

## 2026-10-21 — Lifted arithmetic in the runtime

`+ - * / %` over arrays (10.6) call one runtime function that receives both
operands, their array depths and the number type. It checks the whole shape
first (`P0006`) and then computes in order with the checked scalar rules, so
panics match the scalar operators. `a += b` builds the new array and then
stores it, which gives the strong guarantee for free. A slice assignment of a
different length also panics with `P0006`: 10.5 requires equal lengths but
does not name the panic.

## 2026-10-21 — Unions are anonymous enums

A union type is normalized when it is built: nested unions are flattened,
`Never` and duplicates disappear, and members are sorted by name, so
`A | B` and `B | A` are one type with one layout. Its value is an enum with
one variant per member, which reuses the enum layout, boxes for recursive
members, glue functions and Maranget's exhaustiveness (a missing member is
reported as `Int(_)`). A value is injected only when its type is exactly a
member; an unsuffixed literal takes the only integer or float member, and
`none`/`some`/`ok`/`err` the only option or result member. `?` widens an
error into the function's error union, re-tagging when the source is itself
a smaller union. In patterns, `Member(p)` tests a member and binds the whole
value, while record, variant, option and literal patterns select the member
their own type belongs to; a bare type name is rejected because it would
bind everything.

## 2026-10-21 — Printing cannot fail

`console.print` and `console.println` return `Unit`: they only append to the
runtime's output buffer, so the `!ConsoleError` they used to return could
never report anything and only forced `_ =` on every line. The runtime
delivers the buffer by itself (when it fills, at every line on a terminal,
and at exit), so programs never flush. `console.flush()` returns delivery
failures to programs that want them; a failure nobody observed is reported
on stderr at exit with status 1, and a closed pipe ends the process silently
through `SIGPIPE`, like other command-line tools. See standard library spec
19.1.

## 2026-10-21 — Generics: checked once, monomorphized

Generic functions are checked once with their type parameters as opaque
types; what generic code may do with a parameter comes only from its bounds
(12.5). Type arguments are inferred at each call by unification from the
explicit arguments, the values (literals and other context-dependent
values last) and the expected type. A monomorphization pass then copies
each function reachable from `main` once per combination of type arguments,
so lowering and code generation only see concrete types. An instance of a
generic record or enum, such as `Pair[Int, String]`, is an ordinary nominal
type whose fields are the template's with the arguments substituted; it
reuses every layout and glue path. Instantiations that keep growing, such
as polymorphic recursion, are rejected instead of looping.

## 2026-10-21 — Traits resolve at monomorphization

A call to a trait method, through a bound (`value.summarize()` with
`T: Summary`) or qualified (`Summary.summarize(value)`), is checked against
the trait's signature with `Self` as a type argument. Monomorphization
replaces it with the implementation for the concrete `Self`, or with the
trait's default body instantiated for it; coherence leaves at most one
candidate. Interpolating a user type calls its `Display.display`; built-in
values keep their intrinsic `Display`, and the user implementations needed
by collections being displayed are recorded for code generation.
Implementations whose bounds could require themselves forever are rejected
statically by the size-change check of 12.6 (`E1112`).

## 2026-10-21 — Closures are records of captures

Each closure expression has its own concrete type: an anonymous record of
the bindings it captures, generic over the enclosing function's type
parameters. Its body is a function whose first parameter borrows the
closure, so a `var` closure keeps changes to its captures between calls,
while calling it through anything else works on a copy (11.8). Bounds such
as `F: Call[fn(Int): Int]` pass closures to generic code with direct calls
after monomorphization. A `fn(...)` value is a reference-counted object
holding code and captures: named functions are static objects with a thunk,
and a closure that never changes its captures is boxed when coerced; a
changing closure is rejected with `E1108`.

## 2026-10-21 — Opaque results are revealed by monomorphization

An `impl A + B` result (12.8) is an opaque type over the function's type
parameters whose bounds are those of a hidden parameter, so callers use it
like a bounded type parameter. The checker infers its witness from the
body, requires one concrete type on every path, checks it against the
published bounds and requires `Discard`. Monomorphization replaces the
opaque type with the witness instantiated for each call.

## 2026-10-21 — `defer` is a closure the runtime can also run

A `defer` creates a closure when it registers: the block form captures
values then, and the call form evaluates its operands then (13.7). It is
stored in a hidden local and called on every exit of its scope in LIFO
order. Registration also pushes the closure's body and address onto a
runtime cleanup stack, popped before the normal call. A panic runs the
remaining entries before terminating: since a panic ends the process,
frames are still alive and the native stack never unwinds. A panic inside
a cleanup is reported as suppressed and the other cleanups still run.

## 2026-10-21 — Ownership is checked on generic code before monomorphization

Every concrete value of 0.1 is `Copy`, so moves and obligations (8.10) only
concern type parameters declared `~Copy` and the composites that hold them. The checker analyses each function's HIR once,
before monomorphization, following its structured control flow: branches
merge "moved" into "moved on some paths", and a loop body is checked again
with what its previous iteration moved. A use of a moved binding is
`E1401`; moving a part, copying a non-`Copy` element out of a place or
moving out of a loan is `E1406`; overwriting a value that cannot be
dropped is `E1408`; and dropping one at a scope exit, with `_ =`, a `_`
pattern or `clear()` is `E1409`. `E1404` is left for the terminal types
that come with native handles. Closure bodies are not analysed yet.

## 2026-10-21 — Type parameters are `Copy` unless they say `~Copy`

Requiring `T: Copy` or `T: Discard` wherever generic code reads, indexes
or drops a value put a bound on almost every generic function. Type
parameters of functions, methods and impls, and opaque results, now assume
`Copy`, as Swift assumes `Copyable`; `~Copy` drops the assumption for code
that also accepts affine values, and `Discard` can be added back. A type's
parameters and a trait's `Self` and parameters assume nothing, so data can
hold anything and each function says what it needs. One relaxation keeps
the syntax small: `~Copy + Discard` covers values that may be dropped but
not copied.

## 2026-10-21 — A region loan is a copy that goes back in place

`mut values[start:end:step]` (16.4) lends the callee a temporary array with
the selected elements and assigns them back to the same region after the
call. The loan is exclusive and `mut` keeps the length, so nothing can
observe the difference from a view into the original storage, and arrays
keep one representation everywhere. Bounds and indices are evaluated once,
in the order written; then the call checks that its exclusive loans of one
array share no element (`P0004`), and lending a whole place together with
part of it is rejected statically (`E1403`). `ref values[start:end]` passes
the slice as a read-only value.

## 2026-10-21 — Borrowed `for` bindings point into the collection

A `for` whose pattern has `mut` or `var` bindings (13.3) walks the
positions of the array or map; each iteration binds every binding of the
pattern to the address of its part of the element, after giving the
collection storage of its own, so writes reach the collection and never a
snapshot. The collection cannot be used directly or resized while the loop
runs (`E1403`), which keeps those addresses valid. With only `ref`
bindings the loop reads the elements like any other `for`, and the
collection cannot change inside it.

## 2026-10-21 — Loan modes are part of function types

`fn(mut Array[Float], Float)` and `fn(Array[Float], Float)` are different
types (16.3): a call through a function value lends `mut` and `var`
arguments by address, as a direct call does, and a closure declares the
mode of each parameter or takes it from the expected type. Terminal resources and their unwind actions move to H6, where
the first types that need them (files, processes) arrive.

## 2026-10-21 — Modules are linked by renaming

A project's directories are its modules (6.1). Before checking, the module
linker resolves every import and renames each declaration of a module other
than the root after its module path, and each path that reaches it: `User`
in `app.models` becomes `models.User`, which is also how code that imports
`app.models` writes it. The checker then works on one namespace and shows
types as they are written. The linker reports unknown modules and
declarations (`E1008`, `E1001`), private declarations (`E1501`) and import
cycles with their path (`E1006`); the checker knows the module of each
declaration and of the code it checks, for `priv` fields, private
operations, public APIs that expose private types (`E1503`) and coherence.
Imports of `std` modules are shared by the files of a program for now.

## 2026-10-21 — JSON diagnostics without structured types yet

`tondo check --json` prints the diagnostics in the form of 22.3, ordered as
22.6, with SHA-256 ids. `source_id` is `pkg:<name>` for a project and
`root:<file>` for a single file. `expected`, `actual`, `related` and `fixes`
are `null` or empty until the checker records them as data; the messages
already state the fix in words.

## 2026-10-21 — The formatter prints the syntax tree back

`tondo fmt` builds the document of 21.2 from the syntax tree rather than
from a lossless tree: literals are copied from the source, the parser
records which expressions were written in parentheses, and the lexer
records comments, which return before or after the unit they touch.
Ranges stay tight (`0..count`), as every example of the specification
writes them, and a string of several lines stays on the line of its `=`.
A block that produces a value and holds only an expression (a closure
body, a block used as a value, the branches of an `if` with `else`) stays
on one line when it fits, so short lambdas and conditional values read as
in Kotlin or Swift; function bodies and loops are always blocks.

## 2026-10-21 — Dependencies come from paths, git and archives

There is no registry, so a dependency names where it lives: a directory, a
git repository at a tag, branch or commit, or an archive URL with an
optional SHA-256. Fetching uses the system's `git`, `curl` and `tar`, as
linking uses `cc`, into a cache that is never modified in place. `tondo.lock`
is written by the toolchain, Cargo-style: it pins the commit or content of
every fetched dependency of the graph, builds use the pins without the
network, and `tondo update` resolves again. Each package's modules are named
after the package, and a package imports its own modules and the aliases it
declares. The toolchain specification was rewritten around this; targets,
capabilities, generators, compiled interfaces and the internal JSON
manifests of the earlier draft were removed.

## 2026-10-21 — Concurrency without colors

Functions are not colored: any call may wait, and waiting stops the task,
not the thread. There is no `await`, `suspends`, `selectable`, `@sync`,
`scope` or `spawn thread`. `spawn call()` returns a `Join[T]` whose `wait()`
gives the call's result, with an optional `timeout:` that cancels the task;
an unconsumed `Join` is waited when its block ends, so no task outlives its
owner and nobody writes anything to ensure it. `Group[T]` covers dynamic sets
(first error cancels the rest), channels carry streams (`channel[T]()`
unbounded, `channel[T](n)` bounded, closed when the last moved `Sender`
disappears), `select` waits for the first of `receive`, `send`, `wait`,
`next` and `sleep`, and `std.sync` holds shared state. `Group`, `oneshot`'s
role, unbounded channels and timeouts were kept or added after review: the
aim is a middle ground, not channels for everything. `oneshot` and
`AsyncIterator` were dropped: `Join` covers a future result, and any
`Iterator` may wait in `next`.

## 2026-10-21 — One task queue for all cores

`main` runs as the first task on the process's main thread, and the first
`spawn` starts one worker thread per core. Workers take tasks from a single
queue; a task that waits saves its registers on its own stack and switches
back to its worker, so compiled code knows nothing of scheduling. Task stacks
are 8 MiB, mapped lazily with a guard region and reused across tasks. A
`Join` counts only the program's references and the last one waits for the
task, which is how an unconsumed `Join` waits at the end of its block. When
every worker is idle and nothing can run, the program panics with `P0013`.
A single queue keeps the scheduler small; work stealing can replace it when
measurements show contention.

## 2026-10-21 — A move gives the references away

Values are reference-counted and calls borrow their arguments, so moving a
value used to be a copy, with the source released at the end of its scope.
That is invisible for ordinary values, but not for a `Sender`, whose channel
closes when the last one disappears, or for a `Join`. The ownership analysis
now records where a binding that is not `Copy` moves; lowering hands its
references to a temporary there and zeroes the binding, so the end of the
scope releases nothing. Moving a sender into `spawn` or into a call therefore
closes the channel when that task or call is done with it. Releases accept a
zeroed value, which needs no drop flags.

## 2026-10-21 — Waits are claimed, then notified

`select` and timeouts wait for the first of several operations, so a wait
is an object of its own: the task registers it with each join, group,
channel or timer, and whoever completes one of those operations first
claims it with a compare-and-swap, under that object's lock, and then
notifies the task. A notification that arrives before the task has
switched out is kept as a token, so no lock is held across a switch.
`select` locks all of its objects in address order while it checks which
operations are ready and registers itself, as Go does, which makes the
check and the registration one step. Timers live in a heap that idle
workers sleep on; a wait that ends another way leaves its timer behind, and
those are purged once they are most of the heap.

## 2026-10-21 — Cancellation unwinds through ordinary returns

A cancelled task must run its `defer`s and release its values, but a panic
ends the process and so only runs cleanups. Cancellation instead reuses the
paths `return` already has: after every call that may wait, compiled code
asks the runtime whether the task is cancelled and, if so, returns at once
through the function's cleanup, with zeros its caller never uses. Which
calls may wait comes from a whole-program pass over the lowered functions
(any waiting operation, call through a function value, or call of a
function that may wait), so code that never waits pays nothing. Waiting
operations end at once in a cancelled task and leave zeros where a result
would go; zeroed values release safely. Releasing a `Join` or a `Group`
from a cancelled task cancels those tasks too and waits for them.

## 2026-10-21 — `std.sync` hands its state to closures

`std.sync` keeps the classic toolbox — `Mutex`, `RwLock`, `Semaphore`,
`Once`, `Barrier`, `Atomic` and five shared collections — because shared
state should not have to go through channels. Tondo has no references to
return, so a lock never hands out a guard to its value: `update` and `read`
run a closure with the state lent as `var` or by value, and the lock is
released when the closure returns, whatever happens. `updateWhen` replaces
condition variables: it waits until a predicate holds, checked again after
each change, so there is no `notify` to forget. Only `Permit` is a value
of its own, so that moving it into a task bounds concurrency. Atomics have
no memory orderings, and a `for` over a shared collection walks a
snapshot. Each value is a lock plus an ordinary copy-on-write value, so
snapshots cost O(1); the checker turns every operation into a block that
takes the lock and runs the ordinary operation on a loan of the state.
Taking a lock the task already holds panics with `P0014` instead of
hanging.

When `ready` returns false, it has only seen a copy. Waking the other
waiters then made two false predicates wake each other forever. The
task registers before giving up the lock and wakes only those waiting
to take it. The next writer wakes the predicates. In sync_ready.to two
tasks waiting for one change each check the value twice.

## 2026-10-21 — Shared collections are built for contention

A collection behind one lock is something any program can write; the
standard library's are worth having only if tasks rarely wait for each
other. `sync.Map` and `sync.Set` follow .NET's `ConcurrentDictionary`:
readers walk the buckets without locks, a writer locks one of several
stripes per core, and growing locks them all and copies the nodes.
`sync.Queue` is a lock-free queue of segments in which producers and
consumers never block each other, `sync.Stack` is a Treiber stack whose
nodes record the depth, so `length()` is one read, and `sync.Array` locks
stripes of slots. Without a garbage collector, memory a reader may still
see is freed through epochs. Two semantics follow from this, as in .NET,
Java and Go: shared maps and sets have no order, and their `length()` sums
per-stripe counters without locking, so it is exact only when no writes
run concurrently. Atomics of integers, `Bool`, `Char` and `Byte` use
hardware instructions. The task lock was also reworked: one compare-and-
swap when free, a short spin, then parking, and releasing lets a running
task take it ahead of the woken one, which avoids lock convoys.

## 2026-10-22 — Locks starve nobody

Letting a running task take a released lock ahead of the woken one avoids
convoys, but it can leave one task losing indefinitely, and with readers
always present a writer of an `RwLock` might never get in. As in Go's
`sync.Mutex`, a woken task that keeps losing for more than a millisecond
turns the lock to starving: nobody may take it ahead of the queue, and each
release hands it to the first waiter, or to every reader in a row. The lock
returns to normal when the queue empties. With eight readers that never
stop, a writer now waits 4 ms instead of up to a second.

## 2026-10-22 — Files without ceremony

`std.fs` keeps to what programs use: whole-file reads and writes, a
directory listing and a `File` for reading line by line or in chunks.
Paths are plain `String`s and `std.path` only works on their text, so
there is no path type to convert to and from. Binary data is
`Array[Byte]`, with `text.bytes()` and `String.fromBytes` between it and
text, instead of a separate bytes type. A `File` closes itself at the end
of its scope; `close()` exists to see the errors of closing, and the
`E1404` terminal resources stay for values whose ending must not be
silent. Errors are one `FsError` enum, which displays as its variant in
words, like every standard error. Each operation runs on a pool of host
threads while the task waits, so a slow disk never holds a worker, and
whole-file writes go through a temporary file and a rename, so a reader
never sees half a file. There is no capability for the filesystem: a
program that imports `std.fs` uses it.

## 2026-10-22 — Parameters with default values

An optional decision such as deleting a directory with its contents is one
parameter, `fs.remove(path, recursive: true)`, rather than a second
function or an options record. Defaults are constants (literals, `none`,
`[]`, or variants, tuples and records of them), evaluated at each call that
omits the argument, so they never depend on other parameters or on state.
Loans, variadic parameters and trait methods have none, and a `fn(...)`
value forgets them. LLM authors write defaults in Python, C# and Kotlin;
the error for a missing argument now names its type.

## 2026-10-22 — No terminal obligations; resources clean up on exit

The spec had types whose values could not be dropped: every normal exit
from a scope had to call a terminal operation such as `wait()` or
`close()`, or register a `defer` for it, or fail with `E1404`. Supporting
that took the `Discard` capability and its bounds, rules against
overwriting, ignoring with `..` or `clear()`-ing such values, unwind
actions, armed and disarmed cleanup entries, `defer` guards and confirmed
transfers in every call. All of it is gone. Every value can be dropped,
and a resource's type defines what dropping it does, as files and joins
already did: a file flushes and closes, a join waits, a process handle
closes the child's input and waits, and a panic cancels instead.
`close()`, `wait()` and `cancel()` remain to see errors. A deferred call
now takes its arguments when it is registered.

The opposite case, work nobody should wait for, is explicit:
`job.detach()` lets a task run on, and when `main` returns the runtime
cancels the detached tasks still running and waits for their cleanup.

## 2026-10-22 — One stream type behind files, console and memory

`std.io` has a `Writer`, a `Reader` and a memory `Buffer`. Streams are
shared handles, as in Go and .NET: copies use the same stream, every
operation is atomic, and the stream closes with its last copy. That lets
the console hold one: `console.setOutput(buffer.writer())` captures
everything printed, from every task, until `console.setOutput(previous)`,
and a file or a process pipe can stand in the same way. In the runtime a
`File`, a `Writer` and a `Reader` are the same object, so `file.writer()`
converts nothing. Work that may block runs on host threads, with no limit
for reads that can wait indefinitely such as a terminal, but an operation
the bytes already read ahead, or the room left to gather writes, can
satisfy runs in place: reading stdin line by line is faster than Python.
`ConsoleError` is gone; console and streams fail with `io.IoError`
(`Closed`, `InvalidData`, `Host`), and `console.readLine()` replaces
invalid UTF-8 rather than failing, since what a person types is text.

## 2026-10-22 — The program owns a copy of its environment

`env.set`, `env.setAll` and `env.remove` change the environment of the
whole program, and processes it starts afterwards inherit it, as in every
mainstream language. The runtime does not call the host's `setenv`, which
is unsafe while other threads read the environment, and our programs
always have several; it keeps a table of its own that it passes to child
processes. Native code reached through FFI would not see the changes, so
`env.syncNative()` copies them to the host explicitly. `env.args()` leaves
out the program's name, and invalid UTF-8 in arguments and variables
becomes U+FFFD; an invalid variable name is a programming error and
panics (`P0015`).

## 2026-10-22 — Time without failure modes

`time.now()` reads a monotonic clock and cannot fail; there is no clock
domain to mismatch, no `ClockError` and no `DurationError`. A `Duration`
overflows like the `Int` it holds: with the panic `P0005`. Durations
display as Go writes them (`1h2m3.5s`, `250ms`), which LLM authors and
people already read. For the wall clock there is `time.utcNow()`, a
`DateTime` record in UTC that displays in RFC 3339, and `time.unixTime()`;
time zones, local time and calendar arithmetic wait for a later version.
Integer arithmetic on a newtype now follows the sign of the integer it
holds; it used to check `time.Instant` subtraction as unsigned.

## 2026-10-22 — Processes with pipes and typed redirections

`std.process` keeps the spec's plans and adds what a shell offers without
parsing shell syntax. `Command` and `Pipeline` are immutable shared plans
composed with `|`; `stdin`, `stdout` and `stderr` take an `Input` or
`Output` enum for `<`, `>`, `>>`, `2>&1`, `/dev/null`, a fixed text, a
stream of `std.io` or a pipe the program reads and writes through the
`Process`. `run`, `status`, `output`, `check` and `start` differ only in
their default streams, and an explicit redirection always wins. A non-zero
exit is data except for `check`, which returns `Failed` with the status
and the whole output; a pipeline succeeds only when every stage does,
except a stage ended by a closed pipe before a later one succeeded, so
`yes | head -1` succeeds. A child that inherits the console writes to the
program's replaced console stream when there is one, so capturing the
console captures children too. Waiting runs on host threads and a
cancelled task kills its children; dropping a `Process` closes its input
and waits, a panic kills them, and `detach()` lets them outlive the
program.

## 2026-10-22 — std.json is written in Tondo, and every type encodes

`std.json` is the first standard module written in Tondo itself: the
compiler carries its source and links it as a module of a package `std`
when a program imports it. Rust provides only what Tondo cannot do as
fast, a tokenizer and an emitter, reached through `std.internal.json`.
The surface follows the spec's three routes. The typed one, `encode` and
`decode`, works for any record, enum and newtype without `derive`: the
compiler writes the `Encode` and `Decode` implementations as Tondo source
in the type's module, for every type whose parts can be encoded, and a
hand-written `impl` replaces them. `@name("wire")` and `@ignore` on fields
are the only knobs. The dynamic route is `json.Value`, which a program
navigates as `document["users"][0]["name"].asText()`, missing parts
reading as `Null`. The event route is a `Reader` and a `Writer`, which the
other two are built on. `Number` keeps numbers exact, `Raw` keeps a value
unparsed, and `canonical: true` writes RFC 8785. The traits live in
`std.json` until a second format needs `std.serialization`.

Two language rules the spec already had now work, which JSON code relies
on: a fallible function may end with, or `return`, a whole `T ! E`, which
propagates like `?`; and `call(...)?` infers the call's type arguments
from the type its result is expected to have, so
`let users: Array[User] = json.decode(text)?` needs no `[Array[User]]`.

## 2026-10-22 — Unused values are dropped, except results and options

Requiring `_ =` for every unused value made `cmd.run()?`, `cache.insert(...)`
or a closure whose last call returns something ceremony. A value nobody
uses is now dropped, as in Go, Kotlin or Swift; only a `Result` or an
`Option` still has to be used, since it may hold a failure or an absence,
as Rust's `must_use` does for its `Result`. The same holds for the final
expression of a block whose type is `Unit`, which Tondo cannot mark as a
statement with a semicolon. `T ! E` now displays as `ok(value)` or
`err(error)`, like `T?`.

## 2026-10-22 — JSON streams in constant memory

`json.readerFrom` pulls 64 KB at a time from an `io.Reader` as the parser
needs input and lets consumed input go, keeping line and column counts for
what it dropped; `json.writerTo` hands output to an `io.Writer` every
64 KB. `decodeFrom` and `encodeTo` are built on them, so reading a 51 MB
document event by event peaks at the memory of an empty program. Only
canonical output buffers, since it sorts keys at the end.

## 2026-10-22 — unsafe as the spec writes it, and the flag on function types

H7 implements 16.12 as written: `unsafe fn`, `unsafe { ... }` blocks,
`unsafe (...) { ... }` closures and `unsafe fn(...)` types, and the six raw
operations of `Pointer[T]` (`read`, `write`, `offset`, `cast[U]`,
`address`, `UInt64.toPointer[T]`), each of them `E1701` outside a region.
Being `unsafe` is part of a function's type, so an `unsafe fn` cannot
become a safe `fn(...)` value and a call through one still needs a
region; a closure that captures a pointer must be `unsafe` (`E1702`), as
must an implementation of an `unsafe` trait method. A write retains a
counted value it copies and a read retains what it copies out, so raw
memory holds references like any owner. With no FFI yet, nothing gives a
program real memory, so `std.internal.memory` allocates zeroed blocks for
the tests of this milestone.

## 2026-10-22 — Calling C: extern declarations, std.ffi, implicit widening

A program calls C with `extern fn` and lays out C structs with `extern
type` (16.16). No ABI string: the C calling convention is the only one, and
`@symbol` names a symbol that differs from the Tondo name. Every call needs
`unsafe`. What crosses is closed: numbers, `Bool`, `Byte`, pointers,
`extern fn(...)`, `extern type`s and `ffi.CString`; a `String` passes where
a `CString` is taken as a copy freed after the call (`P0016` for a zero byte
inside), and arguments of C's `...` get C's promotions. `T?` of an address
is one address, zero for `none`, as C's null pointer, which makes optional
pointers cross without conversion.

`extern type` follows C's layout, with `@packed`, `@align(n)` and
`@count(n)` arrays stored in place; without a body it is opaque. Structs
pass by value with System V's classification: up to two eightbytes in
integer or vector registers, otherwise in memory; `...` goes through a
runtime trampoline that sets `al`, which Cranelift cannot.

A named function or a closure without captures becomes an `extern fn(...)`
through a generated adapter; context travels through `ffi.context`. A
callback on the caller's thread runs in its task and may wait: with C
frames on its stack the task waits on that thread instead of migrating. A
callback from a thread of C runs as a new task while the thread waits.

Instead of a `@blocking` annotation, which an author can forget, workers
mark the time they spend in C and a monitor starts another worker when one
stays in the same call past a millisecond while tasks wait to run, as Go
does; it retires when the call returns.

With it, numbers widen implicitly language-wide when no value can be lost
(`Int32` to `Int`, `Float32` to `Float`), at coercion sites and between
operands; anything that may not fit stays a compile error that gives the
exact checked conversion, so no conversion fails silently or panics at
run time.

## 2026-10-22 — Deadlocks with C: count the threads of C

Whether every task waiting is a deadlock depends on whether C will call
back, which the runtime cannot see; Go stops detecting deadlocks once cgo
callbacks exist. Tondo reports `P0013` exactly when nothing of C can act:
every worker is idle or waits inside a function C called, no worker runs C,
and the process has no thread the runtime did not start (counted from
`/proc/self/task` or `task_threads`, against the runtime's own count, minus
threads of C waiting for a callback's task). Otherwise idle workers look
again every 100 ms. This also removed a false `P0013` for programs waiting
on a callback from a C timer or a library's thread.

## 2026-10-22 — arm64 and macOS before H8

Running on Apple silicon moved ahead of the testing milestone. The C
calling convention became one plan per call in `codegen/cabi.rs`, shared by
calls, signatures and callback adapters: System V on x86-64, AAPCS64 on
arm64 (structs of one to four floats of one type in vector registers,
others up to 16 bytes in integer registers, larger ones by the address of a
copy since Cranelift has no stack struct arguments there, and a struct
that no longer fits on the stack with its class of registers used up), and
Apple's variant, which passes `...` on the stack in 8-byte slots: filler
arguments use up the registers, and integers widen to 64 bits because
Cranelift packs narrower ones. Narrow integers cross as extended `int`s on
every target, since Cranelift does not extend them for Apple. Only x86-64
needs the runtime trampoline for `...`. CI runs on Linux x86-64, Linux
arm64 and macOS arm64; tests can be limited to a platform.

## 2026-10-22 — Constants, static and shared libraries, `tondo bind`

`const` (6.5) is implemented: a constant is checked once, folded when it
is integer arithmetic so that a would-be panic is `E1903`, and inlined
where used; cycles are `E1902` and other runtime values `E1901`.

`[native] libraries` takes a name (dynamic, `-lname`), `static:name` (the
archive `cc -print-file-name` finds), or a file: `.a` links statically,
`.so`/`.dylib` dynamically with its directory as the run-time path.

`tondo bind` reads headers through `cc -E -dD`, so macros and platform
`#if`s are the compiler's, and parses C declarations itself instead of
depending on libclang. It binds the given headers and the headers of their
directory they include directly (curl's `easy.h`, zlib's `zconf.h`, but not
`unistd.h` from `/usr/include`). Pointers are optional, since C allows
`NULL`; structs with bit fields become their bytes with the size GCC and
Clang give them; what cannot be bound is listed in the module. A
test builds a C library as an archive and as a shared library, binds its
header and runs a program against each on every CI platform.

## 2026-10-22 — macOS on Intel, musl, and what `tondo bind` could not bind

CI also runs on macOS x86-64 and, in Alpine containers started from the
host, on musl for x86-64 and arm64. musl's Rust toolchain links its own
`libunwind`, which Alpine's C compiler lacks, so the compiler embeds that
archive and links it in place of `-lunwind`. Cross-compilation with
`--target` waits for the self-contained linker (H12), since linking for
another platform needs its C library.

C unions are `@union extern type`s: fields share offset 0, a literal sets one
field, and they pass by value under the C rules for their size. `va_list` as
a parameter is `Pointer[ffi.VaList]`, which Tondo only passes along. A
pointer macro is `none` when it is `NULL`, or else a function that makes it
with the raw operation `toFunction`, for sentinels such as
`SQLITE_TRANSIENT`. A macro with parameters that calls a function becomes an
`unsafe` function with that function's parameter types.

Without a header, `tondo bind` asks `pkg-config` for a package's headers,
and otherwise reads the library's DWARF with `gimli`: its exported
functions, their types and the constants of its enums, but no macros. If
neither finds declarations it fails asking for the header.

A struct with bit fields keeps its other fields and turns each run of bit
fields into the bytes it spans, with a getter and a setter per bit field
(`flags.mode()`, `flags.set_mode(3)`); the setter panics on a value its
width cannot hold. Bytes are integers to the C conventions, as bit fields
are, so such a struct passes by value as C passes it; only padding in a run
that may share eight bytes with floats keeps it from crossing by value.

## 2026-10-22 — Tests run in workers that restart after a failure

Tests run in worker processes, each running tests one after another as
plain calls; a panic, `testing.failNow`, `testing.skip`, a timeout or a
crash ends the worker, and a new one runs the rest, running again the setup
of the suites they need. A process per test would cost about 0.7 ms on
Linux and would need the values a suite shares to be serialized; `fork` per
test is cheaper but unsafe with C libraries that keep threads, and Windows
has none. Recovering from a panic inside one process would leak what the
test held and could not stop a loop. Tests in one worker share what C keeps
in globals; the runner restores the working directory and the environment
between tests and replaces a worker a test leaves tasks running in. A crash
is its own state, `crashed`, and the run goes on.

Tests see the environment of whoever runs `tondo test` and the project root
as working directory; there is no test plan file and no profile of public
and secret inputs. The testing spec lost what described the earlier
implementation (its VM, bytecode, worker protocol, instruction budgets,
quality evidence), and its formats start again at `/1`.

A suite compiles to a function: its setup, then a call that hands the
runner its members as closures, which capture the setup's `let` bindings
of `Copy` types (`E2005` otherwise), then its `defer`s as its teardown. A
test is checked as such a closure, inferring its errors like a script.
`testing.failNow` is the assertion panic `P0007` where it is called, so its
location is the test's; `testing.skip` is a panic the runner reports as a
skip. Workers report through frames on stderr, and mark stdout at each
frame, so each entry gets the output written while it ran. Panic locations
use a file's path in its package (`src/main_test.to:12:5`).

## 2026-10-22 — A panic cancels every task; where a test's error left

A panic in any task runs that task's `defer`s and then cancels every other
task, which runs its own at its next wait, as cancellation does (11.11,
11.15); the process ends once the main task and the rest have finished, or
after five seconds if one keeps computing without waiting. Before, only the
panicking task cleaned up, so a panic in a task a test started skipped the
test's cleanup and its suite's teardown, and `main`'s `defer`s in any
program.

A test or a setup that ends with an error reports the `?` or `fail` the
error left through, which the runtime learns on that path only; errors stay
plain values without a trace. `tondo test` keeps the test executable and
its tree in the cache, named after everything the build reads, and runs
them without compiling while nothing changes.

## 2026-10-22 — Selection, shards, order, retries and repeats

`tondo test` selects with `--filter`, `--glob` or `--exact`, splits the
selection with `--shard` by the SHA-256 of each identity, and orders it by
identity or, with `--order random`, by the digests of each node's members
under a seed it always prints. Each retry round runs every unit in a new
worker: a failed test, or a suite that failed in its own setup or teardown
with the tests inside it, which absorbs the units within; a pass after a
failure is `flaky-pass` and fails the run unless `--allow-flaky`. `--repeat`
runs the whole plan again in new workers and passes only if every attempt
does. Owners come from CODEOWNERS at the repository's root, the nearest
directory up from the project that holds `.git`.

## 2026-10-22 — JSON and JUnit reports

`tondo test --test-format json` prints the canonical report, `--list` with it
the list, and `--report json=<path>` or `junit=<path>` write them too; a build
that does not compile still gets a JSON report with `compiled: false`. The
schema of the testing spec lost what the native compiler has no use for: a
target's capabilities and the hash of a resource profile. Locations are a
file, a line and a column, which the runtime and people already use, instead
of byte ranges, and `crashed` joins the failures and their counts. Fields of
attachments, snapshots and virtual time are there, empty until those land.

## 2026-10-22 — Attachments and snapshots

`testing.attach` sends its bytes to `tondo test`, which stores them as
content-addressed objects under `target/test-artifacts` (or `--artifacts`)
and writes the manifest after the run. `testing.snapshot` checks against
`snapshots/tondo.snap.json`, which `tondo test` reads strictly before
running and hands each worker; a missing or different value is `P2007` where
it is called, and the report shows the first line that differs.
`--update-snapshots` records them instead and publishes the store only after
a run with nothing failed, skipped or blocked.

## 2026-10-22 — Virtual time in the runtime's scheduler

`testing.withVirtualTime` gives the calling task, and the tasks it starts,
the clock of a domain: `time.now()` reads it, and `sleep`, timeouts and
`select` set their timers on it. The scheduler counts the domain's tasks
that run or can run and its waits on the host; when both are zero it
finishes a `settle`, goes to the next deadline (no further than an
`advance`'s target), or reports `P2003`. A worker runs one test at a time, so
there is one domain at most. The closure gets the `VirtualTime` by value, a
counted handle that only acts while its domain runs; mixing instants of two
domains is not caught; and a wait on a channel or lock shared with tasks
outside the domain counts as one the domain brings. A `P2003` found outside
any task cancels every task, so their cleanups run, as a panic does.

## 2026-10-22 — `std.regex` on the `regex` crate

The runtime links Rust's `regex` crate, built with Cargo as a static library,
and `std.regex` is Tondo over a handful of natives. `regex-syntax` checks the
dialect first, so each error has its kind and offset; embedded flags and
`(?P<name>...)` are refused. Limits are the ones the engine can enforce:
pattern, depth, captures, program size, input, matches, output and
replacement. A step budget, a heap budget and their error kinds are gone, as
the engine runs in O(m·n) and bounds its own memory by the program size. The
first match is `find`, since `match` is a keyword. `findAll` and `replaceAll`
pass over an empty match where the last one ended, as the crate does, so both
see the same matches.

## 2026-10-22 — A file per snapshot, of any value

A single store file put every snapshot on one escaped line, unreadable in a
review, and only took strings. Now each snapshot is
`snapshots/<kind>/<module>/<suites...>/<test>/<name>.snap`, holding exactly
the text compared, and `testing.snapshot` takes any value: a `String` as it
is, anything else as the JSON `json.encode` writes, indented with sorted
keys. `import std.testing` brings `std.json`, so every type gets its
encoding. `ignore` paths turn varying values into `"[ignored]"`, `matches`
also checks their form with a regular expression, and `replace` rewrites
the final text, mostly for strings. The runtime does all of it, on the
`regex` crate. The parameter is `matches`, not `match`, which is a keyword.

## 2026-10-23 — Reflection is code the compiler writes

`std.reflect` reads, writes and calls by name, but the runtime does not walk
type descriptors. Like `json.Encode`, the compiler writes `reflect.Reflect` as
Tondo source for each record, enum and newtype whose parts implement it: a
`match` on the field or method name that reaches it directly, the display,
and the conversion from a value of the same shape. Only the types that reach
reflection are instantiated. A `reflect.Value` is the value in a runtime box,
which knows its type so that `to()` to the same type is exact, with the
dispatch function of its type. `as` is a keyword, so the conversion is
`to()`; `get` and `call` take the value as a copy, since reflected values are
`Copy`. `reflect.convert` between known types is checked after
monomorphization: an impossible shape is `E2110`, a field left `none` is
`W1012`. Method calls now pass their expected type to inference, so
`let x: Int = value.to()?` works, and a `?` on a call that gives a result
infers its success type even when an option is expected. Spilling a
variable for a `mut self` call reloads it with its own type, which a `Bool`
or `Float` receiver needs.

## 2026-10-23 — Type descriptions are code too, and lazy

`reflect.typeInfo[T]()` and `typeOf(value)` describe a type with the same
mechanism as the rest of reflection: the generated `impl Reflect` has a
`reflectDescription` with its kind, fields (and the `///` lines before
each), variants, methods and generic arguments. A `TypeInfo` holds the
identity, name and capabilities of its type and a function that works out
the rest when asked, so a recursive type does not unfold forever. Only the
capabilities the compiler demonstrates are reported: `Copy`, `Equatable` and
`Key`; `Send` and `Share` are not checked yet. A literal path or method of
`reflect.get`, `set`, `call` and `callMut` on a type known at compile time is
checked there (`E2110`); paths and methods computed at run time fail as a
`ReflectError`.

## 2026-10-23 — A prelude in Tondo for the intrinsic types

The everyday methods of `String`, `Char`, `Int`, `Float`, `Option`, `Result`,
`Array`, `Map`, `Set` and every `Iterator` live in `std/prelude.to`, which
every program links with. Only the prelude may declare methods on intrinsic
types (`fn Array[T].map[U](...)`); their owners are keyed by the intrinsic
kind over parameters of its own, so a call on `Array[Int]` finds them. What
Tondo cannot do well goes to the runtime: splitting, Unicode case and
classes, numbers to and from text, and `std.math`. Ordering and sums use the
prelude traits `Ordered` and `Numeric`, which a program can implement; there
is no ordering capability in the language. The prelude's `trait Iterator[T]`
adds default methods to the intrinsic trait: lazy adapters and consumers
that copy the iterator, so they need a `Copy` iterator. Closures passed to
these methods infer their parameters from a partly known `fn(A): B` and wait
for the other arguments and the expected result first. Tuples display as
`(a, b)`, and the intrinsic numeric types have constants (`Int.max`,
`Float.pi`). The standard modules written in Tondo now import the runtime
under distinct aliases, since a package's alias names one module.

## 2026-10-23 — `derive` runs providers as programs

Before the program is checked, each `derive` asks the provider of each trait
it names for an `impl`. The package that declares the trait names the
provider's file in `[derive]` of its `tondo.toml`; the trait is resolved as
the linker resolves imports. The toolchain appends a `main` that serves the
request to the provider's file, builds it for the `meta` profile and caches
the executable per compiler and source. It runs it with an empty environment
in an empty directory, the request in a JSON file and the response in
another, of length-prefixed sections. The `meta` profile rejects the host
modules, `spawn`, `unsafe` and `extern` while compiling (`E2108`); the code
counts a step at each call and each turn of a loop, the runtime's allocator
counts memory when it has a limit, and a run over a budget ends with its own
status (`E2107`). What comes back must parse as exactly the `impl` asked for
(`E2105`); it joins the type's module, and `tondo expand` shows it. The
provider's function is `provide`, since `derive` is a keyword; a `TypeRef` is
the type as the declaration's module writes it, so no imports are needed.

## 2026-10-23 — Generators run before the package is checked

Each `[generators.<name>]` of a package runs as a provider does, with
`generate` served instead of `provide`, before the program is checked. Its
request carries the inputs as bytes with their SHA-256 and the declarations
its roots reach: the roots, and the public records, enums and newtypes their
public fields, variants and wrapped types name, found by following the
imports of each module as written, since nothing is resolved yet. An output
is a module inside the package, and a root a type of one, both written
without the package's name: `outputs = ["palette"]`, `roots =
["models.User"]`. Any problem of a generator, from a panic to
a missing output or one that is not Tondo source, discards everything it
wrote, so a build never sees half a generation. A root that reaches an
output of the same build is `E2109`. A run over budget names the limit and
how `limits` raises it, and a public constant without its type gets the type
to write in the error.

## 2026-10-23 — Ranges are a prelude type

`start..end` outside a `for` header builds the prelude's `Range[T]`, a
record with private fields that implements `Iterator[T]` through a private
`Discrete` trait, so ranges get every adapter without new code generation.
A `for` over an integer range keeps its counting loop; one over characters
uses the record. `x in range` and `c in text` call private prelude functions
that take the element first, keeping the textual order of evaluation.
`String.chars()` walks the text by byte offset with one runtime call per
character, and `Array.iter()` is the lazy counterpart of the eager array
methods. The prelude's intrinsic types show their own names in messages.

## 2026-10-23 — Encoding, digests, randomness and UUIDs in Tondo

`std.encoding`, `std.hash`, `std.random`, `std.uuid` and `std.format` are
written in Tondo over one internal module, `std.internal.codec`, whose
runtime side does the byte work: Base64, hexadecimal and percent-encoding,
SHA and HMAC through the RustCrypto crates, the system's entropy from
`/dev/urandom`, and SplitMix64's mixing. A decoder checks first and decodes
after, so an error names its offset without a status protocol. Tondo's
checked arithmetic cannot step a generator, so the runtime mixes a seed and
a counter, and the generator is a record of both. A `Uuid` holds its
lowercase hexadecimal, which is `Key` and orders as its bytes do; an
`Array[Byte]` is not `Key`. ISO 8601 parsing and `DateTime.sinceEpoch()` are
Tondo in a module that `import std.time` links, like `std.testing` links
`std.json`. Providers and generators can call what is deterministic in
`std.random` and `std.uuid`, but not `Uuid.v4`, `Uuid.v7`, `Random.new` or
`random.entropy`: the checker knows these four and reports the call, and
`v7` reads the clock through the runtime so that `std.uuid` does not import
`std.time`.

## 2026-10-23 — CSV streams through iterators of results

`csv.rows` and `csv.records` are iterators whose elements are
`T ! CsvError`, so a file of any size reads with `for row in csv.rows(file)`
and `row?`, and every adapter applies. A record that spans lines is read a
line at a time until its quotes close; the runtime checks and splits a
record, and the Tondo side tracks lines for errors. `parse` and
`parseRecords` read a whole text through the same iterators over
`io.reader(text)`. The writer quotes only what needs it and ends lines with
`\n`.

## 2026-10-23 — A simple std.log

The old design of sinks, backpressure modes, dynamic log values and
redaction gave way to one `Logger` value: an `io.Writer`, a minimum level,
text or JSON lines, optional timestamps and context fields as
`Map[String, String]`. Each event is one `writeLine`, which `io.Writer`
makes atomic between tasks. A failed write loses the event rather than
making every log call fallible; `flush` reports the stream's error. `with`
is a keyword, so the context method is `withFields`.

## 2026-10-23 — std.http on reqwest, with one handle for runtime values

The API is Tondo (`std/http.to`); the transport is reqwest on a tokio
runtime of the Tondo runtime's own, with rustls on ring, so HTTP/2, TLS,
compression, redirects and proxies come from libraries that are used
everywhere. A task waits for a future the way it waits for host work: the
future runs on tokio and wakes the task when it ends or is dropped, and a
cancelled task drops it. A response's body is a stream of `std.io` over the
body's chunks, so `json()`, `lines()`, `events()` and `copyTo` all stream.
The runtime's objects (client, body, form, response) reach Tondo as one
handle type, `internal.Native`, a reference count and a boxed value, rather
than a handle kind each. Request bodies stay Tondo data until a request
sends them, so a `Body` is reusable except for what a stream reads. TLS
trusts the system's roots, or Mozilla's when the system has none. Status
400 and above is an error that carries the response. A standard module that
imports `std.json` brings its automatic implementations, as `std.http`
does.

## 2026-10-23 — WebSockets in std.http

`WebSocket` runs on tokio-tungstenite with the same TLS roots, offering only
HTTP/1.1 in ALPN since the handshake is an HTTP/1.1 upgrade. Its halves sit
behind separate locks, so one task sends while another receives. Receiving
skips pings and pongs, which the library answers, and turns a close into
the end; a socket is an iterator of messages until then, like CSV rows and
response lines.

## 2026-10-23 — The HTTP server hands requests to Tondo tasks

hyper serves on the client's tokio runtime and sends each request through a
channel to the task that serves the app, which starts a task per request;
the reply goes back through a one-shot channel. No Tondo code runs on a
tokio thread and no callback crosses into Tondo. Route parameters are
`:name` and `*name`, as in Express and Hono, because `{name}` would
interpolate inside a Tondo string. Files, ranges, conditional requests and
uploads to disk run in the runtime; middleware, routing and problems are
Tondo. Networking ignores SIGPIPE once it starts, since `writev` on a closed
connection raises it; programs without networking keep the default. A match
now holds its scrutinee until every arm ran: a later arm that bound the
whole value used to move it out of the frame for the earlier arms too.

## 2026-10-23 — Typed route handlers are written by the checker

`app.get("/users/:id", (id: Int) { ... })` cannot be typed with a function
type, since handlers take any parameters and Tondo has no overloading. The
checker recognises the routing methods of `http.App` with a literal path:
it checks a typed handler on its own, binds it to a hidden local and checks
an adapter it writes as syntax, `(·request) { http.Reply.json(·handler(
·request.intParam("id")?, ·request.json()?)) }`, so every rule and error of
the language applies to it; the expected types of the handler's parameters
pick what `json()` decodes. The route becomes `app.route(...)` with the
operation and schemas of OpenAPI written from the types, as `std.json`
encodes them. Untyped routes with a literal path get their operation too.
The AST derives `Clone` for this.

## 2026-10-23 — No LLM dialect; an API inspector instead

The Tondo LLM Form was measured before building it, on the repository's
171 sources and seven tokenizers (OpenAI o200k and cl100k, Qwen2.5-Coder,
DeepSeek-V3, Llama 3, Mistral Nemo, Gemma 3), with an encoder on the real
lexer whose output kept every file's tokens. Against canonical Tondo without
comments, TLF used 81–88% of the tokens, and Tondo without indentation or
optional spaces, a statement per line, used 84–87%: the saving is the
whitespace, which plain Tondo already allows, and the `;` line was cheaper
only on Gemma. Tabs saved 2%, no indentation alone 8–9%, and a Python-like
dialect without braces only 5%. Words are 53% of the tokens and punctuation
34%, so syntax alone cannot save much more. Declarations without bodies took
26% of the tokens, which is where an agent saves: it reads far more than it
writes. So the dialect and its specification went, `tondo fmt --compact`
prints the compact form, and `tondo api` shows a module's declarations and
documentation, with the compiler's intrinsic modules written in `std/api`.

## 2026-10-23 — The toolchain carries its guide

`tondo guide` is the documentation an agent reads before writing Tondo,
shipped in the binary so that it matches the compiler: an overview with the
rules that differ from other languages and the commands an agent uses, and
a topic per area, short enough to read only what a task needs. Every
example compiles in a test, and every example of a mistake fails with the
code it names, so the guide cannot drift. `--skill` prints the overview as
an agent skill. Writing the mistakes down showed six that the parser and
checker only reported as unexpected tokens or unknown names; each now says
what to write: `if let`, `|` in patterns, `else` on its own line, a keyword
as a name, a C-style `for`, and braces inside a string.

## 2026-10-23 — Panics say what failed and how the program got there

A panic that only named its class (`bounds`) left the reader to rebuild the
values and the path. Now each message carries the values: the index and the
length with the valid range, the operands and the type of an overflow, the
divisor, the shift count, both sides of an asserted comparison, where a
reentrant lock was first taken. And every report has a stack trace. The
compiled code and the runtime keep frame pointers, and the compiler writes a
table from each call's return address to its function and line, so a walk
of the frame chain costs nothing until something fails and needs no debug
information or unwinder. A spawn records the stack it was called from (a
loop spawning from one place shares one record, so spawns cost what they
did), and a task's trace continues through the tasks that started it up to
`main`. A deadlock lists where each task waits, from the frame pointer it
saved when it parked. Stack overflows and invalid memory accesses, which
stay outside the panic model, print the same trace from a signal handler on
an alternate stack before the signal ends the process; a crash inside C is
traced from the program's call into it. Reading a trace allocates nothing,
so the handler cannot deadlock on an allocator the crash interrupted. The
test runner's JSON report fills `stack` from the trace.

## 2026-10-23 — Errors name the fix

A battery of the mistakes that people and models bring from Rust,
TypeScript, Go, Python, Java and C# showed which errors only said
"expected end of line, found `-`" or "unknown name `null`". The parser now
looks at the tokens around a syntax error and names the Tondo form: `->`,
`as`, `<T>`, `[Int]`, `===`, closures with `|x|` or `=>`, `struct`, `class`,
`interface`, `impl P {`, `use`, `async`, `await`, `while`, `loop`, `do`,
`try`, `switch`, `throw`, `let mut` and template strings. The checker does
the same for names, types and methods of other languages (`null`, `True`,
`println`, `HashMap`, `int`, `toInt`, `unwrap`, `forEach`), suggests a
close name for a typo of a binding, function, field, method, variant or
standard module, lists the fields or variants otherwise, and says when a
standard module is not imported. Errors that cascaded are reported once:
`{}` for an empty map, an operator on a value still in an option or a
result. Two silent mistakes are errors now: an `if` without `else` whose
value is used, and `return value` in a function without a result. A root
type named like a type parameter of the prelude, such as `E`, no longer
reports errors inside the prelude.

## 2026-10-23 — One serialization protocol for every format

Before TOML, YAML, MessagePack and CBOR, the traits that JSON owned moved to
`std.serialization`, as its specification foresaw: events that every
format reads and writes (scalars, numbers as written, text, bytes, and the
bounds of lists and maps with their keys), one error type with a path, a
line and a column, a `Source` and a `Sink` that each format gives, and
`Encode` and `Decode` with methods generic over them. Generic methods keep
every call direct after monomorphization; the cost on a JSON round trip of
100,000 records is about 3%. `Source` has three required methods and the
helpers that generated code uses as default methods. The compiler derives
the shared traits, so one type reads and writes every format without
code; a format without null leaves out the members that are `none`.
`json.JsonError` and `json.ErrorKind` remain, as aliases of the shared
ones; `json.Encode` and `json.Decode` are gone, since the language has no
trait aliases, and their users now name `serialization.Encode`.

## 2026-10-23 — TOML on the shared protocol

`std.toml` reads TOML 1.1 with `toml_edit`, the reference parser of the
Rust ecosystem, into the events of `std.serialization`, each with the path,
line and column of its value, and writes documents from events through the
same library, so quoting, escaping and the order of tables are right by
construction. The writer chooses the form: a map in a map is a `[table]`,
a list of maps `[[tables]]`, and a map in another list an inline table.
TOML has no null, so formats now say whether they leave out `none`
members, and a `none` elsewhere is an `Unsupported` error with its path.
Dates and times are a shared event, `DateTime`, which `time.DateTime`
reads and writes; JSON writes it as text. The legacy specification of
`std.toml` described views, validators and canonical encoders that no
program needed; the section now specifies what exists: `decode`,
`encode`, `parse` and a navigable `Value`. A program that uses TOML grows
by about 500 KB, and one that does not by nothing.

## 2026-10-23 — YAML as a safe subset

`std.yaml` reads YAML 1.2 with `saphyr` and keeps the safe subset its
specification asked for: the core schema, so `yes`, `on` and dates stay
text; only core tags; text keys that do not repeat; no merge keys; and no
infinities. Aliases repeat their anchor's value, as a copy of its events
with the paths of where the alias is, and a document stops at a million
values, so a few lines cannot expand into gigabytes. Several documents are
read with `decodeAll` and written with `encodeAll`; `decode` asks for
exactly one, and says how many there were otherwise. Writing uses the
library's emitter, which quotes any text another reader would take for
something else and writes text of several lines as a `|` block; `none` is
written `null` rather than its `~`.

## 2026-10-23 — MessagePack, and bytes for every format

`std.messagepack` decodes with a reader of its own, small enough to give
each failure its byte and path, and encodes with `rmp`, which writes the
shortest form of every integer and length. Because MessagePack writes the
count of a list or map before its items, the shared `Sink` receives counts,
and the writer checks each against the items written: a count that does
not match can only come from an `Encode` written by hand, so it panics
with what happened instead of making every `encode` fallible. Bytes became
a shared type, `serialization.Bytes`, written natively by binary formats
and as base64 by text ones, and the timestamp extension is the shared
`DateTime` event. Keys are text, or integers read as their digits; the
legacy specification's maps of any keys, raw views and canonical encoder
were left out until a program needs them. Generating the decoding of an
enum used a local that a field named `name` shadowed; it is `__variant`
now.

## 2026-10-23 — CBOR in its preferred serialization

`std.cbor` needs no library: the decoder reads every major type with
definite and indefinite lengths, half, single and double floats, the date
tags 0 and 1 as the shared `DateTime`, and the integer tags 2 and 3 when
they fit 64 bits, passing any other tag through to the item it holds; the
encoder writes the preferred serialization of RFC 8949, the shortest head
and the shortest float that keeps the value, with definite lengths. Map
keys keep their order unless `deterministic: true`, which sorts them by
their encodings as section 4.2 asks and rejects a repeated key; the
writer buffers each container's items for that, which costs a copy per
level. The examples of the RFC's appendix A are a test.

## 2026-10-23 — The network without a thread per connection

`std.net` is TCP, TLS, UDP and names over the tokio runtime HTTP already
has. `connect` resolves its host and tries each address, which the legacy
specification forbade; a program that wants to choose calls `resolve`.
A connection's reads and writes go through two `std.io` streams of a new
mode, `Ready`, whose host never blocks: when it would, the task polls a
future in place with a waker that notifies it, so it parks without holding
a worker or a thread, a timeout is a deadline on that future, and a
cancelled task drops it. The stream's operations run again after the
wait, so each changes nothing before its host says it would block;
`read_rest` keeps what it read ahead for that. Over plain TCP the task
reads and writes the socket itself; a write the socket cannot take whole
leaves the rest to a tokio task that sends it in order, and waits only
past 256 KiB pending. TLS moves its bytes in two tokio tasks, and a
listener's handshakes run in their own, so a slow client holds up no other.
Listeners queue as many connections as the system allows, after 2 000
simultaneous clients were found retrying for seconds behind tokio's 1 024.
Reads into a stream's buffer no longer zero 64 KiB each time. `http.Tls`
became `net.Tls`. Measured on loopback against Go: bulk transfer 4.5 GB/s,
one connection's round trip 22 µs (Go 12), 2 000 connections of ten round
trips 0.19 s (Go 0.10); the rest is the hop from tokio's reactor thread to
a worker, which only polling the network from the workers would remove.

## 2026-10-23 — Protobuf waits for gRPC

Serializing Protobuf without gRPC calls would serve the least common use
of it, and the two share one generator: messages and services come from
the same `.proto` files. gRPC also needs what `std.http` does not offer
yet, HTTP/2 trailers, streams both ways and deadlines, since its client
does not expose trailers. Both are a later milestone, designed together;
the standard library's fourth milestone closes with `std.net`.

## 2026-10-23 — `spawn detached`, and a warning for spawns in loops

A task nobody waits for is still waited at the end of its block, which
keeps what structured concurrency gives: a function returns after the
work it started, and cancelling a task cancels what it started. The
surprise was a loop: `for connection in listener { spawn serve(connection) }`
served one connection at a time, silently, which is what a program written
by someone used to Go or JavaScript does first. Releasing a task is now a
form of the language, `spawn detached call()`, instead of
`(spawn call()).detach()`, and a `spawn` whose `Join` nobody uses inside a
loop warns (`W1013`) with both ways out. Making every unused `Join` detach
was the alternative; its mistakes are races and lost work, which tests see
less than a program that is slow or waits.

## 2026-10-23 — Idle workers do not spin

A task woken by the network waits for a worker to wake, which is most of
what separates a round trip over loopback (20 µs) from Go's (12 µs). Idle
workers that spin 20 µs before sleeping, two at most, took a quarter to a
third off that round trip, and cost 3 to 11 % on channels between tasks,
spawning and many connections, whether they spun busily or yielding; that
trade was not taken. The way to Go's latency is the one Go takes, workers
that poll the sockets themselves instead of a tokio thread waking them,
which belongs to a later milestone. The experiment found that a worker
spinning when `main` ended missed the notification and slept for good: any
wait added to the scheduler must look at everything again afterwards.

## 2026-10-23 — Functions compile on every core

Cranelift compiling each function took two thirds of a large build: 0.95 s
of 1.48 s for 43 000 lines in 2 400 functions. The IR of every function is
still built in order, since building it declares what it uses, and then
the functions compile on every core and are defined in the same order as
before, so the executable is the same, byte for byte. That build takes
0.67 s; a small program's, about 0.25 s, is mostly linking. A cache of
compiled functions between builds would save the rest of the compiling,
but with generics its invalidation is subtle, and no build is slow enough
yet to need it.

## 2026-10-23 — Tests in many orders of their tasks

Safe Tondo has no data races, but a test can still depend on which task
runs first. `tondo test --schedules N` runs the selection N times, each in
a fresh worker whose tasks run on one thread: whenever several can run, a
seeded generator picks the next, and each task gives way after every call
that may wait, the points where the order between tasks can change. The
generator also picks among the ready operations of a `select`. A failing
test prints the command that runs its first failing order again, which
repeats it exactly while the test waits only for its own tasks; the clock,
the network and files stay real. With one worker a panic's wait for the
other tasks' cleanups would wait for itself, so that thread runs them.

## 2026-10-23 — A test that leaves tasks running fails

The runner already moved to a fresh worker after a test that left tasks
alive, and said nothing. Such a task, waiting on a channel nobody closes or
running on, is usually a mistake, and it makes the tests after it flaky; the
test now fails, saying for each task where it waits, or that it still
runs, and where it was spawned, from what the runtime already keeps for
deadlocks. Cycles of shared handles, the other way to leak, are left until
`Ref[T]` exists and makes them common.

## 2026-10-23 — Workers poll the network

Sockets without TLS left tokio for an `epoll` or `kqueue` of the workers'
own, through mio. A worker with nothing to run waits on it instead of
sleeping, unless another worker already does, and runs the first task an
event wakes on its own thread, waking no other worker for it, as Go's
scheduler does; the hop from tokio's thread to a worker is gone. What a
socket could not take at once goes when it says it can take more, from
whichever worker sees that, and a stream that lets go of the socket
before then ends its direction after the last byte. Two rules keep the
network attended. A worker with tasks queued looks at it every 61
tasks, so the tasks it wakes do not wait behind a queue that never
empties. A watcher wakes a sleeping worker when no worker has waited on
it for 10 ms, which is Go's `sysmon`: a server whose polling worker ran a
handler 100 ms long answered another client after 95 ms without it, and
after 5 ms with it. The watcher sleeps while a worker waits on the
network. TLS and names stay on tokio. Scheduling a task no longer signals
the condition variable when no worker sleeps. On loopback: one
connection's round trip 12 µs (Go 12), 2 000 connections of ten round
trips 0.13 s (Go 0.11), bulk transfer unchanged.

## 2026-10-23 — `Ref[T]`

A `Ref` is a handle to an object that holds its value after a header of
two counts, strong and weak, so `WeakRef` needs no other object, and the
value's size. `==` compares addresses and hashing takes the address, which
never moves. `reference.value` is a projection through the handle, a place
that compiled code reads where it is, so observing a large or affine value
copies nothing; a read that keeps the value retains it as reading a field
does. Nothing writes through it: an assignment or a method that changes its
receiver says that the value never changes and points to `sync.Mutex`,
and moving an affine value out of it says to use it in place. Encoding a
`Ref` is refused like any handle, since identities are not serialized.

## 2026-10-24 — Cycles of references are collected

Reference counting kept every cycle forever, which the specification
forbids (16.7): a `sync.Mutex` holding a closure that captures it was
three objects lost. A cycle needs something that changes after it is made,
since values, closures and `Ref`s never change, so it passes through
shared state: a `std.sync` cell, a channel's buffer, a task's result. The
compiler works out which types can reach a cycle (a closure, or a cell
whose state can reach a cell of its own type again) and generates, for
those only, a function that reports a value's references, as it already
generates one that releases them. Cells whose state is such a type
register with the collector, closures and reflected values keep the
function for what they hold, and nothing else changes for other types.

A collection starts from the registered cells and counts, for each object
it reaches, the references coming from the others; an object with more is
held from outside, by a task, a variable or the runtime, and lives with
all it reaches. The rest is garbage: its cells give up their state, and
counting frees everything else, so there is no second way to free. A task
still running holds its join and its group without a count, and says so.
The counts must not change while they are read, and a task walking a
graph could move a reference between two reads, so the workers stop at
safe points: between tasks, after calls that may wait and around calls
of C. A task that runs long without one makes the collection give up
after 2 ms and try again. The runtime's own threads never follow the
references of Tondo values; one that frees a registered cell waits.

A collection comes once as many cells were created as objects stayed
alive in the last one, at least 1 024. Six tasks doing nothing but making
cycles outran the collector's thread, and pauses grew to 42 ms; a thread
that registers cells four thresholds ahead now waits for the collector at
its next safe point, and the same run paused at most 0.9 ms. Channels,
spawning and network round trips measured the same as before. Garbage
found is released after the workers resume.

Memory runs out only after a collection: when an allocation fails, or a
`meta` program's budget would be passed, the allocating thread steps out
of Tondo code where it is and waits, up to a second, for the collector's
thread to finish a collection, then tries again. The collection does not
run on the allocating thread, which may hold a lock that freeing garbage
needs; the collector's thread starts with the first registered cell, so
it exists before memory is short, and may itself go past a budget while
it frees. A program making 1.6 GB of cycles runs in a budget of 200 MB,
or under `ulimit -v` of 1.5 GB, where it used to stop.

## 2026-10-24 — `WeakRef[T]` in the prelude

`WeakRef(reference)` and `weak.get(): Ref[T]?` are all there is, with the
prelude's other names in the language specification (26.3), since the
library's may not add any. A weak reference is the `Ref`'s own object with
one more weak count, so making and copying one allocate nothing; `get`
takes a strong count unless the strong ones reached zero. Garbage on a
cycle still has counts until its cells give up their state, so the
collector marks the `Ref`s it found dead while the workers are stopped,
and `get` refuses those: a weak reference never gives back a half-freed
cycle. Weak references have no equality, since what they compare by would
be an object that may be gone; comparing what `get` gives says what is
meant.

## 2026-10-24 — `std.executor`, on tasks the language already has

The legacy contract was written for the old language: `scope`, `await`,
`suspends`, a `Join[T, E]`, pools a program had to close or cancel, a pool
for blocking work. Here a job is an ordinary task, `pool.submit(job)` gives
its `Join`, and the block that owns the `Join` waits for it or cancels it
as any, so a pool needs neither a cancellation of its own nor closing: it
is a handle of two semaphores and a flag, written in Tondo. A job holds
its place and then a worker as permits, which return as the task ends,
also when it is cancelled waiting for a worker. Which waiting job starts
first is not promised. There is no blocking pool, since a call of C that
stays in the system already gets another worker in its place.

An actor is a task reading a channel. Its `Actor` holds the only strong
`Ref` to the sender, its `ActorRef`s weak ones, so `send` cannot find a
channel closed under it, and the end of the owner's block releases the
`Ref` first, which closes the mailbox, and then the `Join`, which waits
for the messages to be handled. Sending uses a private operation of
`std.internal.channel` that reports a closed channel instead of panicking.
`ref` is a keyword, so the handle comes from `reference()`; and since a
library's `self` is a loan, `stop` does not consume the actor: it closes
the mailbox and waits for the outcome the task records, which stopping
again gives as well.

A closure that cannot fail now fits `fn(...): !E`: inferring it with the
error unknown makes it infer its errors, `Never` when there are none, and
`?` on a `T ! Never` only takes the value. The same made the testing
specification's canonical `testing.withVirtualTime(...)?` compile, and a
result that cannot fail may be dropped like `Unit`.

## 2026-10-24 — What the language review found missing

Multiple assignment is lowered to what exists: the places are resolved
left to right with their indices held in temporaries, the value is
destructured into hidden bindings, and each place is written in turn, so
swapping values that are not `Copy` works because writing a moved
binding fills it again. Places that overlap before the program runs (the
same binding, field or constant index, or one inside the other) are
`E1405`; swapping affine elements of a collection is not offered. Single
variadic arguments may come before a spread, which concatenates them
with it when the elements are `Copy`. A script, a test or a closure that
infers its errors now infers the union of all it propagates, where the
first one used to fix it. `defer` takes calls through function values,
as `spawn` already did.

`Send` is checked where a value crosses between tasks: what `spawn`
takes and gives back, a channel's values, a closure that becomes a
`fn(...)` value, which any task may call, and a type argument for a
parameter declared `T: Send`. Only a `Pointer` and what holds one fail it
in 0.1, and a type parameter without the bound is taken as `Send`, so
generic code instantiated with a pointer is not caught.

## 2026-10-24 — The `core` warnings

A warning is for the code its reader can change: those about the standard
library, the dependencies, and what derives and generators wrote are
dropped. Imports, naming and confusable names are checked as the linker
walks each file, before declarations are renamed; unused bindings and
parameters as the checker resolves names, where a read is a use of the
binding by name and an assignment is not, except through a `mut` or `var`
loan. A name that starts with `_` is not reported, so a binding or a
parameter that holds a permit or a lock until its scope ends has a way to
say so; `_` alone binds nothing, as 5.4 says, so a function may take
several.

Names follow 5.4 with acronyms as words: a run of capitals before a word
ends one word at its last capital (`HTTPClient` is `Http` and `Client`,
`UInt8` is `U` and `Int8`), and the warning gives the conventional name.
What mirrors C keeps its names: `extern` functions and types, and a module
`tondo bind` wrote, known by the line it starts with. Two names are
confusable when their UTS #39 skeletons match and one is not ASCII, as
`unicode-security` computes them for Unicode 16.0.0; between two ASCII
names the skeleton would confuse `modern` with `modem`.

Writing the cases found that a discarded index, `_ = values[9]`, did not
check its bounds, because a place that is never read was never loaded;
lowering now reads it.

`E1504` replaces `E1002` for a method on a type the module does not
declare, which a qualified owner, `fn models.User.greet`, now reports
instead of a syntax error, and `E1505` for fields, variants and methods
that clash. A `#!` below the first line, or one starting a file that is
not a root script, is `E1805`.

## 2026-10-24 — Interrupting `tondo test`

Each worker runs in a process group of its own, so a Ctrl-C reaches only
`tondo test`. It stops dispatching tests and sends each worker `SIGTERM`,
which a test build answers by cancelling all its tasks, the one running
the test too: their `defer`s run at their next wait, and the worker
starts no other test. A worker that ignores it, in a loop that never
waits, ends when its own grace after a cancellation does (5 seconds,
killing the processes it started) or when the runner's does (10 seconds,
killing its group), or at a second Ctrl-C. Exit `4` says the workers
ended by themselves, `3` that one was killed. What the interruption cut
has no outcome, the human output shows what ran and says it was
interrupted, and no report, JUnit file or snapshot is written.

## 2026-10-24 — `tondo doc-test`

The fixtures of Appendix C are written once, in the manifest the
appendix names, `conformance/0.1/fixtures/tondo-fixture-manifest.txt`,
whose hash every record carries. The runner turns its lines into Tondo:
an opaque type is a record without fields, or one holding a `Join` when
it is `Send` but neither `Copy` nor `Share`, so moving it is checked as
the language checks any affine value; an operation gets a body that is
never run. A fixture's declarations go at the end of the example, as the
appendix says, and its modules replace the standard ones of the same
name, except `std.console` and `std.process`: what the manifest declares
of them is part of what they have, and a pipeline only runs through the
real one. An operation a fixture declares on a type of the language is
used only where the toolchain has none, and a type the prelude has, such
as `Deque`, is the prelude's. An example without `main` or statements is
checked as a library.

The examples showed that the language had no closures called once: one
that gives a capture away is now `CallOnce`, a call consumes it, and it
cannot become a `fn(...)` value or satisfy `Call` or `CallMut`. Only the
check changes: reading a capture still takes its own reference, which the
closure gives up when it goes.

They also showed two places where the specifications disagreed with
themselves: the `tondo` category took no imports, which fifteen examples
of the standard library and one of the language write before their
statements, so a syntax sequence may now begin with them; and
`spec.application` took an `Array[env.Value]` that `env.args()` does not
give, so it takes an `Array[String]`. The examples of the four
specifications pass, and a test checks them.

## 2026-10-24 — Tondo links ELF executables itself (H12, first part)

The linker reads the program's object, takes from the runtime's archive
and from native archives only the members that define what is missing,
and binds the rest to shared libraries found where the system keeps them
to run programs, by the names they run with (`libc.so.6`, `libm.so.6`,
`libgcc_s.so.1`; musl's one library), so no development package is
needed. What shared libraries define is bound when the executable
starts, all at once (`BIND_NOW`), through a GOT and PLT entries that jump
through it, with the versions each library defines. Sections that
nothing reaches from the entry and the constructors are dropped, the
runtime's thread-local accesses are relaxed to the executable's model,
and `.eh_frame` keeps the descriptions of the functions that stay, which
`.eh_frame_hdr` indexes. The runtime brings the entry, `tondo_rt_start`,
which calls the C library's `__libc_start_main` with a function that runs
the constructors, as the C toolchain's start files do. `tondo build
--strip` leaves out the symbol table; Tondo's traces use their own table.

Executables are position independent, as a C toolchain makes them, so
the system loads them anywhere and attacks cannot rely on where their
code is. The code costs nothing more, since it is already position
independent; the words that hold the executable's own addresses move
with it when it starts, listed as `DT_RELR` bitmaps where glibc reads
them (it defines `GLIBC_ABI_DT_RELR`, which the executable then asks
for) and as relocations otherwise.

## 2026-10-24 — Static executables (H12, second part)

`--static` on `build`, `run` and `test` links a static executable on
Linux: the runtime built for musl, musl's C library and its unwinder,
which Rust ships for its musl targets and the compiler carries. Tondo's
linker links them with no loader and no dynamic section; the executable
starts in musl's `rcrt1.o`, which relocates it and calls the runtime's
`main`, as a C toolchain's start files would. Shared libraries cannot
come in: a static executable has no loader, musl's `dlopen` needs one,
and a library built for glibc would bring a second C library into the
process. Archives can; one built for
glibc links when it uses nothing only glibc has, and the error says when
it does. The compiler carries both runtimes compressed, at about a
quarter of their size, and writes each to the cache the first time it
links. Where there is no C compiler for musl, the runtime's C code for
musl is compiled by the system's, without `_FORTIFY_SOURCE`, whose checked
functions musl lacks.

## 2026-10-24 — Tondo links Mach-O executables itself (H12, third part)

On macOS the linker cuts each section of the objects into atoms at their
symbols and keeps the atoms the entry and the constructors reach, as
`-dead_strip` does. What `libSystem`, the frameworks and other dylibs
define is bound when the program starts, by name, in whichever library
the program loads that has it (flat lookup), so linking needs no SDK and
no `.tbd` stubs: a dylib is named by the path it has in the system, where
it no longer exists as a file. The executable is position independent,
as macOS requires; thread-local variables are descriptors that `dyld`
initializes; `__unwind_info`, rebuilt from the objects' compact unwind
entries and pointing into `__eh_frame` for the functions only DWARF
describes, lets C++ exceptions and backtraces cross the program; and
an ad-hoc signature, which arm64 requires before it runs any code, covers
the file.

## 2026-10-24 — Executables without a C toolchain (H12)

`tondo` links every executable with its own linker, on Linux and macOS.
`TONDO_CC` names a C compiler to link with instead, should a system need
it. CI runs the cases and projects in containers with
no C compiler, Debian and Alpine, dynamic and static, and the cases once
more with `TONDO_CC=cc`. `tondo bind` still reads headers with a C
compiler's preprocessor.

## 2026-10-24 — Counters of running programs (H13, first part)

A Tondo program started with `TONDO_DIAGNOSTICS=1` serves the tools that
watch it on a Unix socket, `$TMPDIR/tondo-<uid>/<pid>`, in a directory only
its user can open, as .NET's diagnostics do; without it, the program opens
no socket and counts nothing for them, so that one nobody watches pays for
nothing but a load where each count would be. Attaching from outside, with `ptrace` or
`task_for_pid`, needs permissions that macOS does not give and Linux
restricts. A runtime thread of its own answers every tool with `poll`, so
a program whose workers are busy or stuck still answers, and neither its
sockets nor its memory count in what the program shows. `tondo ps` lists
the programs and removes the sockets of those that died without removing
theirs; `tondo counters` samples one every second, named by its process or
its file, as a table or as JSON lines with the rate of each total. The
runtime counts memory, objects, the collector's pauses, tasks, workers and
their calls of C, timers, the bytes of `std.net` and HTTP requests;
sockets, files and pipes come from the process's descriptors, so those of
C libraries count too. `std.diagnostics` gives a program counters and
gauges by name.

An atomic operation for each allocation would cost dearly on many cores.
The count of live objects that the leak check reads already was one
atomic for the whole process, and a program that allocates on four tasks
ran 40% faster without it. Each thread now counts in a block that only it
writes, with no atomic operation, and the tools read the sum of every
block; a runtime thread's block goes to the next one that starts. While
nothing watches the program, an allocation, a free and each object read
one word of flags inline, the same word that says whether a `meta`
program keeps to a budget of memory, and nothing else runs: a call to
code that would return at once, or two flags read apart, had cost that
program 4%. Watched, it runs about a fifth slower, every allocation
counted and some sampled. The leak check still counts objects in one
atomic, so that the count at exit is exact.

Measuring it showed that the program's time on four cores changed by
nearly half with where its memory lay: a single allocation of a few
bytes before `main`, as reading an environment variable makes, moved it
from 150 ms to 280 ms, while on one core it did not change. glibc makes
a thread's cache of freed blocks, whose counts change at every
allocation, at the thread's first free, right after the block freed.
That block, allocated again, became the closure of the first task, which
the thread that ran the task freed and then reused for a text builder at
every interpolation; when the counts and the block shared a cache line,
the main thread and that one took it from each other at every
allocation. The runtime now frees a block and allocates it again before
anything else, and keeps it, so the main thread's counts follow a block
nobody uses. The time also moved by a tenth with where the runtime's
functions lay, whenever one of them changed; each now starts a cache
line, which costs an executable 8 KB, and that program takes 147 ms
whatever its layout.

## 2026-10-24 — Traces of running programs (H13, second part)

While a tool traces it, the runtime records each run of a task on its
thread, where the task waits when it stops, each spawn with the function
the task runs, the collector's pauses, calls of C of a millisecond or more
and panics, every thread into a buffer of its own; while nothing traces,
each of those costs a load. Every millisecond of processor time, `SIGPROF`
samples the stack of the thread that runs into a ring made in advance,
which a signal handler can write without allocating or locking; samples
come as often as the kernel's clock lets them, every 4 ms at 250 Hz. The
tool takes what was recorded ten times a second, over the same socket, and
writes Trace Event Format, which Perfetto opens, and folded stacks, which
flame graph tools read: formats that people and models already know. The
runtime names the program's frames from its table of functions; other
frames carry the file and offset `dladdr` gives, and the tool names them
from the file's symbols. The body of `spawn f()` is now named `spawn f` and
kept in that table, so a trace names a task by its function; panic traces
still skip it. A program that `tondo trace -- program` starts waits for the
tool before `main`, up to five seconds, so the trace covers all of it.

## 2026-10-24 — Dumps of running programs (H13, third part)

`tondo dump` asks a program for its tasks, counters and live memory, and
`TONDO_DUMP=<dir>` makes a program that panics, faults or deadlocks leave
the same dump there; `tondo dump read` shows one. It is JSON in a format of
Tondo's own: an operating system's core dump on macOS needs entitlements,
and reading one would need to know the runtime's structures anyway. To show
where a running task is, the workers stop at their next safe point, each
noting its frame, as for a collection; a worker that reaches none, as a
loop that only computes, is asked with `SIGPROF` and answers from the
frame the signal interrupted. A task inside C shows the frame that called
it.

Live memory comes from samples that the runtime takes while it is
watched, as Go does: an allocation for every 512 KiB on average, at random
intervals so that no size is favoured, with the stack that made it, kept
in a table of four entries by address while it lives. An allocation costs
a thread-local countdown, and a free a byte read of its bucket. A sample of `n`
bytes stands for `n / (1 − e^(−n / 512 KiB))` of them, and its site is the
program's code past the standard library. Its type is the one the statement
made, or the collection it changed: the compiler gives each statement its
own source location and writes the type beside each call in the table of
traces, so naming it costs nothing when the program runs. Objects carry no
type, so who holds one waits for debug builds, where a header can say.

## 2026-10-24 — A debugger for debug builds (H13, fourth part)

`--debug` compiles a debug build: unoptimized, with a probe where each line
starts, and a table the runtime reads that names each function's bindings
and their types, with a function that shows each type: texts in quotes,
records with their fields, enums with their variant, collections with
their elements. A build without `--debug` has none of it. A probe passes
the addresses of the function's bindings and a bit for each that holds a
value: the code sets it when a binding is assigned and clears it when its
value moves or is released, so the debugger never reads memory that is
gone. A binding in a variable is copied to the stack when a probe runs.
While no debugger is attached a probe reads one flag; a stopped task waits
outside Tondo code, so collections and dumps go on, and the others stop at
their next probe. The debugger lives in the program and speaks over the
diagnostics socket, so it needs no `ptrace` or Mach ports, knows the tasks
for what they are, and shows values as Tondo writes them; gdb and lldb see
neither. `tondo debug` reads commands from a person or from its input,
with `--json` answers for tools and models; `tondo dap` turns the Debug
Adapter Protocol of an editor into the same commands. A program that
`tondo debug` starts waits before `main` from the moment the debugger
attaches, so that its first `continue`, however soon it comes, is the one
that lets it go.

## 2026-10-24 — Every object in the dump of a debug build (H13)

A release build's dump samples the live memory and names each sample's
type at no cost when the program runs; who holds an object needs every
object, which only a debug build pays for. While it is watched, its
allocator notes each allocation that compiled code made, with the call
that made it, whose type the table of traces names. A dump then reads
every object word by word for pointers to the others, and the tasks'
stacks for the objects they hold, so `tondo dump read <file> object
<address>` gives the shortest chain that keeps one alive, from a task's
stack. Pointers are found by their value, so a number that equals an
address counts as one; for a debugging tool that errs on the side of
keeping, which is the side that answers "why is this still here".

## 2026-10-24 — Libraries for C (H14, first part)

A Tondo package can be a library that a C program links. What C calls is
an `extern fn` with a body: the keyword already means C's calling
convention and a symbol, and `pub` already means published, so a library
publishes the `pub` ones of its package and nothing else needs a name.
Their types are those that cross to C as callbacks already do, and the
adapter that runs a callback runs them, with the symbol exported. A
library is asked for with `--library` rather than inferred from a missing
`main`, which scripts are to have a use for.

`tondo build --library` writes `lib<name>.a`, the program's object with the
whole runtime, and `<name>.h`, written from the signatures: C's names for
`std.ffi`'s aliases, `stdint.h`'s for Tondo's numbers, the `extern type`s
the functions reach, after those they hold, and the `///` documentation.
The archive is the runtime's as Rust builds it, 65 MB; linked with
`--gc-sections`, as the line the build prints does, a program that calls
it takes 1.2 MB without debug information, as a Tondo executable does.
A runtime in an archive brings no `main` of its own: the compiler writes
an executable's `main`, and the start code that the toolchain's own
linker uses refers to `main` and to `__init_array_start` weakly, through
the GOT, so a shared library made with the C toolchain links it too.

The runtime starts at the first call. A call from a thread of C used to
become a task that a worker ran while the thread waited; now the task
starts on the calling thread and moves to a worker only if it waits: a
call that returns a sum takes about half a microsecond, where the trip to
a worker and back took 7. The output a library writes is delivered when each call
returns, so it comes before what its caller prints next. Faults outside
the library's tasks and code go to the handlers the process had before,
since hosts such as Java's take faults on purpose; and a thread of C keeps
the signal stack it has. Two Tondo archives in one program would bring two
runtimes with the same symbols, so a program links one.

## 2026-10-24 — Shared libraries for C (H14, second part)

The toolchain's own linker makes the shared library, as it makes
executables: the roots are what the library publishes, which its dynamic
table holds and nothing else of the runtime, so a process loads several
Tondo libraries, each with its own runtime and none in another's way. The
library reaches its thread-local variables through the loader, with
`__tls_get_addr` on x86-64 and TLS descriptors on arm64, rather than in
the block a program reserves when it starts, so `dlopen` loads it at any
time. It holds itself loaded while its runtime runs, until its `<name>_stop` ends it (see "A
library that Tondo built ends, and is unloaded"). On macOS
it is a `MH_DYLIB` whose install name is `@rpath/lib<name>.dylib`, with an
export trie of what it publishes. The shared library of the example
program takes 1.2 MB, as its executable does.

## 2026-10-24 — A lighter runtime

Asked how heavy a library's runtime is, the measure was: 1.1 ms for the
first call, 31 threads and 6 MB more than the C program had, all for a
call that adds two numbers. Three things made it so, and none was needed.
The first call started a worker for each core; now a call from C starts
them only if it waits, as a spawn already did, and a call that returns at
once leaves the process with no thread of the runtime's. The samples of
live memory and the ring of a trace's samples were 8 MB of static tables
in every program; they are mapped when a program is first watched. And
where the system backs memory with huge pages whenever it can, the top of
a task's stack took a 2 MB page for the few kilobytes it uses; stacks now
ask for small pages. The library's first call takes 46 µs, it adds 0.8 MB
to its host, and nothing runs while it waits for calls; a program that
prints a line takes 3 MB instead of 7, and one with a thousand tasks that
wait, 8 MB instead of 63 to 84. The four-task program that allocates went
from 146 ms to 157; builds that differ from this one only in code that
does not run take from 157 to 163, since Rust's standard library comes
compiled and where its functions fall moves with the code before them.

## 2026-10-24 — Under qemu

Tondo for arm64 under qemu's user emulation, as `docker run --platform`
runs it on an x86-64 machine, failed seven of the cases that pass on arm64
hardware; they had been taken for the emulator's. Each had its cause.
qemu 11.1.1 gets `smulh` wrong when one factor is a 1 it knows when it
translates the code and the result goes to the register of a factor: five
cases multiplied by `sizeOf[T]()` of a byte, which panicked as an
overflow. The compiler no longer multiplies by a constant 1, which is the
other factor and cannot overflow. qemu also has a thread of its own,
which the runtime took for a thread of C that could still wake a program
whose tasks all wait, so a deadlock was never reported; the threads an
executable has before its program starts are now not counted. And a
debug build handed its table to the runtime after the diagnostics socket
existed, so a debugger that asked at once, as one under emulation does,
was told the program had none; the table now comes before anything else.
The cases now pass under emulation for arm64, dynamic and static, and for
x86-64, and so do the other tests, but two that need `git` and `kill`,
which the container did not have.

## 2026-10-24 — Targets

`--target x86_64-linux` and `--target aarch64-linux` build a static
executable for Linux on either architecture from any machine, as `--static`
builds one for this machine: Cranelift has both backends, and the linker is
the toolchain's own, so the target's static runtime and musl are all a
build needs. Go builds its runtime from source for any target; Tondo's is
Rust and C, which a user does not have the compilers of, so another
target's runtime comes built, as Rust's `rustup target add` brings it.
Carried in `tondo`, each would add 17 MB to its 50; it carries its own
machine's, and another target's comes in a pack, the runtime, musl and
the identity of the runtime's source, which `tondo target pack` writes on
a machine of that target. `TONDO_TARGETS` finds packs; downloads of them,
fixed by hash as dependencies are, come with releases. A program for
another architecture runs under qemu's user emulation, `qemu-<arch>` from
`PATH` or what `binfmt_misc` has, so `tondo test --target` tests it here.
The CI builds `tondo` across, tests it under emulation, and builds for
the other architecture with the pack of the emulated `tondo`.

## 2026-10-24 — Agents

`tondo mcp` serves the toolchain to agents over the Model Context
Protocol, from the compiler's own binary, as `tondo lsp` serves editors:
it needs nothing else installed and always matches the compiler. It
speaks both eras of the protocol, since clients still open with
`initialize` while 2026-07-28 drops the handshake for a version on each
request. The commands' tools run `tondo` itself, so they behave and fail
as the commands do, a crash or a hang does not take the server down, and
a timeout ends the whole process group; `check`, `fix` and navigation
analyze in the server, since they need the spans. Places count lines and
columns from 1, columns in characters, as diagnostics print them, which
the language server now does on request, publishing nothing. A debugging
session is a handle the server gives, as the protocol advises for state,
and no call waits on a running program longer than `wait`: `pause`
interrupts the debugger as Ctrl-C does. The results carry their data
without an `outputSchema`, since the JSON of the commands is what the
specifications define. `std.mcp`, for programs to serve their own tools,
and reloading a running program for agents are later milestones.

## 2026-10-25 — Setting agents up

`tondo setup` gives the coding agents of a machine the skill and the
MCP server, and checks that `tondo` compiles, runs a program and serves:
a `tondo` downloaded alone has no repository and no script to do it, and
the repository's script now only builds or downloads it and calls the
command. It registers the server with the agents' own commands, `claude`
and `codex`, since their configuration files are theirs to write, and
with the path of the `tondo` that runs it, since an agent started from a
desktop does not see the shell's `PATH`. It finds an agent by its command
or by its directory in the home, writes the skill where each reads
skills, and replaces what it registered before, so that running it again
updates everything.

## 2026-10-25 — Packages without `main`

A package of declarations only, as one others depend on, gave E1806 to
`tondo check`, to editors and, against testing 6.3, to `tondo test`,
whose check of the tested sources on their own asked for `main`. Only
building or running a program needs an entry point now: `check`, the
language server, `tondo mcp` and the tests check such a package as it
is, and `run` and `build` still say there is nothing to run, and that
`fn main() { ... }` or statements at the top of the file give it
something.

## 2026-10-25 — Live builds

`--live` builds a debug build whose code changes while it runs, under the
debugger or not, so that an agent or a person tries a change on the state
a program already has. Every call of a program's function loads its
address from a slot, one per function and signature, and the image keeps
tables of the runtime's functions, which it links all of, of the functions
of C it calls and of each type's identity. A reload compiles the whole
program again from the directory it was built in: Cranelift makes that
fast, and every later call then runs one consistent version. The
toolchain's own linker lays the object out as an image the runtime maps
anywhere, whose references to the running image are entries the runtime
fills from those tables, so no symbol of the executable is read and moving
it does not matter. The old code is never freed: frames still in it finish
there. A type whose fields or variants change is refused, since values of
the old shape are alive; `--watch` runs the program again instead. A
debug build's standard output now comes at every line, as to a terminal,
for the tool that reads it. Restarting a stopped frame with the new code
comes later.

## 2026-10-25 — What a reload changes

A closure made before a reload ran its old body, so a server whose handler
is a lambda never saw a change: closures and `defer`s now call their
bodies through slots too, and a closure's identity is its place among its
function's closures, how many those are, its signature and the shapes it
captures. A type changes shape in place when no running frame can hold a
value of the old one: Tondo has no globals, so then no such value exists
and nothing needs copying. The runtime stops the program, looks at every
task's stack against the types each function's frames may hold, and puts
the patch in before it goes on; otherwise it names the frame. Identities
carry the shapes their signatures reach, so that old code that remains,
as a closure that captured old values, keeps its version. Copying values
into a new shape while code that reads the old one runs needs on-stack
replacement: a milestone of its own, after the one that moves frames to the
new code of a function without type changes. `restart` returns from the
stopped frame as `return` would and calls its function again with the
same arguments: parameters are borrowed, so they are still there, and the
probe of the line answers whether to do it, so a live build checks for it
only where a debugger can stop.

## 2026-10-25 — Frames move to the new code

A reload left every running frame on the old code, so the loop of a
server's `main`, which never returns, never saw a change. A frame of a
changed function now moves to the new code at the next statement it
starts, on its own: each statement start of a live build checks, at its
probe, whether the patch moves frames from there, and if so writes the
values live there to a buffer the runtime lays out as the new code expects,
calls the new function with its arguments and that state, which enters at
the same statement, and returns what it returns. The old frame stays
below, waiting, and stacks leave it out. Statements match by text, not by
line numbers: the lines of the function that stay the same are matched by
their longest common sequence, a changed line takes the place of the old,
and the statement there must be of the same kind. Values match by binding
name, by order among the bindings of one name live at once, and those the
compiler makes by the statement that makes them, and each must keep its
type. When one does not match, a binding is lent, a value would not be
released or the `defer`s differ, the frame stays on the old code until it
reaches another statement, and reload says where and why. A patch now sets
only the slots of the functions that change, so that a function a later
reload changes still has the points of the code its frames run. A move
enters the code its state was made for, which the runtime records with the
move, so a patch that comes meanwhile does not mix two versions. Values of
a type whose shape changes still need starting again: copying them into
the new shape is the next milestone.

## 2026-10-25 — Less under emulation

CI took about 50 minutes, and 37 of them were the cases run three times
under qemu's emulation of x86-64 on arm64: as they are, linked statically
and as debug builds, about 12 minutes each where natively they take less
than one. The static and debug runs repeat what the test jobs of both
architectures already run on their own hardware, and the musl jobs
statically too. Under emulation the tests now run once, which still checks
that the `tondo` built across, for glibc 2.28, works where it was not
built.

## 2026-10-25 — Values of a changed type convert

A reload that changed what a type is made of was refused while a running
frame could hold a value of it, which a server's state always is. Values
have no identity (4.1 of the language), so a value of the new shape made
from the old one is that value: a frame converts the values it holds as
it moves to the new code, and until then it runs the old code with the
old values, so the two never meet. The running build's manifest
describes each type its points hold, by the keys of the types it is made
of; the patch rebuilds the old types from it as types of their own, of
the same names, so their layouts are the old ones, and writes for each
pair a function that converts a value or gives `none`, as the checker
would write it, so that layouts, references and the release of what a
failed conversion made come from the compiler as they are. Fields go by
name, variants by name; a new field, or one of another type, starts with
its type's empty value, and one without, as an enum, keeps the frames on
the old code with a hint to make it optional. A value of a variant that
is gone is only known when the frame moves: the conversion fails, every
value made so far is released, and the frame stays, which the program's
error stream says. Values with identity, as a `Ref` or a channel, would
need every frame that may reach them to move at once; a reload is
refused while a frame may keep a value of a changed type in one.
Frames of a function whose parameters or result change still finish on
the old code. A number converts to another numeric type as `T(x)` does.

A value whose type changed and no longer converts is never replaced by
an empty one. A field of such a type used to get one, as `none` for
`last: In?`, and the program went on without its value and without a
word. Now what holds such a type does not convert either, whatever is
between the two: an option, a tuple, a collection, a record or a
variant. A frame that holds it stays on the old code, and the report
says why, with the innermost type at fault. In a `Ref`, a context or a
`std.sync` value there is no frame to leave behind, as every task's code
reads the same value, so the reload is not applied. A field given
another type on purpose, as an `Int` made a `String`, starts empty as
before, and the report says that too. So does a field renamed that is
not taken for one, as when the same edit adds another or gives another a
new type: only when as many fields are gone as are new, and none becomes
of another type in their order, does each new one have the value of the
old one.

A refusal is the better mistake. Refusing without need costs a restart,
of seconds, and says so; going on without a value, or with one read by
another layout, is found much later, if at all.

An old type is found again by a digest of what it is made of. The digest
depended on the order in which the compiler met the types, so an edit that
only moved a type could make the old one look new, and what a `Ref` held
was read with another type's layout. The texts it is made from are now
sorted by name.

## 2026-10-25 — Frames move with their parameters converted

A function whose signature reaches a type of another shape is another
identity, so that callers and callees always agree, and its frames used
to finish on the old code: a server's `serve(config)` loop never saw a
change to `Config`. Such a frame now moves to the identity of the same
name and signature, with its parameters converted. Parameters are the
caller's, so the old frame hands them to the runtime, a word each, the
runtime gives the call of the new code converted copies, and releases
them once the call returns, to the old frame that then returns to its
caller. The result must be the same, as the old caller takes it, and a
parameter lent with `mut` or `var` must not reach a changed type, as it
points at the caller's value of the old shape. A reload reports only the
changes of shape it makes, while its conversions still reach frames that
earlier reloads left on older versions.

## 2026-10-25 — Numbers convert, closures follow

A field that became another numeric type started empty; it now converts
as `T(x)` does (8.6 of the language): always when the new type holds
every value of the old, and otherwise when the value fits, a frame whose
value does not staying on the old code until a statement where it does,
rather than losing it. A closure's identity carries its place among its
function's closures, so that editing its body keeps it; adding another
closure to its function renumbered it, and its frames finished on the old
code, as a server's handler loop did when `main` gained a lambda. The old
closure is now matched to the one of the same function and signature
whose text is most like its own, by the pairs of characters they share,
which a one-line lambda keeps through an edit as lines would not; its
frames move with their captures converted, unless the closure changes or
gives its captures away, as it then works on the closure's own; and when
only its number changed, the old identity's slot leads to the new code,
so values of it made before run the new body.

## 2026-10-25 — Renames keep values

A field renamed was a field gone and a field new, its values lost. The
language has no annotation to say so, and asking for one would go
against doing things by themselves; the edit itself says it well
enough. When a record loses as many fields as it gains, and each lost
one's values convert to the gained one in the same order, they are the
same fields renamed; variants pair the same way. A type the program no
longer has is the one it has newly, of the same kind and most of the same
field or variant names, if no other is as close; functions whose
signatures named the old type are then the same functions. The report
says each rename, so a pairing that was not meant shows.

## 2026-10-25 — What goes back to the old code converts back

Three kinds of frames finished on the old code because something of the
new shape would go back to the old: a result its old caller takes, a
value lent with `mut` or `var`, which is the caller's, and the captures a
closure changes, which are the closure's. Each now converts back, with the
same conversions the other way. The new code writes its result in the
new shape where the runtime says, which converts it into the caller's
place; a lent value, or captures, are copied in converted and, as the
loan is the call's alone while it lasts, the copy goes back converted
over the caller's when the call returns. Only a way back that loses
nothing is taken: every old field comes from a new one, every new variant
is an old one and every number fits; otherwise the frame finishes on the
old code, as before, and the report says why.


## 2026-10-25 — Values with identity convert in place

What a `Ref`, a channel or a `std.sync` value holds is shared between
tasks, so a copy of the new shape cannot replace it: it converts once, in
place, and no old code may touch it afterwards. A reload that needs it
stops every task at the start of a statement, as a debugger pauses them.
A task that waits does not get there by itself, and a server spends its
life waiting: when its wait has done nothing yet — a receive, a send to a
full channel, a lock, a sleep, a line of input — the wait ends and the
statement starts again with the new code, repeating what it did before
waiting, as evaluating its arguments. The alternative, waiting until each
task gets to a statement alone, changes nothing visible but would almost
never happen. Waits that did something, as `updateWhen`, which let go of
the lock, or `Barrier.wait`, which counted the task, do not start again.
The compiler records, for each call, what the rest of its statement may
use through such values; a frame whose rest uses them, other than passing
them to the program's functions, which run the new code, and whose task
cannot start the statement again, refuses the reload, and so does a lock
taken. A live build keeps a `Ref`'s value apart, one indirection more,
where one of another size fits, and remembers each `Ref`'s release glue,
so that old code releases a converted value with the new glue.

For a line of input to be such a wait, the console's input became a
stream like a socket's: a host thread reads it when a task asks, and the
task waits without holding a thread. A cancelled task waiting for a line
now stops at once, as 11.15 of the language says, and what arrives stays
for the next read.

## 2026-10-25 — Old code stays

A live build never frees a patch's code, and a frame that moves to new
code leaves the old one below it, returning what the new one returns.
Measured over a hundred reloads of a small program, memory grows by
about 13 KB each; a move costs one frame of a task's 8 MiB stack. Freeing
a patch would need to prove that nothing points into it: string literals
of its code are immortal and may be in any value, closures keep the code
of the patch that made them, and the frames that moved are still below.
Not leaving the old frame below would need tail calls, and so Cranelift's
`tail` calling convention for every function of a live build, with
adapters for all the runtime calls. Neither is worth its cost while only
a reload during very deep recursion would notice.

## 2026-10-26 — The compiler and the linker on every core

A build must give the same bytes whatever the machine (8 of the
toolchain), so work spreads over the cores only where items are
independent, and their results come back in the items' order: the
linker reads the archive members a round needs, the relocations of the
sections it reaches and relocates the sections on every core, and takes
their symbols in, in order; Cranelift compiles functions, and the parser
reads files and standard modules, the same way. The threads are made
once and wait between calls, since many calls have less work than making
threads costs; a call from inside another runs on its own thread. A test
builds a program twice and compares the bytes.

Measuring first showed that the largest costs were not a lack of cores:
reading the runtime's 65 MB archive at every link (now mapped), a lexer
that copied every token and every identifier, a parser that copied
tokens to move past them and climbed eleven levels of precedence for
each operand, and two checks for names that look alike that compared
each name with all others. A program using `std.http` and three
encodings builds in about 70 ms instead of 120; one of 24,000 lines in
about 430 instead of 770.

Building each function's IR on another core meets declarations made as
the IR asks for them, a string, glue, a function of the runtime, a debug
build's sites, which number the object's symbols in the order they come.
A worker builds a function with names of its own for those, recording
what it asked in order; then, function by function in their order, the
asks are declared as one core would have declared them, and the
function's references renamed. The object is the same, byte for byte,
which every case of the tests confirms in each kind of build. A function
that calls C is built again in its turn, since whether it calls a symbol
directly depends on the calls before it.

## 2026-10-26 — The VS Code extension

The extension lives in this repository, in `editors/vscode`, so that it
changes with what it drives: everything it does is `tondo`'s, through
`tondo lsp`, `tondo dap`, `tondo test --test-format json` and `tondo mcp`,
and it only connects them to VS Code. It is TypeScript with one runtime
dependency, the official language client, bundled with esbuild into one
file. What does not need VS Code, finding `tondo` and reading the tests'
list and report, is tested with Node's own runner in CI, which also makes
the `.vsix`; running VS Code itself in CI would test VS Code more than the
extension. It is not published to the Marketplace or Open VSX yet: that
needs a publisher account, which is the maintainer's to create.

Debugging one test needed `tondo dap` to build a project's tests and run
one of them: `launch` takes the test's id, builds the tests with debug
information as `tondo test --debug` would, gives the executable a plan of
that test alone, and turns the runner's frames into a line that says how
the test ended.

## 2026-10-26 — The command line for tools

Every command takes `--json` and writes one object, `{"format":
"tondo-<command>-0.1/1", "ok": ..., ...}`, so that a tool reads the result
instead of parsing text, and knows which format it reads. `ok` is whether
the command did what it was asked, which a tool needs besides the exit
status: `check` exits 1 for errors and still answers. An error that stops a
command is `tondo-error-0.1/1` when JSON was asked, with its status and
whether it is one of usage. `check --json` was an array of diagnostics; it
is now that object, with the array as `diagnostics`, since an array leaves
no room for anything else a command has to say.

The commands, their options and what each does are one table, from which
`--help`, `tondo help` and the completions for bash, zsh and fish are made,
so that they cannot disagree. A mistake shows that command's help, not
every command's.

`tondo graph` reads the imports of a program without compiling it: the
packages, the modules with their files, and what each imports, as text,
JSON, Graphviz or Mermaid. Given a directory or a file, it says which
project holds it and which module it belongs to, which is what an editor
asks of a file it opens; a separate command for that would have answered
less. Tests are left out: they are not part of what the program is made
of.

`tondo test --test-format events` writes a line as each pass begins and
each suite or test starts and ends, and the report last, so that an editor
shows results as they come and still has the report that decides them
after retries. What a test wrote travels with its end rather than as its
own events: the runner learns which test wrote what from the frames that
order a worker's output, which may come after the test ended.

## 2026-10-26 — Tests for editors

An editor lists a project's tests when it opens and after each save, so
`tondo test --list` now stops once the tests are analyzed: it needs their
tree, not their code. The tree is cached with the build's key, which a
build of the same sources reuses.

`--exact` can be given again, so that the tests chosen in an editor run in
one invocation, sharing its build and its workers. Each id must still name
something: an id that names nothing is an empty selection, as a selector
that matches nothing is.

A failed `assert` on a comparison already showed both sides; the failure's
JSON now gives them apart, as `comparison`, so that an editor shows a diff.
What a test writes is an `output` event as soon as the runner knows whose
it is, so a long test's output shows as it runs; its `end` still carries
all of it, so that an event alone says everything about an attempt.

`tondo version --json` lists `features`, so that a client checks for what
it uses rather than for a version number, which a build of `main` does not
change.

The language server already analyzes each project as a build of its
tests, so it knows the tests as they are written: an editor that asks for
them gets `tondo/tests` with a project's tests whenever they change,
without saving and without a process. `--list` stays for a project no file
of which is open. The lenses over `main` came from a pattern in the
extension, which a script without `main` or a `main` in a string fooled;
the server puts them where the parser finds `main`, or a script's first
statement, which also serves editors other than VS Code.

## 2026-10-26 — Tests that run as files change

`tondo test --watch` runs the tests, then after each change those it can
affect, which VS Code's continuous runs use. Which tests a change affects
comes from the same imports as `tondo graph`: a test whose file changed,
or whose module or imports reach a changed module. Anything else, as the
manifest, runs every test, rather than guess. Each run is a whole
invocation in the format asked for, so a client reads a watch as it reads
one run.

A run that an editor cancels is ended with `SIGTERM`, which now stops the
workers as Ctrl-C does instead of leaving them to finish alone.

## 2026-10-26 — Coverage

`tondo test --coverage` counts what the tests run of the project's own
code, not its tests, dependencies or the standard library. The compiler
adds a counter where each statement the program wrote starts, at a loop's
head, at the start of each function, and where each way of an `if`, a `match` or `and` and `or`
starts, in blocks that lowering already makes for each way; a test build
with coverage is a build of its own. Each worker writes its counters when
it ends and `tondo test` adds them up, so the workers stay as they are. The
counts are not atomic: two tasks may lose an increment between them, which
can make a count low but never zero when the code ran, and an atomic add on
every line would slow the tests more than coverage is worth. Counting
where the generated blocks of a line start, as first done, made the line of
a `match` count once more for each arm that ran; counting the statements as
written makes a line's count the times it ran.

A function nothing calls is code that did not run, so a test build now has
every function of the project that is not generic, called or not. The
report is JSON for tools and LCOV for the many that read it; the counters'
layout leaves room for profiling and profile-guided optimization, which
need the same counts of blocks.

## 2026-10-26 — Running programs in VS Code

The extension shows what `tondo` already says as JSON: the programs to
attach to, picked by name from `tondo ps` instead of from every process of
the machine; their counters from `tondo counters`, in a view; a dump's
summary; and the modules of each project from `tondo graph`, in a view and
in Mermaid. A trace opens in Perfetto's web UI, which loads a file only
from a server it allows: the extension serves the timeline once on
127.0.0.1:9001, as Perfetto's own script does, rather than ship a viewer.

## 2026-10-26 — The debugger, part by part

The debugger already showed each binding as text with its structure, as
Tondo would write it: a record with its fields, a variant with its payload,
a collection with its elements. Rather than another kind of glue for every
type, the runtime reads that text back into its parts, so a value opens
field by field and a path names a part: `user.name`, `items[2]`,
`scores["x"]`, in `print`, in conditions, in logpoints and in an editor's
watches. Parts of a value too long to show whole do not open.

A function keeps the addresses of its bindings in a slot of its frame, at
the same place in every call: the first of its probes that runs with a
debugger attached says where, and the frames of any stopped task then show
their bindings, as they were when their line started. A binding that lives
in a register has a copy the probe writes; it is read back after the probe,
so a value the debugger sets stays.

A panic stops where the program's own code panicked, before it unwinds,
with its text: the most useful stop there is, so it is on by default. A
logpoint and a count of hits are the runtime's, so the program does not
stop for each hit. A dump opens in the same adapter, without a program,
at its tasks and stacks.

## 2026-10-26 — The language server, the command line and agents for an IDE

The language server answers what an IDE asks beyond names: who calls a
function and what it calls, from the uses the index already has; the
`impl`s of a trait or a type, and the types of a trait, which the index now
records; the declaration of a binding's type; the parameter each argument
goes to; the structure of a file, from its tokens; and the format of a
range, as the hunks where the canonical format differs. A name that is a
module the file does not import offers the import, as completion and as the
compiler's repair. In Tondo a directory is a module, so renaming one renames
the module: the imports of it and the names it is used by change with it.
The projects of the editor's folders are analyzed when it starts, so their
problems show before any file is opened.

`tondo explain` turns the registry of codes the specifications keep into
help, with the examples of the guide, whose examples of errors already
compile to the code they name; a diagnostic's code links to it. `tondo
new` and `init` make a project with a program and a test, `add` and
`remove` edit the manifest as a person would and fetch at once, so a
mistake shows while the manifest can still go back, `fix` is the MCP's
tool on the command line, and `clean` empties the cache of builds but keeps
what was downloaded unless asked. Agents get the same as tools.


## 2026-10-26 — The extension, from the first day

The extension says where it stands: the status bar has the version of the
`tondo` found, or that it is missing or too old, and a menu of what the
extension does; *New Project* runs `tondo new`, and a walkthrough goes from
installing `tondo` to a project run, debugged and tested. Check and build
tasks read the diagnostics as JSON, rather than match their text: the
Problems panel gets their ranges and codes, and the terminal shows them a
line each. The arguments and environment of programs and tests are
settings, for runs without a `launch.json`; one that has them keeps its
own. A snapshot that differs offers to be updated where its failure
shows, and the examples of Markdown documents are tests, by the line of
their fence, as `tondo doc-test` reports them.

## 2026-10-26 — `tondo setup` installs the extension

Setting Tondo up should leave the editor ready too, with nothing to do by
hand: `tondo setup` installs the extension in each editor of the VS Code
family it finds, through the editor's own command, as it registers the MCP
server through each agent's. The binary does not carry the extension: it
installs the `.vsix` it is given, or downloads the one CI made for the
latest good build of `main` with `gh`, as the install script already
downloads `tondo` itself; without `gh`, the install script makes it with
npm from the checkout. A missing extension does not stop the rest of the
setup, and the line about it says how to get one. The editors' own
commands find them, on `PATH`, or on macOS inside their applications,
which do not put them on `PATH`.

## 2026-10-26 — Benchmarks are tests that measure

The testing specification rules out a keyword for benchmarks, and a
benchmark that is not run with the tests rots. So a benchmark is a `test`
whose own body calls `testing.bench(name, closure)`: the analysis knows it,
as it knows the tree, so `--bench` runs exactly those and the list and the
editor mark them, and a plain `tondo test` runs each closure once, so a
broken benchmark fails like a test. The call is allowed only in a test's
own body, not in a helper, a closure or a suite's setup, so that whether a
test is a benchmark never depends on what happens when it runs.

The compiler turns the call into a loop that asks the runtime how many
runs come next, as Go's `b.Loop` does: the runtime warms up, sizes the
batches so that 50 samples fill the time given, and counts the allocations
of one more batch with an allocation hook of their own, so the samples are
not slowed by counting. What the closure gives goes to an opaque call, so
the optimizer keeps the work that made it. The spread reported is the
median of the distances to the median, which a sample delayed by
something else does not stretch.

## 2026-10-26 — Comparing benchmarks, and a gate for CI

A benchmark compared with numbers measured on another machine, or at
another time on a shared runner, measures the machines. So besides a
baseline saved with `--save-baseline`, `--against <revision>` extracts that
revision from git, once per commit into the cache, builds its tests with
the same compiler, and runs each unit there and then here, one after the
other: both sides share the machine and the moment. That is the comparison
a CI gate should use.

A change is judged by the interval of the change of the median, from a
thousand resamples of each side's samples with a fixed seed, so the same
measures always give the same verdict: slower or faster only when the
whole interval says so and the change is past 2%. `--max-regression`
fails the run on a slower verdict past the percent given, or on more
allocations or bytes per run, which are exact and need no statistics.
Each side is measured in four rounds that alternate which goes first:
a shared machine that speeds up or slows down between two runs otherwise
reads as a change, as when CI on a busy runner judged the same code 68%
slower.

## 2026-10-26 — Reports for people

The JSON report is for tools; people read a run in a pull request, in the
summary of a CI job, or in a browser. `--report markdown=<path>` and
`--report html=<path>` tell any run, not only benchmarks: what failed,
what skipped, what the benchmarks measured and how they compare, and the
coverage. Their form is not normative beyond their sections, so they can
improve without breaking tools. The HTML is one file that loads nothing
and runs no script, so a CI artifact opens anywhere: its charts are SVG,
the samples of each benchmark, its change with its interval, and the
coverage of each file.

## 2026-10-26 — Profiles: pprof, with lines

`tondo trace` already sampled where each thread is every millisecond of
processor time, but named only functions, and only as folded stacks. A
profile is useful when it names the line, and when the tools people
already use read it, so `tondo profile` writes pprof, which `go tool
pprof`, speedscope, Pyroscope and Datadog read, with the function, file
and line of every frame. The compiler already knew where the code of each
statement starts; it now keeps that, compressed as runs of lines, beside
the table of calls of stack traces: less than 1% of a binary, and nothing
to run, so a program in production can be profiled without building it
again. The encoder needs only the standard library, so the runtime can
use it when programs profile themselves.

A profile of processor time does not count memory, which would change what
it measures; a profile of memory does, as sampling memory was always
turned on only for the tools. Besides the samples of live memory, each
stack's samples now add up to what it allocated, which is what to cut
first. `show` credits each line of the program with what the runtime and
the standard library do for it, so the lines it lists are the program's.

## 2026-10-26 — Profiles of tests and benchmarks

A benchmark says how fast; its profile says why, so the two come from the
same run. `tondo test --profile` has each worker sample its threads, or
count its allocations, only while a test runs or a benchmark takes its
samples: the warm-up and the batch that counts allocations are left out,
so the profile is of what was measured. The worker writes what it
collected as the trace channel does, frames named, and `tondo test` makes
each into pprof, named after its test and benchmark. Sampling the threads
records no events, which nobody would read; counting allocations slows
them, so a benchmark measured that way says so in its documentation.

## 2026-10-26 — Profiles of tests and benchmarks

A benchmark says how fast; its profile says why, so the two come from the
same run. `tondo test --profile` has each worker sample its threads, or
count its allocations, only while a test runs or a benchmark takes its
samples: the warm-up and the batch that counts allocations are left out,
so the profile is of what was measured. The worker writes what it
collected as the trace channel does, frames named, and `tondo test` makes
each into pprof, named after its test and benchmark. Sampling the threads
records no events, which nobody would read; counting allocations slows
them, so a benchmark profiled for memory is not compared with one that
was not.

## 2026-10-26 — std.profile and labels

A continuous profiler, as dd-trace-go's, lives in the program: it takes a
profile every so often and sends it. `std.profile` lets a Tondo program do
that, with the same pprof as `tondo profile`, so the encoder moved to the
runtime, which the toolchain includes as a file. In the process the
runtime names its own frames from the executable's table of symbols,
which the loader does not export, and its Rust names it demangles.

Labels divide a profile, by endpoint or by span. A task carries the number
of its set, which the tasks it starts inherit, and a sample keeps that
number, which a signal handler can read; sets live in a table of fixed
size whose slots are taken in turn, each number with its slot's
generation, so labels made per request do not grow without end and a
sample whose set was replaced has none, rather than another's.
`withLabels` takes a body that gives anything, a result included, so a
body that fails is passed on with `?` like any call.

## 2026-10-26 — Profiles where the code is

A profile is read against the code, so the editor puts it there: after a
*Profile*, each hot line of the program ends with its share, its own and
with what it calls, and the flame graph opens beside it. The share credits
each line with what the runtime and the standard library do for it, as
`show` does, so the lines marked are the ones to change. An agent asks the
same with the `profile` tool, which gives each hot line with its code, so
it can optimize without reading a flame graph.

## 2026-10-26 — Signed and notarized on macOS

A `tondo` downloaded with a browser on macOS carries the quarantine
attribute, and Gatekeeper refuses a binary that is not signed with a
Developer ID and notarized. CI's builds of `main` are both: the
certificate goes into a keychain of the runner's own for that job, the
binary is signed with the hardened runtime and a secure timestamp, and
Apple notarizes a zip of it, with an App Store Connect API key, which
needs no account's password. `tondo` makes no executable memory of its
own, so the hardened runtime needs no entitlement. A bare executable
cannot be stapled, so Gatekeeper asks Apple on the first run. Builds of a
pull request have no secrets and are not signed; the script says so.

## 2026-10-26 — Inlining, with every frame kept

Go is fast on small functions because it inlines them, closures included
when the function that calls them is inlined too. Tondo now does the same
in its MIR, in builds that neither step through code, count it nor reload
it: a call of a small function becomes its blocks, with its parameters
the caller's arguments and a loan the place lent, which the MIR's
explicit ownership makes a copy without retains. A call through a `fn`
value the function made itself, a closure or a named function, becomes a
call of its body, the captures read from the value, and is inlined in
turn; the check for cancellation after it goes when the code inlined
cannot wait. Rounds repeat this, so `apply(f, n)` with a closure becomes
one loop.

A trace still names every frame (language 15.7), and a profile gives each
its function, file and line (toolchain 7.15): each call and each run of
code records the call it was inlined at, which records the one around
it, and the runtime expands them, without allocating, into the frames
they were. A heap's site skips the standard library inlined into the
program's code as it skipped its frames.

## 2026-10-26 — mimalloc

Tondo's tasks move between workers, so the memory one task allocates is
often freed on another thread. glibc's allocator makes that free wait for
the lock of the arena the block came from, and the benchmark that spawns
a thousand tasks spent most of its time there. mimalloc, under the
allocator that counts budgets and samples, gives each thread a heap of
its own and sends a block freed elsewhere back to it without a lock. It is
a dependency of C, as `ring` already is, and smaller than an allocator of
our own would be.

## 2026-10-26 — Strings grow in place

`x = "{x}..."` builds a new string and drops the old one, which makes a
string built in a loop cost the square of its length, and `format.Builder`
kept its pieces apart to avoid that. When nothing else holds the string,
which its count says, the text now goes on in the string's own block,
which mimalloc says how much it can hold, and the block grows by doubling
when it must; a string another binding holds is copied as before, so no
program can tell. The rest of the text must be of types whose `Display`
runs no code of the program, and must not read `x` again, whose bytes
would move under it. `format.Builder` is a string grown so, and a string
literal, which counts no references, is retained and released no more.
On 2026-12-12 a piece that changes `x` was found to break the promise:
`x = "{x}-{change(var x)}"` grew the text that `change` left in `x`,
where the pieces run in order (5.12) and `{x}` gives what `x` held before
them. Such a piece now keeps the string from growing in place as well,
and `tondo optimizations` says so where a loop pays for the copy
(`interpolation_append_changed`).

## 2026-10-26 — Cranelift, patched

Every `+` and `-` of integers is checked, and Cranelift 0.137 branches on
the overflow of a signed one with `seto`, `test` and a jump, where it uses
one `jo` for unsigned additions and for multiplications: arithmetic loops
paid twice the instructions Go's do. Four rules of its instruction
selection make the signed ones one instruction too, on x86-64 and arm64.
The maintainer chose to keep the patched crate in `vendor/`, which
`[patch.crates-io]` puts in place, over waiting for Cranelift to take the
rules: `vendor/README.md` says what changed and how to update it. On
2026-10-27 a third change made a multiplication by 3, 5, 7 or 9, as a
remainder by a constant has, a shift and an addition, as Go makes it:
`i * i % 7` over a million integers went from 849 to 816 µs, Go's 820.

On 2026-11-11 a pass of its own too, after the e-graph's: a branch whose two ways compute a few
integers, six instructions each and ten together at most, without failing, touching memory or
calling anything, chooses between them with `select`, `cmov` on x86-64, rather than jumping, as
other compilers do and Cranelift does not. A jump on the data, as collatz's on whether `n` is even,
which Go takes too, is guessed wrong often: collatz ran 7% faster, with 92% fewer branches
mispredicted, and in six orders of its program's functions between 826 and 908 µs, where it was
between 883 µs and 1.08 ms. A way's checks stay, failing when the way would have run and its
condition holds; a way that runs nothing beside one that checks stays a branch, as it is most
often a count a rare case adds to. Its instructions move to the line of the branch, and the latent
sites of its lines go, as a loop that calls nothing has none: a logpoint on a line of a way made a
choice has no place in a release build.

On 2026-11-11 three more, for floats: a float times 2.0 is its sum with itself, as exact; a float
constant is computed once, out of a loop, rather than made again in each block that uses it, as
making one takes two instructions on x86-64; and equal constants that instructions read from
memory are emitted once, where each read had its own 16 bytes. `mandelbrot` took 19% fewer
instructions, in the same time or 3% less, as each turn waits on its multiplications, as Go's do.

## 2026-10-26 — A notified task runs next

A task that wakes another, as a sender wakes a receiver or a task that
ends wakes the one that waits for it, now leaves it next to its worker,
which runs it as soon as the waker waits or ends, as Go's `runnext` does:
two tasks that hand values to each other run one after the other on one
thread, without crossing cores or waking a sleeping one, and a channel
benchmark runs faster than Go's. A task that waits there longer than
20 microseconds, because its worker runs on, is taken by an idle worker,
which is woken for it at most once every 100 microseconds, so stages of
a pipeline still run in parallel; and the queue goes first now and then,
so two tasks that wake each other do not hold back the others. A task
that a task starts goes to its worker's own queue, which an idle worker
takes half of when it finds nothing else, so spawning many tasks no
longer takes the queue's lock for each.

## 2026-10-27 — One worker looks for tasks at a time

Tasks that a task starts wait 20 microseconds in their worker's own queue
before an idle worker takes half of them, as a task next does: short
ones end on the worker that started them, in the caches where they were
made, and long ones are shared out about as soon. Only one woken worker
looks for tasks at a time, as Go wakes a thread only when none spins: it
looks again after the 20 microseconds if what it found was too young,
and once it finds a task it wakes the next if more wait. Before, a loop
that started a thousand tasks woke a worker a hundred times and had them
stolen three at a time, by workers that read the lines its worker wrote
at each start, and that worker lost more than the others gained; a round
of a thousand short tasks takes a third less on 32 cores now, and long
tasks are shared out twice as fast, as the woken worker no longer gives
up its turn as soon as it wakes. Idle workers also look at the others'
queues without the queue's lock, which they took in turns.

## 2026-10-27 — The compiler proves indexes and sums

A pass over each function's MIR, `prove`, after inlining and outside
debug and live builds, proves what Go's `prove` pass does: that `xs[i]`
is within `xs`, and that a sum, a difference or a product of `Int`s
cannot overflow. It keeps bounds on differences, `a - b <= k`, between
integer locals, zero and the lengths of array locals, closed under
transitivity: the condition of a branch adds one on each way, `x = y + c`
moves them, and at a loop's head those a turn does not keep are dropped.
Anything that may change a length forgets it: a mutation, an assignment,
a loan, or the array passed whole to a call that may borrow it. A read
or write it proves becomes `InBounds`, and an operation `Exact`, which
codegen compiles without their checks; it follows only the locals that
index arrays or take part in arithmetic, and what those come from or are
compared with, so that compiling costs no more. `for x in xs` over an
array or a deque needs no proof: it walks a snapshot that nothing else
names, and reads each element without a check but in live builds. Summing
10,000 integers by index went from 6.2 to 2.5 µs, with a panic's values
passed to the runtime in memory rather than in the registers of a call,
which a loop's own values had been moved around for.

A `load` or a `store` of `std.simd` is proved the same, for all its lanes: `at` not below zero and
`at + lanes` not past the length, with the lanes `lanes()` gives; neither forgets the length, as
no lane changes it. A local that is one the
pass follows plus or minus a constant is followed too, so that `for at + 8 <= xs.length()`, as a
loop over lanes is written, bounds `at`: a dot product of two arrays of floats with `Vector256` took
12% fewer instructions, without the check of its loads and of the counter's sum.

## 2026-10-27 — Short counted loops run four turns at a time

A loop over a range of `Int`s whose body is short, 24 statements or
fewer, and holds no loop runs its body four times in a row while four
turns remain, and the last turns as before. A bound `last - 3` is
computed once before it, when it fits, so a turn of four tests the range
once and jumps once; `continue` and `break` in a copy go to the loop's
own step and exit, so each turn means what it did. It runs after
inlining and before `prove`, which then sees each copy's index under the
length that bounds the loop, and only where `prove` does. A closure
applied a thousand times took 36% less, and summing integers by index
10%. Cranelift does not unroll, nor does Go's compiler.

A loop over an array's elements, `for item in items`, is the same counted loop, whose first
statement reads the element at the counter, known to be within the array, rather than the counter
itself; it runs four turns at a time too since 2026-11-11, which `sum` and a program's own loop
over 10,000 integers took in half the instructions and half the time, and `map filter sum` in 21%
fewer. A loop over elements whose turns call the runtime, to count a value or measure a text, as
most loops of the standard library do, is not: it gained nothing, and four copies of each made
compiling a large program cost 8 to 10% more instructions, where without them it costs the same.
A square root, a floor or a rounding, which the processor does in one instruction, calls nothing,
and a loop of them runs four turns at a time too.

## 2026-10-27 — What inlining hands around is not made twice

Inlining leaves a call's result in the callee's result local, copied into
the caller's, and a test of what the caller got right after the callee
decided it: `math.sqrt(x).unwrapOr(0.0)` made a `Result` in memory,
copied it twice, and read its tag back. After inlining, a copy of a value
read nowhere after takes the value directly (`elide`), and a short block
that ends in a test is copied into each way into it (`thread`), where
what the way knows folds the test: the variant an enum local was given,
a constant, or the local a value was copied from; a known variant's
payload is read from where it came from, and a value read by nothing is
not made. A binding that borrows, and what it borrows, are never known
and always written. Copies keep the scope of inlining of their block, so
that traces still name each function, and are merged into the block
before them only within one scope.

## 2026-10-27 — A caller makes its callee's first test

A function that starts with a test of its parameters that may return at
once, as `if n < 2 { return n }` or a `match` whose first arm makes a
value, has that test and that way out copied into each caller that still
calls it after inlining, as GCC splits a function's head from its body:
the caller calls only when the test does not return. Half the calls of a
recursion end in its base case, and each paid for a frame, the registers
it saves and restores, for a comparison; Cranelift does not delay saving
them past such a test, as LLVM does. The test and its way out hold four
statements at most, each of which only computes, with no read that may
panic, so that making the test again in the callee changes nothing. The
call's arguments are read by both, and the result goes where the call's
did. `fib(35)` went from 52 to 29 ms, and Go's takes 37.

## 2026-10-27 — A source finds a record's keys among its fields

Decoding a JSON object into a record made a string for each key, and an
event, with its own string, for the first token of each member the record
has no field for: in a document with ten members and five fields, more
than half of the time. `Source` has a new method, `nextField(names)`,
with a default that does what derived decoders did: it gives the index of
the next member's key among the record's keys, and skips, or rejects,
the members of none of them, failing at the same position as before.
JSON's reader compares the key in place and skips an unknown member
without events; it also reads every string and number into one buffer it
keeps, and the keys of the objects open into another, rather than a
string each. A record's derived decoder matches the index, not the key.
The maintainer chose this over a format-specific decoder: other formats
keep working through the default. Decoding the benchmark's ten-member
object went from 3.05 to 1.58 µs, and from 52 to 13 allocations; Go's
takes 1.28 µs.

## 2026-10-27 — A string knows its room

A string appended to in place, as `x = "{x}{y}"` and `format.Builder`
make one, asked the allocator each time how much its block held. The
header of a string is now 24 bytes, not 16: its count, its length and
its room, which an append checks first and asks the allocator about only
once that room is used. The maintainer chose the 8 bytes more for every
string, which the specification leaves to the implementation, over a
call of the allocator for each piece appended. Pieces of up to 16 bytes,
as most are, are also copied with two moves of a word rather than a call
of `memcpy`, for a new string, an interpolation and an append. A hundred
appends of a word and a number went from 1.40 to 0.89 µs, and an
interpolation from 29.8 to 23.6 ns. A text of up to 16 bytes known when
compiling, as a literal a function is called with, is then appended by
the compiled code itself, as an element is pushed, when the string is
held only there and has the room: 0.71 µs, under Go's 0.76.

## 2026-10-27 — An array of constants is made once

An array literal whose elements are all constants, integers, floats,
booleans, characters or strings, was made anew each time it ran, a
constant's at each use, as the field names a derived decoder hands its
source. It is now made once, in the program's data, with a count of
2^62 that no release brings to one: changing it, or a copy of it, copies
it first, as for any array that is shared, so each run of the literal
still sees the value it wrote. The count is written as the array is
shared, so the data is writable. A live build makes the array each
time still: a reload that converts an array replaces and frees it. A
million calls that walk a constant array of three names went from a
million allocations to none.

## 2026-10-27 — What an owner gives up moves rather than being counted

After inlining, a value read out of a local that owns it, a payload a
match binds or the result a `?` unwraps, is retained for where it goes,
and the local is released later without that part having been read
again: three atomic operations for a string decoded from an event,
where moving it takes none. A pass over the MIR after inlining, `moves`,
turns such a retain into the zeroing of the part in the local, as the
lowering already does for a binding a match takes by value: the copy
keeps the local's reference, and the local releases the rest. It does
so only when the local is the function's own, not a parameter, its
result or what a binding borrows or lends; when the part is reached
through fields and variants only; and when on every way on the local is
released, whole or by a part that holds this one, before anything reads
that part or the function returns. A whole local moved and then released
loses both statements. Decoding the benchmark's object went from 1.54
to 1.38 µs, parsing one from 3.1 to 2.4 µs, and a thousand numbers from
85 to 69 µs.

## 2026-10-27 — The editor says what became of each change to a live build

Saving a file under Debug Live showed, for five seconds, which functions
changed, and a change the program could not take in came as an error,
the same as one that did not compile; Run Live said it only in its
terminal. Nobody could tell, after a save, whether the program ran the
new code or had to start again. The extension now reloads both itself:
Debug Live through the debugger's `reload`, whose refusals are answers
with `message` and `restart` as in `tondo reload --json`, and Run Live,
which runs `tondo run --live` rather than `--watch`, through `tondo
reload <pid> --json` when a file is saved or changes on disk. A status
bar item stays while the program runs and says what became of the last
change: applied; applied with frames that finish on the old code; not
applied, the files not compiling, with the program on its old code; or
needing a restart, which Run Live does by itself, as `--watch` does, and
Debug Live offers. The debugger had turned the program's own refusal
into a failure, so that a change needing a restart read as a broken
reload: it now reads the program's answer as `tondo debug` does.

## 2026-10-27 — An executable for macOS names its own functions

A profile of a program for macOS named the program's code, which the
compiler's table describes, and nothing else: the runner's frames under a
test, the runtime's and the C library's showed as `tests+0x57cb0`. Two
things were missing. `tondo` read the executable's symbols from address 0,
where `object` puts a Mach-O file's base, while the runtime gives offsets
from the Mach header, which the `__TEXT` segment loads at 0x1_0000_0000;
the base is now the address of the segment that maps the file's start, for
ELF as well. And the linker wrote only the symbols other files can see,
while the runtime's and the compiler's functions are local: it now writes
the local symbols of code too, unless it strips, so that `tondo`, the
runtime's own reading for `std.profile`, and debuggers find them, as the
ELF linker always did. The flame graph's page takes the editor's colors in
VS Code, or the system's light or dark, and its width, with Tondo's code
in warm colors and the rest in grey.

## 2026-10-27 — A test fuzzes by calling `testing.fuzz`, with typed inputs kept as JSON

Fuzzing follows benchmarks: a test that calls `testing.fuzz(name, seeds,
body)` in its own body fuzzes, which the analysis knows, rather than a
keyword or an annotation. Its input is a value of any type with `Encode`
and `Decode`, which the compiler writes for records, enums and newtypes,
not raw bytes as libFuzzer takes: seeds are written as values in the code,
and every input is kept as the JSON `json.encode` writes, so that a failure
reads and edits like a snapshot. Without `--fuzz` the body runs with each
seed and each input that failed before, from the `fuzz/` store beside
`snapshots/`, committed: a failure found once is a test of regression with
nothing random. The search of `--fuzz` mutates inputs knowing their type's
shape, is guided by the counters of `--coverage` over the project and its
dependencies and by the operands of its comparisons, reduces what fails,
and runs until Ctrl-C or `--fuzz-time`; an `err` of the body is a failure,
like an `assert`. The loop is written in Tondo, `std/fuzz.to`, which the
compiler calls with the input's type and the body's error, inferred as for
`testing.bench`; the runtime gives it the inputs.

## 2026-10-27 — A response's text is read in the charset it names

`Response.text()` read every body as UTF-8, and failed on the pages that
servers still send as ISO-8859-1, as google.es does. It now reads the
`charset` of the content type, and `lines()` and `Request.text()` with it:
UTF-8 when it names none, and Windows-1252 for that name and for the labels
of Latin-1 and ASCII, as the WHATWG Encoding standard has browsers read
them, which is a table of 32 characters. Other charsets, as Shift_JIS or
UTF-16, would need the large tables of a library of encodings for bodies
that are rare now: a body in one fails with an error that names it and
says to read its bytes. The body is still read once, but a second read,
which gave nothing and said nothing, now fails and says to keep what the
first read gave.

## 2026-10-27 — A `Byte` encodes as an integer from 0 to 255

`Byte` had no `Encode` or `Decode`, so neither had an `Array[Byte]` nor a
record with one, and a fuzz test of a binary parser had to take a
`serialization.Bytes`. A byte is now an integer from 0 to 255 in every
format, so an `Array[Byte]` is a list of them, as JSON readers of other
languages write it, and one out of range fails as `Range`;
`serialization.Bytes` stays the type for bytes that a format holds as its
own, natively or as base64. The fuzzer knows the shape: it makes and changes
a list of bytes as bytes, with flipped bits and the values at their edges.

## 2026-10-27 — `main` infers its errors

A `main` that used `?` had to declare the union of everything it
propagated, as `!(serialization.Error | process.ProcessError |
text.TextError)`, and import modules only to name those errors. The
implicit `main` of a script and the body of a test already inferred that
union, because no one imports their signature, and neither does anyone
import `main`'s: `fn main()` now infers it too, and a declared error stays
what it was. So that nothing sees the signature before its body is
checked, nothing calls `main` or takes it as a value (`E1803`). Every other
function declares its errors, which are its interface; when one propagates
an error it does not declare, a single `E1301` names all it propagates, and
its repair writes the result and the imports those errors need.

## 2026-10-27 — The toolchain writes a file's imports

Every module a file uses is imported, the standard library's too: the
imports say at a glance what a file touches, to a reader and to an agent,
and modules are not names that a variable called `text` or `json` could
hide. Writing them is the toolchain's work instead, as `goimports` does for
Go. A name of a module the file does not import is `E1001` with a safe
repair that adds the import where the formatter would sort it, and an
unused import is `W1001` with one that removes its line; the arguments of a
call of an unknown name are checked for unknown names too, so that one pass
finds every import missing. The language server's `source.organizeImports`
applies those repairs, which the VS Code extension runs on save, and
`tondo fix`, and the tool `fix` of agents, apply them with the rest of the
safe repairs, inserting where another repair removes.

## 2026-10-27 — `App.files` lists a folder when asked

A folder served with `App.files` answered `404` at its own path, so a user
could fetch a file only by knowing its name. `listing: true` answers a
folder's path with an HTML page of its entries, folders first, each file
with its size and a link that downloads it, and a link to the parent but at
the top. It is off by default, because a list of the files a server keeps
is not something every server should show; the page is plain HTML with
absolute links, so that it works at a folder's path with or without its
final `/`.

## 2026-10-27 — A union shows the member it holds

A union had no `Display`, and one could not be written for it: neither a
union nor its members are the module's own, so `impl Display for Scalar` of
`alias Scalar = Int | Float | Bool | String` broke the coherence rule. Only a
newtype could take one, at the cost of wrapping each value. A union now has
`Display` when each of its members does, as arrays, options, maps and tuples
have when their parts do, and shows the member it holds. That lets a map of
plain values of several types, as the data a panic carries, be shown without
a `match`; an error names the members that lack it.

## 2026-10-27 — A panic has a code, a message and data, and a JSON form

A panic said only a message under `P0008`, so code that wanted to tell one
panic from another, a log aggregator or an agent read text. `panic` now
takes the program's own code, dotted camelCase words that cannot be the
language's `P` codes, and data, a map whose values are `Int`, `Float`,
`Bool` or `String`, rather than `Any`, which Tondo does not have and which
would make a panic carry anything at all: a panic always has the same
shape. The report shows the data the program gave; the language's panics
carry their values too, an index and a length, without repeating them. A
literal code that is not one is a compile error, a computed one `P0017`.
`TONDO_PANIC_FORMAT=json` makes a program write how it failed, a panic,
`main`'s error or a fault, as one line of `tondo-panic-0.1/1`, which the MCP
tool `run` sets and returns as data and which a test's failure shares; the
panic's data come to `tondo test` in a frame of their own.

## 2026-10-27 — `recover` stops a panic, by returning

A panic ended the program, so a server could not survive a bug in one
handler, and a tool that runs plugins or jobs could not report one and go
on. Go's `recover()` in a deferred function, and `try`/`catch`, are
ceremony and catch by type; `recover { ... }` is an expression of type
`T ! Panic` instead, handled as any result, with the panic's code, message,
data, place and stack, and `p.resume()` to let it go on. It stops what the
block runs: its code, what it calls, and the tasks it starts without
`detached`, the first of whose panics stops the block's task as soon as it
can, at the latest at its next wait, so that a worker that panics cannot
leave the block waiting forever. A deadlock, a crash, a panic in code that
C called and the test runner's `skip` and `failNow` are never stopped.

It unwinds without tables of unwinding and without walking the stack.
In a program with a `recover`, a statement that may panic is followed by a
check of one global word, the reasons the runtime has to be asked
anything, which is zero but while something happens; a panic records itself
in its task and returns, and the check leads to the frame's cleanups, which
release what the frame holds and run its `defer`s, and then to the caller,
or to the `recover`. A panic the compiler raises inline jumps straight
there. Programs without a `recover` compile as before; with one, the checks
cost about 7% on a loop of calls and 2% of size. `std.sync` locks are let
go rather than poisoned, as the cleanups run, and `std.http` answers a
handler's panic with `500`, reporting it with the request's method and path.

## 2026-10-27 — A `recover` costs nothing where nothing panics

The first cut checked for a panic after every statement that may raise
one, and each check split the code into blocks that the optimizer counted
as cost: a program with a `recover`, as every server of `std.http`, lost
inlining, unrolling and the closures it calls directly, up to four times
slower on a loop of closure calls. The optimizer now counts only the code
that runs when nothing panics, and a call it inlines unwinds straight to
its caller's cleanups, with no check after it. A call it does not inline is
a `try_call` of Cranelift: a function that unwinds makes its frame's return
address the handler of the call that called it, which a table beside the
stack traces' gives, so a call that returns costs nothing more; a
two-instruction entry of the runtime reads the frame record, so leaf
functions keep going without frame pointers. Arithmetic of floats and the
operations that only add or take an element need no check, nor do those
the optimizations proved cannot panic. The benchmarks of `bench/` run
within their noise of the same programs without a `recover`.

## 2026-10-28 — A context goes with the work that runs

A server needs values that belong to the work it does, such as the
request, the user or the trace, in every function below the one that knows
them. Go passes a `context.Context` to each, which is ceremony. Odin passes
a hidden context to each call, with fixed fields. .NET's `AsyncLocal` needs
global state to declare. A Tondo context is declared as a record with
constant initial values and read by its name: `Trace.span`. A `with`
statement changes it until its block ends, restored whichever way the block
ends, so three contexts are three lines and never three levels of nesting.
A change never flows back to a caller, and a task takes the context of the
point where it is spawned, as .NET does. A value set at the start of `main`
is the program's, which covers what a mutable global would hold.

Each task points to a table of `Ref`s, one per context the program
declares, which nothing changes once it is made. A `with` makes a new table
and keeps the old one to restore it, and a spawned task shares its
parent's. Reading a field loads it from its `Ref` in place, and the table
of initial values is made when a task first reads one, from a function the
compiler writes for each context.

## 2026-10-28 — A deadline unwinds its block, as a panic would

`within limit { ... }` needs to stop a block in the middle of a wait and
leave it the way a cancellation leaves a task, with its `defer`s run and
its tasks cancelled, but only the block. It uses the unwinding of
`recover`: a wait arms a timer at the task's deadline, which ends the wait
as a cancellation does and marks the task, and the task then unwinds to the
`within` that set the deadline. A `recover` and a `within` each ask, where
they catch, whether what unwinds is theirs; what is not, a deadline at a
`recover` or a panic at a `within`, goes on to the next one out. Only the
task that runs the block keeps the deadline; the tasks it starts read it
and are cancelled with the block. `spawn detached` now tells the runtime
before the task starts, so that a detached task never belongs to a
`recover` or a deadline, even for the moment before its `detach`.

## 2026-10-28 — What a context shows, the compiler writes

A field marked `@log` goes in every log event and panic report, and one
marked `@label` in profiles, while it differs from its initial value. The
runtime cannot show a value by itself, and an option should show what it
holds rather than `some(...)`. So for each context with marked fields, the
compiler writes a function in Tondo, checked as any other, that gives each
field's name and `Display` text when it differs from its initial value, or
when an option is `some`; the runtime calls it where it needs them. The
labels of a task are those of its contexts with those of `withLabels` over
them, made again whenever a `with` changes the contexts, so that a sample
reads them as it read the labels before.

## 2026-10-28 — Every number has every width and every operation

Porting dd-trace-go showed that only `Int` and `Float` were complete: a
`UInt64` could not be encoded, parsed in a base, multiplied modulo 2^64 or
rotated, and a trace's 128-bit id had no type. Every integer of 8 to 128 bits,
signed and unsigned, and both floats now get the same operations (language
18.9): the overflow variants 18.2 promised, the bits, the bytes, text in any
base and the named conversions. `UInt` is the unsigned `Int`, shown as such
as `Int` is shown for `Int64`. The operations are intrinsics rather than
some three hundred functions of the prelude: each is the machine
instruction Cranelift has for it, as Go's `math/bits` are, and what
Cranelift does not do for 128 bits, dividing, telling the overflow of a
product and converting with floats, the runtime does. An integer of 128 bits
is aligned to 8 bytes in Tondo's own memory and to 16 in C's.

`Additive` (`+`, `-`, `sum()`) and `Number`, which requires it and adds `*`,
`/` and literals, let generic code compute and let a program's types take
the arithmetic operators, with their arithmetic meaning only: a money amount
or a duration adds without inventing a product, a decimal does all four. A
trait may now require others, which is what `Number` needs; it receives
none of their methods. `Integer` is closed over the ten integers and gives
generic code everything a concrete integer has.

## 2026-10-28 — An integer past `Int` travels as its digits

The serialization events carry an `Int` or a number's digits, and the
formats had turned digits that did not fit into a float, so a `UInt64`
trace id lost its last digits. Every integer now writes itself as an `Int`
when it is one and as its digits otherwise, and each format writes the
digits as its own integer: JSON and YAML as they are, CBOR as a major type
or past 64 bits as a bignum tag, MessagePack up to 64 bits unsigned, and
TOML up to its signed 64 bits; what a format cannot hold fails instead of
rounding. The impls of every width are one line each over two functions
generic on `Integer`, which is why `Integer` also requires `Ordered` and
`Display`. A `Float32` writes its shortest digits, so that JSON says
`0.1` and not the `Float` it widens to.

## 2026-10-28 — Annotations are records the program declares

Gin binds and validates a request through tags on fields, and a router reads
the routes of its handlers; Tondo had only its own closed annotations. A
program now declares an annotation as a record with defaults, the form of a
context, and writes it with its type's capital, `@binding.Check(min: 3)`, so
that it resolves, imports and completes like any type, and its arguments
are checked as a literal of the record: a misspelled field is an error that
names the fields, not a tag that silently does nothing. The language's own
stay lowercase. Annotations change nothing about what they annotate.

Reflection reads them with their types: the description the compiler writes
for a type asks for the values of its annotations, and the checker puts them
there, so a program pays for them only where it reflects. `meta` reads them
before the program is checked, so the compiler evaluates their constants
itself, and a `const` whose value needs the checker is an error that asks for
the value. A provider cannot import the program's modules, so it decodes an
annotation into a record of its own with the fields it reads. A generator's
root can be a public function, which is how a library writes a router; and
a method takes its own type arguments, `info.annotation[Check]()`, which the
grammar always allowed and the checker now does.

## 2026-10-29 — Embedded files are constants of the program

Go embeds templates, pages and data with `//go:embed`, and Gin and Hugo serve
them from memory; Tondo needed files next to the executable. `embed.text`,
`embed.bytes` and `embed.files` of `std.embed` read files of the package
when the program compiles: a call is a constant, so it goes in a `const` or
any expression, rather than a new kind of declaration, a table of the
manifest or an annotation. The path is a literal relative to the file that
writes it, as Rust's `include_str!`, and cannot leave the package; hidden
files of a directory are left out, as Go does, so `.env` does not ship.

The bytes become a static array of the program's data, as constant arrays
already are, so nothing is copied when the program starts or uses them; an
`embed.Files` is two sorted arrays and a digest of each file, which
`app.embedded` serves as its `ETag`. What a build reads must be known before
it compiles, for the caches of `run` and `test` and for `--watch`, so the
toolchain finds the calls in the sources' tokens, as `tondo graph` finds
imports, instead of asking the checker. A provider or generator does not
embed: what it reads comes as an input.

## 2026-10-29 — A program stops in order when it is asked to

Ctrl-C, `kill` and `docker stop` ended a Tondo program at once, without its
`defer`s, as they end a Go program that does not catch them; a server in
Kubernetes needs to stop accepting, finish what it does and close what it
holds, and in Go every program writes that. `SIGINT` and `SIGTERM` now
cancel the program as `job.cancel()` does, which the runtime already did for
a panic: every wait ends, the tasks run their `defer`s, and it ends with
`128 + signal`; a second one ends it at once, for a program that computes
without waiting. A handler only writes the signal to a pipe, which a thread
reads, so the program's code never runs in a handler. `process.signals`
gives a channel of the signals a program wants instead, which then no longer
end it; two equal ones not read yet are one, as the system's are.

The rest of the first lot of what porting dd-trace-go needs follows the
same rule of doing what the system would otherwise make every program write:
the route that answers a request is chosen before the middleware runs, so
that it sees the route's template; a Unix socket's address is an `Address`
with a path, so the operations of TCP and UDP take it unchanged; the hashes
that are not for security are written in Tondo over the numbers' named
operations, and give integers, which is what they are used as.

## 2026-10-29 — The web's pieces, as Go's and as a browser's

The second lot for porting Gin and Hugo. URLs follow RFC 3986, as Go's
`net/url` does, rather than the WHATWG standard browsers follow: a link in
a page is a relative reference, which WHATWG cannot hold without a base. The
`Url` is a record of decoded parts that `with` changes and `Display` encodes
back, and resolving is written in Tondo after the RFC's own algorithm, which
its examples test. Cookies are encoded with `urlEncode` as Gin does, so any
text fits, and a client keeps them only when asked to, since a program that
calls several services rarely wants one's cookies sent to another.

`request.clientIp()` believes `X-Forwarded-For` only from the networks an
app declares as its proxies, once for the app as Gin's `SetTrustedProxies`
does, but trusting none by default where Gin trusts all: a client can write
the header, and a rate limit or an audit log keyed by a forged address is a
hole. `std.regex` now takes the flags `i`, `m`, `s` and `U` in a pattern and
replaces by a function, which 0.1 had refused: Hugo passes its users'
patterns, written for Go, and the function cannot fail, so the cost the
refusal guarded stays visible.


## 2026-10-29 — Under emulation each night

CI took about 50 minutes a push again, bound by the tests under qemu's
emulation of x86-64 and by macOS on Intel, the slowest runner. In 120 runs
the tests under emulation failed alone ten times: three were races of the
runtime that hardware has too and emulation's slowness brought out, seven
were tests whose time limits were too tight for it. A race that shows once
in hundreds of runs is found as well by a run each night as by one each
push, so they run each night now, with clippy and the cases' other builds
on Intel, which arm64 and Linux already run on each push. Each push still
builds `tondo` across for the other architecture and builds for it with
the pack the emulated `tondo` writes, which nothing else tests, and the
musl jobs keep their builds between runs as the others do.

## 2026-10-29 — Zones from the system, names from CLDR

The third lot for porting Hugo: walks, globs, watching, compression and
time zones. A zone comes from the system's tz database, which the system
keeps current, and one it lacks from the copy jiff bundles, which a
container with no database still has; `TONDO_ZONES=builtin` takes every
zone from that copy, for the same answer on every machine. A
`ZonedDateTime` is a type apart from `DateTime`, which stays UTC: records
are equal by their fields, so a `DateTime` that could hold any zone would
make two names of one moment unequal, as Go's `==` on `time.Time` does.
Patterns are `strftime`'s rather than Go's reference date, as C, Python,
Rust and Ruby write them; the names of months and days come from CLDR in
the language a call names, never from the system's locale, which musl and
most containers do not have. Globs take `**` and braces, as people write
them, and every text is a pattern, so `path.matches` cannot fail.
`fs.watch` sends a batch once changes settle, each path once, telling a
file replaced through a rename from a new one by the paths it saw exist;
it ends when no copy of its receiver is left. Zstandard is ruzstd's, pure
Rust at its fastest level, so the runtime builds for every target without
C.

What can be Tondo is Tondo, so that what makes compiled code faster makes
the library faster too: paths, globs, ISO 8601, `strftime` patterns and
durations are written in it. The runtime keeps what Tondo cannot do or a
crate does better: the system's calls, zone rules, CLDR's names and
compression. The checker keeps its own list of the directives, to reject a
wrong literal pattern while compiling; a case uses every directive, so the
two lists cannot drift apart unnoticed. A stream that writes into another,
as gzip's, closes itself with `close()` and lets go of the other, which
closes with its last copy, as the writers of JSON, CSV and logs already
did: closing it outright would close the console under
`gzip.writer(console.stdout())`.

## 2026-10-29 — A producer learns that nobody listens

Only senders close a channel: closing says no more values come, which only
a producer knows, and a consumer that closed would make the producers'
`send` panic. So a producer could not tell that every receiver had gone,
and a task a library starts with nobody holding its `Join`, as `fs.watch`'s,
went on sending to nobody. `sender.isAbandoned()` now says that no copy of
the receiver is left. What a send does then is chosen when the channel is
made, since a program may want either: by default it keeps the value or
waits, as before, and `discardWhenAbandoned: true` drops it at once, a send
that was waiting for room included.

## 2026-10-29 — Streams across tasks, hooks around requests

The fourth lot, for Gin and dd-trace. A stream the program writes is a task
that reads a pipe: the runtime calls the program's code only when a task
starts or a `defer` runs, never in the middle of a write, and a writer made
of functions run by a task behind it would report a function's error in a
later write, which would mislead. `io.pipe` writes at once, with no buffer
but its capacity, so a reply streamed through it reaches the client as it is
written. A request's host and scheme believe `X-Forwarded-Host` and
`X-Forwarded-Proto` only from the proxies an app trusts, as `clientIp` does.
A client's hooks have the shape of a server's middleware, one function
around `next`, so a tracer times a call and sees its error where it is.

## 2026-10-29 — What a tracer reads of the runtime

The fifth lot, for dd-trace. The program reads the counters `tondo counters`
shows as a list, so a counter the runtime gains reaches it without a new
field, and each goes to a metrics service as it is. The runtime counts only
when something watches it, so that a program nobody watches pays nothing;
a program that reads its metrics counts from its start, since the compiler
sees the call, rather than from the first, which would miss what came
before. The profile of contention attributes a lock's waits to where it was
let go, as Go's mutex profile does, which points at the code that holds it
too long; the profile of blocking has the waiters. Both sample a wait for
each 100 µs waited on average and every longer one, so many short waits do
not each pay for a stack. `setLabels` gives back the labels it replaced, for
a span that starts and ends in different calls.

## 2026-10-29 — Formats in interpolation, normalization and XML

The first half of the sixth lot, for Hugo. An interpolation takes a format
after `:`, Python's and Rust's, since every author knows it: a program
pads, aligns and rounds where it writes the text, instead of calling
`padStart` and `toFixed`. The format is literal, so the compiler checks it
against the value's type and says what that type takes; braces that only
look like one, as `{color: red}`, stay text, but those that mean one and do
not read, as Python's `{price:.2f}`, are an error that shows how to write
it. The formats are functions of the prelude in Tondo; only the digits of a
float in scientific notation come from the runtime, which rounds them
exactly.

Unicode's normalization is in `std.text`, written in Tondo over the
`unicode-normalization` crate, whose tables are data the runtime keeps, as
it keeps the zones'.

XML goes through `std.serialization`, as every format does, so a type that
reads JSON reads XML. What XML needs and no other format has, attributes,
text and element names, comes from annotations of `std.xml`, which the
code the compiler writes passes to the format as notes, before a record's
map and a field's key: a format reads its own notes and ignores the rest,
so an XML annotation leaves the type's JSON alone, and Protobuf's field
numbers can come the same way. XML has no types, so its scalars are a new
event, `Untyped`, that every scalar reads from its text; the formats that
have types never emit it, and stay as strict as they were. Reading builds
the tree first and walks it, which lets elements of one name after another
become a list only when the type asks for one, and text alone become a
record when the type is one. No DTD is read, so no document reaches a file
or a URL, or grows by expanding entities.

## 2026-10-30 — Templates written in Tondo

The second half of the sixth lot, for Hugo and for the sites a program
serves. A template's actions are Tondo's expressions, not Go's language of
dots, pipes and `printf`: an author writes what they already write in code,
`{{ post.title.toUpper() }}` and `{{ price:.2 }}`, and a condition is a
`Bool`, as everywhere else. Go is where porting starts, so the delimiters,
`{{-`, the blocks and the escaping by context are Go's, and the guide gives
the equivalent of each of its forms. A line that holds only blocks is left
out, which spares templates the `{{-` that Go's need everywhere.

A template whose text the compiler sees is compiled into the program, and
not interpreted: its expressions are linked and checked as code, with the
type of its data, so a misspelt field is a compile error that lists the
fields, and its `render` cannot fail. It runs as fast as the code it is.
Before the program is linked, its templates become statements whose leaves
are two nodes, a value written in its place and another template written,
so that `if`, `for` and the bindings are the language's own. A template's
names are its data's fields, so its closure captures nothing of the
function that makes it. A `Set`, for templates that arrive while the
program runs, sees its data by reflection, with the names the code uses,
and not through `Encode`, whose `@name` serves formats. One parser, in
Rust, reads both kinds, for the compiler and for the runtime, which gives
`std/template.to` the parts of a template to interpret; their escaping,
their formats and the code of a `Set` are Tondo.

## 2026-10-30 — Commands and MCP servers from the program's types

The seventh lot. A command line is read into a type, as clap does with its
derive, and not built with calls, as cobra does: the record is what the
program uses, so it is the description too, typed, and its `///` the help,
which cannot fall out of step with the code. An enum is the subcommands. Both
are read by reflection, which now gives the documentation of types,
variants and methods as it gave that of fields. A default is a text, as
written on the command line, since an annotation cannot hold a value of each
field's type.

Styles are Spectre's markup, blocks that return to the style before, rather
than functions that wrap a text, whose resets do not nest. Since the
compiler sees which parts of an interpolated markup are the program's and
which are values, it escapes the values and checks the styles, which spares
Spectre's `Markup.Escape` and its errors at run time. Everything a terminal
shows goes through `console`, as in Spectre, and only errors go to standard
error; a bar or a question off a terminal writes nothing that a pipe would
mind.

An MCP server is a value whose `pub` methods are its tools, as the helpers of
a `template.Set` are its functions: one idea for both. A tool with one record
parameter takes the record's fields as its arguments, which is how their
documentation reaches the schema a model reads. While `mcp.serve` serves,
the console writes to standard error, since a `println` on the protocol's
stream would break it. For the error of a tool to be its `Display`,
reflection shows a value whose type implements `Display` in its file as it
displays, which a `Set` writes too.

## 2026-10-30 — Numbers for people, and what a program was built from

The eighth lot. Numbers, percents, money and plural forms follow CLDR, the
data the dates already carry, and never the system's: musl and containers
have none, and a program should write the same text on every machine. The
data is a table the runtime keeps compressed; the patterns, the rounding
and the plural rules are read and applied in Tondo. A number's digits come
from its `Display`, so an integer, a float and the decimal types to come
are written alike, and a float is rounded as people read it, from its
shortest digits: `2.675` is `2.68`.

`format.apply` takes a format chosen while the program runs, the same that
an interpolation takes after its colon, and, as there, the value's type
decides which options it may have: the compiler calls the version for
integers or floats, so a generic `T: Display` is all it asks.

`env.build()` is read when the program compiles, as `embed` reads files:
the name and the new `version` of `tondo.toml`, the git commit and whether
tracked files changed, the dependencies, and, from the runtime, the target.
It has no time of the build, which would make two builds of the same code
differ.

`trim` moved from the compiler's intrinsics to the prelude, to take the
characters to remove; Go's `Cut` is `splitOnce`, which gives an optional
pair rather than a flag.

## 2026-10-30 — Cryptography that does the safe thing by itself

The ninth lot. Each operation of `std.crypto` makes what is easy to get
wrong: `seal` draws its nonce and puts it before the data, so none is used
twice; `hashPassword` picks Argon2id and OWASP's parameters; a key has no
`Display`, so none is written to a log. `==` on `Array[Byte]`, and so on
digests, now takes a time that depends only on the lengths, which costs
nothing measurable and makes comparing an HMAC with `==` safe rather than a
mistake to remember; strings keep their usual comparison.

The primitives are ring's, which rustls already brings; PEM, DER, PKCS #8
and X.509 are read and written in Tondo. `verifyPassword` reads the hashes
of bcrypt, PBKDF2 (PHC, passlib, Django) and Argon2, so that a program
ported from another keeps its users. `PrivateKey.generate` takes a curve,
and RSA keys are only read, since ring does not make them.

A `Tls` is built from files or from PEM text, explicitly, rather than by
guessing which a string is; `trust`, a single argument of many functions,
takes either. `startTls` lets a connection that started plain go on over
TLS on a duplicate of its socket, which PostgreSQL and MySQL need.

## 2026-10-30 — Rules on the type, checked wherever a value comes in

The tenth lot. Rules are annotations on the fields of a type, as with Gin's
binding tags, but they belong to the type, not to one way of reading it:
the `Decode` the compiler writes checks them, so a value read from JSON,
YAML, a form, the command line or an MCP tool's arguments never breaks
them, and a program cannot forget a call. What is required is the type,
`T` or `T?`, and a closed set of values is an enum, so there is no
`required` or `oneOf`. The compiler checks each rule against its field,
which a tag in a string cannot have. A failure lists every violation: an
API answers `422` with all of them, a model corrects its call at once.
`Range` is a type of the prelude, so the bounds are `Min` and `Max`; an
integer literal is accepted for a `Float` field of an annotation, so that
`@validate.Min(18)` reads as written.

`App.client()` serves the app on a Unix socket of its own instead of
building requests in memory, so a test exercises the same server, streams
and all, without a port. `http.proxy` sends through a `Client`, whose hooks
observe what it sends. A closure is accepted where an optional function is
expected, which `sync.retry(work, when: ...)` needed.

## 2026-10-30 — Integers of any size and exact decimals

The first half of the eleventh lot. `BigInt` and `Decimal` are written in
Tondo over limbs of 32 bits held in `UInt`s, with Knuth's algorithm D, so
they gain from every optimization of the compiler and depend on no crate.
A `Decimal` keeps no zeros to spare, because `==` is structural: `1.50` and
`1.5` are one value, and a format fixes the decimals when it is written.
`/` of a `Decimal` gives 34 significant digits, as decimal128 does, and
`divide` what is asked.

A literal where one is expected is exact: the compiler hands its text to
the type, never through a `Float`, and a decimal literal wider than
`UInt128` is accepted there alone. Comparison operators stay closed to the
program's types, as 18.10 says; `Ordered.compare` orders these.

## 2026-10-30 — One type for a tree of files

The second half of the eleventh lot. A directory of the disk, the files
kept in the executable, files in memory, an archive's and layers of them
are one type, `fs.FileSystem`, with the operations of `std.fs` by the same
names, so what serves, loads or packs files takes any of them: a site is
served from the disk while it is written and from the executable when it
ships, a theme lies under a site's own files, and a test builds its tree in
memory. `embed.files` gives one, which still is a constant; `App.embedded`,
`Set.addGlob` and `Set.addEmbedded` went, as `App.files` and `Set.addFiles`
take a tree. Without dynamic dispatch, the tree is an enum of its kinds.

`std.archive` reads and writes zip and tar in Tondo, the runtime only
deflating, inflating and checking CRC-32. One API covers both, the format
read from the first bytes or the name; extracting refuses an entry or a
link that would leave its directory, as an archive made to attack does.


## 2026-10-30 — Databases whose queries cannot be injected

The twelfth lot. A query is a string literal where a `sql.Query` is
expected, so the compiler, which sees each interpolation, makes every value
a parameter and every `Query` a splice: the most natural way to write SQL is
the safe one, and SQL made at run time has to say so with `sql.raw`. A
`String` is not a query, and the error says how to keep a part of one. Rows
read through `std.serialization`, so a record, a scalar, an option, a JSON
column or an array reads as any format reads it, rules of `std.validate`
included.

`use` wraps each statement as `App.use` wraps a request, with what
OpenTelemetry names (`system`, the text, the database, the host), so a
tracer is a middleware and no driver knows about traces. A transaction
hands `work` a `Database` pinned to its connection, so code that takes a
`Database` works inside one without a second type, and a panic rolls back
before it goes on.

SQLite is the C library in the runtime, which a program without `std.sql`
does not link. PostgreSQL and MySQL are written in Tondo over `std.net`,
SCRAM, MD5, `caching_sha2_password` and RSA-OAEP included, so they gain
from the compiler and need no crate; a connection prepares a statement once
and keeps it, and asks PostgreSQL for the types of its parameters, as pgx
does, rather than guessing them. TLS always verifies the server, unlike
libpq's `prefer`; instead, `prefer` skips TLS for a server on the same
machine, which no network reaches, and a certificate that does not verify
says to give its authority or to disable TLS. Taking over a socket for
`startTls` no longer ends its writing when the plain stream is freed.

## 2026-10-30 — Comparison operators by `Ordered`

A type that implements `Ordered`, and a `T: Ordered`, gets `<`, `<=`, `>`
and `>=`, which are `Ordered.compare(a, b)` against zero: a price is
`price < limit`, not `Ordered.compare(price, limit) < 0`, and generic code
reads as concrete code does. Arithmetic stays with `Additive` and
`Number`, and equality stays structural; `Bool` keeps no order operators
although it implements `Ordered`. A type without it gets an error that
writes the `impl`, and a failed `assert` shows both values, not the result
of `compare`.

A type that takes a name of the prelude is still an error, since every
module sees those names, but the rest of the program is checked against
it, so the error is the only one instead of one at each use and in each
implementation derived for it.

## 2026-10-30 — Images, as a site makes them

The thirteenth lot. Decoding and encoding PNG, JPEG, GIF and WebP is the
`image` crate's in the runtime, as a codec is the kind of large crate
that belongs there, and only a program that imports `std.image` links it;
what a site does with them, fitting, filling with an anchor, keeping
proportions, is Tondo. An image never changes, so its copies share the
pixels and each operation gives a new one, which the runtime makes on the
host's threads. A photo comes up the way its EXIF orientation says, and
`info` gives that size from the header alone, as a page's markup needs.

## 2026-10-30 — Certificates that a server obtains by itself

The fourteenth lot. `acme.tls(["example.com"], email: ...)` is all a
server writes to have Let's Encrypt's certificates, obtained and renewed
while it runs. The authority checks each name with TLS-ALPN-01, which the
server answers on its own port, so nothing besides it has to be reachable,
as port 80 for HTTP-01 would be. The protocol is Tondo over `std.http`
and `std.crypto`: JWS with ES256, and the certificate request and the
check's certificate written in DER, so the runtime only had to learn to
show certificates that change.

That is `net.Certificates`: a server that shows them takes the last one
set at each handshake, and a client that asks for a protocol it keeps a
certificate for, as `acme-tls/1`, gets that one. A `Tls` names its
certificates to the runtime in its `certificate`, so `Tls` and the
natives of every listener stay as they were. ACME lives in a module of
its own, `std.acme`, because `std.net` cannot use `std.http`, which is
built on it.

## 2026-10-30 — GraphQL from the program's types

The fifteenth lot. As `std.mcp` serves a value's methods as tools,
`std.graphql` serves them as fields: the schema is the types the program
already has, their fields, their `pub` methods with parameters as
arguments, their docs as descriptions, so there is no schema language to
keep in step with code. Queries are parsed and run in Tondo over
reflection; introspection describes the schema to the tools of GraphQL,
and GraphiQL is a `GET` away. Server first: a typed client, subscriptions
and batching of fields come when a program needs them.

A root holds its state, as a database or a `std.sync` value, which
reflection now carries without looking inside, so such a record can be a
root of `std.graphql` or `std.mcp`; the schema leaves those fields out.

## 2026-10-30 — Servers that hold up in production

The sixteenth lot, from the second review of Gin, Hugo, dd-trace-go and
ddtest: what a server open to the internet needs and the first one lacked.

The limits are on by default, since a server that has to be told to
protect itself usually is not: 10 MiB of body, 64 KiB of head and 30
seconds to send it, which also closes a kept-alive connection that sends
nothing and a TLS handshake that never ends. `Limits` changes them for a
server and `Request.limitBody` for a route, as one of uploads needs. The
body is limited where it is read, so the handler's `?` answers `413` with
the way to raise it.

A client that goes away cancels the task that answers it, with the
cancellation tasks already have: the server drops the response nobody
waits for, and a guard in it cancels the task, which stops at its next
wait and runs its `defer`s. In Go a handler has to watch its context to
stop; here every wait is a place to stop.

`queryAs` and `formAs` read with the `Decode` the compiler writes for
JSON, through a `Source` that matches names as clients write them,
`page_size` or `page-size` for `pageSize`, and makes a list of a single
value when the field is one. No field needs a tag, as Gin's binding does.

`compress` is a middleware, so it compresses what the ones after it
return; zstd wins a tie because it is faster for the same size. A
WebSocket's handler gets its request and runs inside its route, so the
contexts the middleware sets, as the user or the trace, reach it.

## 2026-10-30 — What the `defer`s of a cancelled task still do

Since a client that leaves cancels its handler, cancellation is common in
servers, and it showed a gap: in a cancelled task every operation that may
wait ended at once, even one that would not have waited. A `defer` that
took one from a counter under a `Mutex`, or sent a last value to a channel
with room, did nothing, and said nothing. A `defer` is there to leave the
state right, so in the `defer`s of a cancelled task, and in what they
call, what needs no wait is done; a wait they need ends at once, and ends
that `defer`, as before.

Outside the `defer`s nothing changes: a cancelled task stops at its next
wait without doing it, so a worker cancelled between two jobs does not
take one from a queue only to drop it.

The runtime counts the `defer`s a task runs. In them, the check after a
wait unwinds only when that wait ended at once, so the functions a `defer`
calls go on after the lock they took.

## 2026-10-30 — Values the whole program shares, in contexts

Porting ddtest showed 116 regular expressions compiled once at the level of
a Go package. Tondo had no place for them: a `const` is evaluated when the
program compiles and cannot hold a compiled pattern, a pool or a `std.sync`
value, and a context field had to be `T? = none`, set with `with` in
`main`, so every read handled the `none` and a library could not own its
patterns.

Rather than a new kind of global, a context field's initial value may now
be computed: once, the first time the program reads it, and from then on
every task shares it. It is lazy, so importing still runs nothing and the
order of files never matters; it is a context, so a test replaces it with
`with` for a block. A `?` there panics at the read that computed it, and
the next read tries again; a literal pattern of `Regex.compile` is checked
when the program compiles, so that `?` does not fail. A `with` copies the
other fields without computing them: the table of contexts knows which
fields a `with` set, and a computed one it did not set is read from where it
was computed.

`static` and a top-level `let` were the alternatives. A `let` at the top of
a script is already a local of its `main`, so it would mean two things, and
`static` would be one more concept beside contexts.

## 2026-10-31 — Files of each system

Code that only exists on one system, as the C a library calls through
`inotify` on Linux and FSEvents on macOS, goes in files that their names
mark: `watch_linux.to`, `watch_macos.to`, and `signals_unix.to` for both,
the way `_test.to` marks tests. The specification had kept conditionals
out of the code and promised source sets declared in the manifest; a
suffix keeps the first promise without the configuration, and is the
convention a reader, an agent and Go already know.

A program built for one system must still be right for the others, so
`tondo check` and the language server check every system the package runs
on and name the system of an error that only one has. What common code
calls must exist for each with one signature: a name missing for a system
says where the others declare it and what to write, and two heads that
differ are an error on both. `systems` in `[package]` is for a package that
only runs on some.

In the editor those files are checked code, so they are never greyed out:
a badge says their system, and a file of the other system is read as that
system reads it. What does not run on this machine says so where it would:
its breakpoints stay unverified with the reason, its tests show without a
run button, and coverage names its files apart instead of counting them as
code that never ran.

## 2026-10-31 — Process groups, asked for

The seventeenth lot starts with what ddtest asks of the system. It runs
`go test`, which builds and runs a program for each package: cancelling
`go test` alone leaves those running. `Command.group()` starts a command
in a process group of its own, and `cancel` and `signal` then reach the
group whole. Go asks for `Setpgid` and a negative pid, Rust for
`process_group(0)` and libc; .NET's `Kill(entireProcessTree: true)` walks
the tree instead, and misses what is born while it walks or was already
orphaned. A group misses nothing, and on Windows the same `group()` will be
a job object.

It is asked for, not the default, because the terminal's Ctrl-C reaches
the group in the foreground: a command in its own group no longer gets it,
and the program decides, with `process.signals`. That is what a tool that
runs tests wants, and not what an interactive program started by one does.

`env.user()` and `env.system()` cannot change while a program runs, so a
private context of `std.env` keeps them, computed the first time they are
read: the standard library's own use of initial values computed once.

## 2026-10-31 — Config files edited in place, and tools that wrap tools

The rest of the seventeenth lot is what tools of the ddtest kind write and
read. A tool that changes a CI file or a project's settings has to leave
what a person wrote: re-encoding the YAML loses every comment and the order
of keys. `yaml.Document` keeps the text and where each node is in it, and
`set` replaces only the characters of the value it changes, as an editor
would. It is a document of a config file, in memory whole; what is too big
for that wants an event reader, which can come later. `writeTo` is there so
that writing it back does not make a second copy, which `text()` would.

A merge key `<<` is how such files share settings, and without it `job.x`
was `none` where the reader sees a value; it is resolved where every map
is made, so `parse`, `decode` and `Document.value` agree.

`@omitNone` exists because APIs differ on whether a missing value is
`null` or no key; `null` stays the default, as `encoding/json` and serde
write, and the annotation goes on the field or on the whole type, where a
request of a dozen optional fields wants it. `htmlSafe` is asked for, as
Go escapes always, because only JSON put inside HTML needs it and the
escapes make every other JSON harder to read.

In `std.cli`, a command's options also work after its subcommands, because
`app run --verbose` is what people type. `@cli.Rest` is for a command that
runs another, as `ddtest run -- go test -v`: it gets what the command does
not read, as written. `env` became a list because a renamed variable has to
keep its old name working for a while, as `DATADOG_API_KEY` beside
`DD_API_KEY`; the first that is set wins, and the help names them all.

## 2026-10-31 — Templates that build sites

Lot eighteen starts with what Hugo's templates do that ours could not.
A partial takes several values in Hugo through `dict`, a map of any
values; Tondo's maps hold one type, and a loaded template that allowed
mixed maps would stop compiling when moved into the program. `include`
takes values by name instead, as a call does: compiled, they are a record
of their own, typed; loaded, a map the included template reads by name.
Its literals follow the language's rules in both modes, and a loaded
template that writes `Card { ... }` is told to name the values or build
the record in a function, since it cannot know the program's types.

A computed name is a string with values in it, as everywhere in Tondo,
which has no `+` for strings: `{{ include "summary/{kind}.html" self }}`.
A compiled template cannot compute it, since it reads what it includes
when it compiles.

The functions of a `Set` are called as `reflect.call` calls them, and that
call now takes what a call in code takes: defaults, variadic arguments,
and any value for a parameter `reflect.Value`. A function that fails is
the template's error, as the spec already said.

The values of JSON, YAML and TOML read as what they hold rather than as
enums with methods: `{{ data.count + 1 }}` instead of reaching into
`Number`, because data files are what a site's templates read most, and
Hugo reads them that way.

Giving those values `Reflect` meant importing `std.reflect` into the
formats, and a program that brings `std.reflect` gets the trait derived
for all its types, which every program that read JSON would then pay for
in compile time. A module that imports it only for its own types no
longer brings it; `std.uuid`, `std.math` and the parts of `std.time` and
`std.sync` had done so already without need.

## 2026-10-31 — Dates that move along the calendar

A month after January 31 is the last day of February, as .NET, Java and
jiff answer, rather than March 3, as Go's `AddDate` normalizes it: a
monthly date that drifts into the next month surprises everyone who meets
it. `addDays` in a zone keeps the clock's time, so the day the clocks
change is 23 or 25 hours long, while `add(time.hours(24))` is exact time;
both are wanted, and the names say which is which. The week of ISO 8601 is
a value of its own, `IsoWeek`, because its year is not the date's near
January 1, and a week and its day read a date back with `%G-W%V-%u`.

## 2026-10-31 — Unicode's categories and each language's order

The categories and scripts come from ICU4X's `icu_properties`, which the
runtime already linked through URLs, so they cost 93 KB to a program that
asks for them and nothing to one that does not. `Script` is an enum of the
178 scripts that have characters, so a misspelt one is a compile error
rather than a string that never matches.

Collation is ICU4X's too: the Unicode Collation Algorithm with CLDR's
orders, which is what Hugo's `collate` and every browser use. Its data for
every language adds 1.36 MB to a program that makes a collator, the same
for one language as for all, since the language arrives while it runs; a
program without one carries none of it. Cutting the languages would need
data generated for Tondo and would save about one megabyte, only to
programs that sort text for people, so all of them stay.

## 2026-10-31 — Image filters in Hugo's scales

Hugo's `images.Filter` takes brightness and contrast from -100 to 100,
saturation to 500 and hue in degrees, through the gift library; `adjust`
takes the same numbers with the same formulas, so a theme's filters port
by copying them. They are one call with named values rather than one
method each, because a site adjusts several at once and the order they
apply in is then fixed and written down. `colors` answers Hugo's `.Colors`
with the most frequent exact color of each group of similar ones, so a flat
red is `#ff0000` and not an average its edges blurred.

## 2026-10-31 — Profiles of each period

A continuous profiler sends a profile of each minute: Datadog's does, as
Go's delta profiles. The totals that grow from when sampling began, what
was allocated and waited, subtract: `later.since(earlier)` gives the
minute, by stack and labels, and keeps what is alive now as it is.
The processor time does not keep totals: labels by span would make them
grow without end in a process that runs for days, so `cpu.period()` hands
over what was sampled and goes on. Each profile says how often it samples,
`every`, with today's rates as the defaults, since Datadog samples the
processor each 10 ms and a busy server may want fewer samples of memory.

## 2026-10-31 — A body read once, given on by hand

The third review found a middleware that read a request's body leaving
the handler an empty one, with no error. Keeping every body read in memory
for whoever reads it next would hold whole uploads and streams; instead a
body is still read once, reading it again is a panic that says how to give
it on, and `request.withBody(bytes)` gives a middleware's bytes to the
handler, which reads them as text, JSON or parts, as Gin's middleware puts
the body back. A route added twice or a parameter that is not a whole
segment were silently accepted and never answered: now they are errors, at
compile time for a literal path.

## 2026-10-31 — Defaults for a record's fields

Gin's and Hugo's configurations, and dd-trace-go's options, are records of
many fields of which a program sets a few: without defaults, Tondo had a
constructor for each, or every field written in each literal and an
`Option` for each one a file may leave out. A field now declares its
default, a constant as a parameter's, which a literal that leaves it out
takes and decoding too when the input lacks it, so one record serves the
code and the file. Being constants, they run no code where nothing is
written, as the specification's records promise. A record whose `priv`
fields all have defaults is built outside its module with the rest, which
keeps state a module owns, such as a URL's raw path, out of the hands of
those who build it.

## 2026-10-31 — Unions as the member they hold

Gin's handlers answer `gin.H`, a map of mixed values, and Hugo's and
ddtest's files hold values that are a string in one place and a list in
another: Tondo had to declare an enum, with a tag no format writes, or
reach for `json.Value`. A union is now written as the member it holds, as
every one of those formats does, and read as the first member that reads
the value. The language says `A | B` is `B | A`, so the order cannot be the
one written: members that read fewer values go first, floats after
integers, `String` after what reads text, as dates and enums, and a
format's `Value` last, which settles `Int | Float` and `Status | String` as
a reader expects. A tuple is a list, as JSON and YAML write pairs. The
compiler writes each union's code where its members are known, since a
union is no type an implementation in Tondo could name.

## 2026-10-31 — Failure: what the program was doing

dd-trace-go and ddtest wrap errors with what they were doing, as Go's
`fmt.Errorf("...: %w", err)`, and look for a cause by its type, as
`errors.As`. Tondo's typed errors are right at an API's border, where a
caller matches each case; inside a program they made every function
declare a union of what its calls fail with, only to print it. `Failure`,
in the prelude, is a message with the error that caused it:
`.context("reading {path}")?` on a result or an option, and
`failure.find[E]()` through the chain. It is written in Tondo, with the
cause kept as the runtime keeps any value for reflection, so any error is a
cause, the standard library's too, which implement no reflection. A `?`
that would propagate another error into a `Failure` is an error that
proposes `.context`, rather than a silent conversion.

## 2026-10-31 — Contexts captured and given back

dd-trace-go hands a span to the code that runs next by returning a context,
and its queues carry the context of each message to the worker that
handles it. Tondo's contexts follow tasks and blocks, which covers a request
but neither of those: a worker handles each message in its own task, and a
function's `with` ends with it. `Contexts.current()` captures every context
as a value, and `with captured` gives them back until the block ends: the
queue keeps one with each message, and a function that starts a span
returns the contexts its caller activates. One value for all of them keeps
a library that adds a context working with queues that know nothing of it;
it shares the task's table, which never changes, so capturing copies
nothing.

## 2026-10-31 — Indexing text without a cursor

Hugo's code walks text by index, as Go's byte indexes do, and in Tondo each
`text[i]` counted characters from the start: 1.2 million of them took 38
seconds. A cursor type would have made such code rewrite every loop.
Instead the runtime remembers, for a few long strings at a time, whether
they are ASCII, how many characters they have and the last character it
found with its byte: an ASCII string is indexed directly, and another walks
from the last position, so a loop takes a step each and the 38 seconds are
a fraction of one. The header of a string stays as it is, since the code
generator, the debugger and live builds read it; a string's entry goes when
it is freed or a builder takes its block, so no new string at the same
address meets an old position.

## 2026-10-31 — A live build's new fields start with their defaults

When a reload adds a field to a type whose values are alive, they got the
empty value of its type, and a field with none, as an enum, kept the frame
on the old code. A field's default says what a value that does not give it
has, which is what a value made before the field existed is: the reload now
gives it that, and the empty value only to a field without one. The
compiler hands the defaults it checked to the reload as constants, so
nothing runs while every task waits.

## 2026-10-31 — Defaults that the command line and tools see

`std.cli` took an option's default as text, `@cli.Option(default:
"8080")`, written again beside a field that could now hold it typed. A
field's default reaches reflection as `field.default()`, and `std.cli`
gives it to a missing option, after the variables of the environment and
the text of `@cli.Option`, and shows it in the help as the line would write
it; `std.mcp` no longer requires such a field of a model, and a reflected
value without the field gets it. The text form stays for values a type
cannot hold as a constant.

## 2026-10-31 — `@name` outside the formats too

`@name` names a field or a variant outside the program, and the formats of
`std.serialization` honoured it, but `std.mcp`, `std.graphql` and a
template's `json` read and wrote values through reflection, which only
knew the program's names: a type that a file reads with `user_id` showed
`userId` to a model or a GraphQL client. Reflection now gives
`externalName()` beside `name()`, and those libraries name fields and
variants with it, in their schemas, the values they read and the ones they
write, while the program goes on with its own names. GraphQL's habit of
upper-case enum values is then `@name("ADMIN")`.

## 2026-10-31 — Replies a middleware changes, and forms with files

Gin's middleware writes a response's status and body after the handler,
logs its size and renders errors with its own headers; Tondo's middleware
saw the status and the headers but could not change the first, nor read
the body, and a handler's problem reached it as an error it could not add
headers to. A reply now gives its body when it holds it and takes another
status or body, and `Reply.problem` is the reply the server gives for a
problem. `header` replaces a header, as Go's `Set` does, since two
`Content-Type`s were never meant; `addHeader` adds a value for the headers
that repeat. A multipart form reads into a type as a URL-encoded one does,
its files into `UploadedFile` fields in memory, as Gin binds them; the
streams of `uploads` stay for files that do not fit.

## 2026-10-31 — A type's own rules

Gin's validator writes rules between fields, on each element and of its
own; `std.validate` had five annotations, and every new kind of rule would
have been another. A type that implements `validate.Rules` says the rules
its fields cannot, in Tondo, with paths from the value; reading checks them
after the fields' rules and reports them together, and `check` too, since
reflection carries them. The annotations stay for the rules a field says by
itself, which the compiler checks fit its type.

## 2026-10-31 — Time between the bytes of a body and of a reply

A client that sends a head and then a body slower than it promised held a
handler for as long as it liked: a probe waited 24 seconds, and a server
has a handler per such client. A body now has `bodyTimeout` between its
bytes, after which it is a 408, and a client `replyTimeout` to take more of
its reply, after which its connection closes and its handler is cancelled
as for a client gone. Both count from the last byte rather than in total,
as Go's `ReadTimeout` does not, so a large upload over a slow link ends
while a stalled one does not hold the server.

## 2026-10-31 — Time to finish after SIGTERM

dd-trace-go flushes its last traces when the process stops, with an HTTP
request that waits, and in Tondo every wait in the `defer`s of a cancelled
task ended at once, so the request never left. A global grace period would
have given every task time it did not ask for. Instead a `within` entered
in such a `defer`, or in a function it calls, lets its waits go on until
its deadline: the library that needs time says how much, in its own
`stop()`, and a program only writes `defer tracer.stop()`. Its deadline
still bounds it, so a flush that hangs does not keep the process from
ending.

## 2026-10-31 — Stopping a child gently, and programs with many names

ddtest runs `go test` and must stop it as `docker stop` would, with
`SIGTERM` and time to write its reports, and `cancel` sent `SIGKILL` at
once. `grace` on a command gives it that time, for `cancel` and for the
cancellation of the task that waits for it, so the structured way of
stopping work stays the one way; the same time bounds the wait for output
a descendant keeps open, Go's `WaitDelay`, since both answer how long a
process may take to let go. ddtest's go shim also decides what it does by
the name it was run by and then becomes the real `go`: `env.invokedAs()`,
`invokedAs` and `exec` give it both, and `splitWords` and `quoted` read and
write the command lines it passes on, as a shell would, expanding nothing.

## 2026-10-31 — The system's number in `FsError.Host`

A tool that fails on a full disk, a loop of links or too many open files
had only `host` to say why, and Go's `syscall.Errno` and Rust's
`raw_os_error` give the number. `Host` keeps it, `Host(Int)`, and shows
it with the C library's text of it, so the message a user reads names the
cause; the named variants stay the ones a program decides on. The
number is the system's, which differs between Linux and macOS, so it is
for messages and for the rare program that compares it with one it knows.

## 2026-10-31 — Tags of their own in YAML

GitLab CI writes `!reference [.setup, script]`, CloudFormation `!Ref`, and
`std.yaml` failed on any tag outside the core schema, so neither file could
be read. `yaml.Value.Tagged(tag, value)` keeps the tag and writes it back,
which a tool that edits such a file needs, while a type decoded from it
reads the value, as it would without the tag, and the accessors of
`yaml.Value` see through it. The tag reaches `yaml.Value` through `tag()`
on `Source`, which other formats leave `none`, rather than as an event
every `Decode` would have to skip. A tagged scalar is text: the tag, not
the core schema, says what it means.

## 2026-10-31 — One path of keys and indices for every format

GitLab CI names jobs `.setup`, and `find` split its path at every dot, so
such a key could not be reached, nor could an item of a list but through
`yaml.Document`. Every `find`, of each format's `Value` and of
`yaml.Document`, now reads the same path, `jobs[".setup"].script[0]`, as
JSONPath and jq write a key in brackets, and `json.Value` gains the
`find` it lacked. The runtime parses it once for all, and writes the paths
of a document in the same form, so a path a user writes and the one the
outline gives compare as text.

## 2026-10-31 — What a YAML node is, and inserting and removing

A tool that rewrites CI files, as ddtest does with GitLab's, must know
whether a value is a literal block or a flow list to keep its look, and
must add a step in the middle of a list or drop a job, which `set` could
not. `Node` gains `kind`, `style`, `tag` and `anchor`, read from the text,
since the parser gives anchors only as numbers, and `Document` gains
`insert` and `remove`, which work on the lines of a block collection as
`set` does and write a flow one again. An item inserted goes before the
comment lines above the one it displaces, and a value removed takes those
above it, since `find` gives them as its comment.

## 2026-10-31 — Several JSON values in one text or stream

`go list -json`, `docker inspect` piped through jq and JSON Lines logs
write one value after another, and `std.json` rejected anything after the
first. The reader gains a mode that reads the next value where one ends,
with or without space between them, as Go's `json.Decoder` does, which
`parseAll`, `decodeAll` and `values` use; `decode` stays strict, since a
second value there is a mistake. `values` is an iterator like `csv.rows`:
a stream from a process gives each package as it is written, and an
error ends it.

## 2026-10-31 — MessagePack integers past `Int`

MessagePack holds unsigned integers up to 2⁶⁴ − 1, as Datadog's agent
protocol and Go's `uint64` fields write them, and `messagepack.Value` read
those past `Int.max` as a `Float`, which lost their low digits. They read
as `Value.UInt(UInt)` now, and are written back as the same integer; a
type with a `UInt` field already read them exactly.

## 2026-11-01 — Variables, `if` as a value and `define` in templates

Hugo's themes count and sum in loops with `$n := 0` and `$n = add $n 1`,
choose a word with `cond`, and keep partials in the file that uses them
with `define`, and a Tondo template could do none of it. `var` declares a
variable that `=` and `+=` change, inside loops too, and only a `var`
changes: the check is made when the template is read, from the blocks
around the assignment, so a loaded template fails when added and a
compiled one when compiled, rather than when written. An `if` with braces
gives a value, as in code, and needs its `else`. `define` writes a
template in the text of another; in a `Set` it joins the set by its name,
as Go's does, and a compiled template finds it in the templates being
written before it looks for a file. The syntax is the same in both kinds,
since the parser is shared.

## 2026-11-01 — Lossy WebP with libwebp

Hugo writes WebP with loss, at a quality, and `std.image` wrote it only
without, as the `image` crate does, so a site's photos came out several
times larger than Hugo's. Lossy WebP needs Google's encoder, and no Rust
one is close to it, so the runtime builds libwebp's C with `cc`, as it
builds SQLite, through `libwebp-sys`; only programs that import
`std.image` link it. `encode` and `save` take the `quality` of JPEG for WebP too,
85 unless given, and `quality: 100` keeps it without loss, so WebP is
lossy by default, as in Hugo.

## 2026-11-01 — A photo's EXIF

Hugo's galleries sort photos by `.Exif.Date` and put them on maps with
`.Exif.Lat` and `.Exif.Long`, and `std.image` read the EXIF only to turn
an image. `image.exif(bytes)` gives the date, the place, the camera, the
orientation and every tag as text, from `kamadak-exif`, a reader in pure
Rust, without decoding the pixels. EXIF dates are a camera's clock with
no zone unless the photo gives its offset, so `date` uses the offset when
there is one and reads the clock as UTC when not, which keeps photos in
the order they were taken without guessing the zone.

## 2026-11-01 — Walks that prune and skip

A tool that walks a project must not go into `node_modules` or `.git`,
and one that walks a system must go on past a directory it may not read,
and `fs.walk` did neither: it read everything and failed on the first
directory it could not. `enter` decides, for each directory, whether the
walk goes into it, as Go's `filepath.SkipDir` does, and lists it either
way; `skipUnreadable` leaves out a directory below the root that cannot
be read. Without `enter` the runtime still walks the whole tree at once;
with it, the walk lists one directory at a time, since `enter` runs in
the program. `fs.watch` now skips such a directory too, rather than
watching nothing.

## 2026-11-01 — A literal can be a `Byte`

A `Byte` literal had to be `Byte(255u8)`, so a file's magic number was
`[Byte(0x89u8), Byte(0x50u8), ...]` and a pixel `pixels.push(Byte(255u8))`,
and a program that wrote `255` where a byte goes got E1102. The rule kept
binary data apart from arithmetic, but a literal is a constant whose
value the compiler sees, and the type keeps that boundary: a `Byte` still
has no arithmetic, and a variable still converts with `Byte(n)`. So an
unsuffixed literal from 0 to 255 is a `Byte` where one is expected, in
expressions and in patterns, and one out of range is a compile error.

## 2026-11-01 — `contains` on arrays

`Map`, `Set` and `String` had `contains`, and `Array` and `Deque` only
`value in array`, so `names.contains("ada")`, which a program from any
other language writes, was E1001. `Array.contains` and `Deque.contains`
ask what `in` asks, for an `Equatable` element, and a `Set` template has
the array's too.

## 2026-11-01 — Protobuf as a format with a trait of its own

gRPC needs protobuf, and the earlier design generated codecs from `.proto`
files only. Protobuf is now a format like XML, whose records carry their
field numbers as annotations, so a program can declare a message without
a `.proto`, and the `.proto` reader, next, writes such records. It does
not ride on `std.serialization`, though: that protocol's events say what a
value is as it goes, and protobuf's bytes do not, since a length-delimited
field may be text, bytes, a message or packed numbers. So the compiler
implements a trait of its own, `Message`, field by field with each field's
exact protobuf type, on a native writer and reader of the wire format; the
same records still get `Encode` and `Decode` for JSON and the rest. The
numbers come only from the annotations, never from field order. An enum
is open with an `Unrecognized(Int32)` variant, a name many protos do not
use themselves as they use `UNKNOWN`. A field with a default is skipped
while it has it, which is proto3's implicit presence and the approved
reading of proto2's `[default = v]`; a field with neither default nor `?`
is proto2's `required`.

## 2026-11-01 — A `.proto` file is a module

Services and libraries publish their `.proto` files, OTLP and Datadog's
among them, and a program should use them as they are, with no generator
to run or configure. A `.proto` file among the sources is a module of its
own, named by its file, which the compiler writes from it as the
annotated records and enums of `std.protobuf`; the files of a package are
read together, since one names another's types by their full names, and
an error is reported at its line of the `.proto`. A `.proto` file is a
module rather than part of its directory's, as `.to` files are, because
protobuf's own unit is the file and two files of one directory often hold
types of the same names. Enum values drop the enum's name, as protoc's
other languages do, and keep it as their `@name` for JSON; generated
enums show that name. The well-known types are Tondo's own types, so a
`Timestamp` is a `time.DateTime` everywhere.

## 2026-11-01 — gRPC from the services of `.proto` files

A `service` gives a trait of its calls, a function that makes a server's
`grpc.Service` of a value that implements it, and a client, so that
`app.grpc(users.userService(Users { db }))` is checked by the compiler
like any other implementation: a call with the wrong types, or one
missing, is an error at the value, not a failure when a client calls.
The service is routes of the `http.App`, one `POST` a call, so gRPC shares
a port and its middleware with the rest of a server, over HTTP/2 with or
without TLS. A method runs in a task of its own, whose messages go out as
it sends them through a pipe; the headers wait for its first message, so
that `setHeader` works until then, and the status goes in trailers, which
`std.http` sends after a streamed reply with `Reply.stream(trailers:)`.
What a call carries besides its messages comes by context, `grpc.call()`,
as a deadline does, instead of a parameter every method would take. A
stream from the server is the prelude's `Sender`, so a method sends as a
producer task does; when the client goes, sending fails and the method's
task is cancelled. A `within` around a call becomes `grpc-timeout`,
rounded up so the server's deadline is never the earlier one, and the
client gets its `within`'s `TimedOut` as any other wait does. The client
keeps one HTTP/2 connection a channel, shared by its calls and made again
when it drops; the value behind a service is copied into each method, as
closures copy what they capture, so it holds handles, not a `Sender`.

## 2026-11-01 — gRPC's interceptors

A tracer, an authenticator or a log wraps every call of a service or a
client, which `onCall` does with `next`, as `App.use` and `Database.use`
do, the first added outermost. On a server, `next` runs the method in the
call's own task, so a context the interceptor gives with `with` reaches the
method and what it calls, which is how a span would. On a client, a unary
call is wrapped where it is made; a stream returns as soon as it starts and
is read afterwards, so its interceptors run in a task of their own, with
the caller's contexts, and `next` gives the status when the call ends,
while the caller reads the call that `next` made: one `onCall` serves the
four kinds of call, instead of a second pair of hooks for streams.
`onMessage` shows each message as a `reflect.Value`, which reads any
message without knowing its type, so messages implement `Reflect`.

## 2026-11-01 — gRPC's health and reflection

Load balancers and orchestrators ask a server's health through
`grpc.health.v1`, and tools as grpcurl call a server they have no `.proto`
for through reflection, which gives the descriptors of the files that
declare its services. The compiler writes each file's `FileDescriptorProto`
itself, as protoc does, byte for byte for a file without options, into a
`fileDescriptor()` of its module, so a program needs neither protoc nor a
generated file; a service of the file carries it, and
`grpc.reflection([services])` gives those it is handed, rather than every
service of the app, since an app does not keep its routes' kinds. The
messages of both protocols are written in `std.grpc` by hand, as
`google.rpc.Status` is, since the standard library is not derived; the
descriptor of `health.proto` is a constant, which protoc and the compiler
both write the same.

## 2026-11-01 — A line that starts with `-` begins a value

A line that started with a binary operator continued the one before, `-`
among them, so a `match` could not have a negative arm after its first,
`-1 =>`, and the arms protobuf derives for an enum with a negative value
did not compile. A `-` at the start of a line now begins a negative value,
as `+`, `*` and the others still continue the line; a subtraction that goes
on to the next line ends the first with `-`, as `tondo fmt` writes it. Code
that split a subtraction before its `-` now has a statement of its own,
which warns (`W1014`), so it does not change its meaning in silence.

## 2026-11-01 — A gRPC method is cancelled when its client goes

A method used to learn that its client was gone only when it sent a
message, which failed; one that waited, as a health watch with no change or
a stream of rare events, kept its task and what it held until it sent, which
might be never. Now the method's task is cancelled as soon as the client
goes, before the reply or during it, as a handler of `std.http` is: the
server lets go of the reply, and so of the pipe the method writes to, and a
pipe whose reader goes before its writer cancels the task that follows it.
A streamed reply now reads its pipe without a thread, so that letting go of
the reply lets go of the pipe at once rather than after the next write.

## 2026-11-01 — Descriptors with the options of descriptor.proto

A real `.proto` file has `go_package`, `java_package` or `deprecated`
options, reserved numbers and `extend` blocks, which protoc writes into its
descriptor, so the compiler's descriptor of such a file differed from
protoc's. The parser now keeps them and the descriptor writes them in
protoc's order, the options of `descriptor.proto` by their numbers. An
option of the program's own, `(name)`, is still left out: writing it needs
the extension that declares it and its values in protobuf's text format,
and tools that read a server's reflection do not need it.

## 2026-11-01 — gRPC compresses with gzip when asked

Every client and server reads messages compressed with gzip and says so in
`grpc-accept-encoding`, but sends them compressed only when the program
asks, a channel with `compression: Compression.Gzip` and a service with
`compress()`, as grpc-go does: compressing costs time on every message and
gains only on large ones, which the program knows and the library does not.
A server answers compressed only a client that reads gzip. A message that
would grow past 16 MiB once decompressed is refused, so that a small one
cannot take all the memory.

## 2026-11-01 — proto3's JSON, and the program's table of messages

gRPC's JSON, as Connect and transcoding speak it, and the JSON other
languages write of a message, follow proto3's own mapping, not std.json's:
lowerCamel names, 64-bit integers as text, enums by name, the types of
`google.protobuf` in their own forms. The compiler writes each message's
JSON beside its bytes, and keeps a field's `.proto` name in
`@protobuf.Field(name:)` for `protoNames`. An `Any` in JSON holds its
message's fields, so writing one needs the message's type from its name:
the compiler lists every message type of the program for `std.protobuf`,
as a table it reads at run time, so that an `Any` of any message the
program has needs no registration; one of a type the program does not have
fails, since nothing could say what its fields are.

## 2026-11-01 — CORS as a middleware of App

A page served from another origin, as a gRPC-Web or Connect client in a
browser, can call an app only when the app answers the browser's preflight
and says in each reply that the page may read it. That is the same for
every API an app serves, so it is `App.cors`, a middleware of the app
rather than of gRPC. It lets in only the origins it is given, or `*`;
with cookies (`credentials`) it names the origin, since browsers refuse
`*` then. It sends `Vary: Origin` on every reply, without an `Origin`
too, so that a cache does not give one page's reply to another, and it
adds its headers to a `Problem` as well, so that a page reads the error
instead of a CORS failure.

## 2026-11-01 — gRPC-Web on the same routes

A browser cannot speak gRPC: it gives a page neither HTTP/2 trailers nor
always HTTP/2. gRPC-Web carries the same frames with the trailers as a
last frame of the body, and other languages need a proxy, as Envoy, to
translate it. A Tondo server reads the request's content type and answers
gRPC-Web itself, on the same routes and with the same methods, so a page
calls a service with no proxy and no other declaration; the text form,
Base64 for clients that cannot read bytes as they arrive, decodes each
padded piece a client sends. Only the server speaks it: a Tondo client has
HTTP/2 and speaks gRPC.

## 2026-11-01 — Connect on the same routes

Connect is a protocol of the same calls that plain HTTP clients can speak:
a unary call is a `POST` of the message alone, in protobuf or proto3's
JSON, and its reply is the message or a JSON error with the HTTP status of
its code, so `curl` and a browser's `fetch` call a service without a
library. Its streams carry gRPC's frames and end with a JSON message
instead of trailers. A Tondo server answers it on the same routes as gRPC
and gRPC-Web, by the request's content type, with the same methods; a
method marked `NO_SIDE_EFFECTS` also takes a `GET`, which caches and CDNs
can keep. Reading JSON ignores fields the message lacks, as Connect's own
servers do, so a newer client can call an older server. Only the server
speaks it, as with gRPC-Web: a Tondo client has HTTP/2 and speaks gRPC.

## 2026-11-01 — Client balancing, and targets with several servers

A service of several servers is reached through a name with several
addresses, as Kubernetes' headless services give, or through a list of
them. A channel now keeps a connection per address and spreads its calls
as gRPC's two common policies do: `PickFirst`, the default as in every
gRPC library, keeps them on the first address that connects, and
`RoundRobin` gives each to the next of those that answer. A target may
list servers separated by commas, which needs no DNS and lets a test run
several servers on one machine. An address that fails waits as gRPC's
connection backoff says, so that a server that is down is not hammered,
and a call while every address waits fails at once with `Unavailable`
rather than wait, as gRPC does without wait-for-ready. The channel
resolves its hosts again when a connection drops or an attempt fails;
like gRPC's DNS resolver it does not poll, so servers added behind a name
are found when a connection changes.

## 2026-11-01 — A server that stops drains its connections

`Server.stop` stopped taking connections and returned while the ones
clients kept open were still taking requests, which it then answered
`503`: the first call after a server stopped failed in 8 of 20 tries, and
in a deploy that restarts servers one by one every restart would fail
some calls. `stop` now drains, as gRPC's `GracefulStop` and Go's
`Shutdown` do: each connection is told to take no more, with a GOAWAY on
HTTP/2, answers what it has and closes, and `stop` returns once they all
closed. A reply that never ends, as a stream a client still watches,
would hold it for ever, so `grace`, 30 seconds by default as Kubernetes
gives a pod, bounds the wait; then what is left closes as it is.

## 2026-11-01 — gRPC's transparent retry

A server that goes away, as one draining when it stops, refuses the
streams it will not begin, and a connection that closes may drop a
request before sending it. Neither reached a method, so making the call
again cannot do it twice; gRPC's clients do it by themselves, once, and
a Tondo channel now does too, up to three tries, on the address its
balancing picks next. A call of one message keeps its bytes to send them
again; a call that streams its messages goes again only when it was never
sent, since the ones it sent are gone. A call a server began is not
retried: whether to do it twice is the program's to decide.

## 2026-11-01 — Round robin resolves its name every 30 seconds

gRPC's DNS resolver looks a name up again only when a connection drops,
so a round robin client keeps the servers it first found until one
breaks, and servers added behind the name, as a service that scales up,
get no calls; gRPC's answer is for servers to close their connections
from time to time. A Tondo channel with `RoundRobin` instead looks its
hosts up again once 30 seconds passed since the last time, in the
background of the call that notices it, which then does not wait: new
addresses are connected as round robin connects the others, and those a
name lost are dropped once their calls end. `PickFirst` stays on one
server and has no use for it.

## 2026-11-01 — A server that listens drains on SIGTERM

A deploy ends a server with `SIGTERM`, which cancelled the program: every
task, the handlers answering requests too, so those requests failed, and
the program ended within seconds. `App.listen` now receives `Interrupt`
and `Terminate` itself, through `process.signals`: the first drains the
server as `Server.stop` does, within `grace`, while its handlers go on,
and then ends the program as the signal would have, with its `defer`s
run and 130 or 143, so a program whose server listens in a task of its
own still ends. Its channel goes after the first, so a second signal
ends the program at once, as before. A program that wants to decide by
itself starts the server with `App.start` and listens for the signals.

## 2026-11-02 — The guide names every command and tool

The guide taught a dozen of `tondo`'s commands and almost none of
`tondo mcp`'s tools, so an agent learned the rest only by trying them.
`tondo guide cli` now goes through every command and `tondo guide mcp`
every tool, grouped by what they are for, and a test fails when the
table of commands or of tools has one they do not name, so that they
keep up with the toolchain without anyone remembering to.

## 2026-11-02 — The debugger shows what a block can use

Stopped in a test, the debugger showed the test's own bindings and none
of its suite's, though the test uses them: a test is a closure, what it
captured lives in its environment and not in its frame, and the suite's
frame was left out of the table of functions so that a failure's stack
would end at the test. Now a closure's frame shows its captures as its
bindings, the suites are in the table and a failure's report stops at
the test by itself, and `locals` adds the bindings of the functions a
frame is written in whose frames are below it on its stack, as a
closure's maker or a test's suites, each with where it is from. What is
not on the stack, as the maker of a closure called later from elsewhere,
is not shown: its values are gone.

## 2026-11-02 — Examples in the library, and finding what to call

Every standard declaration was documented, but none showed how it is
used, nothing searched the library, and an editor showed a module as
its name alone. Each standard module now starts with an example, a whole
program, and the entry points that need one carry it in their `///`; a
test compiles every one, so they cannot rot as the guide's cannot.
`tondo api std.http.Client` or `tondo api String` shows one declaration
with its methods, `tondo api --search` finds declarations by their names
and documentation, the MCP tool `api` does both, and the editor's hover
of a module and its search of symbols reach the standard library too,
those the compiler implements included.

## 2026-11-02 — The runtime counts gRPC calls

gRPC already had its observability hooks, `onCall` and `onMessage` on a
service and on a channel, as HTTP has `App.use` and `Client.use`. What
it lacked against HTTP were the runtime's own counters, which `tondo
counters` shows with nothing written: a channel's calls went uncounted.
The runtime now counts, on each side, the calls, those that run and
those that failed: a status other than `Ok`, or on a server a call its
client left before it ended. Metrics with labels, as by method or
status, stay the interceptors' to write, as the guide shows.

## 2026-11-02 — More of the editor from the language server

A review of the language server against the protocol found what an
editor could not yet do: complete a call's parameters by name or a
record's fields, write a keyword's construction as a snippet, show the
type of a closure's parameter, fade unused code, say what a keyword
does, show the values of bindings beside their lines while debugging
(`inlineValue`, which the debugger's `evaluate` answers), give the
tokens of some lines, follow files that change on disk, as after a
checkout, and offer an arm for what a `match` misses, which the
compiler gives as a fix that requires a decision, since its body
panics until written. The tokens are also counted in one pass now: a
large file took time quadratic in its lines.

## 2026-11-02 — An example for every type of the library

A module's example showed where to start, but a type met later, as the
`Response` a call gives or the `Event` a stream yields, still had only
its declaration. Every public type of the standard library now carries
an example in its `///`, a whole program that uses it as a program
would, compiled with the rest; a test fails when a new type has none.
Writing them ran each one, and what they showed was fixed on the way:
a URL host that RFC 3986 does not allow, `http.Saved` without a
decoder, protobuf fields typed with an alias, reflection without `Send`
and `Share`, and a `derive` error that did not say what to write.

## 2026-11-02 — Leading agents to `tondo api`

Agents wrote Tondo by guessing names from other languages, and only the
guide's overview told them to look first. The MCP server's instructions,
the `api` tool, the overview and the guides of the library, the CLI and
MCP now say to look up what a program calls before calling it, and that
a type's view has its methods and an example that compiles. The
compiler's errors lead there too: a name a module does not declare gives
the near one it does, with its repair, or the `tondo api` of the module;
a method a type of the prelude or the library lacks gives the `tondo
api` of the type. `tondo api` takes `http.Client` as the compiler writes
it, and a search ends by saying how to see one result.

## 2026-11-02 — Refactors that keep the program checking

The language server gained the editing help an IDE is expected to give:
the method an `impl` lacks and the fields a literal lacks, written by
repairs of the compiler so that `tondo fix` and agents get them too;
what a `?` or a `fail` propagates and where to, on hover; counts of
references and implementations over each declaration; and extracting
an expression into a variable or lines into a function. A refactor is a
guess about the program's meaning, so each is offered only after the
server has checked the program with it applied and found no error it did
not have, and only where moving code cannot change when it runs: not
past an `and`, out of a closure or an arm, nor lines that leave their
block or change a `var` of their function. They come when asked for, not
with the light bulb, so that selecting text does not check the program
again each time.

## 2026-11-02 — More help from the editor, and where a binding is written

A second round of the language server: a test for a function, written
into the module's tests to fail until it says what it checks; templates
after a value's dot, as `.match` and `.for`; the exits of a function
under `fn`, `return`, `fail` and `?`; the type of each line of a chain
of calls; inlining a `let` read once in the next statement, checked as
the extractions are; what fits the type expected first; `var` bindings
marked `mutable`, which VS Code underlines; and the colours of
`image.Color`. Writing the test of the marks showed that the binding an
assignment writes was no reference, so a rename left `sum += value` as
it was; it is one now.

## 2026-11-02 — Every missing arm, `pub` where needed, extraction of methods

A `match` that misses several cases gets them all as arms in one repair,
found as the exhaustiveness check finds one: each case missing is added
and the check asked again, with a value of an open domain written `_` so
that it covers what it says. A name private to another module gets the
repair that declares it `pub` there, a decision because it widens what
the module offers. Extracting lines lends a `var` of the function with
`mut` and makes lines that use `self` a method of the same type, still
offered only when the program checks with them. Imports and embedded
paths are links.

## 2026-11-02 — Names from modules a file does not import

`Uuid.v4()` without `import std.uuid` said only `unknown name`, and a
model or a person had to know where `Uuid` lives. The compiler now says
which standard modules declare a name and repairs it with the module
and its import: safely when one module declares it, as a decision for
each when several do, as `encode`, those the file imports first. The
editor completes the names of modules the file does not import, the
standard library's and the project's, writing the module and adding the
import, and finds symbols by the letters of their words.

## 2026-11-02 — Enums show their variant; references reflect; literals for generators

An enum whose variants hold nothing now implements `Display` without one
written: it shows its variant's name, as `High` for `Level.High`. Twenty
enums of the library could not be interpolated, as `hash.Algorithm` or
`fs.FileKind`, nor could a program's, and writing a `match` only to show
a name was the commonest friction of writing examples. The compiler
writes the implementation into the enum's module, for the library's
modules too, and its own enums, as `fs.FileKind`, show their names in
the generated code; an `impl Display` the module writes wins, and the
library's errors still show their words, as `not found`.

`Ref[T]` implements `Reflect`, reading through to its value, so a type
with a reference can be used by templates, MCP tools and GraphQL, and
`ReferenceKind.Ref` is what its description says, which nothing produced
before. A reference cannot hold itself, so reading through ends; setting
a part fails, as its value never changes.

`meta.literal` writes a text as the Tondo string literal that reads back
as it, for generators, which wrote their own escaping and missed `{`.

## 2026-11-02 — Diagnostics point to the other place

The diagnostics format had `related` from the start, but the compiler
left it empty, and an editor could not lead from a duplicate to what it
repeats. It is filled now where another place explains the error: the
first declaration of a name, field or variant declared twice, the
binding another would shadow, the method of a trait an `impl` does not
match or repeats, the `impl` another overlaps, the first of a repeated
`derive`. The language server gives them as `relatedInformation`, and the
text shows each as a `note`. An unused binding gets the repair its
warning described, renaming it `_name`, as a decision rather than a safe
repair, as an unused binding may be a mistake.

## 2026-11-02 — Tests and layout for every editor

VS Code runs and debugs tests from its Testing view, through
`tondo/tests`; other editors had no way to run one. An editor that does
not ask for `tondo/tests` gets *Run test* over each test and suite,
which the server runs itself with `tondo test` and reports in a message,
with the panic that failed it; VS Code, which asks, gets no duplicate.
Writing `}` lays out the block it closes, in every editor that formats
on typing, which the VS Code extension turns on as it does on saving.


## 2026-11-02 — A debugger that evaluates, watches and stops at errors

A condition compared one path with one literal, and `print` read a path,
so `items[i]`, `total / count` or `a > 1 and b` could not be asked. The
debugger now evaluates expressions in conditions, logpoints, `print` and
watches: bindings and their parts, literals, arithmetic, comparisons,
`and`, `or`, `not`, and methods that only read, as `length()` or
`contains()`. It reads values as it shows them and never runs the
program's code, so looking changes nothing and works in a stopped task;
calling the program's functions is left out for that reason. A condition
is checked when it is set: a name that is no binding there is an error at
once, not a breakpoint that never stops.

`watch` stops on the line after the one that changed a value, in the
watching frame or a call it makes, reading it at the task's probes rather
than through the processor's watchpoints, which see memory but not a
value that is rebuilt elsewhere; it ends with its frame. `catch error`
stops where an error starts: a `fail` of the program's code, or a `?` on
what a function of the standard library failed with, so that an error
that travels through several `?` stops once, where it began. `break fn`
stops where functions of a name start. A value is read whole and opened
one level at a time, so an array of any size opens, in pages, where the
answers clipped it at a megabyte before.

## 2026-11-02 — The debugger shows every task, and steps through the program

A task that waited in a channel, a lock or a `sleep` reached no probe, so
the debugger did not list it, and a hang was the case where it mattered
most. While the program stands still, `tasks` lists the tasks that wait
or are ready to run, from the frame pointer each saved as it switched
out, as dumps read them, and their frames show their bindings. Steps go
over the code the program's files do not have, the standard library's
and the derived, unless a step starts there, as other debuggers' "just my
code"; `steps all` goes in. A function's return tells a debug build's
runtime its value, which it keeps only while that task steps, so the stop
after leaving a function says what it returned.

## 2026-11-02 — `set` writes into parts of values

`set` changed whole bindings of a few types. It now takes a target, a
binding or a part of one, and an expression. The compiler describes in
the debug table how each binding's type is laid out: a record's or a
tuple's fields by offset, a plain enum's tag, an array's item size. The
runtime walks that description, so it writes in place without code of
the program running. An array another value shares is copied first, as
the program's own write would, but only when its items hold nothing
counted, because the runtime has no retain glue for them; otherwise the
change is refused with what to change instead.

## 2026-11-02 — Watches of shared values follow the value

The debugger showed a `Ref` or a `std.sync` cell as its type's name, so
shared state, where races hide, could not be seen. It shows what they
hold, as a record whose `value` is what the program's `.value` reads.

A watch belongs to a frame, as a local's value lives there; a cell's
value does not, and any task may change it. A watch whose binding holds
a `Mutex`, `RwLock` or `Atomic` keeps the cell alive and reads it at
every task's probes, taking it to read without waiting, and skipping a
check while a task holds it to change it, so it never reads a value
halfway through a change. It stops the task that changed it, which is
the one that runs on after the change. Watches take a condition and a
count of hits, as breakpoints do, so that a value changing in a loop
stops only where it matters.

## 2026-11-02 — Debugging a program elsewhere goes through a relay

A program on another machine or in a container serves the tools on a
local socket there, and a debugger had no way to it. Rather than a port
the program would open, with its own authentication, `tondo debug --via
"ssh host" <name>` runs `tondo relay <name>` through that command, which
joins its standard input and output to the program's connection. Access
is the command's: ssh's keys, docker's permissions. The relay passes
each piece on at once, as `std::io::copy` held pieces back between a
socket and a pipe and a debugger waits for every answer.

## 2026-11-02 — Going back is a history of values

Going back in a program can mean running it backwards, which needs every
source of nondeterminism recorded, as rr does, or running a frame again,
which repeats its effects. He chose a history instead: `record` keeps,
at each line of the program's own code a task runs, its stack and the
bindings its code can use, as the debugger shows them, clipped, in a
ring of the last lines. `back`, `forward` and `reverse` move through it
while the program stands still, and `locals`, `print` and `stack` read
the moment shown; nothing runs backwards, and `continue` goes on from the
present. It is slower while it records, as every line renders its
bindings, and it keeps the innermost frame's bindings only.

## 2026-11-02 — `goto` moves a frame as a reload does

Set Next Statement moves a frame to another line of its function without
running the lines between. A live build already moves frames at
statements, to the new code of a reload, with their values copied by
the names the points' layouts give. `goto` is such a move inside the
same code: `tondo` reads the build's manifest, finds the points of the
two lines, and lets the copies decide: a binding the target line uses
that holds no value at the current one refuses the move, and says so.
The runtime keeps the move for the stopped frame only, once, and the
frame shows at the target line until it goes on; a move the frame cannot
make where it stands is forgotten at its next line.

## 2026-11-02 — A debugger's call is a live patch

The debugger's expressions read values and never run code. A call of the
program's own functions needs its code, typed and compiled, so `call` is
for live builds and uses what a reload does. `tondo` adds a function to
the stopped function's file, in memory as an editor's unsaved text: it
reads the bindings the expression names from their addresses, which the
runtime passes, and returns the value's `Display`. The function is a root
of that analysis, as nothing calls it, and the patch adds it to a slot.
The stopped task, waiting in the runtime, calls it on its own stack, and
its probes let it run to its end. Conditions, watches and logpoints never
call, so that looking at a program does not change it unless asked.

## 2026-11-02 — Every tool of a running program takes `--via`

The relay serves any connection to a program, not only a debugger's, so
`ps`, `counters`, `trace`, `profile`, `dump` and `reload` take `--via`
as `debug` does: the connection they open goes through `tondo relay` on
the other machine, and `ps` runs `tondo ps` there. In `tondo mcp`, their
tools take `via`, and `debug_start` takes `test`, so that a model debugs
one test alone as `tondo debug --test` does; `goto` answers as a step
does, so that a session waits for the stop it brings instead of timing
out, and moving through a history that has nowhere to go says so.

## 2026-11-02 — A stop at once, and the cause of a task

A model debugging over MCP asked `tasks`, `stack`, `locals` of each
frame and the history in as many calls, each a round trip. `snapshot`
answers all of it at once. A task's stack ended at its first function,
though what started it is half of why it is there: the runtime keeps
where each task was spawned, and its spawner's, for dumps, and `stack`
and the editor's call stack go on with them, as async stacks do in other
debuggers. `locals` marks what changed since it last showed a frame, as
an editor highlights it; `until` runs to a line; a breakpoint can be one
task's; and `back until <condition>` searches the history rather than
stepping through it.

## 2026-11-02 — What a task waits for, and a deadlock's cycle

A task that waits showed where, not for what: a lock, a channel, another
task. Each task now records what it is blocked on while it blocks in a
lock, a channel's receive or send, or a join; a lock's holders come from
the locks each task holds, which the runtime keeps for dumps. `tasks`
says what each waiting task waits for and who holds it, and a deadlock,
under the debugger or not, names the cycle of tasks and locks behind it
with where each lock was taken, which is the fix's first line. A channel
has no holder to name, as any task with a sender may send; its fill is
what it says.

## 2026-11-02 — Breakpoints at events, and frozen tasks

Concurrency bugs live between lines: a task that starts, a value sent, a
wait that lasts. `break on spawn` stops each new task at its first line
of the program's code, after the wrapper `spawn` makes; `break on send`
and `break on receive` stop a task inside the runtime as it uses a
channel, at the program's frame that called it, as a panic's stop does;
`break on wait <ms>` stops a task whose wait for a lock, a channel or a
task lasted longer, when it ends. They are breakpoints with ids, and the
editor sets them as exception filters, as DAP has no events of its own.
`freeze <task>` keeps a task held while the others go on, to let one
side of a race run first; a frozen task that runs stops at its next
line.

## 2026-11-02 — What keeps memory, while stopped

Dumps already find every object of a debug build and what points to it,
from the words of the heap and the tasks' stacks. A stopped program asks
the same: `retainers` gives, for the object a binding or a part of one
holds, the stacks that point to it and the shortest chains of objects
from a stack to it; `memory` counts the objects by where they were made
and says how each place grew since it last counted, which between two
stops shows what accumulates. The editor's console takes them as typed,
with the other commands that only look.

## 2026-11-02 — A type chooses how the debugger shows it

A linked list showed as nested records and a matrix as one long array.
He chose a trait that gives another value rather than a text: a type
that implements `debug.View[T]` shows as the `T` that `view` gives, with
its parts, pages and expressions, and its value as it is stays at hand
as `raw()`. The compiler finds, for the types a debug build's functions
hold, the implementations by their target alone, as the view's type is
what it looks for, and the show glue of such a type calls `view`; a
second glue shows it raw. A view is the program's code, so it runs on
the stopped task, which the debugger's thread asks as `call` does, and
its probes let it run; on the debugger's thread it would wait for
workers the stop holds.

## 2026-11-02 — Captures that do not stop

A server that stops at a breakpoint stops serving, and its clients time
out while one looks. A breakpoint ending in `capture` gives, where its
condition holds and its count says, the stack and the bindings as an
event, and the program goes on, as dynamic instrumentation does in
production tools; `hits 1` takes the first time only. It is a logpoint
that writes what `snapshot` would, and the editor writes it in its
console.

## 2026-11-03 — Conditions compiled in live builds

The debugger reads a condition as it shows values, which is safe and
slow, and cannot call the program's code. In a live build, `tondo`
compiles each breakpoint's condition with a patch, as `call` does, into a
function that reads the bindings it names from their addresses, and the
probe calls it on the task instead of reading the condition. A condition
the debugger cannot read, as a call, stops nowhere until it compiles, and
one that does not compile is an error; one it can read falls back to
reading. Each compiled version keeps the sites of the code it was
compiled with, whose types it knows: a reload that changes the line's
code adds sites the debugger reads, and `tondo` compiles the condition
again for them.

## 2026-11-03 — A value as a table in the editor

An array of records read part by part in the variables view hides what
a table shows at once: which row is wrong. `tondo dap` answers a request
of its own, `table`, with a page of a value's parts, a column for each
field, built from the debugger's `children` without a new command of
the runtime; the extension shows it beside the code, sorted and
filtered in the page, and asks for the next page with *Load more*. The
editor's references name other values after the program goes on, so a
page carries the stop it is of, and one of another stop is refused
rather than mixed with it. Images and charts stay out: a table covers
the values programs hold most.

## 2026-11-03 — PCT for the orders of a test's tasks

`tondo test --schedules` chose the next task at random at each point
where tasks may change places. A random walk finds an order that needs
one task to stop at a given step among many only rarely, and less the
longer the test runs. PCT (Burckhardt et al., 2010) gives each task a
priority as it starts, runs the highest, and at a few steps the seed
chooses drops the task that would run below all, which finds an order
of depth d among n tasks and k steps with a probability of at least
1/(n·k^(d-1)). Two changes give depth three; the scale of the steps they
fall in is the seed's too, so that runs of many seeds cover short tests
and long ones. The algorithm's name in the report changed with it, as a
seed of the old one gives another order. A failure also names the
command that debugs the test in its order, `tondo debug --test <id>
--schedule <seed>`.

## 2026-11-03 — Recording a run, and replaying it

A failure that happens once, as one that depends on the time, the input
or the order of the tasks, cannot be debugged by running the program
again. rr records every call to the system and every switch between
threads, from outside the process, with `ptrace` and the processor's
counters; Tondo's debugger lives inside the process, which `ptrace`
would freeze. So the runtime records: a recorded run puts its tasks on
one thread, in the order of a seed (as `tondo test --schedules` does),
and every function of the C library that reads the world is a wrapper
in a debug build, which `tondo`'s linker gives the program in place of
the function. The wrapper writes what the call gave, its result,
`errno` and the bytes it wrote, and in a replay gives them back without
making the call. Linking them rather than calling them from the runtime
reaches every call, the Rust library's and C's as well; the functions
the Rust library looks up as it runs come through a wrapper of `dlsym`.
The allocator's own calls, the debugger's, and the runtime's threads'
are not the program's, and run in a replay as in any run. What the
program waits for on the host runs on the program's thread while it
records, and signals arrive at the worker's turns, which the recording
numbers. What runs on threads of its own, as tokio's for the network,
cannot be put in that order from inside the process: the recording
marks where such a thread starts, and a replay ends there, saying why,
as it does where the program makes another call than the one recorded.

## 2026-11-03 — What changed between two moments

"What did this request change?" is the difference between two probes of
a replay. `diff` takes the program as it is at each, every task's frames
with their bindings and the memory by place, keyed by the task, the
function and its depth from the bottom of the stack, which stay the same
from one moment to another of the same run, and says what is not the
same. The program stays where it is: the earlier moment is a replay that
stops there.

## 2026-11-03 — Causes across tasks

A value a task receives was made by another: the cause of `let got =
inbox.receive()` is the line that sent it, in its task. While a scan
follows, each value that enters a channel carries the line of the task
that sent it, in a queue per channel, where `try_send` and `try_receive`
move values, the two places every send, receive, `select` and `offer`
pass through; and a task that ends leaves its last line to whoever waits
for its result. A line that received has that line among its causes, so
`origins` goes on in the other task. A value in a channel before the scan
began has no known sender.

## 2026-11-03 — Recordings that travel

A recording is worth most where the failure did not happen: a test that
failed in CI, debugged on a laptop. It had the program and what it read,
but its lines were read from the files where it was recorded. It keeps
the program's sources now, which the DWARF of its debug build names, and
a replay reads its lines from them when the file is not where its path
says; the editor gets the copy too. The directory is what moves, as CI
uploads it; a command to pack it would only call `tar`. Its `run.json`
has the program's environment, so a recording is shared as that is.

## 2026-11-03 — When a condition held

A question about a run is often "when did this first go wrong?". In a
replay, `first` and `last` follow the condition as `timeline` follows a
value, in the frame of its binding, over the whole run, from a replay
that goes to its end, where the program gives what it followed; the
first change to each value is kept, which the last changes may no longer
have. The program goes to the line after which the condition held,
before it runs, as `why` goes to the line that gave a value.

## 2026-11-03 — The origins of a value

`why` answers one step: the line that gave a value, and what that line
read. A failure is explained by the chain, back to what the program read
from outside, which a person asks for one `why` after another. `origins`
asks them all in a replay, from the line of the value, or of the stop,
each line's causes found by a replay that stops at it, while the program
the debugger looks at stays where it is. It gives a tree, each line in
it once, with limits on its size, so an agent gets the whole autopsy in
one answer.

## 2026-11-03 — Following children

A program that starts others, as a server its workers, is debugged in
pieces. With `follow`, the children it starts get `TONDO_DEBUG=1`, which
makes a debug build of Tondo wait before `main` for a debugger, as
`tondo debug` starts one, and leaves any other program as it was; the
debugger hears of each. The editor's adapter asks for a session of the
editor's own for each child, with DAP's `startDebugging`, and that
session attaches: a session is one process, as the editor shows it,
rather than one adapter that mixes the threads of several.

## 2026-11-03 — A `tondo` command in lldb and gdb

dotnet's SOS teaches lldb the runtime's structures. Tondo's dump already
holds what such a command would show, the tasks, their stacks and the
live memory, and `dump read` shows it: so the command, a Python script
for each debugger that `tondo dump plugin` writes, has the stopped
program write a dump through a function of its runtime, which the
debugger calls on the stopped thread, whose task's stack is below the
call, and shows it with `dump read`. It reads nothing of the runtime's
memory itself, so it stays right as the runtime changes. A core file,
which no function can be called in, has the dump `TONDO_DUMP` wrote at
the crash.

## 2026-11-03 — DWARF for gdb and lldb

gdb and lldb read DWARF, and a Tondo executable had none: they saw
symbols without lines. A debug build writes it now, from what the table
of the trace has: a unit with each function, its name and code, and a
line program with a row for each statement, whose probe's code starts
there, and one at the function's start that ends its prologue, where
lldb puts a breakpoint on the function's first line. The compiler writes
the sections in the program's object with relocations to its functions,
and the linker keeps them, the addresses resolved, after the symbol
table. The unit says C, which DWARF has a code for; bindings have no
DWARF yet, and macOS, whose linker leaves DWARF in the objects for
`dsymutil`, has none.

## 2026-11-03 — The editor asks why

`why`, `timeline` and the tasks' waits were answers of the command line
the editor could not ask for. The adapter gives them as requests of its
own, as `table` is, and the extension puts them where a person looks at
a value: the variable's menu and the code's, the call stack's menu for
the tasks, and the lines themselves for what each changed, which an
inline value shows as `then total = 12`. A timeline in a replay is a bar
of the run whose changes take the program there with `seek`. The tasks'
waits are a Mermaid graph, as the modules' are, rather than a view of
its own.

## 2026-11-03 — Recording the network and processes

tokio drives the network on threads of its own, and a child's pipes are
drained by threads too: their calls cannot be put in a recorded order.
A recorded run, and its replay, build tokio on one thread instead, and
the worker drives it between tasks; with nothing to run it waits in
tokio, whose sources include the workers' poller, so a task woken there
wakes it through the poller's own descriptor, a recorded event. tokio
registers the address of each socket's state with epoll, which another
run has elsewhere: the wrappers of `epoll_ctl` and `epoll_wait` keep each
event by its descriptor, and give a replay back what it registered, an
epoll and its copies being one. What tokio would do on its blocking
threads, as looking a host up or reading a file the server sends, the
worker does between tasks; a child's pipes are pipes of tokio, and its
end is its pidfd becoming readable. Children do not run again in a
replay: the program gets what they gave, but what they wrote straight
to the terminal is not shown. `fs.watch`, the sampling profiler and C's
threads still end a replay where they start.

## 2026-11-03 — Going back in a replay

The history `record` keeps is the bindings of each line, as text: it
cannot show a value of the heap it did not keep, nor go on from there. A
replay is the same each time, so going back is running it again to an
earlier probe of its one thread, which it counts, and stopping there with
the whole program as it was. `back`, `reverse` and `why` first run a
replay to where the program is, keeping what they look for: where the
stopped task's lines start, where breakpoints would stop, or the history,
whose lines carry their probe; then another to the probe that gives, which
takes over, with the session's breakpoints. Each stop forks a checkpoint,
a copy of the process that waits on a socket of its own, which those
replays start from instead of the start: the nearest before, or an
earlier one when it does not have what they look for. A breakpoint that
counts its hits counts them from the start, so they start there. `why`
reads the history: the last line that began with another value is the
line that gave the value, in any session that records.

## 2026-11-03 — Checkpoints as a replay runs, and scans that follow

A checkpoint at each stop leaves a long `continue` without one: going
back from its end ran the replay again from the start. A replay that
runs keeps one every second, or every 4,194,304 probes, which it checks
every 16,384 so that the probe stays cheap; 32 at most, the oldest let
go. A scan kept the whole history, every binding of every line as text:
a loop of 12 million lines took minutes and gigabytes. It follows now
what it was asked, the changes of one expression or the runs of one
line, and keeps the last of them. A checkpoint ends when the debugger
that started the replay does, gone or not yet waited for, as one killed
left its checkpoints an hour, each with a copy of the program.

## 2026-11-03 — Why follows a frame, not the innermost one

A value changes where the code that changes it runs: in a method with
`mut self`, a function with a `var` parameter, or another task through a
`sync.Mutex`. A scan that read the expression in the innermost frame
lost it there, or read another binding of the same name. `why` and
`timeline` follow it in the frame that has its binding, found again in
another replay by its task, its distance from the top of the task's
stack and its function, as addresses may differ; that frame lives from
its first probe until its task runs in a caller. A replay runs one
thread, so a change shows at the next probe of any task, and the line
that gave it is the line of the program's code before it, whichever
task ran it.

## 2026-11-03 — Recording the tests that fail

A test that fails once in CI and passes on the next run is the failure
a replay is for. `tondo test --record` runs each test alone in its own
worker, as a recording is of one process, records it, and keeps the
recordings of those that fail, with the tests' executable and the plan
that runs that test: `tondo debug --replay` debugs it as `--test` would,
its frames read as they are there. A recording of a test that passed is
deleted at once, so the directory holds only what is worth looking at.

## 2026-11-03 — Bindings in gdb and lldb

gdb and lldb stopped at Tondo's lines but showed none of its values:
DWARF would have to describe every type and where each binding is at
each instruction, which the debugger of Tondo already knows from its
table, the addresses the probes store and the glue that shows each type.
So the `tondo` command of the plugin asks the program instead, as it
does for a dump: `tondo locals` and `tondo print <expression>` call the
runtime's `tondo_rt_debug_to` with the frame's pc and frame pointer, and
it answers with what `tondo debug` would, its expressions included. For
it to find a frame's slots without a debugger of its own attached, the
compiler writes where each function's slots are in its frame, which
Cranelift's frame layout gives for slots with a key, in the table. A
statement's DWARF row starts after its probe, so a breakpoint on a line
stops where the probe has stored its bindings' addresses, rather than
where they are still the last line's.

## 2026-11-03 — What threads gave, recorded

A replay ended where the program started `fs.watch` or the profiler,
whose threads the recording does not follow. Each is closed its own way.
On Linux `fs.watch` reads inotify itself, in a task of the runtime that
the worker of a recorded run drives, so its calls are the program's
thread's and replay as the network's do; notify stays for macOS. The
profiler's samples come from signals when processor time says, which no
replay repeats: what the program receives of them, the samples of a
profile, goes in the recording as one call, with the frames of the
executable as offsets in it, and the replay gives them back without
sampling; the handler's own calls are not the program's. A child that is
a debug build of Tondo records its own run in the parent's recording,
`children/<pid>`, written as `tondo run --record` writes one, so a replay
of the parent, where the child does not run, names it to be replayed in
a session of its own. Callbacks from threads of C remain unrecorded.

## 2026-11-03 — DWARF in a Mach-O executable

On macOS a linker leaves DWARF in the objects and writes a map of them,
which `dsymutil` gathers into a `.dSYM` bundle beside the executable.
Tondo's objects are temporary and its linker its own: it puts the
program's DWARF in the executable instead, in a `__DWARF` segment that is
mapped with no access, as Go's linker does, with the functions'
addresses resolved and nothing for the loader to rebase. lldb reads it
there, so a debug build is debugged where it is, as on Linux; `--strip`
leaves it out.

## 2026-11-03 — Recording on macOS

Record and replay rest on one idea, that the linker gives the program
wrappers of the C library's functions, and Tondo's Mach-O linker is its
own as the ELF one is: it redirects the same references, to libSystem's
names, as `realpath$DARWIN_EXTSN` and Intel's `$INODE64` variants. What
differs is what macOS calls. `kevent` replaces `epoll_wait`: its events
name their descriptor and filter, so a replay gives each event what this
run registered, where addresses differ. A child's end is a kqueue with
`EVFILT_PROC`, as the pidfd is on Linux. `fs.watch` watches with kqueue
in a task of the runtime, as with inotify on Linux, which leaves no use
for notify. On Apple's arm64 a variadic argument is on the stack, where a
function of Rust does not look, and stable Rust cannot define a variadic
function: `open`, `openat`, `fcntl` and `ioctl` enter through a few
instructions that load it into the next register.

## 2026-11-04 — Threads of C in a recorded run

A function of the program that a thread of C calls ran on that thread, at
once, beside the worker: nothing placed it among the program's calls, and
a callback that waited hung, the only worker being in `pthread_join`. C's
own work cannot be recorded in general: what it writes through a pointer
has no size the runtime knows, so a replay does not give back C's results,
it runs C again. What a replay can hold is the order. One thread at a time
now runs the program's code, whichever has the baton: it lets go in C, in
a wait, at a turn when another asks, and at the end of a callback, and
each move goes in the recording, with the probes, the calls of C and the
way it was let go, which together place it exactly: one place of the
program may let go several ways. A callback that waits works as a worker
on its own thread, and a task that waits with C's frames on its stack gets
a thread that stands in for its worker. A thread that stands in stops by
the task's state, not when the worker sees it, which depends on time. In a
replay threads arrive in another order, and giving a turn to the first that
came deadlocked one that joined the other: each thread is known by which
`pthread_create` of the program made it, and only those the C library
starts by itself by their function and order. A fork loses threads, so `back` runs such a replay from the start. C that
reads the world from its threads is not exact, which only recording every
thread at the level of the system would be, as rr does, and that is
another mechanism, unknown on macOS.

## 2026-11-04 — Crashes say more, and nothing waits for ever

A replay that only looks wrote nowhere, so one that crashed reached the
person as "the program ended". It now writes its errors to a file the
debugger reads when it ends early, and passes on `TONDO_DUMP`. A fault
says what it says outside the recording, and a runtime fault leaves a dump
as the others do. The same silence hid something worse: `exited` runs at
`atexit`, which a fault skips, so a search over the recording of a crash
found nothing, and a crash is what such a search is for. A crash now gives
what the scan followed, unless it holds a lock that needs. A wait for the
baton in a replay used to be endless when the threads of C came in an
order the recording did not have: with nobody running and nothing of the
recording used for 30 seconds it says so and ends, and while recording,
the calls that wait let the baton go, since a callback may be what they
wait for.

## Two recordings compare by the lines each task ran

A failure that happens once in ten runs leaves a good run and a bad one,
and the question is where they stop being the same. `tondo debug --compare`
replays both and keeps the lines each task ran, in a file, since the scan
that gives them runs in the program; then it looks at each task by itself,
because the order between tasks may differ in two runs without meaning
anything, and answers with the earliest line by which a task parts. What
differs at the last line they share comes from `diff`, and where it came
from from `origins`, cut down to the branches that reach a value the other
run got differently at the same line: the full tree was long, and nearly
all of it the same in both. Only runs of one build compare, since the
probes of two builds do not name the same lines.

## Memory and instructions come from the program

An editor asks for bytes and instructions by address, and the debugger is
inside the program, so reading a wrong address would crash what it looks at.
`peek` and `poke` go through a pipe: `write` and `read` answer `EFAULT` where
a load would fault, in Linux and macOS alike, in a container too, with
nothing that a sandbox may refuse. A disassembler reads the bytes in the
tool and not in the runtime, which every program links; yaxpeax, in pure
Rust, adds no C to build, and each target takes only its own architecture.
Instructions are decoded from the start of a function, as the runtime's
tables know it, since x86 cannot be decoded backwards and an editor asks
for those before an address. The first frame is shown where its line starts:
that is where the stop is, and its real address is inside the runtime's
call. Breakpoints on a column are left out: a probe is a line, and a stop
inside one needs a probe per expression.

A long search of a replay is a process of its own, so `cancel` kills that
process and the session stays where it was. The adapter reads the editor on
a thread of its own for that, and only the searches can be cancelled.

## The end of a run is held in copies of the program

A recording is a log of calls, and a log only replays from a state: to drop
its start, something must hold the program as it was at the first call kept.
That state cannot be written to a file and read back without restoring a
process, its C library and its threads included, which on macOS means the
state of dyld and of Mach ports. `fork` already gives that state for the
replay's checkpoints, so `--last` uses the same thing while recording: a
copy sleeps at a probe, the calls after it go to a file of their own, and a
replay is the copy going on with those files. Memory is shared with the
program until either writes it, and the fork takes no time from the run but
copying page tables. The price is that the end of a run lives in processes:
it does not survive a reboot or a container, and CI has to record whole
runs, which is why the calls are compressed too. A copy listens only once it
is stopped and replaying: before, a debugger could reach it while it still
recorded.

## A line stops once, however many blocks it takes

A probe starts each run of code of a line, so a line that a call that may
panic cuts into blocks had several, and a breakpoint stopped at each: three
times on the last line of an HTTP handler. Those probes stay, since `why`
needs them: a value that came from a wait is seen there, on its line, and
not at the next line of another task. What changes is that a probe whose
line goes on from the only block before it says so, and breakpoints, `ran`
and conditions leave it out.

## A copy of the program shows a dump's bindings

A dump is taken when the program is at its worst: memory may be broken and
the thread that crashed may hold any lock. Showing a value runs the
program's glue, and a crash there would lose the dump, so a `fork` of the
program shows them, a line at a time down a pipe, and the dump keeps what
arrives. A copy that crashes costs one binding, as the next copy starts past
it, and one that hangs is killed at three seconds. Text with its parts goes
in the dump rather than raw memory, so that a dump opens with no build and
no knowledge of layouts, on another machine.

## A failed end of a run writes what it held

Copies of the program do not outlive a machine, and CI ends. So a failed
`--last` run writes a report at once, while the copies are there: the last
line, what every frame held, and where what that line reads came from.

## Dumps of optimized code say where the compiler left each binding

The hardest case is a service that fell in production, so a dump shows
bindings without probes too. Cranelift's value labels say where each value
is over the code, and cost no instruction, only a table; the frame layout
says where each slot is, and the unwind information what each function saved
of its caller's registers, which walks them up the stack. Show glue stays in
the binary, 0.5 % of a small one, so a value reads the same as in a debug
build, in the copy that renders them. The inliner keeps which binding is of
which inlined call, since in an optimized build most frames are inlined.

Two limits are the optimizer's. A value that nothing reads later is gone,
and at a panic nothing is read later: so a `panic` the program wrote stores
its numbers in code only that panic runs, which keeps them alive until then.
Bounds checks do not, as they sit in hot loops, and values of the heap do not,
as a dead one may have been moved. Past the runtime's own frames a task that
waits has its registers from the unwind tables the executable keeps: `switch`
left them on its stack, and each frame of the runtime says what it saved, which
a small reader of `.eh_frame` follows in the copy that shows values. macOS keeps
those tables in another form, `__unwind_info`, which says the usual frames of
arm64 and x86-64 in a word each and leaves the rest to `__eh_frame`; the reader
takes both, so a task that waits shows the same there (2026-11-07, found by the
golden test of a dump, which showed fewer values on macOS).

## What is secret is what the program says is secret

A dump of a service has its users' data in it, now that it keeps bindings. The
tools could guess by names like `password`, but a guess that misses leaks with
a good conscience and one that hits hides what someone needed to see. So
nothing hides by itself: `@secret`, on a field or a type, says it, and
`TONDO_DUMP_VALUES=off` takes every value out when no marking is enough.

The mark lives in Show glue alone, so every tool that prints a value gets it at
once, and a part cannot be opened because parts are read from the text. A
newtype shares its representation's glue, so Show of a secret type goes to one
glue of its own. What the mark cannot follow is a plain `String`: a string does
not know whose it is, so a debug dump of a program with secrets leaves out the
text of its objects, and a field's value copied to a binding shows there. That
is why the guide says to prefer the type.

## A dump answers before it is read

A dump of a service with two thousand tasks is data, and someone at three in
the morning wants an answer. So each task's dump says what it waits for and
for how long, which the wait already knew, and `dump read why` adds it up.
The graph goes by who can end a wait, so a task behind a lock leads to the one
that holds it, and that one to what it waits for: the root is what to look at.
A channel has no such edge, as anyone may send on it. The same code reads the
debugger's `tasks`, so `blocked` is this graph live.

## What came before a crash costs what happens rarely

A stack says where a program fell, not how it got there. `tondo trace` keeps
every event, too many to leave on, so a dump's events are only what is rare
enough to read: tasks that start and end, panics, requests, long waits, pauses
of the collector. They go in a list of 256 that only a program with `TONDO_DUMP`
fills. 800,000 spawns ran in the same time with it on, within the noise of
0.3 to 0.4 s, as each is a push under a lock nobody holds for long.

## A call in a replay runs in a copy that ends with it

Asking a recorded run a question should not change the answer to the next one.
A call runs code: it moves the count of probes that `back` and `seek` go by, and
may change what it reads. So it runs in a copy of the process, from a checkpoint
that was there anyway, and the copy ends with it: called twice, a counter says
the same. Recordings are live builds for this, which cost nothing that could be
measured, and a call is then any expression, with what `tondo debug --live` has.
What the code asks of the world is not in the recording, so it reads nothing true.

## Code that is not here is fetched, as if it were

The build knows the repository and commit of everything in it, and the file a
stack points to is often elsewhere: a dependency, or a version that moved on. So
the executable keeps those and a hash of each file, and a tool opens what the
build had, not what happens to be on disk. A stale file with the right name is
the worst case, as it shows wrong lines without a word.

It goes through git, with what the person already has: a partial clone brings
one file, over whatever keys or helpers reach the repository, on any host, where
a provider's raw URLs would need a token and a template each. Templates are only
for links to read. The hash also tells a dirty build, so nothing runs `git status`
at each build, and sources that did not change need no new build for a new commit:
the older commit has the same files. The editor gets a reference, not a path, so
nothing is fetched until a file is opened.

## A dump that stays in a dead container was never written

Most services run where the disk goes with the process, and the kernel's OOM
killer leaves nothing at all. So a dump can leave by a command, which a program
that falls waits for, and a threshold can be a share of the cgroup's limit, which
is the only warning such a death gives. A command rather than an upload built in:
each place has its own storage and credentials, and `aws s3 cp` already knows them.

Many instances fall the same way. A signature goes by the panic's code and the
functions, not its text or lines, as those differ with each value and build.

## Incremental analysis waits, because the numbers say so

It was worth asking again now that the editor does more. A project of 72,000
lines in 61 modules checks whole in 0.16 s with a release build, and an edit gets
its answer in the same time, as parsing and checking already run in parallel.
Reusing parts of an analysis would add invalidation to everything that reads it,
to save time nobody waits for. It comes back when a real project is slow.

## A refactor is what still compiles

Changing a signature, moving a declaration or inlining a call edit text across
files, and text is not the program: a comma in a string, a name passed as a value,
a private helper left behind. Each edit is checked by analyzing the program as it
would be before the editor hears of it, so one that would break it is refused with
the error it would make. That keeps the code that writes edits small.

A hint that a `pub` is for nothing lives in the editor only: in a program it
is a tidy-up, in a library it is a mistake, and `tondo check` has no opinion.

## A logpoint in production writes over a nothing the compiler left

Reading a value at a line of a service that cannot stop needs code at that line.
A debug or live build has it, and runs four to five times slower on code that
computes. Patching any instruction of a Release build costs nothing until used,
but moves code under a running program, and needs single-stepping that aarch64
does not give a process. A check of a flag per line was the safe way: 102 % slower
in a tight loop over an array, as a load and a branch per line add up and the
cold call weighs on registers.

Cranelift has what Wasmtime made for this: a patchable call in the `PreserveAll`
convention, which clobbers nothing, written as `nop`s. That still costs 30 % in the
same loop, where a call is a barrier the optimizer stops at, so a loop that calls
nothing has no sites. Measured on five programs, the rest is noise, under 2 %, and
under 1 % of size. Activating one writes a call over bytes that were put there for
that, with every thread stopped: nothing moves, and no instruction is emulated.

A line in such a loop is refused, saying the nearest that can take one. It would
be hit millions of times anyway, and each hit forks.

## A deadlock is found by the orders that could cause it

A deadlock needs two tasks at the wrong moment, which a test run rarely is. The
orders locks are taken in are there on every run, so each lock taken while another
is held is an edge of a graph, and a cycle is the bug without the bad luck. It costs a
load for tasks that hold nothing. A lock is known by its address, and forgotten when
it is freed, as another may come there. In a test it fails only when asked: the
order may be fine for reasons the graph cannot see.

## A core is read for where tasks were

A program that dies with no dump leaves at most a core, and the runtime is not
there to ask. A core has the threads, which in Tondo are mostly idle workers: what
matters is on the stacks of tasks. Each task starts with a mark while it lives, so
a scan of the memory finds them, without knowing how the runtime's lists are laid
out, and even when those lists are what broke. The stack of a waiting task follows
from what it saved; the lines come from the trace table of the executable, which
has a mark too, as a `--strip` build has no symbols. It turns into a dump for all
that already reads one. Values are read across the runtime's frames by the
executable's frame tables, and shown by the shape of each type the build keeps,
as `Show` writes them and with the same secrets, since a core does not run the
code that shows them. What only code can show, as a view, is left out.

## A copy of a process has one thread, and the memory of them all

A checkpoint is a fork, and a fork keeps every thread's memory and none of the
threads. What the others were doing stays half done, with no one to end it: three
bugs came from that. A result left on the debugger thread's stack, which glibc gave
to the next thread of the copy; the table a copy's own stack still held, so a patch
waited for ever; and a stop of the world nobody was left to end. So every copy that
goes on comes from one place, which holds what the scheduler shares across the fork
and ends a stop, a command of the debugger and a copy wait for each other by flags
the copy can clear, and what a job gives is not on the stack of who asked.

What a thread other than these holds at that moment stays held: locks of the
runtime's other threads, and the allocator's. They are held for moments, and those
threads are idle while a replay runs, so it is not worth a lock of every lock.

## A failure in a dump becomes a test

A dump holds what a function was called with, and a test is that call written down,
so a failure in production can be reproduced at a desk with no guessing. Values are
written as the program shows them, which is what its code reads, and the test is run
before it is kept, so what does not write back is refused and what does is known to
fail the same way.

## What reaches what is read from names

Which tests a change reaches, and what no test or `main` reaches, come from what the
code names: exact for calls, and a superset where a value is passed around, since
naming a function is what reaches it. No run is needed, and an answer that is too
wide costs a test that did not have to run, never one that had to and did not.

## A Release build answers as a debugger would

A breakpoint in a running Release build is a logpoint that stops its task and brings a
dump. Something on the tool's side answers the debugger's protocol from that dump, so
`tondo debug`, the tools and the editor need nothing new, and the red dot and the
variables work as ever. It stops one task, for a bounded time, and does not step:
stopping a service for someone who left is worse than not stopping it.

It steps since 2026-11-06, by a logpoint of that task on the lines it may go on to. The
program stops for a moment while they are written, and a busy one may not in the two
seconds it is given, so a step can be refused. A refused step changes nothing: the task
stands where it stood, and its stop is told again. The other way, letting the task go,
would lose the place someone was looking at, and waiting for as long as it takes would
hold up what the tools ask meanwhile, as one thread answers them all.

What the program printed before it stops is out when the tool hears of the stop
(decision 464). A release build delivers its output once it has nothing left to do, so
with another task at work the last lines stayed in the buffer for the whole stop, and
who read them took the program to be somewhere else. The stop does not wait for the
output's reader, who may be the tool that waits for the stop: it delivers what the
output takes at once, and the rest goes first in the next delivery. `poll` before each
write is not enough, as another writer of the same pipe may fill it in between; nor may
the output's own flag change, which every process that has it shares. So a socket is
told not to wait at each write, and a pipe or a terminal is opened again with a flag of
its own, or the write alone is told so where it may not be opened. Where neither is
allowed, as with the terminal of another user, or a pipe or a socket on macOS, whose
`send` takes the flag and waits all the same, the output waits for the next delivery, as
it did. A debug build and a live one deliver at each line, and at
a stop what `print` left without its end, the same way. A stop delivers nothing in a run
that is recorded or replayed: each write of the program is in the recording with its
length, and a stop that took bytes from the next one, in one run and not in the other,
would end the replay there. What `print` left shows with its line then.

## A request is followed by inheritance

A task works for the request of the task that started it, and the request keeps what
they did. Nothing is passed by hand and the program does not change. What a task does
after the answer is left out: the timeline is that of the request, not of its tasks.

## Lost updates warn, they do not fail

The runtime sees a read and a later write of a cell around another task's write, not
whether the value written comes from the one read, so a test only warns. The compiler,
which sees that, warns too. Both are on without a flag: the cost is in the tests that
take locks.

## Live is for development

Its probes stay, and its cost is not a goal: what matters is that a change shows when
it is saved. So a frame takes what it passed instead of staying on old code: an entry of
the patch runs the bindings it lacks and a `let` written anew above its loop, and it goes
on where it was. A `var` is state and keeps its value. What runs twice, and what is left
unreleased, are the price, which production would not pay and a developer does.

## A panic in development is a question

Under `--watch` a panic asks for a fix instead of ending the program: what the program
holds is the reason to keep it, and the fix is the next thing that happens. The function
starts again from its caller's statement, because a fix is often above the line that
panicked, and the caller keeps all it has. `tondo run --live` alone still ends: nobody may
be there to answer, and a script must not wait forever.

## What a line left is read from the next

A binding has its new value after its line, so a line's values are those the next line
of its frame finds. Looking costs only while a tool asks, and stops by itself.

## Tondo's tools diagnose Tondo

What hangs in the test suite says why with `tondo dump` and `why`, in the failure of its
case and in the summary of CI, and leaves its dump to open. A hang that took hours to
explain with a core and a script is what a user would get too, so the tools get what
that needed.

The Nightly also sweeps what no single test thinks of: the language server over every
case, whole and cut as writing leaves it, and the viewer over dumps with each field
damaged. The first run found a function without a body ending the compiler, which any
programmer writes on the way to a function, and a wide character ending the server from
three places.

## What is shared is what is named

`dump redact` keeps the fields it names and drops the rest. Dropping what was known let a
new field out: a field added to dumps stays private until someone says otherwise.

## A `String` nobody reads warns

`cli.markup` gives a text, and a program that called it as a statement printed nothing
and heard nothing. A value may be abandoned (11.9), so this is a warning, `W1018`, and
only for what a call makes: a `String` costs memory to make, and one nobody reads was
nearly always meant to be written. Marking functions `must_use` would ask for annotations
the type already gives. The cases and the benchmarks had no such call, so nothing that
was right has to change.

## A table of arrays is the same table

Rows that are arrays go to `cli.table` rather than to a function of their own: one name
to find, and `columns` means what it reads as, the headers, when there are no fields to
name. Strings that are all numbers go to the right like numbers, since a program that
already has text has no other way to say it.

## The command line is in the tools and the editor

What the toolchain does has one place to be added, the command line, and a test holds the
tools and the editor to it, by command and, for the tools, by option. An agent gets a
parameter for each option, since a schema is how it finds them. The editor does not get a
control for each of its hundred: commands for what people do, settings for what they
set once, and *Run a tondo Command* for the rest, which is honest about being a terminal.

## The extension is tested in VS Code

What the extension does through VS Code's API can only be seen there: a command that is
not registered, a task it cannot run. `@vscode/test-electron` runs a real VS Code with the
extension and a suite inside it, with the questions of each command answered by the suite.
Playwright can come later, for what the API does not show, as the values beside the lines.

## Runbooks run

The tools are many and a model finds them by need, not by name: what it lacks is what to
do in each situation. Runbooks say so, as topics of the guide, so that they are also
resources; but a client picks resources, and a model that has not heard of them does not
ask. So the server's instructions name them, and a result says in `next` where it leads,
at the moment it is useful. Their steps are data a test replays, since a runbook that no
longer works is worse than none: the first run of it found a message that blamed the wrong
thing and two steps that were wrong.

## What is published asks for glibc 2.34

A build asks for the glibc of the machine that made it, and so do the programs `tondo`
compiles, through the runtime: built on a recent system, neither ran on Debian 12. So the
builds for glibc are made on Ubuntu 22.04, which leaves 2.34, the version where threads
joined libc. No system on 2.31 has free support left; RHEL 8 and its kin, on 2.28, are
below what any newer floor would reach, and take the build for musl, as `install.sh` does
by itself. A job runs what is published on those systems, since a floor that moves is only
seen by who cannot start it.

## What is internal is where it lives

A package needs to share things among its modules without giving them to whoever depends
on it, and `pub` is all or nothing. A directory `internal` says so with no annotation:
`pub(package)` would be one more thing to write on each declaration and one more level in
the language, and a list in the manifest one more place to keep. It is a rule of imports,
seen on every line that imports, and the standard library is just one more package, which
closes what let a program import `std.internal`. The owner grants this; there is no
equivalent of `//go:linkname`, where whoever arrives takes what they want and the owner can
no longer change it.

## What a review of the language changed

Writing the runbooks showed what gets in the way, and each change here came from a program
that failed. A trait's method takes a dot on a concrete value: the rule asked for what no
other language does. A root module can take `Key` or `Command`, as other modules already
could. A value with no call is an error where nothing uses it, and a call keeps abandoning
what it gives, since without `;` a block's end is a statement. `try { ... }` gives `?` a
local end, with its type from where it goes, as a block that guessed it would make the
type of `first?` decide what the block is.

## What a test warns of, and what a check is asked

Locks in opposite orders cost a test almost nothing, about 36 ns for each lock taken
inside another, so `tondo test` looks at them always, as it does at lost updates: a
warning, since an order that can deadlock may never do so, and `--lock-order` makes it a
failure. A program outside tests pays nothing unless it asks. `tondo check --docs` and
`--performance` are the two profiles 22.8 names. The second warns of a collection named
again in a loop and written after, which copies it on every turn: 0.243 s against 0.002 s
on the loop measured. It only says it where nothing reads the name after the write.

## What a parameter that nothing reads means

An unused parameter of a public function looked like a defect, and going through the
standard library's 23 showed nine that were: `JsonReader.message` lost the path of a nested
error, `jsonValue` did nothing, and the functions the compiler replaces had bodies that
answered with an empty value. The other fourteen are contracts. A trait's default body
speaks for every implementation, so W1003 leaves it alone, and it leaves alone a parameter
that alone gives a `T` its body names, as `reflect.typeOf(value)`. An implementation that
ignores a parameter is still warned of.

Separate traits for what one format needs were the elegant way to shrink `Sink`, but code
written once for every format cannot ask whether its `S` has one: that is specialization,
which 12 excludes. A record and a field go to the format as data instead, in `beginRecord`
and `field`, whose defaults use them to write the map and the key, and only XML overrides
them. The other hooks stay.

## A warning accepted says why

`// tondo: allow W1004: why` keeps a warning out of the list, on its line or the next one
with code. A comment rather than an annotation, since a warning may be on any line. It has
to give a reason, because the authors Tondo is made for silence what they could repair; it
warns when it silences nothing, so that none outlives its reason; and what it silences stays
in `silenced`, to be reviewed. A program with errors may not have reached the warning, and a
profile nobody asked for gives none, so neither counts as silencing nothing.

## A type is built by calling it

`.new`, `Type(...)` and module functions built things side by side, and W1004 found out when
`RateLimiter`, the one of the `sync` family written in Tondo, did not fit. One rule could
go either way: everything `.new`, or nothing. Calling the type is shorter, needs no word, is
what `UserId(5)` and `Int(x)` already were, and what an author coming from most languages
writes. A function named as a type of its module is its constructor; collections take what
they hold, as `Array[Int]()`; other ways to build keep their names, as `sql.open(url)` and
`PrivateKey.fromPem(text)`. `Type.new` is an error with its repair on the language's types
and the standard library's, with no transition, since nobody has programs to migrate; on a
type of a program it is a method like any other.

## What slowness and orders find, and what emulation added

Emulation left the check before publishing: CI runs both architectures natively, so what it
adds is slowness, at over an hour a pass. It stays in the Nightly. `stress` takes its place
locally, on four cores, on one and on a quarter of one, and one core found at once what no
runner had: a held or frozen task kept its worker, so with one worker the program stopped.
`--schedules` left out what needs no wait: nothing changed the order at a `spawn`, at a lock
let go or at a write of an `Atomic`, so 100 seeds gave one order. Those are points too now, and
the cases run in the order of a seed, since what a case says of its output holds in any.

## Models of the scheduler

`testing/models` has the protocols that lost tasks, in TLA+: how workers find tasks and sleep,
and how a task parks. TLC tries every order of their steps, which no test and no seed does.
The first model found what the tests had not: a worker that retires left a task in the queue
and woke nobody, with the last worker asleep trusting one that was leaving, and it takes three
workers to see. A model is written by hand and knows nothing of the code, so what it proves
is the design, and it has to change with `tasks.rs`. The Nightly runs them.

Modelling the rest found more, some by the model and some by reading closely enough to write
it: the stops of the world were not exclusive, so a logpoint could let the threads go in the
middle of a collection; a task in the next of a worker in C, and any timer on one core, waited
for the call to return; and a connection accepted as a server stopped could wait out the grace, which only the model
has shown: a load of clients around a stop never reached it, and with `listen` the program
ends at once anyway. Channels, `select`, joins, groups, locks and parking held, which is worth
knowing too.

## Stoppers take turns in the order they registered

The collector, a dump and a logpoint can each ask the workers to stop.
When they raced for one flag, whoever let it go could take it again
before a waiting thread got to run. The waiter could spend its whole
timeout there without looking at a single worker.

A stopper that finds the turn taken joins a queue. Only the first
waiter still in time can go next. The owner wakes the waiters when it
finishes. If the first one cannot run, the others look again at its
deadline. Waiting for a turn and waiting for safe points share the
original deadline. The lock protects the queue and the start and end of
a stop. The scan and the work of the stop run with the lock free. It is
held for microseconds, so a stopper that finds it taken gives its thread
up a few times, then sleeps no longer than its deadline leaves; one with
no time left does not wait for it, and one that gets it only after its
deadline takes no turn, as the queue would have passed it over. The
order starts at registration: a stopper that has not got the lock yet is
not in the queue.

A fork takes the lock too, so its copy sees the stop and its count of
attention together. The copy drops the parent's owner and queue. The
tests in `tasks/stop.rs` pause two waiters at registration, let the
owner try again, and advance a clock past the first or the second
waiter's deadline. A separate test makes a copy during a stop with
another stopper waiting, and the copy compares its count of attention
with the one it was made with. Another holds the lock and reads back
the sleeps of a stopper with no time left and of one with three
milliseconds, and another lets a waiting stopper have the lock only
after its deadline, with the turn free.

## Every order, in Tondo

Rather than TLA+ in the toolchain, its idea in two pieces. A model and the code are two things,
and writing the models showed how they part, so the one that counts most needs none:
`--schedules all` runs the test itself through every choice the scheduler has, which only a
language with a scheduler of its own can give with no change to the program. It goes by fewest
changes first, as most faults need few, and says plainly when it did not finish. `std.model` is
for a design with no code yet: a library, in Tondo, that needs no new syntax. TLC stays for
`testing/models`, for what it has and they do not: a longer record of what it found.
`std.model` says what must happen too, as what breaks that is a loop as often as a state:
`reaches` for what can always still come, and `eventually` for what does, given weak fairness of the
steps named in `fair`. A strongly connected set of states out of the goal is a loop that gives a
step its due if the step is taken in it or is impossible somewhere in it, and if it is neither,
no smaller loop can do better, so one look at each set decides, with no search for cycles.

Going through every choice grows too fast to finish but for a tiny test, and most of what it
runs is the same order again. So `--schedules all` is dynamic partial order reduction: each run
says what its steps touched, and only an order that turns around two steps that touched the same
thing is worth a run, as Source-DPOR does it. Three things decide whether it is sound, and each was
wrong at first. A step must say all it touches, so the mark is in the runtime's lock, which nearly
every object goes through, not at each operation, which could forget one, and at both ends of a
`Mutex`, whose free path takes no such lock and lost an outcome for it; what no address names,
files, sockets, a call of C, counts as one thing, marked by the compiler in test builds so that
Release pays nothing. An alternative must carry the whole sequence that turns the pair around:
forcing only its first step lands in the same order, and that was enough to lose outcomes once
runs of a known order stopped being expanded. And a task that could run and never did says nothing
of what it would touch, so it gets tried. It is held to the plain enumeration, kept behind
`TONDO_ORDERS_EVERY`, on random programs: what the one reaches the other must reach.

## All of LSP but notebooks

`tondo lsp` covers LSP 3.18 but what it says of notebooks, which Tondo does not have. Three
choices shaped it. Answers are written once, for the richest client, and fitted to the editor in one
place, rather than each feature asking what the editor takes: a feature cannot forget. What an editor
resolves later is held back the same way, by moving it out of a finished answer: the server still
computes it, so this saves what goes over the wire, not the work, and making each of thirty refactors
lazy was not worth that. And a cancelled request is only skipped before its turn: requests run in
order on one thread, as an analysis holds state that a second thread would have to share. What
the editor gives up on while it waits, which is nearly all of it, costs nothing; one already running
stops between one project and the next, as the analysis of a project is what the next request needs
anyway. Results in parts are there for the protocol more than for speed: `references` and
`workspace/symbol` read an index in memory, so what takes long comes before them.

`testing/editors/neovim.lua` drives a real Neovim, because the extension can hide what a client of the
protocol needs. It caught nothing yet, and is there so that "any editor" stays true.

The standard modules stay files by default, even with `workspace/textDocumentContent`: a virtual
document is read-only to everything else the server offers, so it would lose hover and navigation
inside them. `virtualStandardLibrary` is there for an editor that cannot read the cache.

## `std.model` for what TLC did, and the code kept in step

`std.model` is to do what we used TLA+ for, and what others may: every property TLC checks, not
only the invariants our models use. Formulas of what comes later are checked as Gerth, Peled, Vardi
and Wolper build them, as an automaton of the runs that break the formula, gone along with the
model; a loop it accepts that gives each fair step its due breaks the formula, and strong fairness
is checked by leaving out, part by part, the states where an owed step is possible. It is held to
TLC itself on random graphs, formulas and fairness that TLA+ can write, and to a brute force over
lassos on those with `until` and `next`, which it cannot: hundreds of cases, all the same. Cases
where fairness changes nothing check nothing of it, so the generator builds rings with ways out,
and dropping fairness must change verdicts for the comparison to count.

A model written beside the code drifts from it, which is the weakness of TLA+. So the first answer
is no model: `model.machine` goes through the production function that gives the next state, with
every value of the event's type, which reflection gives, so that nothing is written but what must
hold. The second is properties of the real code, `model.watch`, in every order `--schedules all`
gives. Only then a model, and `model.mark` in the code with `model.follows` hold the two to each
other in every order: a step one takes and the other cannot fails the test, and a step of the model
the code never takes in any order is said. `mark` costs nothing outside a build of tests: the
compiler writes `false` for whether it records.

A state was first a `Key`, which an `Array` is not, as `Key` implies `Copy`, and writing the 11
models of the runtime showed what that cost: six kept a list of tasks in a `model.Queue` and changed
it through a function of their own. A state is now known by what it encodes to, so it can hold
arrays and maps; of a type that can hold a map, the keys of every object are put in order first, as
a map encodes in the order its keys came, and with the numbers as they are, since the canonical form
of JSON writes them as doubles and two large integers would be one state. That costs a search about
twice the time, 0.14 s to 0.38 s for the 66,058 states of `Lock`. `model.Queue` and `model.Bag` stay
for queues and collections without order. `model.step(name, state)` writes a step, `model.expect`
gives what was checked, and `Violation.property` names what broke, so a test of a bug put back says
which property finds it.

The models of the runtime in `testing/models` are written in both: each `.tla` has a test of
`std.model` that goes through as many distinct states as TLC does, and finds a bug the test puts
back, a lost wake or a leak, which an invariant, a deadlock or a formula of what comes later
catches. `cargo test` runs them, and the Nightly runs TLC on the same models, fails if the counts
part, and holds the two to each other and to the brute force on random formulas. Whether to leave
TLC and Java out once that has held a while is the maintainer's call.

## An error nothing fixes is `Never`

A function that does not fail passes where one that may is expected, `fn(S, E): S` for
`apply: fn(S, E): S ! X`, so that `model.machine` takes a production function whatever its result,
under one name. Two rules make it: a type parameter that only stands for the error of a result, and
that nothing fixes, is `Never`, which is the one answer that fits any call; and a function named
there is the closure that calls it, as the closure written by hand already was. Inference otherwise
still refuses to choose.


## `with` takes a field named alone

`user with { name }` is `user with { name: name }`, as the literal `User { name }` already was. The
two forms differ in nothing but whether the record is new, and the shorter one came naturally in
both: writing the models of the runtime, three updates computed a field's new value in a binding of
its name and then had to spell it twice. A field whose name is a keyword still needs its value, as
in a literal.

## A crash leaves its dump by itself

A program that panicked, faulted or deadlocked left a dump only with `TONDO_DUMP=<dir>`, so the
first crash of a program, the one nobody expected, left its report on standard error and nothing
to read the values from. Now it leaves one by default, values and all, in the cache of Tondo,
`~/.cache/tondo/dumps`: a directory only its user can open, as a dump holds what the program held,
which keeps the latest 20, and whose path the last line of the error output gives. It costs nothing
while the program runs, since it is written when the program falls; what a dump of a running
program needs, as the events and the order of locks, still runs only with a `TONDO_DUMP` given, so
that a build for production stays as fast. `TONDO_DUMP=off` leaves none, and the tests of the
toolchain run their programs so.

## `tondo test` tries the orders of tasks by itself

A test of tasks passed in a plain run whatever order the machine gave, and only `--schedules all`
found the order that loses an update, so a test protected nothing unless CI remembered the flag: a
fresh agent, asked for a test that would have caught a lost visit, wrote one, saw it pass, and
found no way for the test to ask for every order. A plain run now does it for the tests that start
tasks, which the checker marks through what they call, up to 200 orders or 2 seconds each, and fails
one in the order that breaks it. A test that reaches outside the program, files, the network,
processes, a database or C, runs once: running it again would change what is outside, and a test
of a database would fail for its own rows rather than for a bug. Test builds already call the
runtime before each of those, for `--schedules all`, so a plain run notes it at the cost of a store;
an order that reaches outside stops the search too. `tests/orders`, 25 tests of the standard
library's tasks, went from 0.6 s to about 1.3 s. `--schedules 1` runs each test once.

## The search of `--fuzz` counts the standard library too

The search was guided by the counters of the project and its dependencies alone, so a test that
fuzzed what the standard library parses, as `xml.parse`, `url.parse` or a template, searched blind:
nothing it ran counted as new. It now counts the standard library as well, as Go's fuzzing counts
every package, and takes its literals after the project's. In ten seconds, fuzz tests of
`url.parse` and `xml.parse` kept 2 inputs each, as nothing counted; now they keep 119 and 169,
which reach 35% and 43% of what their build counts, at fewer inputs a second, since each goes
deeper. The loop of `testing.fuzz` itself is not counted, nor are the tests, whose code is not
under test.

## A key that is no name of XML is escaped as `_xHHHH_`

`xml.encode` wrote a map's key as the name of an element, so a key with a space, one that starts
with a digit or an empty one gave XML that is not well formed, which `xml.decode` refused: the fuzz
tests of the standard library found it at their first seed. `encode` gives a `String`, with no
error to return, and a panic for a user's data would end a program for its input. So a name writes
each character that cannot be in it, and a `_` before an `x`, as `_xHHHH_`, the convention of
.NET's `XmlConvert.EncodeName`, and an empty key as `_x_`; `decode` undoes it. Names that were
valid do not change, and every map reads back as it was written.

## The runtime reads its variables once, as a program starts

Thirty-seven variables of the environment told the runtime what to do, read in 46 places across
16 files: some once, some each time they were needed, as `TONDO_DUMP` at a crash, and a reader had
no one place to learn what a program could be told (docs/refactor.md, phase 3). They are now the
fields of one structure, `Config` in config.rs, read before anything else as the program or the
library starts, and the table of the toolchain's specification (7.17) lists them, which a test
holds to config.rs, as it holds the runtime to reading the environment nowhere else. A program
that changed one of them with `env.set` before it crashed used to see the change; the runtime now
does what it was started with, as a program that sets `TONDO_DUMP` for itself means it for its
children. Those the runtime takes out of the environment for its children not to inherit leave it
where they did. `TZ`, `HOME` and `XDG_CACHE_HOME` are the system's and are still read where they
are used.

## A benchmark measures without the watches of the tests

`tondo test` watches every test for updates that tasks lose and for locks taken in orders that
can deadlock, and kept watching while `--bench` measured: the watch of lost updates keeps where
each lock of `std.sync` was taken, so a benchmark that takes a lock 4,000 times made 4,051
allocations and took 323 µs, of which 82 µs and 29 allocations were the program's. The comparison
with Go measured the watch, and the speed plan (docs/speed.md) was about to chase allocations the
program does not make. `--bench` now measures the program as it runs outside the tests, as it
already did without the diagnostics of a test that does not end; a plain `tondo test` keeps both
watches, and runs each benchmark's body once under them. `--lock-order`, asked for, still applies
when measuring.

## The standard library's bodies are checked as far as a program reaches them

Every build checked the body of every function of every module it loaded, the standard library's
with the program's, and monomorphization then compiled only what `main`, the tests, the exports and
the contexts reach: of the 8 ms that checking hello world took, 6 went to bodies of the standard
library that it never calls. The checker now checks every body of the program, of its tests and of
its dependencies, which may have errors, and then each body of the standard library that a checked
one could lead monomorphization to: a call or a function value, the implementations of a trait's
method that a receiver of its type may use, all of them for a type parameter, the `Display` of
what is shown, the error of a failing `main`, and what monomorphization calls by name
(`check/reach.rs`). A body nothing reaches keeps its signature, and monomorphization stops with an
error of the compiler naming any such body it is asked to compile, so that an edge missing from
reach.rs fails a test instead of compiling code never checked. The standard library has no errors,
and its test of warnings checks every body of it with `TONDO_STD_WARNINGS`, as an editor's
analysis does to know every name; `TONDO_CHECK_STD` checks them all for any build, and the cases
give the same with it as without. Types are interned in another order, so an executable's bytes
differ from before; what it does does not.

## HTTP, gRPC and TLS run on the workers' poller

Plain TCP stopped hopping from tokio's reactor thread to a worker when the workers began to poll
the sockets themselves (`poll.rs`); HTTP, gRPC and TLS still run on tokio's threads, and every
request crosses to a Tondo task and back: with 64 clients at once `http/tls` takes 136 ms where Go
takes 83 (docs/speed.md, H2). They move to the workers' poller. hyper's connection futures run
inside Tondo tasks, polled in place with a waker that notifies the task, as `std.net`'s streams
wait already; their IO is the poller's sockets, hyper's timer the runtime's timers, and the
futures hyper's HTTP/2 runs in the background are Tondo tasks the server owns. TLS is rustls's
connection without tokio, on the same socket, which also replaces the two tasks that pipe
`std.net`'s TLS today. No callback crosses into Tondo: a task for each HTTP/1.1 connection asks
the native for its next request and calls the handler itself, and HTTP/2 gets a task for each
stream, so `serve`'s single queue goes; the public API does not change. A recorded run records
these sockets through the wrappers plain TCP already goes through. The work goes in eleven steps:
the HTTP/1.1 server, HTTP/2, TLS, WebSocket upgrades, files and uploads, compression, the draining
stop, gRPC's server with gRPC-Web and Connect, the client on hyper's connections instead of
reqwest, gRPC's client, and tokio itself once nothing uses it. Each is measured against Go and
leaves no old path behind.

As built, the first step changed how the futures are polled: hyper's connection is polled by the
workers themselves, at their turns between tasks and right after the poller's events, and a waker
only puts it in their list, because the code that wakes a future may hold a lock its poll takes,
as h2's does; the task of each connection polls it too as it asks for the next request. TLS goes
through tokio-rustls's adapter over the poller's socket, which needs no thread of tokio's; its
own sans-IO connection can replace it if A3 shows the adapter costs.

## The pieces of a split share one block

`text.split(",")` made a string for each piece, a hundred allocations for a hundred pieces, where
Go makes one: its strings are a pointer and a length, which point into the text, and its collector
finds the object a pointer is in. Tondo's strings count their references in a header before their
bytes, so a string that points into another needs a header of its own somewhere. Strings of two or
three words, as Go's, were weighed and left: each copy of a string would be bigger or would look
its owner up in the allocator, on the most common path of the language, and the change touches
every native, literal and tool that reads a string. Instead the pieces of one text go into one
block: each keeps the header and the bytes after it that every reader expects, and its count says
that it is a piece and how far before it the block starts, whose own count holds the references
to all its pieces. A piece is never the only owner of its block, so a change copies it first, as
one of any shared string; an array's release drops the pieces of one block in a row with one
operation. `split`, `lines` and `words` make them: 101 allocations become 2, the array and the
block. What it costs is memory: a piece that is kept keeps its whole block, at most as large as
the text it came from, as a Go substring keeps the text it points into; a piece that changes is
copied first, and the copy keeps nothing else.

A JSON reader makes its short texts so, keys, strings and numbers under 64 bytes, since
2026-11-11: pieces of a block it fills as it reads and hands out as it makes them, which holds a
reference for each piece it may yet make and gives back the rest when it closes, so that a piece
let go meanwhile does not free it. The block is as large as the input left, at most 512 bytes, and
three times that after a full one, of a document that makes more texts than its size; it closes
when it fills or the reader ends. A text kept keeps at most 512 bytes. `json.decode` of a record
with a name, two tags and a price went from 5 allocations to 2, Go's 4, in 280 bytes to Go's 288;
`json.parse` of an object from 32 to 17, Go's 36. A number's text, which a `Float` only parses,
was the allocation that left decoding behind Go's: a `Number` event keeps its text, as a decimal
needs it.

## A text only its frame reads is made in the frame

`"{i}".length()` allocated a string and freed it for each number, where Go makes none for numbers
below 100 and one for the rest, which its collector frees in bulk. Escape analysis, as the
maintainer asked of the optimizer on 2026-10-28, starts with texts: a pass over the MIR of a
release build (`stack.rs`) finds the strings that interpolations make and that the function only
measures, compares and releases. Codegen builds each in room of the frame, 56 bytes after a
string's header, whose count says that no one counts it, as a literal's does, so that retaining
and releasing it do nothing; one that does not fit, at the start or as it grows, moves to the heap
and is released as before. Any other read of such a text, an argument, a copy, a loan or a move,
could keep it past the frame, and keeps it on the heap; so does every text of a function that
calls itself, whose frames would each keep room. The room stays under the length from which the
runtime keeps a string's positions by its address, which the room reuses for each text it holds.
Debug and live builds, which skip the MIR's passes, make every text on the heap. `int to text
1000` takes no allocation instead of 900 and 8.2 µs instead of 18.

The value of a closure is made so too when the function only calls it or reads its captures, as
it does once the function the closure was passed to is inlined: its room holds the header of a
function's value and the captures, with the same count, and where it is released the frame lets
go of its captures, which the count would otherwise never free. A closure that another captures,
that is returned, kept, sent or passed on stays on the heap. `closure 1000` takes no allocation
instead of one, and 245 ns instead of 274, where Go takes 426.

A text written to the console or to a socket was made on the heap, as passed to a call that may
keep it, though those calls of the runtime copy it, or send it, before they return: since
2026-11-11 the pass knows them, by name, and such a text is made in the frame. `net/echo 1x1000`
takes 3,000 allocations instead of 4,000, where Go takes 3,744. As the frame keeps room for eight
texts, those made in a loop take it first, which would take the heap in every turn.

A text or a closure made into a named local, as `let label = "{n}"`, lowers to a temporary moved
to the local, and the move kept it on the heap. When the temporary is mentioned nowhere but in
its making and the move that follows it, the pass makes it in the local itself, which then follows
the rules above, as `tondo optimizations` showed it should (2026-11-11). Framing the local beside
the temporary instead would be wrong: a local copied on, as `last = now` in a loop, would still
point at the room the next turn makes another text in.

## `tondo optimizations` says what a release build made of the code

Why a program allocates or checks more than it should was found by reading the MIR the passes
leave (`TONDO_DUMP_MIR`), which takes knowing the compiler. The maintainer asked on 2026-11-10 for
tools that make that easier, for the compiler's work and for anyone who writes Tondo, at no cost to
the code. `tondo optimizations` runs the passes of a release build without generating code and
says, at each place of the program's own code, what they did and what they could not: the calls
inlined and those kept, with why; the texts and closures made in the frame, and what keeps the
others on the heap, followed through the copies to a call, a return, a value or a task; the bounds
and overflow checks dropped, the ones an innermost loop keeps, and the products and divisions done
without multiplying or dividing; and what else is made on the heap at the code that makes it,
arrays whose values are not all constants, maps and sets, slices and the boxes of a type that holds
itself, by the rules codegen follows. What a call allocates inside is told in the called function,
or, for the standard library's, left to the memory profile, which knows the stacks. The passes write a remark only when it is asked for, so a build
does the same work and makes the same bytes as before.

A place is told once, with the functions whose code it is in: its own, and the ones it was inlined
into, where it may fare differently. A loop unrolled or code inlined twice copies a place, and what
is done in one copy and not in another is told as not done when it is a call or the heap, the cost
left; a check that one copy drops and another keeps is told as dropped in one copy, since a
counted loop runs its checked copy only for bounds far from zero. Arithmetic of constants is not told. Each remark has a `kind` for
tools, the done and the not done side by side (`inlined` and `call`, `frame` and `heap`,
`unchecked` and `checked`, `arithmetic`), and its text is English like the rest of the
compiler's, written to follow the code of the place. The MCP tool of the same name gives it to
an agent, filtered by kind or function.

`--against <revision>` builds the code of a git revision the same way, extracted as `tondo test
--against` extracts it, and tells only what changed: what the revision had and what is new. A
place is known by its file, code, kind, text and functions, not its line, so code that moved is no
change. A check kept in a loop is told for every innermost loop, calls or not, so that a call added
to a loop does not read as a check gone.

## A benchmark counts the instructions of a run

A benchmark's time moves by a third when only where its code lies moves, and with whatever else
runs on the machine, so a change to the compiler was judged by `perf stat` on programs written for
it, outside the benchmarks. The maintainer approved on 2026-11-10 counting what does not move:
under `tondo test --bench`, on Linux, where the system lets a program count itself
(`perf_event_paranoid` of 2 or less), the runtime opens the processor's counters of instructions
and cycles outside the kernel on every thread the program has when the samples start, and divides
what they counted over the samples by the runs. The samples are where the time is measured, so the
counts cost nothing more, and the batch that counts allocations, slower for it, is not counted.
A thread started during the samples is not counted, which a benchmark that starts threads of its
own, rare in Tondo, would show as fewer instructions.

On 2026-11-11 the maintainer approved counting, with them, the branches the processor
mispredicts and the reads that miss its first caches of data and of instructions, each left out
where the processor does not count it: when a time moves and the instructions do not, as where code
lies moves it, they say why, and a comparison tells those that moved 5% or more, of an event that
comes once in a thousand instructions or more, as a few misses that come and go say nothing.

The report, the baselines and the reports for people carry the instructions and cycles of a run,
`null` or a dash where they were not counted, and a comparison says how the instructions changed.
`--max-regression` keeps judging time unless `--regression-by instructions` asks for them: the
time is what users feel, and a change that only adds cache misses moves no instruction, so the
choice is the caller's; judging by instructions where a side did not count them fails, with why,
rather than pass a gate that checked nothing.

## `tondo asm` shows a function's machine code under its lines

What a loop costs was read with `objdump` and `perf annotate`, after finding the symbol a build
gave the function, and Cranelift's IR, where the rules of its fork apply, could not be seen at all.
The maintainer approved on 2026-11-11 a command for it. Codegen keeps, when asked, the bytes of the
functions named, the names its relocations give, where each statement's code starts and, with
`--clif`, the IR before and after Cranelift optimizes it; `tondo asm` decodes them with the
debugger's decoder, for this machine, under the lines of the program, each line with what `tondo
optimizations` tells of it. The constants Cranelift leaves after the code end where the last code
with a place in the source ends, so they are counted rather than read as instructions. With
`--against`, a diff of the instructions with a revision's, a jump without its distance, which code
before it moves, and a call by what it calls.

## `--layouts` measures a benchmark in several orders of the code

The same code at other addresses changes a benchmark's time by up to a third, so a change that
moved the functions could look like a regression or a gain it was not. `TONDO_LAYOUT_SEED` showed
it by hand; on 2026-11-11 the maintainer approved `tondo test --bench --layouts <n>`, which builds
the tests in n - 1 more orders, each build kept apart in the cache, and measures each benchmark in
each. Its own measures stay those of the usual order, the one a program runs in, and it adds the
median of each order. Against a baseline measured in several orders too, slower means slower in
every order than in any before, by more than the noise of 2%: a change the orders explain is no
change. Two revisions measured side by side with `--against` would need each built in every order,
so `--layouts` goes with `--baseline`, which is also how two compilers are compared.

## `profile show --asm` takes a profile down to the instruction

A profile says which line takes the time, but a line is a dozen instructions, and which of them is
slow, a division, a mispredicted branch or a read that misses, was read with `perf annotate`. The
maintainer approved on 2026-11-11 `tondo profile show --asm`: the instructions of the function that
took the most, or one named, each with its share. The samples already kept where they were; a
profile now also says where its program was loaded, as pprof's mapping does, so that an address
less that is one of the program's file, and the reader decodes the function from the file by its
symbols, with the debugger's decoder. The innermost frame keeps the address after its instruction,
as the frames that called it do, which the reader takes back. The file must be the one that ran,
and a sample often falls on the instruction that waits for a slow one rather than on it.

`--all` takes every function of the program's own code, and `--compiler <tondo>` compares with
the code another `tondo` makes of the same program, which runs `asm --json`, approved on
2026-11-11: that a change to the compiler leaves the code as it was was proven by comparing
executables, which differ in the date the runtime was built, and which functions a change to a
pass touches was found by hand. Codegen keeps the functions the driver names, by their exact
names, rather than by a part of one.

## `--bisect` finds where a benchmark regressed, with any tondo

`tondo test --bisect` found the commit where a test fails, run by this `tondo` on the code of each
commit. The maintainer approved on 2026-11-11 the same search for a benchmark: with `--bench` and
`--max-regression`, the good commit is measured first and every other compared with it, judged as
a baseline is, so that `--regression-by instructions` makes the search as sure as the instructions
are, where time would take chance for a change. Looking for the change to the compiler that made
a benchmark slower needs each commit's compiler, not this one: `--bisect-with <command>` runs a
command in each commit's worktree that builds the `tondo` to measure with and names it on its last
line, and a commit where it fails says nothing, as one that does not compile.

`--rules` lists the ISLE rules Cranelift applied to a function, approved on 2026-11-11: whether a
rule of `vendor/` matches was guessed from the code it made. ISLE can write each rule that matches
to a log, which costs every rule a check while compiling, so it is a feature of the vendored crate,
`isle-rules`, which leaves out regalloc2's logs that `trace-log` brings, and of `tondo`, `rules`,
for those who work on the code generator: the `tondo` that ships pays nothing and says how to build
one that counts. A logger counts the rules by the function the thread compiles, and a rule is
Tondo's when a comment above it, back to the rule before, says `Tondo:`.

## `TONDO_WAKES=1` keeps each task's last waits and wakes

A program that hangs now and then has most often lost a wake, and finding which one meant
counting with atomics by hand. The maintainer approved on 2026-11-11 a log the runtime keeps when
`TONDO_WAKES=1` is in a program's environment: of each task, its last 16 waits and wakes, which a
dump and `tondo blocked` show, and in every dump whether the wait a task is parked in was claimed,
which, for a task still parked, is a wake lost on its way. It costs a program without it nothing:
it hears the scheduler through the tools' hooks, which a program already pays a load for, in their
cold functions, where a task runs and stops. Which operation claimed a wait is read there too, from
the wait the task resumes in, and who handed a value through a channel with no buffer from the hook
of the debugger's scan, by its mask. Who claimed any other wait is not kept: that is a check where
every wake notifies, which a program without the log would pay.

## An array a loop fills takes its room before the loop

`values.map(f)` made 13 allocations for 10,000 elements, as its array grew by doubling, where Go's
version makes its slice with the length it knows. Reserving in `map` itself, through
`Array.withCapacity`, made its body cost more than the inliner takes, so that `map` stopped being
inlined where it is nested and its closure went to the heap. A pass of release builds
(`reserve.rs`, 2026-11-11) does it instead, for the standard library and for a program's own
loops alike: an array that a counted loop from 0 pushes to once in every turn, and changes in no
other way there, takes room for every turn before the loop, a `Mutation::Reserve` that no source
writes. A loop that may leave before its last turn, by `break` or `return`, or that pushes in some
turns only, as `filter` does, is left to grow, so that an array never takes much more room than
its elements; one that leaves by unwinding or cancellation does not count, as the array goes then.
The room is a hint: the runtime takes it when the system has it, and leaves the array as it was
when not, and grows it to twice its length at least, so that a loop inside another, which reserves
in each turn of the outer one, copies the elements no more often than pushes would.
`Array.withCapacity`, which reserved nothing, takes its room too. `map`, `zip` and `enumerate` of
10,000 elements make one allocation instead of 13, and a program's `for` loop that pushes in every
turn one instead of 13, 5.7 µs instead of 7.5.

## An element of an array a function was given is lent, not counted

A loop over an array of texts or records that a function was given, `for name in names`, held the
array with a reference of its own and each element too: a retain and a release for every element
read, two calls of the runtime and two atomic operations around a measure that costs less. What a
function is given lives, unchanged, for the whole call, which is why `lends.rs` already dropped the
reference of a copy that is only lent; a copy of such a copy lives as long, and so does an element of
an array that does, since nothing releases an element while its array stays as it is. Since
2026-11-11 the pass follows copies of copies, and an element read into a local is such a copy, while
reading an element or a length keeps nothing: an element that is kept, pushed, returned, held past
its turn, captured or given to a task, keeps its reference as before. A function that sums the
lengths of a thousand names it was given runs a third fewer instructions and cycles.

A loop over an array the function made itself, as one is once inlined where the array is the
caller's own local, holds it by a copy the loop retains in the one block that goes to it and releases
only out of it. An element read in the loop and used there alone lives while that copy holds it, so
it needs no reference either; the copy keeps its own, which the order of the blocks shows to cover
every use of the element, though the array's local may be replaced meanwhile. The same sum over
names built in `main` took 34% fewer instructions and 37% fewer cycles.

Copying a field of such an element, or interpolating it, kept the element counted, as any read but
a few did. A copy of a field with a reference of its own needs nothing of the record, and one
without lives only while the record does, which the chain of copies already asks; an interpolation
reads its values and keeps none, but the text it appends to. A loop over a thousand records that
reads and interpolates their fields took 20% fewer instructions and 24% fewer cycles.

## `tondo help` lists the commands by group

With 44 commands, `tondo help` wrote 172 lines of usages, which a person reads past and a model
spends its context on. The maintainer asked on 2026-11-11 for a help to explore instead: `tondo
help` names eight groups, by what their commands are for, each with its commands on a line; `tondo
help <group>` says what each command of a group does, a line each, with the subcommands of `dump`
and the like apart; `tondo help <command>` gives a command's usage as before, and `tondo help --all`
every usage. The groups are a table beside the commands', which a test holds to every command being
in exactly one, and to no group being named as a command, so that `tondo help <name>` means one
thing.

## `--compiler` takes a revision, built once

Judging a change to the compiler meant building the `tondo` before it by hand, in a clone, and
comparing what each made with scripts: the benchmarks' rows, the optimizations, the machine code.
The maintainer asked on 2026-11-11 for the toolchain to do it. `--compiler`, which `tondo asm` took
as an executable, takes a revision of tondo's repository too, in `tondo asm`, `tondo optimizations`
and `tondo test --bench`: its files extracted as `--against` extracts them, and its `tondo` built in
release with cargo, once, in the cache, beside one target for every revision so that a second builds
only what differs; `tondo compiler <revision>` says where it is, for scripts. With `--bench`, the
other `tondo` runs the same tests as asked and saves a baseline, which this one compares with as with
`--baseline`: running both executables in turns, as `--against` does, would hold the runner and the
other's executable to the same protocol, which changes between revisions.

## `--tests` shows what a release build makes of the tests

The benchmarks are tests, and `tondo optimizations` and `tondo asm` read only the program, so a
benchmark's code was copied into a program of its own to be looked at, where it was not quite what
`tondo test --bench` builds: there its body is inlined into the test that measures it. The
maintainer approved on 2026-11-11 that `--tests` read the tests and benchmarks instead, as `tondo
test` builds them, with `--against` and `--compiler` too, which pass it to the revision's and to the
other `tondo`.

## The passes of loops say what they did, in `tondo optimizations`

Whether `unroll` ran a loop four turns at a time, `reserve` gave an array its room before the loop
that fills it, or `lends` read a loop's elements without counting them was found with
`TONDO_DUMP_MIR` and `grep`, as those passes told nothing. The maintainer approved on 2026-11-11 that
they tell it: three pairs of kinds, `unrolled` or `looped`, `reserved` or `grown`, `lent` or
`counted`, each with why not when not, at the loop's range or array, at the push, and at the
element. A loop over a range had no place in the code for its test, which now has the range's, as a
loop over an array's had the array's: on the line of the `for`, which the line tables already gave
the test. A loop only tells of the pushes that are its own, not of those of a loop inside it, which
that one tells.

## `asm --runtime` shows the runtime's machine code

Proving that a change to the runtime costs nothing where it should, as a hook that stays off,
meant disassembling two programs with `objdump` and comparing their functions with a script. The
maintainer approved on 2026-11-11 `tondo asm --runtime <function>`: a function of the runtime as
this `tondo` carries it to link into programs, read from its archive by the function's demangled
name, with what each instruction calls named by its relocation, and with `--compiler` what changed
in it from another `tondo`'s runtime, as `asm --all --compiler` tells it of a program.

## A division of an `Int` not below zero by a constant, as Go makes it

`prove` made a division or a remainder of an `Int` it knows not below zero by a power of two a shift
or a mask; by another constant it stayed signed, a multiplication by a magic number with a
correction for negative dividends, and the backend's unsigned one adds a correction of its own for
the dividends of 64 bits. Since 2026-11-11 a division by any constant above one of such an `Int`
is unsigned, and as one of 63 bits holds the dividend, its magic number needs no correction
(Granlund and Montgomery; Go's is the same): with `s = ceil(log2(d)) - 1` and
`m = ceil(2^(64 + s) / d)`, `umulhi(x, m) >> s` is `x / d` for every `x` below `2^63`, which 120
million divisions by 19,991 divisors confirmed. `sum`, `i * i % 7` over a million integers, went
from 821 to 615 µs, Go's 724, in 41% fewer instructions, and across six orders of its program's
functions from between 783 and 856 µs to between 612 and 616. `tondo optimizations` says that it
"divides without signs".

## A result with nothing to release is not released

After inlining, `math.sqrt(x).unwrapOr(0.0)` built a `Float ! MathError` in memory, its tag and its
value, and released it after `unwrapOr` had taken the value, which read the tag back to find that a
`Float`, or the `Domain` error, holds nothing to free: `MathError` may hold a text, so the type needs
releasing. Since 2026-11-11 the `moves` pass drops a temporary only ever made of variants whose
parts hold nothing to release, and only ever released: its releases and what made it go, and with
them the value's trip through memory. `sqrt` ran 36% fewer instructions, in the same time, bound by
the square roots. A binding of the program stays, as a dump shows it; one of inlined code that
nothing writes then a dump leaves out, as an argument the inliner found unused.

## A closure's capture is read where it was captured

Inlining a closure leaves its body reading its captures out of the closure, `f.captures.0`, which
`prove` knows nothing of: `apply((x) { x + step }, 1000)` with `step = 3` kept the check of `x + step`
and of the sum. Since 2026-11-11 `elide` reads what was captured instead, when the closure, its
captures and what they hold are each written once and lent to nothing, and the value needs no
release, which the closure's copy could outlive: `prove` then finds that neither can overflow. A
closure that comes from elsewhere, as one a benchmark's runner calls with its own captures, is the
same as before.

## A build may leave out the places of logpoints

A build without probes leaves a call that is nothing, five bytes of `nop`, at the start of each line
outside a loop that calls nothing, where `tondo logpoint` writes its call. In five programs it cost
no more than the noise; in a function that does little but call, as `fib`, it is 16% of the
instructions and 6% of the time. The maintainer chose on 2026-11-11 to keep them by default and let
a build leave them out with `TONDO_LOGPOINT_SITES=0` in its environment, which is part of the key of
the build in the cache; `tondo logpoint` then says that the build has no places, and why.

Measured again on 2026-11-16 over every row of `bench/tondo`, the places cost under 1% of the
instructions in 60 of 68 rows, and 25% of `fib`'s instructions and 5% of its time; the code around
them had shrunk since. Of keeping them as they were, a documented way to leave them out, leaving
them out by default, fewer of them, or none and a trap written where a logpoint is asked for, Tony
chose the second: the places stay by default, as a running Release build that takes a logpoint is
why they exist, and `--no-logpoints`, or `logpoints = false` in the `[build]` of the root
`tondo.toml`, as `--cpu` and `cpu` are given, builds without them, in place of the variable of the
environment. A logpoint or a breakpoint asked of such a build says how it was built and to build it
without that. The traps, which would leave nothing in the code and still take a logpoint on any line,
are research: what a line's place in optimized code gives, against a place the optimizer cannot
move, is answered by a prototype on Linux x64 first.

A loop over a text's characters calls nothing on its way either: codegen reads an ASCII character
in place and calls the runtime only for the others, so its loop has no places, which were six of
its 23 instructions a character.

## Workers keep to the cores that share a cache

A task that `spawn` makes waits for a worker, and the worker the scheduler woke was any that slept,
often one on the other chip of a processor with two, as the Ryzen 9 5950X, whose cores share a
last-level cache eight at a time. The task then ran away from the data its starter had left in that
cache. The maintainer approved on 2026-11-11 workers that know the domains of the caches, the
cores that share one, as Linux lists them: an idle worker sleeps in the domain of the core it last
ran on, the worker woken for a task is one of the domain where the task was made, when one sleeps
there, and a worker takes a task waiting next to a worker of another domain only after 200 µs,
ten times what one of the same domain waits. No worker is bound to its cores: the system keeps a
thread near where it ran, and the scheduler follows it. The program that compares the rows with
Go's, measured seven times in turns with Go's, took 64.9 ms on `spawn` where it took 104.7 and Go
takes 76.7, and a little less on `mutex` and `select`; the rows of `bench/tondo` stay where they
were.

The protocol of waking changed with it, so it was modelled first, in
`testing/models/tests/wake_domains.to`: one worker looking for tasks at a time in each domain, and
a task nobody would run is a failure the model finds when a wake is lost. The model does not count
how long a task waits, and the cases found what it could not: a worker woken for a task that waited
next to a busy worker looked once more after 20 µs and slept, which was enough when every task
waited 20 µs, and left the task of another domain to wait for good behind one that never yields.
A worker that looks for tasks now keeps looking while one waits that is not yet its to take. A
machine with a cache for every core, or that says nothing of its caches, or with more than sixteen
domains, is one domain, as before; `TONDO_CACHE_DOMAINS=0` makes it one on any machine.

## A check after a call is one load and one branch

After every call that may panic, compiled code read the runtime's flag of attention, made its answer
0 when the flag was clear, and then branched on that answer, a block's parameter that Cranelift does
not thread a jump through: a clear flag cost a test and a branch more than it needed, after every
call, and the check for a cancellation after a wait a comparison with 1 too. A release build now
emits each check with its branch: a clear flag goes on at once, and only a set one calls the
runtime, whose answer picks the way. Each function also declares the data it uses once, the flag
and its texts, which Cranelift took for as many addresses as uses, each in a register of its own
through a loop. In the loop of a `Mutex.update`, the code after the call to lock went from 13
instructions to 6, and a register freed kept the loop's bound out of the stack.

## A stopped task is looked for only when something asks for attention

The operations that end at once in a stopped task, a send, a receive, a lock, found the running
task, which costs a call, and read four of its fields, on every operation. Every reason that stops
a task, a cancellation, its group's `recover` or its deadline, counts in the flag of attention
before it holds, the flag compiled code reads after every call that may wait; the runtime now reads
it first too, and looks for the task only when it is set. With the check after a call made one load
and one branch, the mutex row does 7 % fewer instructions, `select` 4 % and the channel's 11 %.

## A free lock to change is taken apart from the rest

`tondo_rt_sync_lock` and `tondo_rt_sync_unlock` did all their work in one function each: the
modes, the notes of the tools, the order of locks, the checks of a stopped task, and the lock
itself, so that a free lock to change cost about 50 instructions to take and 38 to let go, most of
them saving registers and testing what is nearly always off. Each now tries first what nearly
always happens: a lock to change, free, that no tool watches, in a task that nothing stops, which
the flag of attention says at once, is one compare and swap and the note of who took it; and the
last lock a task took to change, let go of with nobody waiting, one subtraction. Everything else
goes on in a function apart, as before. The program of the mutex row does a quarter fewer
instructions.

## A closure made with constants reads them as constants

A closure's body takes its captures from the closure it is given, a parameter wherever nothing
inlines the body: the closure a benchmark's runner calls, or one a function that calls itself takes,
kept the check of `x + step` with `let step = 3`, and of the sum it fed. Since 2026-11-12 a pass
before the inliner, `captured`, finds the closures whose every maker gives a capture the same
constant, a number, a character or a boolean assigned once and lent to nothing, where the closure
is made, copied or called and its code is used in no other way; the body, which alone may change
what it was given, reads such a capture from a local assigned the constant, unless it changes it,
lends it or passes it to a call. A closure made inside another learns its captures once the outer
one's are known, a round later. The closure row lost its two checks, and Cranelift folds the four
additions of a turn the unrolled loop makes: 5.8k instructions a run became 2.6k.

## A test the facts decide is a jump

`math.sqrt(Float(i))` tests whether its value is negative before it takes the root, and in a loop
where `i` counts from zero that test never held, yet it was made each turn: `prove` knew `i` was not
negative, but not that a `Float` made of it had its sign, nor did it change a test it decided. Since
2026-11-12 `elide` makes a comparison with zero of a `Float` converted from an `Int`, or of a copy of
one, the same comparison of the `Int`, which the conversion keeps the sign of and makes no NaN of,
when the `Float` is written once, right after the `Int` in the same block or of a parameter, and
nothing lends either; and `prove` follows an `Int` tested against a constant when it is a copy of
one it follows or of a counter, and makes a test its facts decide a jump, which a dump notes.
Following every `Int` tested against a constant made a large build 3.4 % dearer; a counter's copies,
0.6 %. The sqrt row does 27 % fewer instructions: four turns of its loop are four conversions, roots
and additions.

## A spin lock waits reading

The runtime's short spin locks, over a channel's state or a lock's queue, tried their compare and
swap again at every turn of the wait: each try takes the line of memory from the holder, which has
to take it back to let go. In `select 1000`, two senders spun so on the channels the receiving
`select` held, and a send spent nine tenths of its cycles there. A waiter now reads the flag until
it looks free and only then tries, as a test-and-test-and-set lock does. `select` went from 55.4 to
49.8 ms against Go's 48.9; the mutex row, whose four tasks then run more often at once, from 47.3 to
50.0 against Go's 50.8.

## A `select` takes a waiting value with one channel locked

A `select` locked every channel of its cases, in address order, before it looked at any, as Go's
does, and the senders of the others spun on those locks meanwhile. Most often a value already
waits in one of the channels it receives from: it now looks first, in the order it drew, at each
case that receives, taking that channel's lock only if it is free, and takes the first value it
finds. A case of another kind, or none with a value, leaves the rest to the way it took before,
every channel locked, and so does a tool that watches or anything that asks for attention, where
the order of what tasks do must be the one the tools see. The program of the `select` row took 44
ms where it took 53, under load.

## The server of `App.client` is no task a test left

`App.client()` serves the app in the process, on a socket of its own, in a task it starts and nobody
ends: a `Client` has nothing to close. Its documentation and the guide of `std.http` say a test
makes its requests with it, and every such test failed, "the test left 1 task running". A task may
now be marked as the standard library's own, and the tasks it starts with it, as the server of
`App.client` and the connections it serves are: the runner neither waits for them nor counts them
as left by the test. A program's own tasks are never so.

## The array of `split` lives with its pieces

`split` made its pieces in one block, the text but its separators, and the array of them apart:
two allocations where Go makes one, the slice, whose strings point into the text. The block now
holds the array too, before its pieces. The array's count of references has a bit that says so:
it is never the only owner of its storage, so a change copies it first, as one of a shared array,
and its last reference gives back the one the block holds for it, which goes with the last of
them. A program that reads what `split` gives, as most do, makes one allocation; one that changes
it copies it first, which a push did before too, as the array is made at its length.

## Reflection carries what it cannot look into

The compiler implemented `Reflect` for a record, enum or newtype only when all its parts had it,
so a server of `std.mcp` could not hold the `fs.FileSystem` it works on, and a method failing with
an error that held a `fs.FsError` was no tool, left out of the list without a word. Every type of
the program has `Reflect` now. A part without it, as a function or a handle of the standard
library, is carried as it is (`reflect.opaqueOf`): it shows as `<fs.FileSystem>`, has no parts or
methods, is not set, and the value that holds it is not built from a `reflect.Value` of another
type. The derivation keeps two answers for each type, whether it has `Reflect` and whether
reflection can build it, and a method is called by name only when it can build its arguments.
Every error of the standard library has `Reflect`, shown as its message, as `sql.SqlError` had, and
a test holds them to it. A `pub` method of a value `std.mcp` serves that reflection cannot call is
the error E1912 where it is declared, instead of a tool that is not there.

## `else` may start a line

A new line before `else` ended the `if`, and the parser then found an `else` with nothing to
follow: the error said to write `} else {`, and the guide warned of it. No statement starts with
`else`, so a line that starts with `else {` or `else if` goes on with the `if` whose block closed
just before, as a line that starts with a binary operator goes on with the one before. A
`select`'s `else =>` still starts an arm of its own. `tondo fmt` writes `} else {`, and a comment
that stood above the `else` goes into the branch it introduces, at its start, instead of after
the whole `if`.

## A closure infers what it fails with

A closure that failed had to declare its result, `(name: String): String ! LoadError { ... }`,
unless it was given where a function type said so; written without it, its `fail` was E1302. A
closure is no API: what it fails with is seen where it is made, as with `main`, a script or a
test, which already inferred theirs. A closure that declares no result where no function type is
expected now infers the union of what its `fail` and its `?` give, and one that cannot fail gives
its body's value as before. A named function still declares what it fails with, as its callers
in other modules read its signature, and so does a closure that declares its result.

## An option may go unread

A `Result` and an `Option` dropped as a statement were both E1303, so `seen.remove(key)`,
`queue.pop()` and `names.removeAt(0)`, called for what they change, needed `_ =` before them:
nearly half of the `_ =` of the standard library and the examples. An absence is no failure, and
what these calls give is often not needed. E1303 stays for `T ! E`, which may hold a failure the
program has to see; an option is dropped as any other value. What catches a `map.get(key)` left
alone is W1018, the warning for a call with no other effect, which now knows the methods of the
language whatever they compile to: `get`, `length` and `contains` on a binding warned only in
some of their forms.

## A `some` that is not needed warns

A value where a `T?` is expected becomes one by itself, so `limit: some(3)` and `limit: 3` are
the same, and a program that writes both forms reads as if they differed. W1021 says that such a
`some` can go, with a safe fix that writes the value alone, in parentheses only as the operand of
another operator. It leaves alone a pattern, a `some` where nothing gives the type, a member of a
union and an option that holds an option. Removing it showed that the values that take their type
from the one expected did not see through a `T?`: `[]`, `[:]`, a tuple, a number of a type other
than `Int`, `ok(...)` and `err(...)` where an option was expected needed `some` to compile. They
are typed as the `T` now and then become the option, as 9.7 says a value does.

## A function's body stays a block

`tondo fmt` writes a closure of one expression on one line, `(n) { n * 2 }`, as it goes inside a
call. Doing the same for a function or a method that gives a value, `fn Square.area(self): Float
{ self.side * self.side }` when it fits, was tried and left out. The gain is lines, not reading:
a function would change shape when its signature crosses the width, so renaming or adding a
parameter rewrites a body that did not change; the value it gives sits at the end of a long
signature; and a reader meets two shapes for one thing, chosen by a limit nobody sees. A
function's body is always a block.

## `??`: the value, or else this

The value of an option with a default was `value.unwrapOr(fallback)`, which computes the default
even when it is not used, and taking it or leaving the function was a `match` of two arms. `a ??
b` gives what `a` holds, an option or a result, or else `b`, evaluated only then; `b` may be
`return`, `fail`, `break` or `continue`, so `users.get(id) ?? fail ApiError.NotFound(id)` is one
line. After an option, an optional `b` keeps the option, which makes `flag ?? env ?? 8080` chain.
It binds least of all and to the right, as C#'s, so `count ?? 0 + 1` is `count ?? (0 + 1)`. The
error of a result is dropped, as `unwrapOr` did. Two propagations stay `(value?)?`; `value??` with
nothing after it is a lexical error that says so, and so is the type `T??`, written `(T?)?`. The
checker makes it a `match` of the value, so nothing after it changes.

## `?.` on an option goes on only when there is a value

`?` on an option left the function on `none`, so `user.address?.city` was valid only in a function
that gave an option, and a chain of options kept as a value needed a `try` block. Now a `?`
followed by `.` on an option starts a chain: what follows it in the same postfix chain runs on the
value when there is one, and the whole is `none` when there is not, as C#'s `?.`. A chain that
already gives an option is not wrapped again, which `user.address?.city` needs; nothing else is
flattened. A `?` that ends the chain applies to all of it, so `user.address?.city?` reads and
gives what it did. On a result `?.` still propagates the error. The old meaning is written
`(value?).field`, and existing code was rewritten so before the change. The parser keeps the rest
of the chain from a hole that stands for the value, and the checker makes it a `match`.

## `unwrapOr`, `orElse`, `getOr` and `try` blocks are gone

With `??` and `?.`, `value.unwrapOr(fallback)`, `option.orElse(other)` and `map.getOr(key,
fallback)` were a second way to write `value ?? fallback` and `map[key] ?? fallback`, and a
`try { ... }` block a second way to keep a chain of options as a value. Two forms for one thing is
one more to learn and to choose between, so they are gone. Each method is an error whose fix writes
`??`, with the parentheses the lowest precedence needs, `(count ?? 0) + 1`; the fix is safe when
the fallback calls nothing, as `??` evaluates it only when needed, and none is offered inside a
chain of `?.`, where `??` would take the whole chain. The repository was rewritten by those fixes.
`try {` is the diagnostic for other languages' `try` again. A template of a `Set` writes `??` as
code does, and `unwrapOr` is gone there too.

## Several patterns in one arm

Arms that differ only in their pattern were written once each with the same body, about 110 pairs
in the standard library. An arm is now one or more patterns joined by `|`, with one guard for all
of them. They bind nothing, as a name two patterns bind could have a different type or be missing
in one: an arm that binds is written for each pattern, and the error says so. They join only at
the top of an arm, where they read as a list of cases. Exhaustiveness counts each as a pattern of
its own, so one that earlier ones cover is reported. The lowering tests them in turn and jumps to
the one body, which is not copied.

## A variant alone, where its enum is known

1,330 arms of the standard library and the examples repeated their enum's name, as 112 `fail`s
did, when the type there could only be that enum. A pattern at a place whose type is an enum now
names its variant alone, at any depth, `some(Card(number))`, as `some` and `none` always were; and
`fail` does in a function or a closure that declares an enum as its error, or a union of enums of
which only one has the variant. Only there: in other expressions the type is often not known when
the name is read, and a name that meant two things would depend on it. A name that is not a
variant of the enum is a binding, as before. A name that is also a type or a function there is
asked for in full rather than chosen, and where no error is declared, as in `main`, the error for
an unknown name says which enum has it. A leading dot, as Swift's `.card`, was not an option: a
line that starts with `.` continues the one before.

## Constructors and methods are function values

About 120 closures of the standard library and the examples only passed their value to a
constructor or called one method on it: `(error) { NoteError.Files(error) }`, `(name) {
name.toUpper() }`. Where a function is expected, a method with `self`, a variant with positional
data, a newtype, and `some`, `ok` and `err` are now given by name, `names.map(String.toUpper)`. The
checker writes the closure they stand for, with the parameters and modes the expected function
gives, so it compiles to what the closure did. A method of a trait takes the type of the function
expected, as a generic function does. `value.method`, a method bound to a value, is still no value,
and where no function is expected the error says how to give one.

## `sqrt` and the logarithms follow IEEE 754

`math.sqrt`, `math.ln`, `math.log10`, `math.log2`, `math.asin`, `math.acos` and `Float.sqrt` gave
`Float ! MathError` while the rest of the floats follow IEEE 754: `1.0 / 0.0` is `inf` and
`(-1.0).pow(0.5)` is `NaN`, but `(-1.0).sqrt()` was an `err`, and `"{math.sqrt(4.0)}"` printed
`ok(2.0)`. Most calls only wrote `?` or a fallback because they had to, as a distance does. They now
give a `Float`, `NaN` or an infinity outside their domain, and each has a checked twin, `checkedSqrt`,
`checkedLn` and so on, that gives `MathError.Domain` there. The twins keep the old result type
rather than an option, as the integers' `checkedAdd` give, so that the code written for the old
functions only changes their name and keeps its meaning. `MathError` stays for them and for the
parsing of `BigInt` and `Decimal`.

## A record and an enum show themselves

`"{user}"` needed an `impl Display` for every record and every enum with data, and most of those
written only listed the fields. A record and an enum without one now show their parts, each with its
own `Display`, as a collection shows its elements: `User { name: Ada, age: 36 }`, `Card(4242)`,
`Cash`. The compiler writes the text from the type's layout, as the debugger does, rather than an
`impl` in Tondo, so a type that holds itself and a generic one need nothing more, and a part without
`Display` leaves the type without one, with an error that names the part. A `priv` field shows in
its module's code and is `…` in another's, decided by the module of the code that asks for the text,
also for a collection's elements and after inlining: an interpolation in the module shows it, and
`join` or a function that logs, of another module, does not. `@secret` is `<secret>` there too, as
the tools show it, so the standard library's private keys are `@secret` now: they had no `Display`,
which kept them out of logs. A type's own `impl Display` wins.

## An entry of a map with a value for when it is missing

`map[key] += 1` does not exist because the key may be missing, which left counting as
`counts[word] = (counts[word] ?? 0) + 1`: the key written twice and looked up twice, and for a map
of arrays a read, a push on a copy and a write back. `map[key, default: value]` is the entry of
`key`, put there with `value` first when the map has none, and a place to change: `counts[word,
default: 0] += 1`, `byRoom[room, default: []].push(name)`, a `var` method on it or a `var` loan of
it. The key is evaluated once, and the value only when the key is missing. It finds the key's
position in the order of insertion, or inserts and takes the last one, and changes the entry there,
in storage of the map's own, as iteration with `var` bindings already did, so it hashes the key once
when it is there and the code generator needs nothing new but that position. It inserts, so it asks
for a `var` map as `map[key] = value` does. Read as a value it changes nothing, and is an error that
gives `map[key] ?? value`, to keep one way to read; `map[key, default: value] = x` is one too, as
`map[key] = x` already inserts or replaces. The entry is found, or added, when the place is, before
the right side of an assignment, so a right side that fails leaves the entry with its value.

## Commands as text: `$( )`

`process.command("git", "log", "-n", "{count}") | process.command("head", "-5")` says what a shell
line says in three times the text, and scripts are where Tondo meets those lines most. `$(git log -n
{count} | head -5)` writes it as the shell would and gives the same `Command` or `Pipeline`, without
a shell: the compiler splits it when it compiles, so a `{value}` is one argument whatever it holds,
spaces, quotes, `|` or `$` included, and nothing is expanded later. What only a shell does, a
variable, a pattern of files, `&&`, `;`, `&`, backquotes or a command inside another, is an error
that gives the Tondo for it rather than a different meaning, and `process.shell` stays for a line a
real shell must run. The text keeps its words as written, which `tondo fmt` leaves alone; a literal
with a prefix, a line that starts with `$` and backquotes were not chosen, as they read as another
language's or hide where the command ends.

`run()` gave the `ExitStatus`, so `$(make).run()?` went on after `make` failed, unlike a script that
stops there. It now fails with `ProcessError.Failed`, the status of each stage inside and nothing
captured, which the runtime builds only then; `status()`, `output()` and `start()` still give the
status as a value, and a program that wants the code of a command run with its own streams matches
the error. `text()` and `lines()` are `check()` and its output as text without the new lines at its
end, the form a script wants most, as `$(git branch --show-current).text()?`. The calls of `run()`
that read the status were rewritten to match `Failed`.

A line that arrives while the program runs, as a build command in a configuration, is
`process.parse(line)?`: what `$( )` reads, with `{` and `}` as plain characters, written in Tondo in
the standard library. It always gives a `Pipeline`, of one stage when there is one, so that its type
does not depend on the text. What it refuses is `ProcessError.InvalidCommand`, a new variant with the
reason, as `InvalidData` would have said nothing of why. A file that writes a `$( )` uses
`std.process`, which runs it, so its import is not reported unused.

## Files for an architecture, and for a system and an architecture

Code for one processor, as a checksum with an instruction of x86-64 and another of AArch64, had
nowhere to go but behind a test of `env.build()` at run time. A file's name now says its
architecture as it says its system, `crc_arm64.to`, and both, the system first,
`poll_linux_arm64.to`; a target is a system and an architecture, and everything files of a system
had holds for targets. The other order, `crc_arm64_linux.to`, is refused with the name to write, as
it would otherwise be a file of Linux named `crc_arm64`. `tondo check` checks a package for each
target it admits, but one whose files name no architecture is the same on both, and one with no
file of a system the same on each, so it checks one target for those it stands for. An error says
where it happens by what it covers: a system alone when all of its architectures have it, as before,
an architecture alone when all of its systems do, `on arm64:`, and otherwise the target,
`on Linux arm64:`.

## A build is for a level of processor

A build without `--target` took every feature of the machine that compiled it, so an executable
made on a new machine could hold an instruction an older one lacks and fail on it with an illegal
instruction, far from its cause. A build is now for a declared level, `baseline` unless `--cpu` or
`[build] cpu` asks for more: on x64 the level of x86-64-v2, SSE4.2 and POPCNT, one above Go's
default, and on arm64 ARMv8.0. `native` keeps the old behaviour for those who want it. Only the
processor's features change with the level; what the system asks of the code, as macOS signing
return addresses, stays as cranelift-native sets it. The program checks at its start that the
processor has what its level needs, before any of its code, and names what it lacks and the level
to build for, so the failure is a sentence instead of a signal. `cpu.has(feature)` asks for more at
run time, as .NET's `IsSupported`; with a variant written in the call the level answers it when
compiling, so code for the other architecture under an `if` is never generated, and the test that
needs the processor is a bit the runtime read once. `[build]` is a table of its own because it says
how the program is built, which only the program decides: a dependency's is not read.

## Shared libraries loaded as the program runs

A program could load a plugin only by declaring `dlopen` and `dlsym` itself and turning an address
into a function with `toFunction`, which keeps nothing loaded. `ffi.Library` opens a library by its
path or its name, gives its functions as `ffi.Function[F]`, called as the `extern fn` `F` is, and its
values as pointers, and closes it. A function holds its library, so a library that may be unloaded
goes when the last of its copies and of the functions taken from it goes, as any value Tondo
counts; `open` keeps one loaded until the program ends, since Tondo cannot see whether the library
left a thread or a callback behind, and `openUnloadable` is the `unsafe` promise that it did not.
`close` unloads now, also `unsafe`. `function[F]` is checked to be an `extern fn` where it is
written, and a function is called through its address as `F`, which the compiler gives where `F`
is known, so a library's function costs what a call of C costs. A static executable, as `--static`
and every `--target` build make, loads nothing, so a program that reaches the loading is refused
when it links, by what its code calls, rather than failing when it runs.

## `??` and `?.` are branches of coverage

A `??` decides between its value and its default, and a `?.` between going on and `none`, as an
`and` decides whether to evaluate its right side: a test that never meets the missing value leaves
untried the code that is most often wrong. Coverage gives each of them two ways, `value` and `none`
(`error` on a result), at the value it looks at; before, the match the compiler writes for them
counted as one way, covered whichever ran.

## A C function fails with the system's error number

A program that called C could not read `errno`: by the time Tondo code ran after the call, the
runtime had run, and its calls may change it. A C function is now declared `T ! os.Errno`, and the
compiled call reads the number at once when the function gives -1 or null, inside the call, before
anything else runs, and gives `err(os.Errno(number))`, so the error is a value as any other.
Only those two ways of failing are known: a function that reports a failure another way is
declared without it and checked by hand. A function of Tondo that C calls has no number to give,
so it cannot be one. `std.os` holds the number, for every system, and is where the parts of the
library that are of one system go.

## Linux's calls in the standard library, written by `tondo bind`

`std.os.linux` declares what Linux's headers declare, with C's names, so that a program that needs
a call the library does not wrap can make it without writing the declaration, and get it right:
the numbers and the layouts differ by architecture, so there is a set for x64 and one for arm64,
each written by `tondo bind` from that architecture's headers and kept in the repository. Writing
them by hand would have been thousands of lines to keep right. `crates/tondo/std/os/generate.to`
writes them again, the arm64 set with the preprocessor of a container
(`container-cpp.sh`), and `crates/tondo/std/os/fails.txt` names the functions that fail with the
error number, which `tondo bind --fails` declares so; a function that marks its failure another
way, as `mmap` with `MAP_FAILED`, is left out of the list and checked by hand.

The thousands of C names would drown what is written in Tondo: `tondo api std.os.linux` shows the
module's own declarations, and a C one by its name or with `--search`; the suggestions for an
unknown name do not offer them. A module of one system is still listed and shown on any machine,
with its system's files for this machine's architecture, so that `docs/std` is the same wherever it
is written. A file of one system checked alone, as `tondo check watch_linux.to`, is checked for
that system, which is how its examples are checked on macOS too.

`syscall` takes its arguments as `Int` and calls the C library's `syscall`, which gives -1 and
sets the number, rather than running the kernel's instruction itself: the C library already knows
each architecture's convention. macOS has no such call, as Apple does not keep its kernel's
interface stable.

## A `defer` block may free a raw pointer

A `defer` block that freed what a raw pointer held was refused as a closure that captures one,
which must be `unsafe` so that whoever calls it later keeps the pointer valid. A `defer` block is
no value that leaves its scope, and the fix the error offered, an `unsafe` closure, was not one a
`defer` can take, so the memory could not be freed there at all. It now uses the pointer as a
block does, with its raw operations inside `unsafe { ... }`.

## What Linux and macOS share, and the safe calls on descriptors

`std.os.unix` is what a program that runs on both systems imports from a common file. Its C
declarations are those the four targets have with one shape, which the generator finds by
comparing them: a constant by its type, as its value may differ; a function by its signature
without its parameters' names and with every alias written as what it names, since macOS writes
`Int` where Linux writes `off_t`; a type or an alias by its name alone, as `termios` holds other
fields on each system. What a shared declaration names that only one target declares, as the
union glibc puts in `termios`, goes in that target's file too, and a declaration that names what
its target lacks is left out: the generator checks each target's file with `tondo check` until all
four check, rather than reading C's types itself.

The safe calls are written in Tondo over the C library, each made again on `EINTR`. `Fd` and
`Mapping` have one owner, through a handle of the runtime that is not `Copy`, as the language lets
the library declare one: a handle that every copy shares would close the descriptor when its last
copy went, not when its owner did. `close` gives the error of closing, which the value's going
cannot. The calls take C's memory by address in the closures that retry them, as a closure that
any task may call holds no raw pointer.

Both architectures of macOS come from one SDK, the x86-64 one through `cc -arch x86_64`: the two
runners GitHub has carry SDKs of different versions, whose declarations differ by more than the
architecture.

## Vectors in the language, computed on halves where they are wide

`std.simd`'s vectors are types the compiler knows, as numbers are, so that each operation is the
processor's instruction for every lane rather than a call: a vector of 128 bits lives in one
register, and the operations of `+`, `-`, `*`, `min`, the comparisons and the others are the code
generator's vector instructions, which x64 and arm64 both have. A vector of 256 or 512 bits is
kept in memory and computed on its parts of 128 bits, which gives the same lanes as the
definition, so a program that uses one is right everywhere before the generator learns those
widths, and `accelerated()` says which it is.

What the processor has no instruction for is made of others: the product of lanes of 8 bits on
x64, from lanes widened to 16; the saturating sums of lanes of 32 and 64 bits, from the wrapped
sum and the signs that tell an overflow; `fma` lane by lane through C's `fma` where the level has
no fused multiply. `to[U]` between a signed and an unsigned type holds a value that does not fit
at the least or the greatest, as it does a float, rather than wrapping.

The generator was told that memory it reads and writes is aligned: x64's vector instructions fault
on an address that is not a multiple of 16, and a vector can lie at one of 8, so that claim was
dropped, which changes no code made before, as nothing else read it.

A test makes a program for every type of lanes with every operation at each width, and holds what
it prints to each operation's definition worked out a lane at a time, any NaN being equal to
another, since their payloads differ between processors.

## Vectors of 256 bits in the generator, on x64 with AVX2

Our copy of Cranelift makes the vectors of 256 bits where the code's level has AVX2: the
assembler has the VEX.256 forms of the instructions `std.simd` needs, and `wide.isle` lowers
each operation it emits on the six types of 256 bits, and no other. At such a level a vector of
256 bits is a value in a register as one of 128 is, in a function's locals and in its arguments and
results, which pass in YMM registers; elsewhere it is in memory and computed by halves. A function
that has one spills, reloads and moves its float registers whole, and runs `vzeroupper` before a
call and a return, as the runtime and C run SSE instructions, which pay for upper halves left set:
but not before a call that passes or returns one, nor before returning one, as the code on the
other side is of the same level and its arguments would lose their upper halves. The code of one
build is all of one level. The optimizer knew the constants of vectors of 128 bits: one of 256 is a
splat of its lane, zeros and ones are made by a register from itself, and others are read from the
pool. A dump leaves out a binding held in a YMM register, as it reads 128 bits of one.

What AVX2 has no instruction for is made of others: the product of bytes from the products of
words, the product of 64 bits from those of its halves of 32, a shift with sign of bytes or of
64 bits from the unsigned shift with its sign extended, the comparisons of 64 bits without sign
with their sign bits flipped, and the least and greatest of 64 bits by a comparison and a blend.
`min` and `max` of floats are Cranelift's sequence of 128 bits at the new width, which gives NaN
and takes -0.0 as the lesser the same way.

What moves lanes between the halves of a register or takes them one at a time, `of`, `lane`,
`withLane`, `reversed`, `to`, `joined`, `lower` and `upper`, goes by parts of 128 bits, as AVX2's
shuffles keep to each half. `sum`, `minLane` and `maxLane` bring a part of 256 bits to 128 with the
vector operation on its halves before they take the lanes, as the narrower parts are combined at the
baseline: with one more step done on single lanes, the sign of a NaN differed between levels.
`accelerated()` is answered as each function is compiled, from its level. The test of every
operation runs at the baseline and at the machine's level, and holds both to the definitions and
to the same bits.

## Versions of a function for a higher level, picked as the program runs

A build is for the baseline unless asked otherwise, and the baseline of x64 has no AVX2: rule 19
of `std.simd` gives the functions that use vectors of 256 bits a version for `x86-64-v3`, so that a
program built once runs them with the processor's instructions where it has them. A release build
for a level without AVX2 compiles such a function twice, its body for the build's level and its
version, and what every other function, `fn(...)` value and the runtime call under its name is a
small dispatcher: it reads a byte the runtime set before the program's code, from what the
processor has of that level, and calls one or the other. Within a version, a direct call of a
function that has one goes straight to it. The processor is tested once, not at each call, and the
byte costs a load and a branch where code of the build's level calls into code of the version's.

A version passes the vectors of 256 bits in registers, and the build's level in memory: where the
signatures differ, the dispatcher calls a bridge of the version's level, which converts, as the
dispatcher itself runs on any processor and holds no such vector. So that no pointer is called
with the other level's convention, a function keeps no version where it passes such a vector
through a `fn(...)` value or to a function without a version, which the analysis repeats until
nothing changes; nor where it calls C, whose calls are built in their turn. Such a function runs as
the build's level does, at the speed of its halves, and is right. Debug, live, coverage and fuzzing
builds have no versions, which their tools would see twice; `TONDO_VERSIONS=0` keeps the build's
level, which is how the tests run a program as a processor without AVX2 would. Each version has its
own place in a dump's table, as its code keeps a value elsewhere than the body does.

## The sum of floats in a fixed order, and arrays of floats with vectors

`sum` of floats added from left to right, one addition waiting on the one before, and no faster
order gives the same number. The language now fixes the order, sixteen partial sums for `Float32`
and eight for `Float`, each taking the elements at its place in turn, then halves of them: an order
vectors compute at their full speed and that gives the same bits on every machine, level and
width, since each partial sum takes its values in the same order whatever does the work.
`math.dot` adds its products the same way. Both are loops of the runtime, which its compiler makes
with vector instructions, taken where `sum` of floats is instantiated, also from generic code: the
same loops in Tondo with `std.simd` kept a bounds check for each load, and were slower than the
plain sum they replaced. The arithmetic of arrays of floats went element by element through one
function for every type; a loop of its own for each operation and shape now does the same
operations ten times as fast. A row of `bench/` measures each against Go's loops.

## One instruction each, and what each function needs of the processor

`std.cpu.x64` and `std.cpu.arm64` are modules written in Tondo, one file of each architecture, so
that `tondo api`, their documents and the error of an import from a file of the other architecture
come as they do for `std.os.linux`. Each function's body calls itself, and the checker makes every
call of one the instruction, where the call is written: the instruction is in the caller's body,
which is what makes the caller need its feature, as the specification asks, and not in a function
of the library that a guarded call would reach. `carrylessMultiply` takes its `halves` from the
call, a constant the instruction holds; its body, which only a use of it as a value compiles, has
a way for each of the four.

What a function needs is worked out once the whole program is checked, from the bodies before
they are made concrete: an instruction adds its feature unless the level has it, a call adds what
the callee needs but the features of the guards around it, until nothing changes. The analysis
runs only when some instruction beyond the level is used. Each place that may need nothing gets
an error for every call or instruction that brings a feature in, with the shortest chain of calls
to the instruction, so that one reading fixes them all. A call of a trait's method brings nothing,
as an implementation of one may need nothing. `tondo check` takes the level of `[build] cpu`;
`--cpu` is an option of the commands that build.

The generator is made once for the level and once more for each set of features some function
needs, and each function is compiled with its own: on x64 the assembler refuses an instruction
whose feature the generator was not given, and the function's other code gets what the feature
allows too. Inlining, and the copying of a callee's first test into its caller, skip a callee
that needs more than the caller, and `tondo optimizations` says so of the call left.

Cranelift has none of these instructions, and the assembler of x86-64 and the crate that defines
the generator's instructions were dependencies outside `vendor/`: they are brought in beside the
generator, with the instructions and the settings `has_aes` and `has_pclmulqdq` added, marked
`Tondo:`. arm64's instructions are variants of the generator's own, encoded as the architecture's
manual says, which `llvm-mc` confirms. A test runs each function against a definition written
plainly, FIPS 197's rounds among them, on this machine's architecture in a release and a debug
build, and finds its instruction in `tondo asm`.

## Tensors, written in Tondo

`math.Tensor` is a record of Tondo over two arrays, its sizes and its values, always in one block
in row-major order: no view shares another's values, which leaves nothing for a program to see
change. Its operators are the language's one part, a closed rule as arrays have: the checker
makes `a + b` with a tensor on either side a call of the library, a tensor with a tensor or with a
number, and the library broadcasts.

Its speed comes from the rest of the library. Where both operands have one shape, floats go through
the arithmetic of arrays and their vector loops; where one operand's shape is the end of the other's,
as a row with a matrix, a loop of the runtime repeats it along the other without copying it; any
other broadcasting reads both by their steps, a row at a time. `matmul` reads a row and a column in
place, the column by its step, through a `math.dot` of the runtime that takes where each starts, so
that each value is the `math.dot` of its row and column in the order of `sum`, and allocates only
its result. Copying an array that repeats, as `repeat` does, now copies the whole array at once
instead of an element at a time.

The library raises the language's panics of shapes and indexes, `P0006` and `P0001`, with
`std.internal.panic.raise`. The fields are named apart from the methods that give them, `shape()`
and `values()`, and written with those names by an `Encode` and a `Decode` of its own, as the
library's types do.

## Typed plugins

A contract's declarations are Tondo source the compiler writes into its module, as it writes the
implementations of serialization: `NamePlugin`, its `load` and `start`, `serveName`, and two
functions the generated code shares, `NamePlugin.contract()` and `NamePlugin.answer`. A library's
entries are written the same way next to its `@plugin.Export` function, and their three names are
the only `tondo_` names a program may publish. The transport is `std.plugin`, in Tondo: a library is
called through `std.ffi`, a program through its piped standard streams, with a task of its own that
reads the answers and hands each to the call that waits for it by its number.

The fingerprint is the SHA-256 of a text the checker writes, where every type is resolved: the
contract, each method's types, and every record, enum and newtype they reach, written out. The
generated code asks for it by the plugin's type, `plugin.contractText[NamePlugin]()`, which the
checker replaces with the text; a name in a string would not survive the renaming of the modules'
names.

The arguments of a call and the payload of an answer travel inside the frame as MessagePack values,
`[id, method, [arguments]]`, rather than as bytes in it: MessagePack writes an `Array[Byte]` as a
list of numbers, and a plugin in another language reads values more easily.

A plugin that is a program ends when the last copy of its `NamePlugin` goes, as a `Process` does:
its input is released before the process, so that it sees the end of its input before it is waited
for. A library ends its runtime and is unloaded then too (see the next entry).

Building it showed three things. A closure that captures a value of an `impl Trait` result did not
compile: the record of its captures kept the opaque type after monomorphization, which now puts
each opaque part of a definition's fields in its witness. A value taken out of a `sync.Map` keeps
the map's reference until the map's memory is reclaimed, in batches, so a `Sender` taken out does
not close its channel when dropped: the plugin's reader closes them, and the runtime's behavior is
a question of its own. And an annotation before a trait, which the parser dropped, is checked and
kept; one before any declaration that reads none is an error.

A library plugin is a second runtime in the program's process, with its own mimalloc. On macOS
mimalloc 3 keeps each thread's heap in a fixed slot of the thread's storage, which every copy in
a process reads: the library allocated from the program's heap with its own bookkeeping, and what
it wrote read back as zeros, while from a C program, with one copy, it worked. The runtime takes
mimalloc 2 on macOS, which keeps the heap in a thread-local of each copy, as mimalloc 3 does on
Linux.

## A library that Tondo built ends, and is unloaded

A library's runtime leaves four things in the process that point into its code: its threads, what
it registered for the process's end, its handlers of signals, and the destructors of thread-locals
it registered in the threads of its host that called it. The linker marked it never to be unloaded.
`<name>_stop` now ends all four, and `ffi.Library` knows a library of Tondo by the same entry under
a name every one has, `tondo_library_stop`, and ends it before it unloads it, so a plugin's library
goes with its last copy.

The runtime starts its threads with POSIX's `pthread_create` and keeps each to join it: std's
`spawn` registers a thread-local that drops in the thread that calls it, often one of the host, and
a join is the only way to know that a thread's last steps, which run the library's code, are done.
What it keeps for a thread, the signal stack, spare task stacks and blocks, the readers and writers
of JSON, sits behind a key of POSIX threads, which a library's end deletes, rather than in
thread-locals that drop: glibc holds a library loaded while one of those destructors is due, so a
host's thread that called it, as every worker of a Tondo program that loads a plugin does, would
have kept it loaded for good. For the same reason a call from C moves its task onto a worker before
it enters tokio, and the runtime builds tokio and drops it on a thread of its own. A library holds
itself loaded, with `dlopen` of itself, from its first call until `<name>_stop`, so a `dlclose`
without it leaves the library where its threads and handlers still run, as the mark did. What
it registered for the process's end is registered under its own image, and `__cxa_finalize` of
that image runs it at the stop and forgets it.

Each copy of a library that was loaded keeps, after it is unloaded, the memory its mimalloc took:
about 4 MB and a reservation of a gigabyte of addresses. mimalloc can give it all back as its copy
ends (`mi_option_destroy_on_exit`), but 3.3 does it safely only on the thread that loaded the
library, and a host may unload from another; done elsewhere, it faults in mimalloc itself.

The other threads of the host that called the library keep the signal stack it gave them, since
the system may still deliver a signal there; their other values are freed at the stop, and a copy
of the library loaded later keeps the signal stack it finds. A task that never waits again, or
waits where a cancellation does not reach, as for a terminal nobody writes to, keeps the stop
waiting; the processes the library started are ended, as at a program's end. Calling it again after a stop starts the
runtime again, its threads and its handlers, as a first call does. macOS never unloads an image
with thread-local variables, as the runtime's, and musl's `dlclose` unloads nothing: there a
library ends, stays, and a later call or load starts it again, which its tests check there. As
musl's `__cxa_finalize` runs nothing either, the runtime keeps what it registered for the end of
the process and runs it itself at the stop, once.

## `Fractional`: the numbers whose division keeps the fraction

`mean` of a tensor of integers would round, so the brief gave it to tensors of floats alone, by a
method of one concrete instance, `Tensor[Float].mean`, which the language does not have. A method
may already ask more of its type's parameter than the type does, `fn Tensor[T: Fractional].mean`,
so a trait of the prelude says it instead: `Fractional: Number`, with nothing of its own, whose
promise is what `dividedBy` means. The compiler gives it to every float, as it gives `Integer` to
every integer, and `math.Decimal` implements it, as a program's exact fraction may: the name says
what a mean needs, a division that does not round, rather than how a number is stored, which
`Floating` would have and left the decimal out; `Real` would have taken the integers in. A tensor
of integers that asks for its mean is E1105, which says the mean is of floats and how to divide
the sum as floats.

## A terminal's flags are of their field's type

C's headers write the flags of a terminal's mode as plain numbers, which `tondo bind` takes for
`ffi.CInt`, while the fields of `termios` they go in are `tcflag_t`, an unsigned number of 32 bits
on Linux and of 64 on macOS: clearing two flags of `c_lflag` needed a conversion that can fail,
`UInt32(unix.ICANON | unix.ECHO) ?? 0`. The generator of `std.os` writes the flags of the four
fields as `tcflag_t`, from a list of their names in it, rather than teaching `tondo bind` which
macro goes in which field, which C does not say. `std.os.unix` shares a constant written with the
same alias on every target, as it shares the alias, so `ICANON` stays common although `tcflag_t`
names a different number on each system; `CRTSCTS` and `NOFLSH`, whose types differed, are now
common too.

## A `defer` block may use a `ref` parameter

A `defer` block that put a terminal's mode back through the descriptor its function borrowed was
refused as a closure that captures a loan, as be920cfb found for a raw pointer. A `defer` block is
no value that leaves its scope, and a `ref` parameter's loan lasts the whole call, so the block
holds a copy of the parameter, retained and released as any capture is, and its body lends it as a
`ref` parameter, which it can read and pass on with `ref` but not give away: the body of a `defer`
is now checked for ownership too, as any closure's. A `mut` or `var` parameter is still refused, as
the block runs after code that may change it, and so is another closure, which may outlive the
call.


## `Vector[T]` has no `of`

`Vector[T]` is meant to be as wide as each version of a function can make it, which gives it more
lanes in a version for `x86-64-v3` than in the body for the baseline. `of` with its values written
in the call cannot fill both: the count that one version takes is an error in the other, or a panic
as it runs, as with an array spread. `Vector[T]` gives `of` up, as a build error that names `all`,
`load` and the `of` of `Vector128[T]`, where the count is known when the code is written. Keeping
`of` would have kept `Vector[T]` at 128 bits in every version.

## mimalloc 3.6.1, carried in `vendor/`, on every system

mimalloc 3.3 found a thread's heap on macOS in fixed slots of the thread's storage, which every copy
in a process shares, so the runtime took mimalloc 2 there for a library of Tondo that a program of
Tondo loads. mimalloc 2 was 6 to 11% slower than 3 on an M2 in the benchmarks that allocate most:
building and interpolating strings, parsing numbers, records of strings. From 3.4.4 on, mimalloc
finds the heap on macOS through a key of POSIX threads of each copy, read with assembly. The crate
`libmimalloc-sys` still carries 3.3.2, so the workspace carries it in `vendor/` with 3.6.1, which
every system takes. 3.6.1 asks where a block starts each time a string being built asks the size
of its block, a division that 3.3 skipped on a page with no pointer inside a block; the copy skips
it again, marked `Tondo:`, as it made building a string of 100 parts 5% slower. Against mimalloc 2
on the M2, the benchmarks that allocate most are 6 to 11% faster, and two others 2 to 3% slower:
the sum of two arrays of floats into a third, and a channel; against 3.3 on Linux, every benchmark
runs within 1.5% of the instructions it took. The key of the runtime's build holds the vendored
crate, so a change to its C builds the runtime again.

## A shared collection lets go at once of what the program sees go

A value taken out of a `sync.Map`, or replaced in it, kept the map's reference until the runtime
reclaimed the map's memory, in batches of 64 retired entries, as a reader that takes no lock may
still be copying it: a `Sender` taken out and dropped did not close its channel, and its reader
waited for good. The same held for `pop` of a `sync.Stack` and `popFront` of a `sync.Queue`. Now
such a value is let go of before the operation returns, as soon as the readers that may still see
it are done, which takes as long as their reads, as a pinned operation never waits. That holds for
a value that reaches, through its fields, variants and the state it shares, something whose end
another part of the program or the system sees: a channel's end, a task or a group, a process, a
permit or a lock, a file, a descriptor or another resource of the runtime, or a function value,
which may hold any of them. The compiler tells the runtime so for each collection's types, and a
record or enum is such a value when one of its parts is. Values that only hold memory, texts and
records of numbers, the commonest ones, keep the batches, which make taking them out cheap: the
line is drawn at what the program sees go, not at whether a value has anything to release, which
every text has.

## `Vector[T]` lives in locals, parameters and results

`Vector[T]` is to have as many lanes as the version of a function it is in can compute at once: 4
`Float32` in the body for the baseline and 8 in the version for `x86-64-v3`. A value kept where code
of the other version can read it would have half its lanes there: in a field, an array, an option,
a tuple, a channel, a closure's captures or a function's type. Rather than keep `Vector[T]` at 128
bits in every program where one could cross, or in all of them, a `Vector[T]` or a `Mask[T]` lives
only in locals, parameters and results, as the value of a fallible result too, and anywhere else
is `E1120`, which names `Vector128[T]`, `Vector256[T]` and an array of the lanes. The checker sees
what the code writes, and monomorphization what a generic function's instance keeps, where the
generic function keeps it. Showing one, `==` and passing one to a function stay, as the compiler
makes them in each version.

## `Vector[T]` takes the width of each version

Monomorphization gives `Vector[T]` and `Mask[T]` the width of the code they are in: the widest the
build's level accelerates, 256 bits at a level of x64 with AVX2 and 128 bits elsewhere; and on x64
below `x86-64-v3` it makes, of each function that uses one or is given one, a clone where it has 256
bits, which is the body of its version. After it nothing has a width that varies, so the MIR passes
prove a loop's loads within their array by `lanes()`, which is a constant in each body, and the code
generator makes `Vector256[T]` of the clones as of any. In a clone a direct call goes to the callee's
clone, as a version's calls go to versions; a function with a clone is inlined only into one that
has one too, as the code of one width would otherwise be in the other; and one with a `Vector[T]` in
its signature has no dispatcher, as its version takes more lanes, so code of the build's level calls
its body directly, and only versions call its version. A build without versions, debug, live, of
coverage or of fuzzing, compiles the clones as functions that nothing calls.

## The query methods of an array

`Array[T]` gains what LINQ and its like have and it lacked: `minBy`, `maxBy`, `uniqueBy`,
`takeWhile`, `dropWhile`, `toMap`, `keyedBy`, `countBy`, `sumBy`, `average`, `averageBy`, `scan`,
`findLast`, `findLastIndex`, `indexOf`, `joinBy` and `toSet`, written in Tondo in the prelude. An
array names `dropWhile` what an iterator names `skipWhile`, beside `drop`; `toMap` is a map of the
pairs each element gives and `keyedBy` one of the elements by a key; `joinBy` pairs two arrays by
their keys, as `join` already gives the elements as text. There is no `flatten`, which would be a
method of `Array[Array[T]]` alone, one instance of a generic type; `flatMap((inner) { inner })` is
it. `sumBy` adds floats in the fixed order of `sum`, without an array of the values:
monomorphization takes a form of it for `Float` and `Float32`, as it does of `sum`. `Iterator[T]`
gets the chain-ending ones whose bounds are their own parameters', `minBy`, `maxBy`, `countBy`,
`sumBy`, `toMap` and `keyedBy`; `sum`, `min`, `max`, `average` and `toSet` ask more of `T` than the
trait does, which a trait's method cannot, and stay the array's, after `collect()`.

## The rest of a set's operations

`Set[T]` gains `symmetricDifference`, `isSuperset`, `isDisjoint`, `filter` and `map`, giving new
values, and `extend`, `intersect`, `subtract` and `retain`, which change it in place with `var self`
and leave it what `union`, `intersection`, `difference` and `filter` give. The names keep the
prelude's rule: a noun or a participle for what gives a new value, a verb for what changes it, and
`extend` and `retain` are the array's names for the same.

## Debugging where programs run: containers and CI

A program in a container is debugged as one here, and what that takes is checked each night by
`.github/scripts/containers.sh`: an image from `scratch`, a read-only one, one without `tondo` or
`ptrace`, a stripped build, a container beside another, a job of CI and a dump read on another
architecture. What they found is fixed rather than documented around. A program that cannot leave a
dump or serve the tools says so once, with why and what to give, as a container that cannot write
its cache or its `TMPDIR` otherwise loses them unseen; `TONDO_DUMP` names a directory that is made if
missing. The tools reach a program from a container that shares its processes, as `kubectl debug`
makes, through `/proc/<pid>/root` and that process's `TMPDIR` and user, with no `--via` and nothing
added to the program's image; a socket two containers share through a common `/tmp` is listed once,
by the process ID the tools see. A `--via` that reaches no `tondo` says how to put one there, and a
report that a job's summary shows says under each failure how to replay its recording, as the
console does. A test's panic leaves no dump, as `tondo test` reports it.

## The closures an iterator's adapters hold are called directly

A lazy chain, `values.iter().filter(keep).map(change).sumBy(value)`, keeps each closure in the record
of its adapter, and the function that ends the chain is too large to inline into its caller, so each
element made a call through a `fn` value for each step. The inliner already copied a function too
large to inline for a closure its caller passes it, with the calls of that closure made direct, as
Go's generics make `slices.Sort` of a comparison. It now follows a `fn` value into a field of a
record or a tuple made of it, through copies of that record, and through a part of it lent to a
call, as an adapter lends its source to the source's `next`: each function says what it may change
of what it is lent, and only that is forgotten. A call that passes such a record gets a copy of its
callee told, for every parameter, which function each path holds, and the copy keeps knowing it in
later rounds, so code inlined into it later is resolved too. `tondo optimizations` says so where
the program wrote the closure. The lazy chain of numbers of bench/tondo goes from 68 to 46 µs;
compiling the generated program of 3,584 lines costs 4% more instructions, and that of 192,953
lines the same.

## A closure lent to a call lives in the caller's frame

A closure the frame makes goes on the heap when a call may keep it. The function a closure is passed
to, as the copy of `maxBy` the inliner makes for it, often only calls it or reads its captures, and
keeps nothing past its return, while the caller's frame lives for the whole call. Each function now
says which of its `fn` parameters it only borrows so: calls, reads for their captures, or passes on to
a parameter of the same kind, known from every function at once, from all of them down to those every
use of which borrows. A closure passed to such a parameter is made in the frame. A frame keeps sixteen
such values rather than eight, as a function into which many calls are inlined, as a test of
benchmarks, has that many. maxBy and averageBy over an array make no allocation, as Go's loops make
none; the instructions do not change.

## A dump in the logs, and how one leaves a container

A container's files go with it, and its logs stay: `TONDO_DUMP=stderr` writes each dump into the
error output instead of a file, compressed, in base64, between marks, in one write, and `tondo dump
read <log>` takes the last of a log, past the time a container's runtime writes before each line. A
dump written to a file in a container, which the program tells by the marks Docker, Podman and
Kubernetes leave, says how it leaves: `docker cp`, `TONDO_DUMP` on a volume, or the logs. Tony
approved both (P1 and P4 of change 29); a published image of `tondo` for `kubectl debug` waits.

## Methods of a trait that ask more of its parameters

An iterator had `sumBy` but not `sum`: the elements of `Iterator[T]` need not add up, and a method
inside the trait could ask nothing of `T` that the trait does not. So `.iter().map(...).sum()` had to
`collect()` an array first, only to add it up. An array's methods already ask more of its parameter
where they are declared, `fn Array[T: Additive].sum(self): T`, and a trait's module now declares
methods the same way, `fn Iterator[T: Additive].sum(self): T`: methods of each implementation whose
arguments meet the bounds, found where the trait's are. No new syntax, and the bound sits on the
parameter it limits; a `where` on a method inside the trait would have put it apart. An
implementation does not give its own, as Tondo does not choose between methods by their bounds; a
type that wants another declares an inherent method, which its values call first. `sum`, `min`,
`max`, `average` and `toSet` of an iterator are these, and give what the array's give, floats added
in the same order, by `sumBy` and `averageBy` with the element itself. Their errors write the call
to make instead, `sumBy((user) { user.age })` with a record's first field that qualifies. Tony
accepted it as proposed.

## A new map takes memory with its first entry

A server's request made five maps that stayed empty, as the default `query:` and `headers:` of a
client's call and a route's params: each was an allocation of its own. Tony asked that empty maps
be made on demand. Every `[:]` and `Set[]` is now the runtime's one empty map, which never goes and
which reference counting leaves alone, as it does constant strings; the first write copies it, as it
copies any map another holds, with the size of an entry from the map's glue. Reading takes no test
more: a null map was the other way, and every lookup paid a branch for it, 2 to 4% more instructions
in the rows of bench/tondo that look maps up. bench/tondo's http rows make five allocations fewer a
request, and its map rows do the same instructions.
## A server says it listens by having started

A program that called `listen(port: 0)` could not know its port, nor when it listened, and a
test or a supervisor that waited for it waited for the wrong thing: main's `http_listen_signal`
waited for the socket's file, which appears a moment before the server listens. `listen` is now
`start` and then `Server.wait`: `start` returns once the server listens, with its address, and
`wait` is the rest of `listen`, the draining on the first Interrupt or Terminate, the end of the
program as that signal would end it, the second ending it at once. `wait` returns when another task
stops the server, and lets the signals go then, in the same task, so that a signal right after it
does what it does without a server. No `ready:` parameter, which would have been a second way to
say what `start` returning says. A signal between `start` and `wait` acts as it would without
them; `start` keeps not taking the signals, as tests want Ctrl-C to end them. Tony accepted it.

## Orders that widen the windows the system leaves

main's musl job once hung on a case that called a server as soon as its socket's file was there:
the file appears when the socket is bound, a moment before it listens, and a call in that moment is
refused. `--schedules` explored the order of tasks, but that moment is inside one call of the
runtime, so no order had it. Tony asked that `--schedules` reach such windows. A listener is now
bound and then listens with a point between, and a signal the program sends itself is one too: by
the seed the window lasts, a pause of a few milliseconds, or, in an order given by its choices, the
clock moved to the next timer as one more choice, and the other tasks run first. The case as it was
fails in seven seeds of twenty, and each of those seeds fails again. Writing a whole file needs no
such point: it goes through a temporary file and a rename, so the file is never seen half written,
and a file made and then written by the program is two calls, between which an order already
changes. Programs outside `--schedules` pay a test of a flag at those points.

## A Release dump at a failed check keeps what its code still held

A dump of a Release build at a check that failed, of bounds, of an overflow or a division by zero,
showed no locals: the values were dead on the path of the panic, and the place each one had
before it did not reach that cold block. Keeping them live there, as an explicit `panic` does,
cost up to 22% more instructions in loops with checks, and Tony chose to measure a way that costs
nothing at run time. In the vendored Cranelift, a cold block that only its branch reaches gets the
places the values had at the branch, until something of the block writes over them; the call that
keeps the registers for a dump is declared to keep every register, so that the values stay where
they are across it, and saves them all; and the dump reads the frame that panicked there. Four
programs with real panics went from 1 local of 21 to 11, each the debug build's value; the rows
of bench/tondo do the same instructions. The table of where each value is grew, as text, by up to
9% of an executable, so it is now deflated, which only a dump undoes: the examples are 1% to 11%
smaller than before. Two faults came out on the way: a range that ended in a cold block covered
them all, and a logpoint read the registers of x86-64 by DWARF's numbers where the table uses the
code generator's. Tony accepted it with the compact table.

## One owner of the terminal's mode

A program that drew the screen set the terminal's mode itself with `std.os.unix`, and a `defer`
put it back; a cancellation, a Ctrl-Z or another part of `std.cli` that touched the mode, as
`secret` turning the echo off, left the shell in a mode nobody chose. Tony accepted `cli.Terminal`,
its keys and the questions over it as one design, with nothing for a program to coordinate. The
runtime keeps the mode as a stack whose bottom is what the program started with: `cli.Terminal`
pushes its mode and each question the one it needs while it asks; ending a level, by a return, a
cancellation or a panic, puts back the one below. Ctrl-Z puts back the bottom before the program
stops, and `fg` the top. A program that ends with the terminal taken gives it back before writing
its panic, which would otherwise be lost with the alternate screen.

The sizes reach `cli.redraws()` the way signals reach `process.signals`: the runtime holds the
channel and replaces a size the program has not read with the newer one, so two are one; a native
of the standard library can now give a `Receiver` of the type its caller expects for that. The
keys are read by a task of the host's runtime, not a thread of their own, because a recorded run
drives that runtime from its own thread: the keys and the sizes are in the recording, and a replay
gives them again. Keys are read only while the top level wants them, under the stack's lock, so a
question that comes after them takes what is typed after it; what was typed before it, while the
program still read keys, is the program's, as in other programs that switch from keys to lines.

## A lazy chain's elements in registers, and borrowed

A lazy chain, inlined, made `some(item)` in each adapter's `next` and took it apart in its
caller, and Cranelift keeps what lives in the frame's memory there: each element was copied whole
through the frame three or four times, five words each, retained by `get` and released at every
step, so `all.iter().filter(...).sumBy(...)` over records with a text took 380 instructions an
element, four times the eager chain.

A pass after `moves`, `split`, keeps a local for each field of a record, a tuple or an option
that a function only makes, copies and takes apart, which Cranelift keeps in registers. A local
stays whole where splitting would not pay or could not be right: lent, as a `var` argument is,
even through a `fn` value; read whole as an argument or a part of another value, which would put
it together again in memory; only read field by field, where memory costs the same; an enum with
a field that is not a word, whose every variant's fields a copy would copy; a closure's captures,
which are only read; C's layouts, a union's fields sharing their memory; a value a statement
that may panic gives, whose check follows it at once; and the program's own bindings, which a
debugger, a breakpoint's condition and a dump show whole, by name, with their secrets kept, in a
Release build too. An enum keeps its tag as a local, and zero in the fields of the variants it
does not hold, so releasing it releases each field, and a release of a field every path left
zero goes. The first version split every candidate: a giant function, as a test that runs many
benchmarks, spilled the pointer of a loop's array for the registers the captures took, 28% more
instructions in `index sum`, and Release builds' dumps and breakpoints lost the program's records,
so captures, what is only read and the program's bindings stay in memory.

`ArrayIterator.next` now reads the element by its index, a copy whose retain is a statement of its
own, and a second pass, `borrowed`, drops that retain and every release of the locals the element
reaches when its array is a local given its value once that nothing changes, lends or lets go but
where the function returns, and the element is only copied between locals and read where nothing
keeps it: an operation, a comparison, or a call, which borrows its arguments, unless it takes a
loan. An element pushed, kept in a map, given back or lent keeps its count.

Together, `iter().filter(...).sumBy(...)` over records with a text does 73% fewer instructions
and takes 68 µs where the eager chain takes 74; over records of numbers it does 16% fewer and
over numbers 38%. The closure's parameter is a binding of the program, which keeps the element
in memory: split too, the chain takes 19 µs, which needs the tools to show a record from its
fields first. Building takes 2 to 3% more instructions; `reserve`, which looked at every function
on one thread, now does so on every core.

## The program's records in registers too, shown whole from their fields

`split` left the program's own bindings whole, as a debugger, a breakpoint's condition and a dump
of a Release build read them by name: a closure's parameter is such a binding, so
`iter().filter(...).sumBy(...)` over records with a text kept each element in the frame's
memory. They are split now. The table of a Release build's dumps names each record kept as
fields, its type and its fields, `@secret` ones and those of a secret type marked, where the
binding was; a dump, a breakpoint's variables and conditions and a core show it whole from the
bindings named after its fields, `order.id`, with `<secret>` for a secret field and `<gone>` for
one the code no longer holds there. An enum of the program stays whole, as nothing shows one from
its tag. On the way, a parameter of a secret newtype that the inliner gave the caller's own local,
which has the type the newtype wraps, showed its value in a Release dump: such a parameter is no
longer named there.

Two things the dump of a whole record showed would have been lost. Cranelift discarded the labels
of a value that became an alias, as a variable's copy of another does once its block's parameter
goes, so a field copied from another local showed `<gone>`; the vendored Cranelift gives them to
the final value, and `tondo asm --all` over bench/tondo is the same, byte for byte, with and
without. And a field always given the same constant, as `total: 10.0` or the static array
`["a", "b"]`, is kept nowhere: the code makes it where it is used, or folds it away. The table now
holds such a constant, its bits or the address of its static object, which the trace table lists
for the runtime and for a core, from the variable's first line on. That holds for any variable
that only ever holds one constant, as an inlined call's argument: the manual's Release dump of
`bill.to` shows `discount` now, and `tondo dump test` writes its test from that dump.

The entry before said that splitting them would take the chain over records with a text to
19 µs: that was a prototype that split values it may not. Measured on this change, the chain
does 21.5% fewer instructions and takes 67.7 µs, against 80.0 µs on main; its closures are
called through `fn` values, which take the element whole, in memory. `filter` then `sumBy` on
the array does 6.2% fewer, and a loop over records of numbers, `points 1000`, 11.5% fewer and
15% less time: `unroll` took a loop over elements only when its first statement copied the
element whole, and now also when it reads a field of it, as it does of an element split. Every
other row of bench/tondo does the same instructions within 1.5%; `countBy`, whose code is the
same, takes 213–296 µs over eight orders of the functions, against 217–267 µs before, which is
where the code lies. Building the generated programs takes 1.9 to 2.1% more instructions, for
the locals each record now has; checking takes the same. Tony accepted the two sentences of the
toolchain's specification that say what such a dump shows.

## What std.cli draws is text

Tony accepted Spectre's drawing in std.cli on two ideas: everything that draws gives a `String`
to print, which nests with nothing to learn, a table in a panel or panels side by side; and what
moves is a live region at the bottom of the output, which comes later. The first part is
`panel`, `rule`, `beside`, `tree`, `bars`, `breakdown`, `Border`, and `table` with a title, a
border and cells of several lines. Widths count the columns a character takes, as a terminal
draws it: two for one East Asian text writes wide, from Unicode's own table, none for a mark on
the character before or a format character. A grid of fixed columns is `table(border:
Border.None)`, and a tree of the program's own labels is a value of its own type, so there is no
`grid` and no tree builder.

The parameters keep their accepted names, `width:` and, for a pane later, `size:`, which Tondo
does not let shadow a function of the module: the terminal's two are renamed `terminalWidth()`
and `terminalSize()`, which also say what they measure beside the widths of panels and tables,
and the function that puts texts side by side is `beside`, as `columns` is `table`'s parameter.
Tony accepted the three.

`chooseMany` is `choose`'s other half: on a terminal Space marks, and from a pipe it reads the
numbers on one line, `1,3`, an empty line keeping what was marked at first, so a script answers
it as it answers the other questions.

`tree` hides what is `@secret`, as dumps do, and reflection did not say what is: a `@secret`
field and a value of a secret type showed through `reflect.Value` as any other. `TypeInfo.secret()`
and `FieldInfo.secret()` now say so, from a bit of the type's capabilities and a mark the
derived description writes; `tree` and `table`, which showed a `@secret` column's values, show
`<secret>`.

## A live region at the bottom of the output

The second idea of the drawing half: what moves is a region of lines at the bottom of what the
program writes, drawn again in place, and what the program prints goes above it with nothing to
coordinate. The runtime's standard output holds it, the text of each part and the lines it drew:
a write while it is drawn takes it off, writes, and draws it again, all in one write to the
terminal, so nothing flickers. A prompt, a line the program has not ended, leaves it off the
screen until the line typed ends it, when reading the console's input brings it back; standard
error takes it off and draws it again around what it writes. Each of its lines is cut to the
terminal's width, counted as std.cli counts columns, so that a terminal made narrower does not
wrap it into lines nobody clears.

A part is a value of the runtime that ends when its last reference goes, which is `Live`'s exit
action, and the runtime writes what each part last showed as the program ends or panics, so a
program that fails mid-progress leaves no half-drawn screen. `progress` is a part, two at once
stack, and a spinner turns by itself, from a task of its own every 80 ms until it finishes, so a
program that waits shows that it is waiting; `say` changes its text and `finish(failed: true)`
ends it with `✗`. Off a terminal a part writes its last text once, as it ends, and progress
keeps its one line.

## A calendar, JSON and choices that search

The first three of the five pieces Tony added to the drawing half. `calendar` draws a month as
`cal` does, the names of the locale's days from the week's first, today and the marked dates in
color on a terminal, and the marked ones in brackets off one, so a script's output still shows
them. `json` writes a value as `json.encode` does, so an enum, a duration or a date reads as the
program sends it, and hides what is `@secret` as dumps do: reflection says where in the value a
secret is, and the encoded JSON gets `"<secret>"` there. It needs both `Reflect` and `Encode` of
its type, where the accepted signature named only `Reflect`, which cannot give the JSON
`json.encode` gives. `search: true` on `choose` and `chooseMany` keeps the options that have
what is typed in order, as fzf matches; in `chooseMany` Tab marks, as Space is typed.

A function of a standard module can share a name with a standard module, as `cli.json` with
`std.json`: a name used as `json.encode` with neither imported is the module, so `tondo fix`
imports `std.json` there, as its message already said, rather than writing `cli.json.encode`.

## A question takes the live region's place

The accepted design had a question asked while a region is live ask below it; what was built
makes the region give the question its place and come back after the answer. It works the same
for every question, the choices too, whose lists draw themselves in place; nothing moves twice on
the screen; and nothing typed has to be written again, which a secret must not be. Tony kept it,
and the specification's sentence says so now.

## Panes and FIGlet's letters

The last two of the five pieces. A `Pane` is a part of a screen with a fixed size or a ratio of
what the fixed ones leave, `Pane.rows` and `Pane.columns` nest them, and `draw(size)` gives
exactly that many rows of that many columns, so a full-screen program is `cli.Terminal(screen:
true)`, a `Live` and `live.show(screen.draw(size))` at each size `redraws()` gives, and a test
checks a screen as text. Tony took the scrolling with it: a text longer than its pane shows from
line `from` or its last lines with `follow`, a mark on the border says where, and `rooms(size)`
gives a named pane's room to page by. `figlet` has FIGlet's standard font inside, under its BSD
license, kept as FIGlet 2.2 gives it, and reads any `.flf` text, smushing letters together by the
font's rules as FIGlet does, so its output is FIGlet's.

## Calls from threads of C run on their own stacks

Change 30 of the third brief: a function that a thread of C calls, one the runtime never started,
ran as a new task on a worker, with a stack of its own, while the thread waited on a lock for it
to end. Every call took two switches between threads, and with eight threads calling at once
they took turns on the registry's locks and the count of calls in flight. Tony chose the second
of two ways: keep a task and a stack for each thread of C, which halves the cost, or run the
call on the thread's own stack, as Go does, which the target, at or under Go, needed.

The call is a task like any other, in the registry, with an id, contexts and labels of its own,
but it runs on the stack of the thread that called and stays there (`Task::native`): if it waits,
it waits on that thread, as a task with C's frames on its stack already did, and the workers it
waits for start then. Its block, its numbers and its shard of the registry are the thread's, so
calls on several threads share no line of the cache on the way in and out; the lists of each
shard are in lines of their own, since two shards' lists in one block of the allocator made
threads of different shards wait for each other once threads came and went. The handler of a
signal reads the thread's stack bounds, which the call looks up before it starts, as the
system's answer allocates. A thread that ends gives back what the runtime kept for it: its state
for stopping the world and its count of calls of C leave the lists that a dump signals and the
monitor watches, and serve the next thread, and its signal stack waits for the next thread
rather than being unmapped, which cost a new thread more than its call. A library's calls keep
the old way: a library's tasks leave the threads of the program that loaded it, so that it
unloads; so do a test's that explores orders, which one worker runs.

Against Go, measured without the processor's counters, which `tondo test --bench` keeps on
while it measures time: a call from a new thread of C 1000 times, 65 µs to Go's 61; eight such
threads at once, 178 µs to Go's 172; and a thread whose 100 calls each wait for a task they
start, 0.7 to 0.9 ms to Go's 1.05. A call back on the task's own thread does 18% fewer
instructions than before, as what a task without a parent inherits no longer asks for the
running task again. The counters cost every switch of a thread they count, so a row that wakes
threads, as the last one, measured slower with them: they count in a round of their own now
(below).

On macOS a profile does not sample the calls that threads of C make, nor does a dump ask them
where they are. The sampler there signals each thread every millisecond, and a thread of C may
get the signal just after its call, as it ends, when macOS has freed its thread-locals already:
the handler that reads them allocates inside the signal and waits forever, as `sample` showed on
an Intel Mac of CI. Linux samples them, with a timer of the process whose signal comes to a
thread that runs, where its thread-locals live as long as the thread.

## A chain's element split where a panic can unwind, once its check is gone

A test, and a program with a `recover`, as a server is, compiles each statement that may panic
with its unwinding check after it, and `split` keeps whole what such a statement gives: split, it
would be one statement a field, and a panic between them would leave the first fields copied. So
in a benchmark the element `ArrayIterator.next` reads stayed whole in the frame, retained and
released at every step, while a program without a `recover` kept it in registers: the rows did
not show what a program gets.

`split` and `borrowed` run again after `prove`: once `prove` knows the read is within the array
it is no check, and its unwinding check goes, so nothing stops the split. `prove` knows it where
the index is known not to be negative, which `ArrayIterator.next` now says of its position, never
negative as it starts at 0, and where a check of the same element passed before it, which tells
the index was below the length. `MapIterator.next` returns the source's `none` with `?`, which
leaves it under the cost inlining takes, so a chain with `map` is one loop too. In the rows,
`iter().filter(...).sumBy(...)` over records does 34% fewer instructions, `maxBy` 35% and is
under Go's time, `iter().map(...).filter(...).sum` over numbers 40% and `sortedBy` 9%; building
takes under 0.3% more.

Counting a copy between locals as free when inlining, which the copies inlining leaves are,
inlined as much, but made building the largest generated program 30% slower: not kept.

## A benchmark's counters in a round of their own

`tondo test --bench` counted the processor's events, instructions, cycles, mispredicted branches
and first-cache misses, during the samples that measure time: five counters on every thread the
program has, which the kernel saves and restores at each switch of those threads. A row that
wakes threads and puts them to sleep paid for it in its time, as Go's side, counted in runs of its
own, did not: `ffi/waits from a C thread 100` measured 1238 µs with the counters and 687 µs
without, against Go's 1050, and `http/json 64x100` 39.4 ms against 31.2. The other rows moved
within the noise. Tony chose to count apart: the samples take time alone, then as many runs as
five samples count the events, then a batch counts the allocations, and `--regression-by
instructions` judges as before. A baseline saved before measured its time with the counters on.


## One prompt for the runbooks

A person starts from a dump, a process that stopped answering or a test that fails now and then,
and the runbooks say what to do from each. MCP's prompts are the person's way to them: Claude
Code makes each prompt a command, `/mcp__tondo__<prompt>`, with its arguments after it. A prompt
per runbook would be twenty commands and more, which crowd the list a person reads; a few for the
most frequent would leave the others out. Tondo's server has one, `runbook`, whose `topic` is a
runbook's name after `runbook-` and whose `case` is what there is to start from: it gives the
runbook as a message to the agent, with the case, and without a topic the list of runbooks to
choose from. Its topics are those of the guide, so a new runbook is one more without a change to
the server, and `completion/complete` gives the topics that start with what was written.

## Another language's interpolation in a literal warns

Kotlin writes `"hi $name"`, as Groovy and shells do, and in Tondo it compiles and prints the
dollar: a port that carries a string over as it is gives wrong text without a word. Tony chose a
warning, `W1022`, for a `$name` in the text of a literal when `name` is a binding there, with the
fix that writes `{name}`. A `$` before anything else is a dollar, as in a price, a shell's `$HOME`
or a regular expression's end, so those say nothing; a deliberate one is silenced with `// tondo:
allow W1022`. The proposal also warned of a `$` right before an interpolation, Kotlin's
`"${name}"`, but in Tondo that is how a price is written, a dollar and the value, as two of the
toolchain's own test programs do: there is no telling one from the other, so it says nothing.

## The cache of builds is bounded by size too

The cache kept a program's last build and removed what no one had used in 30 days, and nothing
more: a machine that runs suites, as CI or a project's author, holds every program of every copy
of a tree for a month, and this one held 124 GB, `run/` alone 12,742 entries. A new build also
listed the whole of `run/` to find its program's older builds, which, with hundreds built at
once, saturated the disk. Each program's builds now have a directory of their own, which a new
build alone reads, and once a day the least recently used builds of `run/`, `test/` and `meta/` go
while together they hold more than a limit. Tony chose 10 GB, a great many builds of a person's
programs, with `TONDO_CACHE_LIMIT` for whoever compiles more; the fetched dependencies and the
runtime do not count, since losing them costs the network or a long build.

## A profile by instructions samples with the counter's own signal

A profile by time on a busy machine says where the program waited for the processor as much as
where it worked, and `tondo test --bench` judges a change by instructions for that reason; a
profile could not. `--instructions` samples a thread every million instructions it runs, counted
by Linux's `perf_event_open`. Rather than the counter's ring buffer of samples, which needs a
mapping per thread and a reader that unwinds what the kernel copied, each counter raises
`SIGPROF` on its own thread when it overflows (`F_SETSIG` and `F_SETOWN_EX`): the handler that
samples by time records the stack as it always has, so the frames, labels and lines are the same
code. A thread started while a profile runs is counted from the next turn of the thread that
drains the samples, within a tenth of a second. Where the system forbids counting, as a container or a high
`perf_event_paranoid` does, `tondo` says so before it builds anything, and names the profile by
time instead.

## A profile's lines say what the compiler made of them

The runbooks walked a profile's hot lines and `tondo optimizations` in turn and joined them by
line number by hand. Each line of the program a profile shows now has the remarks of
`optimizations` under it, without an option, as Tony chose. They are read again from the sources
at hand, which costs the analysis of the program each time a profile is shown, rather than kept
with the build, which would cost every build for the few that are profiled. Remarks of other
code would mislead more than none, so the executable now keeps the hash of each file even outside
a repository, whether it is a debug build and its level of processor, and a profile whose
program is gone, whose build was not optimized or whose files changed says which and gives none.
A line shows six remarks at most: a loop's line can gather a dozen, and the rest are a call of
`optimizations` away.

## What a turn of a loop runs, at the loop's line in `tondo asm`

The work on `chars()` counted what a turn of a loop runs by reading `tondo asm` and adding up
instructions by hand. `tondo asm` now says it at each innermost loop's line: the instructions
from the loop's head back to it over the blocks that are not cold, and of them the checks,
branches to a cold block, and the calls. Cold blocks are where Cranelift puts a check's panic
and an array's growing, so what is left is what a turn runs when nothing goes wrong; a loop
whose branches give paths of other lengths gives the shortest and the longest. It is said in
`asm` rather than in `optimizations` because only the machine code has the number, and
`optimizations` does not generate code. The count needs Cranelift's blocks and their edges,
which it gives when `machine_code_cfg_info` is set, only for `tondo asm`; Tondo's copy also
says where the cold blocks start, and records each block's start with the block it is, as the
original read the starts by index while it had written them in the order it emitted the blocks,
cold ones last, so that every edge after a cold block took another block's start.

## A division by a divisor above zero has no checks

A division or a remainder by a value kept a check of a zero divisor, and one of `MIN / -1`, unless
the divisor was a constant: `number % divisor` in `for divisor in 2..number`, the runbook's slow
program, ran 71 instructions every four turns, four of them those checks, and signed division.
`prove` knows the ranges of a loop's counters, so a divisor it knows above zero, of a dividend it
knows not below zero, is now an exact unsigned division, which neither check needs. That program
went from 2.72 billion instructions to 1.13 and from 417 to 254 ms; its four turns run 26
instructions. A dividend that may be negative keeps the signed division and its checks: the
MIR has no form yet for a signed division without them, and no measured case asked for one.

## A benchmark from a dump's values

A dump of a slow moment holds the values of the slow call, and `tondo dump test` already wrote a
test that calls a frame's function with them. `--bench`, as Tony chose, writes instead a test
named `bench` and the function's name, whose `testing.bench` is named after the function and
calls it with those values from a closure, and imports `std.testing` for it after the module's
documentation. It runs it once, as the test, and says whether the call fails with those values,
since a dump of a panic gives a benchmark of the failure. What a dump does not hold whole, as a
release build's values, stops it as it stops the test, rather than measuring made-up values.

## Where a build's time goes, with --timings

`TONDO_COMPILE_TIMES` printed each part of a build as it ended, for the compiler's own
benchmarks; nothing told a user which phase, file or function made a build slow. `--timings`,
on `build`, `check`, `run` and `test`, keeps the same parts, summed by name, groups them into
phases a user knows (finding the build in the cache, reading and checking, lowering, the passes,
the code generator, the link), and times each function in the code generator on the core that
compiles it, which is where a release build spends most of its time and the one part that splits
by function; the passes run over the whole program, so they are a phase alone. The files are the
sum of their functions. It goes to standard error, so that a program's or a test's output stays
as it is, and into the command's JSON with `--json`; `run` says it before the program takes the
process.

## What an executable is made of, with tondo size

A program of 37 lines builds to about 3 MB, and nothing said why. `tondo size` builds the
program aside and reads the executable: each symbol's bytes go to a part by who made it. The
compiler names every function it makes, `tondo_f<n>_<name>`, with its name cleaned, so the
code generator records, only while `size` asks, each symbol's name, file and whether it is the
program's, a dependency's or the standard library's; other symbols of the compiler are glue or
tables, by their names; the rest of the code and data is the runtime's, by Rust's demangled
paths, and what no symbol names is the runtime's too, as Rust's constants and the C library's
are, since the compiler names all it makes. Code a call inlines weighs where it was copied, as
the executable has it. A stripped build is weighed by the parts of the build with names and the
size of the one without. `--against` builds the revision's code as `optimizations` does and
gives what each part and function gained or lost.

## Warnings of performance for what the compiler cannot take away

Tony approved warnings, under `--performance`, only for costs the optimizer cannot remove by
itself, each measured over the standard library, the examples and `bench/` before it lands. Of
the four candidates, a text joined to itself in a loop turned out quadratic only with `concat`,
which interpolation already grew in place, so `concat` became an interpolation and needs no
warning. `removeAt(0)` on an array in a loop (W1024) found one place, in `std.graphql`, where it
costs what it says; `insert(0, value)`, which the standard library uses to build a few digits or
groups backwards, was left out after it found five places of a handful of elements each. A
pattern compiled where it runs each time (W1025) found none once a test's body, which runs once,
was told from a closure's. `contains` on an array in a loop found eight places in the standard
library, seven on arrays of a few elements. Shown those numbers, Tony chose the narrower form
(W1023): `contains` or `in` on an array the same loop pushes to, whose search grows with every
turn. It finds three places, of which `std.model`'s steps never taken were a real cost, now kept
with a `Set`. The warnings come from the checker, which knows types and loops, when the check
asks for them.

## `${value}` of a value that is not a number warns too

W1022 warned of `$name` and left `${expr}` alone, since `"${amount}"` is how a price is written,
and the wider form found prices in the test projects. Tony then agreed to warn of `${expr}` when
the value is not a number: a price is a number and stays silent, while `"hi ${name}"` with a text
is almost always a port from Kotlin, TypeScript or a shell, and prints `hi $Ada`. The checker
knows the value's type there, so the rule is by type, and its fix takes the `$` away; over the
cases, the examples, `bench/` and the test projects it found only the case written to show it.

## What the cache holds, with clean --list

Tony agreed that `tondo clean` could say what the cache holds without emptying it, and left
the form open. `--list` gives each part of the cache directory, the largest first, with what it
is, whether it counts toward the limit on the builds (`run`, `test` and `meta`, which the daily
bound evicts), and whether `clean` empties it without `--all`; then what the builds hold beside
the limit. It reads sizes as `clean` would free them, so the two agree.

## A test that says how much a call allocates

Tony approved the simplest form, `testing.allocations(() { receipt(lines) })`, an `Int`, over a
record with the bytes too, on the condition that a plain test's build is the optimized one, as it
is: `tondo test` builds its tests as `--bench` does, unless `--debug`. Tests of a process run at
once, so a count of the whole process would take others' allocations; each task counts its own,
in a field the allocator adds to while any `allocations` runs, under a hook of its own so that a
benchmark that ends does not stop it. The closure is made before the count starts, since making
it may allocate its captures, and what it gives is kept, as a benchmark keeps it.

## A benchmark of the call a recording ran longest

The second half of change 35: `dump test <recording> --bench --function <name>` takes the call
of that function that ran the most lines, or with `--at <probe>` the one that ran there, and
writes its benchmark as from a dump. A replay measures each call by the lines its task runs inside
it, outermost when the function calls itself, so that what other tasks ran meanwhile does not
count; lines stand for time, as a replay's clock is the recording's and not the run's. A second
replay stops where the call starts and gives its frames' values as the debugger shows them, which
are the ones a dump writes, so the test is written by the same code.

## Constants of a type

For `ffi.HResult`, the brief needed values of a type named through it, `HResult.Ok`, which a
module's constant (`ffi.HResultOk`) or a function without arguments (`HResult.ok()`) could only
imitate. Tony chose the change to the language, `const HResult.Ok: HResult = HResult(0)`, and asked
that the standard library's other types that are better with one get them. A constant of a type is
an ordinary constant, evaluated the same way, declared in the type's module as the type's methods
are, and named through the type: `Ok` alone does not name it. A type with type parameters has
none, since a constant has one type; nor does an alias, nor an intrinsic type, whose constants
the language gives. An enum's constant cannot take a variant's name, which `Color.Red` already
reads.

A type may have a function with the name of one of its constants, and a context one with the name
of a field. A call takes the function, as `P.make(1)`, and what is not called is the constant or
the field. Where a function is expected, as in `all.map(P.make)`, that function decides: `P.make` is
the method, declared or a trait's, when what the function gives first is a `P` that the method can
take as its `self`, one that only reads it taking any, and otherwise the constant or the field. A
function without `self` never is. When the call does not say yet what the function takes first, its
other arguments are read before, but not a closure whose parameters wait for their types: the name
is settled before it. If they do not say it either, it is the constant or the field, whose own type
then fixes what the function takes, for the closure too.

A method does not stand for the one of another type: `[7].map(Pair.display)` ran `display` on the
`Int` without a word, and is refused with what to write, `Display.display`, the trait's name for the
method of every type that has it. Of the programs written before, those that gave a method for one of
another type are refused, and one kind changes: a context's field that holds a function and has the
name of a trait's method, or `display`, was the method wherever a function was expected, and is the
field where that function takes another type first. A constant of a type could not hold a function
then. The others keep their meaning.

## Loops over an inclusive range are counted loops

`for n in 1..=upTo` got neither the room for what it pushes, nor four turns at a time, nor the
bounds that drop a check, which `0..limit` gets: the lowering tests `counter <= last` and leaves
after the turn of `last` from a latch before the step, so that the counter never steps past the
type's greatest value, and no pass knew that shape. Making it `counter < last + 1` would lose the
turn of `Int.max` (and of 255 for a `UInt8`, a loop people write), and a copy of the body for that
one case costs code everywhere. So the passes learn the shape instead: the loop is counted, its
latch is its own test and not a way out, a copy that unrolling makes steps without it, as its turn
is never the last, and its turns are `last - start + 1`. The room no longer needs the counter to
start at 0 either: `start..limit` takes `limit - start`, a count that wraps to a negative one, and
so to no room, only past an `Int`.

## The numbers' constants are written in PascalCase

With constants of a type, `HResult.Ok` and `Uuid.Nil`, every constant was PascalCase but the
numbers', which the language gave in lowercase: `Int.max` beside `math.Pi`. Tony chose one rule
over two: `Int.Max`, `Float.Pi`, `Float.NaN`, `T.Max` of a `T: Integer`. The old names are an
error that says the new one, with the fix that writes it, so a program or an agent that learned
them is told at once. `Byte` gets them too, as `UInt8` has them.

## Interfaces of C as traits, and their objects as derived code

Tony chose an annotation on a trait, `@ffi.Interface`, over new declarations, so that an
interface of C is a trait like any: a bound, a default method, one interface requiring another.
Its identity is the annotation's `id`, read as a GUID when the program builds and required of an
interface that reaches `ffi.Unknown`, where `queryInterface` asks for it. The object that calls
an object C made, `NameObject`, is written as Tondo source after the standard modules are
added, as a plugin's contract is: a base interface of another module, as `ffi.Unknown`, has its
methods written with the names the interface's file gives that module. Each method reads the
table from the object's first word and calls its entry through `toFunction`, so the call is an
ordinary call of C; `T ! ffi.HResult` passes a last pointer for `T`, as COM's results do.
`HResult` is a newtype over `Int32` with constants of its type, since its values are open and
an enum is closed. A Tondo type that implements interfaces gets, in derived source too, a table
for each interface of its that no other of its requires, as C++ lays out a class with several
bases: `ffi.object(value)` makes a block of a word for each table and a pointer to what it
holds, the value and an atomic count, and each entry finds the block from the word it is given,
by its place among the tables. The count is a `sync.Atomic` beside the value, since COM calls an
object from any thread; `queryInterface` answers by each interface's `Id`. A value's own
`ffi.Unknown`, which no C calls, does nothing.

## Allocations that judge a regression

`--max-regression` judged a benchmark's allocations by the percentage alone, and a row that
allocates a few times in a thousand runs, as threads of C that start, moved by 10% against
itself from run to run (0.010 to 0.011), failing a comparison of the compiler's speed on code
that did not change. Tony chose that a count fails only when it also grows by one allocation in
a hundred runs, and bytes by eight a run; a real regression smaller than that goes unflagged.
The line of each benchmark shows its allocations and bytes of before whenever they changed,
with the decimals that tell them apart, whether or not they fail the run.

## `tondo bind` finds interfaces of C by their shape

The brief proposed a flag, `--interfaces`, to have `tondo bind` write traits for the interfaces
of a header. A struct whose one field is `lpVtbl`, a pointer to a struct of pointers to
functions that each take the object first, is not mistaken for anything else, so Tony chose
that `bind` writes the trait by itself. An interface needs its IID when it reaches
`ffi.Unknown`, and a header of MIDL read as C keeps it out of the C declarations: it is in the
branch of C++, `MIDL_INTERFACE("...")`, or in `DEFINE_GUID`, often in a file of its own. `bind`
reads the ids from the text of the headers it reads, and `--id Name=<GUID>` gives one it does
not find; an interface without one is left out of the module with what to do, `--id` first.
What an interface extends is the interface of the module whose methods begin its own, the
longest, since the table of C repeats them; `QueryInterface`, `AddRef` and `Release` are
`ffi.Unknown`.

## A logpoint takes what its line did not know from the next site

In a Release build a line's latent site can come before the code that gives its bindings
values, which the optimizer places at their first use, and a logpoint read those bindings as
`?`, the most common thing a logpoint is asked for: a variable on the line after it changed.
The site cannot move without changing Release code, which Tony's rule keeps as it is. Tony chose
that a logpoint with no condition, dump or stop also arms the next site of the block that has
code between, and takes there, for the same task in the same frame, the bindings its own site
did not know, unless that code gives them values: the value the binding had at the line asked
for. The value says where it came from, and the output for people says `(as line N leaves
it)`; a task that leaves the block another way sends the hit as it was, after at most two
seconds.

## The traits `tondo bind` writes give `E_NOTIMPL` by default

A trait `bind` wrote had no method bodies, so a Tondo type that implements one, as a profiler of
.NET implements `ICorProfilerCallback2`, had to write each of its eighty methods to use three.
Tony chose that each method that gives `ffi.HResult` has a body giving
`ffi.HResult.NotImplemented`, COM's own answer for a method an object does not implement; calling
an object C made does not change, as it goes through its table. Not `ffi.HResult.Ok`, which a
profiler often returns for an event it ignores: on an interface that is a service, its caller
would take it for success with its out parameters unwritten, and `E_NOTIMPL` is never mistaken
for success. A method that gives anything else has no body, as no value is right for all.


## A profiler of .NET proves the interfaces of C

The interfaces of C are proved where they are used: `tests/dotnet` holds a profiler of .NET in
Tondo, and `cargo test -p tondo --test dotnet` binds .NET's own `corprof.h`, builds the profiler
as a library and runs a console program of .NET under it. Tony chose to keep a copy of
`corprof.h` in the repository, with its MIT notice and the commit of dotnet/runtime it came
from, so that the test does not depend on the network or on a version of .NET that changes it.
The headers of Windows it includes are stand-ins written for the test with what it takes of
them, as the PAL that gives them on Linux is part of .NET's build. The test runs on Linux where
`dotnet` and its SDK are installed, as on CI's runners, and says it was skipped elsewhere.

## `fs.watch` compares a racy stamp by content

A rewrite in place of the same size within one tick of the file system's clock leaves a
file's stamp as it was, and a watch that decides by stamps misses it: with a `settle` shorter
than the tick, or as the first write after the watch starts. On Linux inotify says the file
was written, and that decides. Where the system does not say it, as kqueue on macOS, Tony chose
what git does for the same problem: a stamp read within two seconds of the file's last change,
the tick of the coarsest clock a watch meets (FAT's), is racy, and the watch keeps a hash of the
file's content beside it; while that stamp stays the same, the content decides. A file past a
mebibyte is not read, and while its racy stamp stays the same it counts as modified when its
directory changes. A floor under `settle` would have covered the clocks finer than it and not
the coarser ones, as HFS+ in whole seconds, and changed what `settle` means.

## Regions are measured before they are built

Memory a frame takes by moving a pointer and gives back whole when it ends would spare the
counts and the frees of what a function makes and lets go. Before building it, Tony chose to know
how much it would reach: `tondo optimizations --kind region` says, for each place that
allocates, whether what it makes would go in the region of the function that makes it, in that
of its caller, or stays on the heap and why, and nothing is built from it. The verdict errs
toward the heap: a value is in a region only when everything that could keep it past the call is
seen. A call of the runtime borrows what it is given unless its name says it puts it somewhere,
as inserting, sending or setting do; C and calls through a function value may keep anything; and
the result of a function called through a value, or of one with no call left in the program's
code, as one inlined everywhere, may be kept by callers the analysis does not see. The verdict
of a function that returns what it makes belongs to its calls, not to it: when some let the
result go and others keep it, a copy of the function for the first would build in their region,
as copies are made for closures, so that one caller that keeps a builder's result does not keep
on the heap what every other one makes and lets go. The kind is
told only when asked for, as the analysis costs a build time and speaks of what does not exist
yet; `TONDO_REGIONS=<file>` in the environment of a build writes every verdict, the standard
library's too, so that they can be joined to a memory profile to count allocations rather than
places.

## A loop reads a length it cannot change once, before it

A loop over a text's characters or an array's elements tests its position against the length
each turn, and Cranelift reloads it from memory each turn whenever the loop calls the runtime,
as for a character outside ASCII, since memory may change there. The `hoist` pass reads it once,
in the block before the loop, when nothing in the loop can change the value: no statement of
the loop writes, releases, lends or clears its local, no call takes it as a `var` parameter, and
no call of the runtime, of C or through a value is given it when it is an array, which such a
call may change in place. A text the runtime is given it only reads. Only a text's length in
bytes and an array's are moved: both are a load from a value the loop reads and does not write,
so it is whole when the loop starts, and reading it there costs one load even when the loop ends
before reading it. A text's length in characters, or a map's, is a call, and stays where it is.
`tondo optimizations` tells each length a loop of the program's code reads, `hoisted` or
`reloaded` with why.

## Regions take what a function makes and lets go

The measurement before building them found what programs make and let go mostly within reach of
regions, and Tony chose to build them as one unit: the region of the function that makes a value
and the region its caller gives. A release build puts in a region an array, a box or an array
that grows by `push` that nothing keeps past the call: in the function's own, or in that of a
turn of the innermost loop whose turn the value does not outlive, which the loop empties at each
turn, since a function's region in a loop would gather every turn's values until the function
returns; an array that grows across the turns goes in the function's, as its old room adds up to
no more than what it ends with, and so does a value that only arrays the loop pushes to keep past
the turn, as it lives as long as they do and leaves nothing to throw away. A function that returns what it makes, fresh, has a copy that
takes its caller's region, which the calls that let the result go call, giving theirs, as copies
are made for closures; a function and its clone for wider vectors are copied together, so that
the copy has its version for `x86-64-v3` too. A value in a region holds only values of a region
or values that count nothing, as nothing lets go of what it holds when the region goes.

A region is three words in the frame: it takes chunks of 32 KiB from a pool the threads share,
since a task moves between threads, and gives them back whole when its function returns or
unwinds. A value in it carries a bit in its count, which goes on counting below it, so that a
change still knows when it holds the only reference, and its last release does nothing; a dump,
the debugger, the cycle collector and a replay read it as any other value. Debug and live builds
have no regions: they run none of the passes of a release build, and a reload moves values a
region would hold. A value in a region is no allocation for the counters, the memory profiles or
a benchmark's allocations; the chunks are.

`tondo optimizations` says where each place's values go by default, as it says what the frame
and the heap take, and why the others stay on the heap, kinds no region takes yet among them:
maps, texts and slices are the next ones. The analysis reads each function once and spreads over
the cores, about 35 ms of a build of examples/warehouse, and a release build with regions runs
4.3 % more instructions than one without, the copies' code included. A tree built and walked to
depth 8 went from 1.04 ms to 699 µs and from 21,845 allocations to none; a parser of 2,000 terms
makes 2,000 fewer; parsing JSON and YAML, which make maps and texts and keep what they parse, did
not change.

## What regions make is counted apart from the heap

Once regions were built, a program that made 21,845 arrays a run showed none: a benchmark's
counts, `testing.allocations`, the memory profiles, the counters and the dumps all came from the
heap's allocator, which a value in a region never reaches. Tony asked that what a program makes
be seen wherever it goes, as an algorithm is made better by seeing where it makes its values,
and that the two be told apart. A benchmark's row says `0 allocs/op +21845 in regions`, and the
bytes alike; a memory profile has `region_objects` and `region_space`; the counters have
`memory.regions`, `memory.regions_kept` and `memory.region_allocations`; and a dump says what
regions hold, by site. A dump's summary and the trend over many give the level of the regions
beside the heap's, as a cache that `main` fills can lie in its region and leave `held` flat. `testing.allocations` counts both, as what it guards is how much a
function allocates, which does not change when the optimizer moves a value from the heap to a
region; `testing.heapAllocations` counts the heap alone, the row's `allocs/op`. The table against
Go keeps its column of the heap, which compares with Go's, and Tondo's figure in regions beside
it: what goes in the region a caller gives leaves its function, and Go would count it.

Counting costs nothing when nobody counts. A region made while a benchmark,
`testing.allocations`, a profile or the tools count keeps its end at its pointer, so that each
value takes the slow path, which counts it; a loop's region follows from its next turn, and a
benchmark runs its body once, counting and not counted, before the batch it counts. The fast
path is the same instructions as before. Chunks come from the allocator beneath the hooks, so
that a region's first chunk is no allocation of the program's, and a thread keeps eight of them
for its next regions, with what the runtime keeps for it, so that a function that enters and
leaves a region at each call takes no lock: such a function went from 6 to 12 % slower than the
heap to 6.5 % faster.

## A region that ends can be made unreadable

The first wrong result regions gave was a value written through a loan in a loop, which went in
the turn's region though what the loan lent outlived the turn: each turn's array took the same
room, and every row read the last one, `[3, 30] [3, 30] [3, 30]`, which looks like data. The cases
and the examples passed with it. A value in a region that ends too soon does not fail; it reads
what the next region writes there, often a value of the same shape.

`TONDO_CHECK_LIFETIMES=1` in a program's environment makes such a value fail where it is read. The
runtime sets apart, as the program starts, an area of address space that costs no memory until a
chunk is in it; regions take their chunks from it one after another, never the same addresses
twice, and a chunk that goes is made unreadable and its memory given back to the system, as is
every chunk of a loop's region at the end of each turn, which otherwise keeps one for the next.
A read of a value that outlived its region then faults, and the report of the fault says that the
address is in a region that ended, which is the compiler's fault, with the line that read it.

A pattern written over a region that ends was the other way, and is weaker: what it reads may
pass for data, and a count of the pattern may be one that a release passes over. A verifier of
the pass's result would have to know what outlives a scope through an analysis of aliases of its
own, which shares the pass's blind spots or doubles it; the memory's own check depends on
neither. The cases run with it but in the static mode, which keeps the runtime's usual way, and
so do the examples' tests and the tests of `bench/tondo`. Nothing of it runs unless the variable
is set: a chunk that goes, and a loop's region at each turn, read one word more, beside the
thread's list a chunk goes to and the hooks a turn already reads.

## A release build can leave regions out

After two wrong results regions gave in one day, Tony chose that a user who meets one can go on
working while it is mended, and compare a program with and without them: `--no-lifetimes` on the
commands that take `--no-logpoints`, `run`, `build`, `test`, `asm` and `size`, and `lifetimes = false`
in the `[build]` of the root `tondo.toml`, with the MCP tools' `no_lifetimes` and the editor's
`tondo.build.flags`. Such a build runs every pass but the regions', puts on the heap what the
program makes and lets go, and is a build of its own in the cache, as one without logpoint sites
is. `tondo optimizations` does not take it: what it shows is what regions would do.

## What regions do not know of stays on the heap

The two wrong results regions gave came from the analysis taking a value not to be kept where it
had no rule: a store through a loan, a result whose type does not say what it holds. Tony asked
that a rule that is missing cost speed, not a wrong result. Every operation and statement of the
MIR now has its rule in the analysis, written out, so that a new one does not compile until it
has its own: what follows a value by its type, what keeps it, and what passes nothing on. A
write through a raw pointer keeps it, as nothing follows that memory; a C array is a copy of the
elements and keeps nothing.

The calls of the runtime were judged by their names, `insert`, `push`, `send` and the like. A
native, written in Rust, can be given a value a region makes only in a parameter of such a kind,
an array or a reflect box: of the 578 natives, 70 have one, and their code was read, each copying
what it keeps or reading it only during the call. They are listed, and a test holds every native
that takes such a kind to a word, so that a new one is read before regions trust it; the other
calls of the runtime are told one by one, and those that keep what they are given by what they
are, a detached task, a context, a panic, keep it. Nothing of bench/tondo or the examples left a
region; three natives the names took to keep, `memory.store`, `labelsPush` and the sends, now
let what they are given stay in one.

## The ways out of a region are a matrix of cases

Tony chose to find the next wrong result regions could give by enumeration rather than by chance:
the ways a value can leave the scope whose region made it are closed lists of the compiler, each
statement and operation of the MIR and each native that can be given a value a region makes, and
each has its cases in tests/cases/run/regions, with the region of a turn, of a function and of a
caller and the kinds of value a region makes, run in release with the memory of each region that
ends made unreadable and in debug; or `-` and why it can take no such value. `matrix.txt` there
says which, and a test holds it to `mir.rs` and to the natives `regions.rs` reads, so that a new
statement, operation or native fails until its cases are written. Writing it found a slice
assignment whose target the analysis did not follow. A native that only reads what it is given
gives a value the runtime made, which holds none of it: what it gives no longer keeps its
arguments on the heap.

## A variable a move empties keeps nothing past the turn

A value a turn makes outlives the turn when a variable live at the loop's head or where it is left
may hold it; the analysis took every variable that ever held it as holding it everywhere, so that
`children.push(build(depth - 1, fan))`, whose array the node then takes and the next turn starts
again, looked kept by `children` from turn to turn, and a tree built that way stayed on the heap.
It now follows each place's value through the statements from where it is made: a variable a move
empties, or that a whole value holding none of it writes over, holds it no more there, and what is
written through a loan holds it in what the loan lends too. Only what holds the value where the
loop turns or is left keeps it past the turn. The loops are now each its own: a loop inside another
was taken as the same blocks as the outer one, and one whose value only an outer array grows went
by the outer loop's rule. The tree of the manual's page goes in `main`'s region, as its builder's
inlined copy now lets its array go at the end of each call: 26.2 million instructions to 20.5.
A loop inside a benchmark's whose arrays went in the region of the outer turn, by the old reading
of nested loops, now has them in its own turn's, as the rule says, with memory bounded by a chunk:
one that makes two small arrays a turn runs 8.5 % more instructions, the reset of its region every
four turns, which an inline reset of a region of one chunk would take back.

## A region takes the texts interpolation makes

The second of the four steps after regions: a text that an interpolation makes and nothing keeps
past its scope goes in a region, as an array does, built there by the builder that the frame's
room already had a form of; `x = "{x}..."`, which grows `x`'s own text in place when nothing else
holds it, stays on the heap. A text in a region is a region's for life, whatever its length: a
long one keeps the positions of its characters by its address, as one on the heap does, so a
text a region makes forgets those its address had, and a chunk that goes back to the allocator
forgets those within it. Texts brought to light two ways out the analysis missed: an
interpolation of one text is that text, which it took for a copy; and a part of a call's result
kept through an operation, which held for arrays too and was mended on its own.

A native of the runtime that takes a text is in one of three lists, by Tony's choice: one that
reads it, one that may keep it, or not read yet, which counts as keeping it, and a test fails for
a native in none. The 170 that take one start not read yet and leave as each is read, with its
case, in order of use; a text given to one of them stays on the heap, and `tondo optimizations`
names the native. Texts in regions are done when that list is empty.

## What a region takes is not told as made on the heap

The frame's pass tells of each place that its frame does not take that it is made on the heap,
with why, and the regions, which come after, tell where it goes: a text a region took said both
"is made on the heap: it is copied" and "goes in a region of `main`", and `--kind heap`, which
gives what allocates, listed it. Where a region takes a place in every copy of it, the frame's
line now says "is not made in the frame" with the same why, of the kind `frame`; a place one
copy of which stays on the heap keeps its line of the heap.


## The frame reads the lists the regions read

A text only read by `contains`, `startsWith` or a native that counts in it was taken by the
frame's pass as given to what may keep it, and went in a region where the frame, cheaper, could
hold it. The operations of texts that answer with a scalar, and the natives whose code was read to
keep none of the texts they are given (`READING_TEXTS`) and that answer with one, are borrows for
the frame now, as printing is; one that gives a text may give back the one it was given, and
stays as it was.

## What only a way out of the loop keeps goes in the turn's region

A value a turn makes stayed on the heap when a variable held it where the loop is left, by any way
out: the body of a loop that ends its steps with `?`, as reading lines, parsing or handling
requests do, released its texts on the `?`'s way out, below the loop, and so kept every text of
its turns on the heap, where the same body in a function of its own put them in that function's
region. A turn's region is emptied only as the turn goes back to the loop's head, and left as the
function returns, after its locals went: what a turn makes and only a way out that never comes
back to the loop holds, as a `?`'s, a `return`'s or a `break` of a loop that no outer loop runs
again, lives in memory the region still has. The analysis now counts only the ways out from which
the loop's head can be reached again, as an outer loop's next turn; those keep a value on the heap
as before. Tony chose this, the compiler doing the work by itself, over naming the `?` in the
remark and leaving the code to the user.

Its cost: after such a way out, what the last turn made is held until the function returns, at
most what one turn makes, and felt only in a function that goes on long after its loop. Measured
by instructions against the compiler before it, every benchmark the same or fewer: users 1000
40.8 % fewer, inserting 1000 strings 19.6 %, interpolating 19.0 %, points 1.1 %, and the
network's JSON row puts in regions 6400 allocations an operation that were on the heap.

## Of the library's copied code, the view tells what reaches the program

`tondo optimizations` tells of the standard library's code and a dependency's, where it is copied
into the program, at the program's call that brings it. Once texts the runtime makes went in
regions, it told there too where a region puts each of them, and a program that writes a number
read two lines on texts the formatting makes on its way, which its author cannot change. Tony chose
that the view tells by default where a region puts what reaches the program's own code, as the
text of `line.trim()` or the array of `row.split(",")`, and keeps for `--kind region` what the
library makes and lets go of inside the call. A place reaches the program when a statement of the
program's code holds or reads it, or its function returns it; what the inliner moves between its
copies is no one's code. Each region line names the program's call of the copy it is of, as a
remark's code that keeps a value does: the library's code copied twice into one function had both
lines told at both calls.

## What the runtime makes goes in the region it is given

The texts and arrays that the runtime's operations make, `split`, `replace`, `toUpper`, the text
of a number, `fs.readText`, a request's headers, a decoded document's fields, `concat`, a slice,
`repeat`, `sorted`, `withCapacity`, are made in the region the analysis chose for them, which the
compiler passes after their arguments, or on the heap when it passes none: a native or an
operation says so by being in one list, `MAKING_IN_REGION`, `StdFn::makes_in_region` or
`ArrayOp::makes_in_region`, and the signature it is declared with lists the region, which a test
holds to the runtime's definition. Tony chose the texts first, then the arrays before the bounded
arrays of the frame. What such an operation gives holds none of what it is given, so the analysis
follows it as a new value; an array it makes holds the elements of those it is given, so one
whose elements count stays on the heap unless a region made them too, by the rule that holds for
a literal. A text or an array the runtime makes and keeps for good, as the versions of HTTP, or an
empty array of the program's data, is no place of a region at all. An operation that runs on a
thread of the pool while its task waits, as a socket's read, makes its value in that task's
region, which the task touches meanwhile no more than its frame.

A text read with `?` in a function that returns `T ! E` stayed on the heap, as the analysis took
the error the `?` returns for the whole result: it now tells the variants of a union apart, so the
error of an operation of the library takes none of its success, and an error made of the text,
or of a part of it, still takes that out. The result of a function of the program passed on by a
`?` stays on the heap, as that function may make its error in the region of its result, and the
remark says so.

## A text that grows in place grows in its region

`x = "{x}..."` grew `x`'s own text on the heap when nothing else held it,
and a region took none: the most frequent refusal of the analysis, at
17482 places of 597 programs, most of them the library's own, building a
text a piece at a time. Such a text now grows in the region the
analysis chose for it: in its own room while it is that region's and
nothing else holds it, its room doubling as it grows, and copied into
the region when something does; the rooms it leaves are the region's
until it ends. Past a mebibyte the text is alone in a chunk of its own,
which grows as a block on the heap does, moving if it must: a long text
holds what the heap would, and at most about two mebibytes more of the
rooms it left before. It stays its region's for life, as what a region
takes must: an array of the region that holds it lets go of nothing,
and a text that had moved to the heap would leak there, as the first
texts in regions did.

A text grown across the turns of a loop, the commonest shape, outlives
each turn, and goes in the function's region as an array that grows
does: its rooms double, so those it leaves add up to no more than it
ends with. It does while the loop writes it whole only by appending to
it, and while nothing holds it as it grows but its own local and arrays
the loop only pushes to, which keep the copy it then makes as they would
on the heap. A value of the turn that held it would have it copied at
every turn, which the heap frees and a region would keep: such a text
stays on the heap.

## A text an append may grow takes the heap's room in a region

`testing.allocations` counts the heap's allocations and the regions'
together so that the count does not move when the compiler puts a value
elsewhere, and a text grown in place broke it: on the heap a text that
an append grows takes all the room its block holds, mimalloc's size
class, while a region gave it the room it asked for, and it grew one
step more. Giving every text of a region the heap's room kept the count
but cost a lookup for each text a region makes, up to 4% more
instructions where a program makes many small texts that nothing grows.

Only a text an append may later grow in place can count otherwise, as
its room decides how often it grows; one built once and read is one
allocation whatever its room. The analysis marks the places whose text
reaches the start of an `x = "{x}..."`: in the function that makes it,
in a function it is given to, or in a caller that appends to what the
function returns, following what holds the text at any time and its
parts, so that where it cannot tell the text has the room. The code says
so in a word of the region while such a place makes its text, at no cost
to any other, and the runtime gives the text the room the heap's block
would hold, as many bytes as it would be given, which mimalloc keeps
while it shrinks by less than half; a text an append makes, copying or
growing one, has it always. Every other text has the room it asks for,
as before. An append takes a text of another region in place too, as the
heap takes the text it is given: the analysis has the region of what it
takes live as long as what it makes. `tondo optimizations` says ", with
room an append grows into" of a place given the room.

## An array of texts and its texts are one allocation, on the heap and in a region

`split` made the array of its pieces and the pieces in one block on the
heap, one allocation, and in a region in two, one for the array and one
for the room of the pieces; the arrays of texts other operations give,
as lines or the names of a directory, took an allocation for each text
and one for the array on the heap, and two in a region. A test that
counts allocations moved when the analysis put one of them elsewhere.
Each makes the array and its texts in one allocation now, a block on the
heap as `split` did, or one room of the region: fewer allocations on the
heap, and the same count on both. A text of such a block keeps the
block while something holds it, as `split`'s pieces did.

## Maps and sets grow in their region

A map or a set was made on the heap wherever it was used, the third most
frequent refusal of regions, 1336 places of 597 programs. `[:]` makes no
map, as it is the runtime's empty one: the first insertion does, so the
places a region takes are the insertions, as an array's pushes are, and
a literal is an empty map and one insertion for each entry. A map a
region makes keeps its entries, hashes and table in the region too, each
grown as a vector is, its rooms doubling, so that those it leaves add up
to no more than it ends with; the heap's maps grow as they did, by the
same steps, and allocate as often.

A change that does not grow a map changes it where it is, in a region or
on the heap: a removal keeps the table of a map of a region, which has
room for fewer, as no region is given for it. The value of an entry
changed in place, as the guide's `m[k, default: 0] += 1` does, is a
place a region takes, as an insertion is: the map, made unique first
when it is shared, in the region of its place, and the value written
held to what the region made or counts nothing, as an element pushed is.
A removal is taken too, as a change in place: the map, unique first, in
the region of its place. `clear` may copy a shared map onto the heap and
is not taken yet: its map stays on the heap, and the remark names the
change, "a region changes a map only by its insertions, its removals and
the values of its entries yet", as it names an array's other changes. An
insertion that grows a map moves it, when it is not where the
insertion's place goes, as an array's push does: a map of a region that
a place on the heap grows goes to the heap, and one of the heap that a
place of a region grows goes to the region. What it holds follows the
rule of an array's elements: only values of the region, or that count
nothing.

A map does not keep across the turns of a loop the values each turn
makes, as an array the loop only pushes to does: an insertion may
replace one, and the region would keep each value replaced, at every
turn.

## An array written by index stays in its region

`a[i] = x` was taken for a change that may copy its array onto the heap,
as a write of a shared array copies it, so that an array that grew by
`push` and was written by index stayed there, and a literal of constants
written, the program's data, was copied onto the heap at its first
write. A write of an element is a place a region takes now, as a push
is: the array, made unique first when it is shared or the program's
data, in the region of its place, and the value written held to what the
region made or counts nothing. The code that writes an element of an
array of a region compares its count with that of a region's last
reference, as a push does, and no longer calls the runtime at each
write to learn the array is its own. `pop` is taken too, as a write is,
and a slice written back, as `values[2:5] = x` writes and `sort()` and
`reverse()` write their array whole. `insert(at:)`, `removeAt`, `clear`
and a call's loan are not taken yet, and the remark names the change.

For `sort()` to keep its array in its region, the analysis tells a
function that may give back what it was given, and keep it no other
way, from one that keeps it: the library's merge sort gives back the
array it was given when it has fewer than two elements. Such a call
keeps none of its arguments, and what holds its result holds them
instead, in the caller and in the summaries of the functions that call
it. A call that might return its argument was taken before for one that
keeps it, and the array sorted, the operands of a `concat` sorted after,
and a text a library function formats and gives back stayed on the heap
for it.

## A closure a value holds goes in its region

A closure the frame cannot keep, because a value holds it, as the
adapters of a lazy chain hold theirs (`amounts.iter().map(f).filter(g)`)
or a record holds its handlers, was made on the heap even in a function
it never leaves: such a chain allocated a block for each closure at each
call. It is a place a region takes now, as a box is: its value goes
where its holder's place goes, made in the region with the count of a
region's last reference, so that its last release lets go of nothing.
What it captures must count nothing, as numbers do: a closure that
captures a text or an array keeps that value on the heap ("a closure
captures it"), as the code it runs later may keep it, and stays there
with it, since its region would otherwise hold what it did not make.

## The objects of the runtime a function lets go of go in its region

A file a function opens, a reader over a text, a buffer, a regex it
compiles: each was made on the heap even in a function that let go of
it. Such an object goes in the region of its place now, where only
locals hold it. Its last reference drops its value as the heap's does,
closing a file, and leaves its memory to the region, whose end drops
nothing; so a file a block writes is closed when the block lets it go,
as on the heap, and can be read back by its path after the block.

No value of a region holds an object: an array, a record, a map or a
closure of a region is let go of all at once and would never drop it,
so one that would stays on the heap, "it holds an object of the
runtime, which a region's value would never let go of". And the
runtime must keep no reference of its own past a call: an object given
to an operation of the runtime is taken to be kept, and stays on the
heap, unless the operation's code was read for it, as those of a
stream, a file and a regex were. The list of what only copies what it
is given was true of texts, not of objects: `console.setInput` keeps
the stream it is given. What an operation gives, when it is an object,
may hold any object it was given, as a buffer's writer holds the
buffer.

An object allocates as often in a region as on the heap: its header and
its value are one allocation on both sides, and what it holds inside, a
stream's buffers, a regex's automata, stays the runtime's. JSON readers
and writers stay on the heap: the runtime gives spares it keeps, which
cost the heap no allocation and would cost a region one. The objects of
the other natives wait for their code to be read for it, and a test
holds every native that gives one to a side.

The documents and writers of YAML, TOML, protobuf, MessagePack and CBOR,
images, hashers and what unpacks an archive or a compressed text came
next: each of their constructors makes its object in the region it is
given. Their methods are in the list of those that only use an object
during the call, each with a case that runs it with an object a region
made: the writers' in each `encode`, the parsers' in each `decode`, whose
parser goes in the region of `decode` now. An image's operations run on the
runtime's threads, which the call waits for, so a count of what they
allocate moves with the machine's load: images, like files, are left
out of the test that holds objects to the heap's counts.

## Deques grow in their region

A deque, which grows at both ends, stayed on the heap in every function,
"regions do not take deques yet". Its storage is an array's, the same
header and the same growth into room of its own, so it is a place a
region takes as an array is: grown by `push` or `pushFront`, emptied by
`pop` or `popFront` and written by index, made unique first when it is
shared, in the region of its place. `clear()` is not taken yet, and the
remark names it, as an array's other changes. A value a loop's turn
makes and pushes into a deque that the loop only grows goes in the
region of the function, as one pushed into an array does. The empty
deque `Deque[T]()` is the program's data, which counts nothing, as the
empty array and the empty map are.


## Slices copy their part in their region

A slice, `a[i:j]` of an array or of a text and the text `slice(start,
end)` gives, stayed on the heap in every function, "regions do not take
slices yet", and the text of `slice(start, end)` went there without a
remark, as did the parts `splitOnce`, `removePrefix` and `removeSuffix`
cut with it. A slice is a copy of its part, a new array or a new text, so
the runtime makes it in the region of its place as it makes the arrays of
`concat` and `sorted`. The copy of an array holds the array's elements:
when they count references, its region must have made them, or the slice
stays on the heap, "it holds a value that its region did not make", as
the region lets go of the slice whole and would never let go of them. A
text's copy holds nothing of its text.

## A text a function returns is copied out of its region

A function that returned one of the pieces of a `split` it made, as the
word a count of words finds most often, kept the whole block of pieces
on the heap, "returns it with what it was given", and with it the map
that counted them, which held its pieces: the return of one small text
cost the collection its region. Tony chose that such a function copies
the text out at its return instead. When the function's result is a
text, what it returns is not only what it made, and the return is all
that keeps a collection it made, an array, a map, a set or a deque, from
its region, each return copies its text, in the region its caller gives
or on the heap, and lets go of the one it copied: the collection, and
what holds its parts, stay in the function's region, and the remark at
the return says "is copied out at its return". A literal returned is
not copied, nor is anything in a function whose every call was inlined,
where the caller's own region decides. The copy costs one allocation a
return that the heap did not make: `testing.allocations` counts one more
with regions than without them, the one place where the two differ, which
the testing specification says. Only a text is copied out: a part that
is not one, as an array or a record read out of a collection and
returned, still takes the collection to the heap, a known limit.

## A call that stays a call sums what the function it calls makes

The view told the program's places and what the library's code makes
where it is copied into them, and nothing of a call that stays a call: a
program whose time went into `json.decode` learned nothing of what it
allocates. Tony chose that the line the view already writes of such a
call, "stays a call of `json.whole[Config]`: its body costs 78, more than
the 30 inlining takes", ends with a sum rather than a line of its own, so
that the view keeps its length: how many places in the function called,
and in those it calls, each function once and each place once across the
copies of an unrolled loop, make values on the heap, in regions of its
own and in the region its caller gives. They are places in the code, not
allocations of a run, and the line says "places" so that it is not read
as a profile; a native's own allocations are not code the view reads,
and a call through a function value names no function. `--json` carries
the three numbers, and `--into <function>` opens the function called, its
own places told as the program's are.

## One variable checks the lives the compiler gives values, one switch turns them off

`TONDO_CHECK_REGIONS` was named for the one check it turned on, that of
a region's memory once the region ends, and `--no-regions` for the one
way out it gave. A part of a text that its frame reads where its source
keeps it, a loan (7.18), is the next way a release build can read a value
past the life the compiler gave it. Its check is to be turned on by the
same variable and it is to be turned off by the same switch: a program
that gives another result in a release build then has one thing to set
to find why, whichever of the two it was, and the report says which, and
one to build without both meanwhile. Under that switch a part costs its
copy again, so a program counts alike with and without it except for the
parts a loan saves, which only the builds that ask for the way out see.
Tony chose the names, `TONDO_CHECK_LIFETIMES`, `--no-lifetimes` and
`[build] lifetimes = false`, and to rename outright, as Tondo has no
users yet: the old names are not kept. Until loans land the switch turns
off regions alone.

## A profile of the tasks with no duration is taken at once

`tondo profile --tasks` saw the tasks when `--duration` ended, and with
none it waited for the program to end, when it has no tasks, and a server
never does. Tony chose that a program that runs is seen at once, and that
one the command starts asks for `--duration`, with what to write: as it
starts it has only `main`, so a picture of that instant would show nothing
of its tasks.

## A text of up to seven bytes is its word

Most texts a program makes are short, as a split's pieces, a map's keys
or an integer's digits, and each took a block of at least 32 bytes and a
count. A text of one to seven bytes is now its word, with no block: the
sign marks it, as no address of user space has it, bits 56 to 62 hold its
length and the low bytes its bytes, the first lowest. Retain and release
test the sign where they tested null, with one comparison, and a short
text counts nothing and is never freed. Tony chose the sign over a low
bit (thirteen rows over 2% in its door, as every count tested it), over a
mark in the count or the room, and the four rows the sign leaves over 2%
land with their reason.

The door measured a short path that trapped, and Cranelift merges traps
of the same condition: it said 2.5% where the first build cost up to 55%,
as a short path that goes on merges nothing. What won it back: a short
text made without a call of memcpy, inline where it is asked for; the
builder starting in its word and appending a short text with one store;
equality, order and hashes testing both forms at once; and a loop that
reads a text in place putting it in place once before it
(`StrOp::InPlace`), a short one in a header the frame keeps, so that the
loop does not test each turn, which needed the hoist pass to take a
loop's blocks as its natural loop rather than every block of the loops
around it. Four rows stay over 2% by the test at a read outside a loop:
contains 1000 +3.1%, builder 100 +2.6%, parse ints 1000 +2.6% and sort
adults +2.2%; 17 are 2% or more under, and every example allocates fewer
and holds fewer bytes.

## Parts of texts lent were built, measured and set aside

Tony approved lending a part of a text that only its frame reads, a
header in the frame that reads its source's bytes where they are, rather
than a copy. It was built on a branch, kept as `views-on-main`
(817050f0..e35b0a91): every text's header gained a word saying where its
bytes start; a pass lent the parts of `trim`, `slice`, `removePrefix` and
`removeSuffix` that nothing took out of the frame and whose source nothing
let go of, gave away or grew while they were used, also through the
functions that only read them; and `TONDO_CHECK_LIFETIMES` and the MIR's
check checked every loan, with cases guarding the two wrong loans the work
found.

Against 4cfdb1d8, both built as releases by `tondo compiler`, every
example held more bytes, 1% to 10%, none allocated less on the heap, and
their instructions grew 0.7% to 2.2%, but for profiler's 1.4% fewer;
notes made 200 fewer values in regions and profiler 190. Six rows of
`bench/tondo` ran over 2% more instructions: `texts/chars ascii` 22% and
`chars other` 13.6%, likely by their loop reading where the bytes start,
which `tondo asm` was not asked; `texts/trim` 5.3%, `programs/sort adults`
3.9%, `queries/filter sumBy` 3.3% and `sortedBy` 2.4%. `net/echo` held
25% more bytes. `texts/trim read`, a trimmed text only measured, ran
14.8% fewer instructions and allocated nothing, and still took 2.74 times
Go's time. Against Go, 16 of 75 rows were slower, and the rows holding
more bytes on the heap than Go's were the same 16 as on main. Short
texts, and a trim that gives a text with nothing to trim back as it is,
had taken what loans were for: the parts the examples cut allocated
almost nothing before loans either. So neither the header's word nor the
pass landed.

If loans come back, the design to weigh first is a view marked in its
header, as a short text is marked by its sign: an owned text keeps its
bytes where they are, with no word more and no read of where they start,
and only a view pays. It needs its own door, measured on these rows and
the examples before anything else.

## `x = []` keeps an array's room for the loop that fills it again

`x = []` gave the array up for the one empty array, and the pushes after
it grew another from nothing. A release build now empties the array where
it is when a push, `pushFront` or `insert` to it can follow before it is
written whole, and the runtime keeps its room when nothing else holds it:
a hundred words of eight letters gathered in one array and emptied after
each allocate twice, not two hundred times. A copy, a closure, a slice, a
map or the array it was pushed to keep its count above one, and then it
takes the empty array, as before. The room is kept up to 64 KiB: a program
may write `x = []` to let go of a buffer that once held something large,
and one past the bound still does, while `clear()`, asked for by name,
keeps any room. `clear()` of a shared array took a new empty one; it takes
the program's, as `[]` is.

It was meant for textkit, whose growing `part` in `slug` makes nearly all
its allocations, and it does not move them, nor those of any other
example: `slug` is called once a word and its `part = []` runs only
between the parts of one. That share is the regions pass's, which leaves
an array that a loop empties on the heap; whether it may take it, and in
which functions, is its own decision.

## An array that a loop empties and fills again goes in its function's region

F left textkit as it was: its `part` was made anew in each call of `slug`,
and the regions pass kept on the heap any array a loop emptied with
`x = []`, as one changed in a way a region did not take. The emptying is
now such a change: it empties the array in place or gives it the constant
empty array, and copies nothing onto the heap, so the array goes in its
function's region, or in a turn's when it is made in a loop around it; and
what such an array keeps from turn to turn may stay in the function's
region, as what an array the loop only pushes to keeps. In a region the
room is kept whatever its size: a room given back would stay in the region
to its end, one more each turn.

That keeps the largest room an array took, about twice with what its
growth left behind, until its function returns, where on the heap `x = []`
gives back what is past 64 KiB. So the pass does not take it in `main`, in
a function C calls or in the body of a task, whose regions may last as
long as the program or the task, and says so at the push. A function that
is none of those and still lives long, as a `serve` that `main` calls,
keeps its region's memory to its end, as every value of its region does.
A room past a chunk is already a chunk of its own in a region, which the
emptying could give back; if it did, the exception and the caveat would
go.

Against F, both built as releases: textkit's 3203 heap allocations a run
became 3 and its 173536 bytes 736, its regions' 6414 allocations 9614 and
455088 bytes 627888, with 4.1% fewer instructions; sitegen's heap 100
allocations and 5168 bytes fewer, its regions 100 and 5600 more. No other
example moves, and no row of bench/tondo by more than 0.5% in
instructions.

## Emptying a collection never costs it its region

After F2 an array emptied by `x = []` went in its function's region, and
one emptied by `x.clear()`, the way that says what it means, stayed on
the heap: the manual would have told its readers to write the one that
looks like making a new array. `clear()` of an array or a deque is now a
change a region takes, as the emptying is, in a turn's region or its
function's own, keeping its room, and not in `main`, a function C calls
or a task's body; and F's pattern sees `q = Deque[T]()` as it sees
`x = []`, with the same 64 KiB bound on the heap, so that neither
collection differs by how it is emptied. No example clears one in a
loop, and none moves: it is for the programs that write `clear()`.

A map's or a set's `clear()` is taken the same way. The runtime told a
map alone in its region from a shared one by a count of exactly one,
which a count with the region's mark never is, and now tells it by the
region's mask, as an array's. A cleared map also kept its entries' room
but let its table go back to nothing, which filling it again grew by
doubling, freeing and allocating at each step on the heap: ten refills
of a hundred entries took 75 allocations where one took 21. It keeps its
table's size now, every slot empty, so that a cleared map keeps its room
as a cleared array and deque always have. What a map keeps from turn to
turn stays on the heap: only arrays and deques keep the function's
region's values across turns, and 7.12 says so.

The other way of emptying a map, `m = [:]`, or a set, `s = Set[T]()`,
made a new one each time: ten refills of a hundred entries took 210
allocations. F's pattern takes them now as it takes `x = []`, with the
same 64 KiB bound counted over the entries', hashes' and table's room,
and ten refills take 21, as `clear()` does: for all four collections the
two ways of emptying agree.

## A function that changes a copy of its parameter takes it

Calls borrow their arguments, so a function that copies a parameter into
a local and changes it, as kvstore's `without` does with `var next =
store` before removing a key, changed a value its caller still held: in
`apply`, where `without` is inlined, the first change copied the whole
map, though the caller most often never read its own again. In a release build such a function now takes the
parameter, and each direct call gives it its argument: without a count
when nothing reads the argument after the call, which the moves pass
turns into a move, or retained first when something does, or when it is
a parameter its own caller keeps, the state a lock keeps or a loan. The
function lets go of it on every way out, and the change is made in place
when it had the last reference. `tondo optimizations` tells each such
call as `given` or `retained`, and where the argument is read after or
who else holds it, and tells a change that copies a parameter its caller
keeps as `heap`, with why the function does not take it.

A function keeps borrowing when some code reaches it other than by a
direct call of the program: called as a value, a closure included, or
from outside the program's code, as `main`, a `display` the runtime
calls, a debugger's view or a context's maker; one with a version for
wider vectors, whose two versions one caller cannot tell apart; one that
reads the parameter after copying it, where the copy is needed anyway;
and one given a value made in place for the parameter. C cannot call a
function with such a parameter (E1703). A debug build, and so a live one,
runs none of the passes and borrows everywhere, which is why a reload
never meets two conventions: the convention holds only between
functions compiled together, in release builds, and nothing from outside
calls a function that takes.

The MIR's check holds every taken parameter released or moved exactly
once on every path out, and no part of a local read after it was moved
away until the local is written whole. Taking exposed a check that cost
nothing before: a write by index compared an array's count with the one
value its place expects, so an array of a turn's region that a function
took and wrote where no region is called the runtime on every write,
which then changed nothing. A program that only sorts the keys of a map
in a loop ran 47% more instructions through it; the cold path now
compares the other value before calling, and the same program runs 4%
fewer than before taking.

Against 0728aeae, both built as releases, kvstore runs 31.6% fewer
instructions in 38% less time, with 1711 heap allocations a run where it
made 3757 and 342526 bytes where it took 1002742: the map's copies and
their releases, 14.6% and 15.1% of its time in its profile, are 0.4% and
0.5%. `sort adults` and `sortedBy 10000` run 3.7% and 3.0% fewer
instructions with one allocation less, and profiler and textkit allocate
one less a run; no row of bench/tondo and no example runs more than 0.1%
more.

## Counts stay atomic while the calls around them cost more

Every count is changed by an atomic instruction, as values may reach other
threads. In CPU profiles of the examples, the retains and releases of texts
took 19.5% of kvstore's time, 12.3% of chat's, 10.9% of notes' and 8.5% of
warehouse's; within them the atomic instruction was about a quarter, the
load of the header 10% to 13%, and the call itself about half. A count no
other thread can see could be changed without the atomic, but a task moves
between threads, so a value is the thread's alone only while nothing hands
it on: it would need a mark set before it is sent on a channel, captured by
a `spawn`, put in a `Ref`, held by a context or given to C, a change of the
mark from the plain count to the atomic one that no other thread reads half
done, and a model of that change proving no update lost. The call, twice
the atomic's share, goes with retains and releases written inline, which
needs none of that, and is measured first; the plain count waits for what
remains after it.

## A comparison of machine code sees what the program reaches

`tondo asm --all --compiler` and the line under a row of `--bench
--compiler` compared only the program's own functions, so A's first
measure showed profiler 1.3% worse in instructions with one function of
its own two instructions shorter: the cost was in `mergeSort[UInt]` of
the standard library, which no comparison listed. They now compare the
instances of the standard library and the dependencies the program
reaches, and the glue made for its types, apart from the program's: its
functions with their diffs, then the others by module with their
instructions before and after, and last how many of each changed and
how many did not, so that a group with no change says so. `--all` alone
still lists the program's own, a few dozen functions where with the rest
it would be hundreds; `--reached` adds them, and the comparisons ask for
it themselves. A `tondo` from before it rejects the flag, and is asked
again without it and said once not to list them.

Glue is named by what it does and the type it is of, as release of
`Map[String, Value]`, where its symbol has a number in the order the
build made it, which tells a reader nothing and moves when any other
glue comes before it. A call of glue is compared by what the glue does,
not by its name, so that the code of a function that calls glue is the
same against a `tondo` that numbered it. Copies of a function the passes
made share its name and pair in their order.

## The glue takes texts' counts where its code is

Every retain and release of a text was a call of the runtime, about half
of whose cost was the call itself (S5's door). Now a retain of a text
whose count is not negative is an atomic add where the code is, and one
of an immortal text nothing; a release of a text others hold too, a
count from two up to the marks of the high bits, takes one off
atomically, and frees it when another thread let go of it meanwhile; the
last reference is freed at once, by an entry of the runtime that does
only that, and the last of a text in a region, which its region lets go
of, counts nothing. Pieces of a block, and the counts of a region's text
others hold, call the runtime, which knows them.

Written at every site, it took 1% to 9% fewer instructions from the
examples, but the program's code grew by 24% to 64% and the standard
library's by 35% to 59%, executables by up to 13%. So only the glue does
it, the code that retains and releases the texts of a record, a tuple
or an enum, and it keeps most of the gain: against 531f45b9, chat runs
6.5% fewer instructions, kvstore 4.4%, linkcheck 7.8%, notes 2.5%,
profiler 7.5%, sitegen 3.2%, textkit 6.3%, warehouse 5.8%, and
`filter sumBy` 11.7%, `sortedBy` 9.3%, `groupBy` 5.6%; no row runs more
than 0.5% more, and executables weigh 0.1% to 0.3% more. Retains and
releases of texts with the glue around them took 25.9% of kvstore's
time and now 23.0%, chat's 23.2% and 21.7%, notes' 17.1% and 12.6%,
warehouse's 24.0% and 21.2%; what is left in the runtime's entries, 3%
to 7%, is the direct sites', to be taken one kind at a time with code
smaller than this.

A character interpolated into a text is written where the code is when
it is ASCII and the text has room, in its block or in a short text's
word, as the runtime would, at no cost in size that `tondo size` shows.

## A row is held to the last table's baseline too

Each change was judged against the commit before it, with a bar of 2% in
instructions. texts/parse ints went from 0.99× Go's time to 1.16× in one
change, 89958411, which passed the bar at 1.7% more instructions while
it cost a fifth more cycles, and nothing held the rows to where a table
had left them. A bar for each change says nothing of a sum of small
ones, nor one of instructions of cycles: AGENTS.md has a rule for cycles
since, and this one is for the sum. So `--baseline <path>` may stand beside
`--compiler` or `--against`, where it was refused: one run is judged
against both, each row's line says how much its instructions moved since
the baseline, and `--max-regression` with `--regression-by instructions`
fails on either. The baseline is that of the last table against Go,
`bench/baselines/table.json`, saved again only with a new table, so that
it does not follow the drift it is there to catch; one measured on
another processor, system or architecture compares nothing, as the same
code runs other instructions there, and the run says so once.

## A short text's digits are read from its word

A short text lives in its word, and the runtime's entries read its bytes
through `str_bytes`, as a slice over the place the call had just written
the word to. On a Zen 3 a load of a byte inside an eight-byte write,
past its first, waits for the write to leave: in `Int.parse` of a short
text, an interlock for each digit but the first. Counted with
`ls_bad_status2.stli_other`, a program that parses 20 million texts of up
to seven digits took 711 million cycles with them short and 594 with them
in blocks, for 3254 and 3198 million instructions; 159 million interlocks
against 42.

Four forms were measured on that program. As it was: 713 million
cycles, 3254 million instructions, 159 million interlocks. The word copied
to an array of the function's own: 716 to 721, 3294 and 155, as it is
again one write read back a byte at a time. The digits shifted out of the
word in a register, one a turn: 658, 3589 and 37, the interlocks gone and
the instructions grown. And the digits put at the top of a word with `0`s
below them, checked as digits all at once with two masks and joined by
three multiplications: 523, 2526 and 10 to 12, under the cost of block
texts. The last is the parser's short path now, a sign handled with one
compare and a shift; anything else is left to the general path, and a
test of the runtime holds the two to the same answers for every text of
up to seven digits and every byte at each place. In the commit the
program takes 523 million cycles and 2566 million instructions with 40
million interlocks: the figure differs from the experiment's, and the
cycles do not. On an Apple M2 it takes 0.123 s where it took 0.158.

The other entries that read a short text's bytes were counted too:
interlocks were 1.5% to 4.7% of the examples' cycles, in the builder's
joins and appends, the case functions, finding, slicing and counting
characters, and code of ours that hands a text's place on. Their count
bounds what there is to gain and does not measure it. Appending a short
text from its word, never through memory, took a million joins of eight
short texts from 8.5 million interlocks to 0.9 and from 124 million
cycles to 142, and joins of long texts from 207 to 268, as the larger
append cost more than the waits it removed; and finding a byte in a short
text costs what it does in a block, 73.4 cycles against 72.5. A load
that waits costs only on the chain of what is being computed, as each
digit of a parse feeds the next multiplication. So only the parser took
the path, and the rest wait for a program of their own to show cycles.

## A region keeps nothing a turn makes that the next no longer needs

The region a caller gives a copy of a function lives until the caller's
region ends. Placement put in it every value of the copy that the
function returns, whether the function made it once or in every turn of
a loop. A function that split a line in each turn and returned the last
turn's words kept every turn's: 240 MB at a million turns, where on the
heap it held 11 MB. A copy that called another function in every turn
and returned its result passed the region on, with the same effect. The
function's own region never did this: a turn's region empties each turn,
and what outlives a turn stays on the heap unless the loop only pushes
it into arrays or grows one text in place (toolchain 7.18). Peak
resident memory of one program, with the release tondo of c93a7679 and
with the change that widened what counts as fresh but without this rule:

| shape | main, regions | main, heap | widened, regions | widened, heap |
| --- | --- | --- | --- | --- |
| a word leaves only by `fail`, 250k / 1M turns | 11.6 / 11.6 MB | 11.1 / 11.6 MB | 65.9 / 240.0 MB | 11.6 / 10.9 MB |
| the last turn's words replace the others' | 65.8 / 240.0 MB | 11.6 / 11.1 MB | 65.8 / 240.2 MB | 11.1 / 11.4 MB |
| every turn's words kept on purpose | 67.7 / 248.3 MB | 72.2 / 266.8 MB | 68.0 / 248.3 MB | 72.1 / 266.4 MB |

Now a value that a copy would make for its caller's region in every turn
of a loop of the function stays on the heap, and the view says "it is
made in every turn of the loop at line N, and the region the caller of
`f` gives would keep each turn's". The exceptions are what the
function's own region would take for the whole loop: one array the loop
only grows with `push`, what only such arrays keep past the turns, and
one text grown by the append the pass sees, `x = "{x}..."`. Each of
those leaves at most its own size behind it as it grows. A value made
only on a way out of the loop that never comes back to its head, as the
error a `fail` carries, is made once a call and keeps the region. A call
that would pass the caller's region on from every turn of a loop calls
the function's own version instead: "`g` calls it in every turn of a
loop, where the region its caller gives would keep each turn's".
`regions/every_turn.to` holds the bound from inside the program, with
the runtime's own count of its regions' and its heap's bytes: 20,000
turns of each shape stay under a mebibyte, where main held 4.5 MB in the
two whose last words replace the others', and the table's million turns
224 MB; 10,000 turns kept on purpose grow by 2.3 MB. The case first ran
200,000 turns, 45 MB on main, and under the lifetimes check took longer
than a loaded CI runner's 60 seconds.

An append under an `if`, `x = if c { "{x}-" } else { "{x}" }`, is not
one the pass sees, so such a text built in a loop goes to the heap.
std's `cli.kebab` and `grpc.percentEncoded` were written so, and they
were quadratic in work on the heap before regions; they now append in
each branch. An append on every branch of an `if` is listed for Phase K.

A probe in placement counted, over the 11 examples and bench/tondo with
the std code they reach, the places of this kind: on main, 4 made only
to leave by an exit and 4 made new in each turn, replacing the last.
With the change that widened freshness there would have been 7 and 9.
All are in the library, and no example's own code has one. By the view,
the rule moves 2 places of bench's derived `Purchase.decode` to the
heap, and stops 3 calls from passing the region on: `links.targets`,
textkit's `frequencies` and a protobuf reader. textkit's `frequencies`
keeps its map's keys from `slug` on the heap with them, as a map keeping
values from turn to turn does in a function's own region. The view also
names a loop by the first of its names that is the program's code: where
it is written, then the calls that brought the code of its head, as the
`for` that a `next()` is inlined into. Eight places that named a line of
std now name the program's.

## The view says why a result is not fresh

A function whose result goes in the region its caller gives returns only
what it made, "fresh". The view said of every other one "`f` returns it
with what it was given", whatever kept it from being fresh, and the
words were taken at face value: logstat's `line.words()` in
`entries.parse`, 97.5% of its heap allocations, was read as a function
that returns what it made or what it was given, and a change was decided
for that shape. A probe in the test of freshness showed otherwise. Of
the 175 places over `examples/` and `bench/tondo --tests` that said
those words, one returns a parameter as given; 80 return a value the
function also keeps; 78 were refused for a value the function keeps that
never reaches its result; 23 return a part of what a call made, as an
element of the array `words` gives, which the fate of the call's value
follows and the test did not; two misfires counted a call's arguments,
and every piece of an interpolation, as written into the result. The
change for the other shape was withdrawn, as no place would take it, and
the test was made to read as the flow does:

- What a call made is followed through its parts, as its fate is.
- Only the values that reach the result are asked whether something
  keeps them.
- A call's argument is written into the result only when the callee may
  return it, or keeps it and returns more than what it made; an
  interpolation writes only the text it takes over or shows alone.

The view now says the cause it found, on the function's side and on its
caller's: "`f` returns it with what it was given"; "`f` returns it with
a value it also keeps: <why the value is kept>: `<code>` at
<line>:<col>"; for a task's result, "a task gives it as its result:
`spawn …` at <line>:<col>", where it said that what calls the closure
through a function value may keep it; and where the summaries do not
settle, which should never show, "the analysis of `f`'s calls did not
settle, which keeps it on the heap to be safe". Over the rule for loops
(the entry before), which already says of one of the 175 places that it
is made in every turn of a loop, the 174 others now say: their function
returns it with a value it also keeps (80), or a caller does (12); they
are fresh now and end at the keeper they reach (66), a call through a
function value (15), a function every call of which was inlined (19), a
caller that keeps it (18), a caller that calls it in every turn of a
loop (12), a task's result (2); they are made in every turn of a loop
(2); they hold a value their region did not make (5); they go in the
region their caller gives (8); and the one that returns a parameter says
so. None leaves a region. logstat's place now says "`entries.parse`
returns it, and a task gives it as its result: `spawn read(path)` at
95:21": its words become the fields of entries that a task returns and
`main` keeps for the whole run, which no region takes.

The test is optimistic, as it was: a function that returns what a call
gave through a local of its own still counts as fresh, and its own
values go in the region its caller gives. What holds its result takes it
for the region's only when all of it is, which the placement checks over
every copy; a case where a result is in part a region's and in part the
heap's (`fresh_whole.to`) leaks an object when that check is left out.

Three consequences. A function that returns a text which is a part of a
collection it made still copies it out at its return, however the test
came to call it fresh, as Tony chose. A record made of such parts, as
logstat's `Entry`, now takes the collection to the region its caller
gives where it took it to the heap. And more functions now make, in
every turn of a loop, what may become their result: one whose error
holds a piece of a `split` made in a loop, and one that passes on, from
a loop, the error of a call (`regions/errors.to`, `found` and
`shouted`). The rule of the entry before keeps each turn's on the heap,
and the view says so. The words for an error passed on by a function
that is not fresh stay, held by `shoutedOr` there.

A known limit: 66 of the 80 are the `reflectSet` bodies the compiler
writes for `Reflect`, generated code, where `self = T(__value.to()?)`
stores the success of a call's result and `?` returns its error. The
analysis holds a call's result as one value, so the error is said to be
returned with a value the function also keeps: the sentence describes
the generated code as the analysis sees it. The variants of a call's
result told apart are listed for Phase K; each of these bodies is called
through a function value, so none would take a region either way.

## Trim stays a native until a call is weighed by what inlining buys

Tony asked whether `trim` written in Tondo could beat the native,
measured first. Two forms were built over 6daf9987 and measured against
main (f561bd1c) with the table's baseline. The plain one scans both ends
a byte at a time with `textNative.byteAt` over ASCII's whitespace, gives
the text itself when nothing is to cut, and otherwise copies the range:
`texts/trim` +12.9% instructions, +23.5% cycles, +17.1% time;
`texts/trim read` +11.5%, +20.7%, +20.1%; and one heap allocation of 67
B where main made none and put 80 B in the loop's region. The second
form scanned in a helper that returns the range and kept the copy in
`trimmed`, and did worse. The view named the cause in both: the scan
costs 95 against the inliner's budget of 30, so the call stays, and a
function over the budget that returns what it was given or what it made
kept its copy on the heap, where the native's copy, in `trimmed`,
inlined into the caller, went in the turn's region. The second cause is
not one the test of freshness can lift: a function that returns its
parameter as given is not fresh. The rows keep their reason in
bench/README. It is reopened by Phase K's weighing of a call by what
inlining buys, here that a region could take the copy.

## An array of tasks is waited for or cancelled whole

Tony asked for fan-out code that reads as what it does: a task for each
element, then every result. `urls.map((url) { spawn fetch(url) })` was
refused, as `map` asked of its result what every type parameter asks,
`Copy`, which a `Join` is not; and an array of tasks had no way to be
waited for but a loop. Of the line he was shown he said "Ala esa
sintaxis mola", and of whether one task's failure should stop the
others, "Dudo que si se cancela 1 las demás tengan que cancelarse".

`map` and `flatMap` now take a result that is not `Copy` (`U: ~Copy`),
and an `Array[Join[T]]` has `wait()` and `cancel()`, which take the
array. `wait()` gives every result in the array's order and cancels
none: a task that fails gives its error in its place, and the whole is
what waiting for each in that order would do, a task's panic reaching
the waiter at its turn and a waiter that is cancelled cancelling the
tasks it has not waited for yet. `cancel()` tells every task to stop
before it waits for any, so that none goes on working while another
stops. `Join` is no type a method can be declared on, so the checker
sends those two names, on that receiver alone, to two private functions
of the prelude written in Tondo; `tondo api Array` and the editor's
completion list them, a wrong name on such an array says what to write,
and so does a lazy chain that makes tasks, whose values must be `Copy`.

`group.cancel()` waited for each task before it told the next to stop, a
loop of what one `Join`'s `cancel()` does; it now tells all first, as
its sentence in the specification now says, and the array's `cancel()`
is a group's. To stop at the first error and cancel the rest, as a
group's `wait()` does today, is the other way of waiting Tony chose,
`waitOrCancel()`, which comes with the group's change.
## Two ways of waiting for many tasks

A group's `wait()` gave `Array[R] ! E` when its tasks could fail: the
first error cancelled the others. Tony doubted that this should be the
way to wait: "Dudo que si se cancela 1 las demás tengan que
cancelarse". So `wait()`, of a group as of an array of tasks, now gives
every result, `Array[T]`, each with its error, and cancels none; the old
way is a second one, `waitOrCancel()`, which gives `Array[R] ! E`: the
values, or the first error to happen, which cancels the rest and is
given once their cleanup ends. Of one type with two ways of waiting,
rather than a flag in the group's constructor or a second type, he said
"Me parece genial", and of the name, "Está genial así". An array's
`waitOrCancel()` moves its tasks into a group, so that the error given
is the first in time, not in the array's order.

`next()` stays the group's alone, as only the group keeps the tasks in
the order they finish: "Ahh vale aquí es donde dices que debería ir el
next solo". `for value in group` takes them so, a `next()` each turn,
and does not take the group: a loop that breaks leaves it the tasks
left, which can be waited for or cancelled, and one that ran out leaves
a group more tasks can be added to.

The type changed, so code written for the old `wait()` stops compiling
where it used the value as one result, with `?`, `??`, `match` on `ok`
and `err`, a method of `Result` an array lacks, or where `Array[R] ! E`
is expected: E1621 says to write `waitOrCancel()`, and `tondo fix`
writes it. `map` is the method of both an array and a result that it
cannot catch; inside its closure, the message names the element's type,
`Int ! E`, which shows what changed. A `wait()` whose value is discarded,
`_ = group.wait()`, is not caught either: it now waits for every task.
The repository's code was read for such a place, and every one discards
the `wait()` of tasks that cannot fail, which is as before. The three
examples, three cases and two benchmarks whose first error had to stop
the rest now say `waitOrCancel()`. `waitOrCancel()` on tasks that cannot fail has no
error to stop at, and is E1620, which says to write `wait()`.

A `wait()` of tasks that can fail gives results a statement cannot drop,
and E1303 said nothing of them, as it looked only at a `Result` itself.
It now looks into an array, a tuple and an option too, which may hold
failures as a result does; a count over the repository found no
statement it would now refuse. A map or another container does not
count, and the library has no way to turn an array of results into its
values or its first failure, so the message says to read them or to
discard them, and, of a `wait()` of tasks, to pass the first failure on
with `waitOrCancel()?`.

## A task that can fail is not dropped where it is made

Tony asked why an array of results nobody uses is an error, and whether
tasks were not waited for by themselves. They are, and that does not
change; but looking showed that a task that can fail and that nobody
waits for lost its failure without a word: `spawn save(order)` as a
statement compiled, the block's end waited for the task, and its `err`
went nowhere, and so did one `spawn detached` started. He asked to look
at it: "Vale investiga, y decidamos si eso es muy malo o si podemos
resolverlo de forma elegante". Of the rule below, with its code, he
said "Vale me gusta".

E1303 reads a `Join` as it reads an array, a tuple or an option: by
what it holds. A `spawn` whose call can fail, written as a statement or
as the value of a block, branch or arm of type `Unit`, is refused, and
so is an array of such tasks nobody takes; and `spawn detached` of such
a call, whose failure has nowhere to go, unless it is written `_ =
spawn detached ...`. The ways out are the message's: keep the `Join` and
wait where the work must be done, `job.wait()?`, or `_ = job.wait()` to
drop the failure on purpose; or handle the failure in the task. Tasks
that cannot fail are as before.

`_ = spawn f()` was first among the ways out, and is not one: `_ =`
drops the `Join` at once, and a dropped `Join` waits for its task, so
two such lines took 400 ms where two `spawn` statements took 200, the
tasks one after the other. It now warns, W1026, wherever it is written,
as W1013 does in a loop. W1002 on a `Join` nobody uses no longer offers
`_`, which would wait at once, and for a task that can fail offers
`job.wait()?` or `_ = job.wait()`, not `_job`, which would hide the
failure again; W1013's repair writes `_ = spawn detached` for such a
task. `job.detach()` of a task that can fail stays allowed, as `_ =
spawn detached` is: an act that says so, where the rule is about a task
dropped where it is made.

A count over std's every body, the examples, the cases, the manual's,
the guide's and the runbooks' programs found five places. Two echo
servers of the cases and the guide's server now let each connection's
failure end that connection, `_ = spawn detached`. A case's greeter is
waited for, so that its failure fails the case. And gRPC's client starts
the interceptors of a call in a task whose status reaches the caller
through the slot it closes with it, so that task is let go with `_ =`;
the function stays one that can fail, since a unary call runs it in
place and its failure is the call's.

## How many workers run a program

Tony asked whether a program could bound how many cores it uses, as Go's
GOMAXPROCS does. The runtime started one worker for each processor the
program may run on, so that only `taskset` or a container's quota could
ask for fewer, and macOS has no `taskset`; that night, two races were
reproduced by pinning to one core half a dozen times. Of a variable read
once at start, with no API to change it while the program runs, he said
"Estoy de acuerdo".

`TONDO_WORKERS`, from 1 to 1024, says how many workers run the program's
code at once. More than the processors is allowed, as in Go, which brings
races out. It bounds the workers, not the threads: a worker held in a
long call of C is replaced as before, so a program blocked in C still
goes on. A value that is no such number is said once on stderr, with the
number used instead, and the program runs. The HTTP server's own threads,
half the processors and two at least, are half the workers and one at
least when the variable is set, so that a program asked to keep to one
core does; the stripes of the shared collections' locks follow the
workers, which are what contend. The cache domains and the processors
are the machine's and do not change.

`env.processors()` stays the processors the program may use. Of a
program that sizes something by it, he wrote "No se si deberíamos tener
un api interna con este valor": a pool or a number of chunks sized by the
processors is sized for thirty-two under `TONDO_WORKERS=2`. So
`env.workers()` gives the workers, as Go's `GOMAXPROCS(0)` beside
`NumCPU`, and the documentation of each says which to size by. `tondo ps`
shows them as "2 of 32", and the counters as `workers.limit`. To a test
that reproduces a race on one core, `tondo test --workers <n>`, which he
called "Guay", passes the variable; it does not go with `--schedules`,
whose runs already put the tasks on one worker.

## A limit of tasks a block keeps alive

Tony asked how to bound how many tasks run at once. Measured over
100,000 tasks of 2 ms each: a semaphore taken inside each task takes 4.0
to 4.7 s and 470 MB, since every task is made and parks at the gate; a
place taken before the task is made, and given back as it ends, takes
3.7 s and 106 MB; so the spawner waits. Of the shape he was shown, a
`within` whose tasks a limit counts, he said "Si, me gusta", and of the
spelling he wanted it beside the deadline's: "los dos son límites pero no
se parecen y pierde elegancia". So `within tasks.limit(64) { ... }`, from
a module `std.tasks`, as `within time.seconds(5)` is from `std.time`, and
one `within` takes both: "Si eso me gusta", and of the cost, "Añadimos".

A limit counts the tasks the block started and that have not ended, and
binds only those the block's own task starts: the tasks they start take
no place of it, so a task that holds a place and waits for its children
cannot stop the program, which a bounded pool would. A detached task
takes none. A limit is a value that every `within` of it shares, so a
server's limit bounds its requests together, and a request's own limit
inside it bounds its tasks too: a `spawn` takes a place of every limit
around it, all or none, waiting for the one that is full while it holds
none of the others, so that two tasks that nest the same limits in other
orders cannot wait for each other. Its block's type is the block's own,
as a limit cannot fail; a wait for a place ends with a cancel or a
deadline, as any wait does, and the debugger names it.

Re-entering the same limit keeps its capacity. A server and a library
it calls can both enter a shared limit of one. Taking a place twice
would give it back and retry forever. The task keeps every entry for
the matching exits, and a spawn takes one place per distinct limit
object, in order of first entry. The copy it already makes for the
child suffices for the short scan. Two limits of the same size still
count separately.

Two deadlines, two limits, or anything else in one `within` are E1622,
which says to nest them. The formatter would have written two nested of
the two kinds as one, but it has no types and the limits are often
bindings, so the checker warns instead, W1027, with the repair that
writes one, the deadline first.

## A `for` as a value

Tony asked for a parallel `for`, "un for paralelo… otro nivel de
abstracción", one that gives what its turns compute; its first piece is
the plain `for` that gives them. A `for` where a value is wanted, bound,
assigned, passed or returned, or ending a block whose type is an array,
gives the array of what its body ends with on each turn: `continue`
gives nothing on its turn and `break` ends with what was given. It is
the loop that pushes each value to an array, written by the compiler, so
the passes that give such an array its room before the loop give it to
this one. Elsewhere a `for` is the statement it was, and `map` stays the
short form of one expression.

The rule decides by where the loop is, not by its body, which would turn
a loop for its effects into an `Array[Bool]` the day its body ended with
an `insert`: a `for` ends a block that must give a value as one, a
function's body with a result type, a branch of an `if` or an arm of a
`match` or a `select` whose value is used, a closure whose result is
written or expected, as for `flatMap`'s `fn(T): Array[U]`, and a turn of
a `for` that gives values, so `for row in rows { for x in row { x * 10 }
}` is an `Array[Array[Int]]`. A block that need not give one, the body of
a function without a result type or of a closure whose result nothing
states, may be for its effects, and a `for` it ends with stays a
statement. There, what says that its body's value is dropped, E1306 or
W1018, adds how the loop gives its values: `return for ...` at the end of
a closure, `let values = for ...` elsewhere. A body whose value has an
effect, as an `insert`, is a loop for its effects and is left silent. A
`for` alone that no `break` ends never ends and stays `Never`, as
functions that end with one and return from inside it compile today. A body that ends without a
value where one is wanted is E1623; one that ends with `if condition {
value }`, as a comprehension with a filter is ported, gets the code with
`continue` written. A task as a turn's value, `for url in
urls { spawn fetch(url) }`, stays alive in the array, so neither W1013
nor E1303 speaks of it. An arm `=> for ...` follows the same rule: it
gives an array in a `match` that gives one, and is the statement in a
`match` statement, where it was a parse error.

## A checkpoint, and whether a task was cancelled

Tony asked how a cancelled task learns of it, thinking of .NET's
`CancellationToken`, and whether the compiler could put the checks in by
itself. A task that only computes was not stopped at all: 200 million
turns ran on after `cancel()`, unless its loop slept for nothing, which
stopped it in 20 ms by the check compiled code makes after a call that
may wait. Asking every 1024 turns costs about 1% of a loop's
instructions, so an automatic check was affordable; but a task stops
only where it waits, so a stretch of code with no wait runs whole, and
checks put in every loop would take that away. He chose the explicit
form.

`tasks.checkpoint()` stops its task where it is written, as a wait would,
when it was cancelled, a deadline of its `within` passed, or its
`recover` has a panic to pass on; otherwise it does nothing.
`tasks.cancelled()` says whether the task was cancelled or a deadline of
its block passed, for a `defer` that tells a cancel from an ordinary end:
a panic is no cancel. A deadline is seen today only at a wait, and nothing
reads the clock for a task that computes, so a checkpoint must: a count
of the tasks inside a deadline would almost never be zero in a server,
which runs each request inside one, and would bounce between workers, so
the runtime keeps a flag set at the first `within` with a deadline and
never cleared. A checkpoint reads it beside the count of reasons to ask
and calls the runtime only when one is set; the clock is read only inside
a deadline, coarsely, as it lags by at most a tick of the system's clock
and so never sees a deadline early: a tick is 1 to 10 ms on Linux, by how
its kernel was built, and on macOS was seen at 0.1 ms on average and
3 ms at most; 8 ns a checkpoint there instead of 21. With one worker, a cancel made
by another task cannot happen while a task computes, as nothing gives the
worker away but a wait; the piece that follows gives it away at a
checkpoint.

## A worker that one task holds

A task that computes without waiting holds its worker: with one worker,
as a container of one processor has, nothing else of the program ran
until it ended, not a cancel, not a request, not the task that would
set the flag it spins on. Tony asked for a minimum of two workers; on
one processor that costs a second thread always and its wakes (spawn
+24%, select +67% by time, measured), and two computations still hold
both. So the runtime does what it already did for a long call of C:
its monitor, which looks every millisecond while tasks wait and no
worker is idle, watches every worker. Each worker counts the tasks it starts. One whose
count has not moved for about 10 ms while tasks wait and none is idle
has the first task to ask with `tasks.checkpoint()` give its worker
away, to run again behind those that waited; one still on that task a
tenth of a second later gets another worker beside it, which retires
when that task leaves its worker. At most one beside each worker. A due
timer counts as a task that waits, as with every worker computing no
worker fires it. A task with frames of C on its stack does not give its
worker away, as it cannot go on on another thread. Under the explorer,
in a seeded order, a recording and its replay, one worker runs the
tasks and the monitor adds none: there a computation that neither waits
nor asks holds it, by design, as a test of such a program under
`--schedules` waits for its timeout today.

That the number of workers given by `TONDO_WORKERS` would be passed was
weighed and kept: "Pero si es así como evitamos un deadlock o que un
código nunca se ejecute por qué el otro no le deja?", then "Vale
entonces si lo aumentamos temporalmente". The number is how many the
program has; the worker beside a held one passes it while it lasts, as
a replacement for a call of C always did.

The second interval was measured, as Tony asked ("20 aún me parece poco
pero supongo que lo medirás"), on 4 processors, the default 4 workers:

| tasks that compute | workers added at 20 ms | at 50 ms | at 100 ms |
|---|---|---|---|
| 5 ms each, 1600 | 0 | 0 | 0 |
| 30 ms each, 266 | 266 | 0 | 0 |
| 80 ms each, 100 | 97 | 97 | 0 |

The work done a millisecond moved by 0.4 to 0.8% where workers were
added; a fixed amount of work took 1961 to 1977 ms whatever the
interval; starting and retiring a worker costs 70 to 110 µs of the
processor. With one worker, a task that waits behind a computation that
never asks runs 22, 53 and 106 ms late at 20, 50 and 100 ms. A worker
added to a saturated machine buys nothing, so tasks shorter than the
interval should never get one: 100 ms, while the task that waits is
still served soon enough for a person and a health check. Both intervals are measured by the clock the
runtime's timers keep, not counted in the monitor's looks: a look sleeps a
millisecond, which macOS stretches, and on an M2 the 110 looks of a loop
on a flag took 182 ms where Linux took 130, and longer on CI's runners,
past what the cases allow. By the clock they hold within one look.

The model in testing/models/tests/watcher.to, written before the code,
found a mark the monitor set on a worker that had gone idle, which no
task would swap off, and a surplus worker that then stayed for ever: a
worker that finds itself idle with its mark on lets one go too. A test
holds the model without that to fail, so that the code's version of it
is not simplified away.

## A tuple of tasks

`var (a, b, c) = await (x, y, z)` was the line of .NET that started the
waits of tasks together, and a tuple is what one writes when the tasks
are of different kinds: a page and a user, a file and a query. Asked
whether a tuple of tasks should be waited whole or each task on its
own, Tony answered "No, creo que si hacemos la tupla." So a tuple whose
items are all a `Join` has `wait()`, `waitOrCancel()` and `cancel()`,
as an array of tasks has.

Tasks of different kinds nearly always fail with different errors. A
`waitOrCancel()` that asked for one error in every task would refuse
its own example, `(spawn fetch(url), spawn load(id)).waitOrCancel()?`,
in most programs that would write it, and send them back to `wait()`
and four lines by hand. The language already has the type it wants:
a result that fails with a union, as `?` passes on. So the error is
that of the tasks that can fail, or the union of theirs, and a task
that cannot fail sits beside them, giving its value and being cancelled
when another fails. `E1620` is only for a tuple none of whose tasks can
fail, as for an array.

`waitOrCancel()` is a group the joins are moved into, as for an array:
the first error to happen settles it whatever its task, and each
result is taken out with its own type, its error widened to the union
there. A group of one type knew whether its tasks could fail; each of
its entries knows it now, since a task that cannot fail has no error
to settle on. A tuple with an item that is no task, as a `String`, or an
array or another tuple of tasks, has none of the three: the message
names the item and says to wait it on its own.

## A script's packages

A script could import only `std`, so one that needed a package had to
become a project. Tony asked for a script's packages one line each ("Una
línea por paquete definitivamente"), in script mode as in a project ("Si
esto vamos a tener que soportarlo también para el modo script"). A line
of the header, `// tondo: dependency http = { git = "…", tag = "v1.2.0" }`,
takes the value a project's tondo.toml takes, so there is one way to
write a source.

The lock is beside the script, its whole name and `.lock`,
`deploy.to.lock`, as uv writes `script.py.lock`: with the stem alone a
script named `tondo.to` beside a project would write over its lock. It
is found by the script's path, so a script run by its shebang from
another directory uses its own.

The lines are read from the header only, before the code. One below the
code, or in a file of a project, is E0009 rather than being ignored: a
dependency that is silently not one is the worse outcome. In a project
the error gives the `tondo add` that writes it into tondo.toml. The
formatter keeps the header where it is: a run of comments right above
the first import was that import's, and sorting the imports would have
carried a dependency line below `import http.client`, where it is E0009.

A script runs where it was installed, often a place its user cannot
write, and failing there for a lock it could not write breaks the reason
for a script: it says so in one line and goes on, resolving again the
next time. A project is built where it is developed, where a lock that
cannot be written is something wrong with the tree, and a pipeline that
builds from a read-only checkout with a stale lock is better stopped: a
project keeps the error. Every package fetched, for a project as for a
script, says so in one line on stderr, since a first run downloads in
front of someone who only typed a name; with the lock and the cache it
says nothing.

`tondo add`, `remove` and `update` take a script through the `--project`
every command has, so there is one rule rather than a flag for each. A
script has no dev-dependencies, native libraries, providers, generators
or `[build]`: one that needs them is a project, and the error says how
to make it one.

## A task woken next to a worker that computes

A task that a running task wakes runs next on that task's worker, as
Go's `runnext`: two tasks that hand work to each other run on one
worker and wake nobody. An idle worker takes it once it has waited
there longer than NEXT_WAIT, but only a worker told to look does, and
telling one is rationed, one in 100 µs, not at every handoff. A worker
that found nothing looked once more at the workers' queues before it
slept, not at their next; and the monitor parked while any worker was
idle. So a task woken by one that then computes without waiting waited
for as long as its waker computed, with a worker idle beside it: a
cancel, a deadline or a consumer late by the whole computation. With
one worker too: the worker the watcher put beside a held one slept
without seeing the task woken next to it, so the watcher kept its word
for a task woken by a timer or from outside, not for one the
computation itself woke. A case of the watcher that waited for a
message rather than a sleep found it (CI run 44789782015, then a gate).

Now a task landing in a next wakes the monitor, which watches until it
runs: with a worker idle, it tells that one of a task there longer than
NEXT_WAIT; with none, it watches the worker held, as the watcher does.
That it wake the monitor with no worker idle too was found after: with
one worker, a computation that wakes a task after the monitor has gone to
sleep, every worker busy and nothing waiting, left it asleep, and no
worker gave way or was put beside (workers_woken_asleep.to; the red of
tasks_give_way.to in CI run 44803131862). The model of the watcher has
its monitor look at every step and does not see that: the monitor's
sleep is the code's. testing/models/tests/next.to weighs it against two others.
The monitor alone keeps the bound, two of its looks, a millisecond or
two. A worker about to sleep that counted a task in another's next as
one that waits, and looked again for it in NEXT_WAIT, would only make
the common case take NEXT_WAIT instead of a millisecond; it was built
and measured, and it cost 5 to 12% more instructions in the rows where
tasks hand work to each other, the echoes and a C thread's waits, as
the idle worker napped and looked while every handoff passed through a
next, for no time gained: left out. So was telling a worker at every
handoff unless one looks, as Go's `wakep`: a worker that is told looks
once and sleeps again, so in a ping-pong it would be a wake of the
kernel at every handoff.

The same monitor broke its own bound. "At most one beside each worker"
was read of every worker, those it had put beside included, so a worker
put beside and held in turn got one beside it too: three computations
on one processor made three workers, and a hundred would have made a
hundred threads. The model of the watcher had the bound, its room for
twice the workers, which the code did not: only a fourth task that never
asks, in testing/models/tests/watcher.to now, holds a worker put beside,
and without the two limits the model finds the fifth worker. Now a
worker put beside is given none, and the monitor adds none once the
program has twice the workers it was given, those that stand in for a
call of C counted with them. The limit is on what the monitor puts
beside a computation and on nothing else: a worker in a call of C is
replaced as it always was, whatever the count. Work with no core to run
on waits: one worker and three computations run two, and the third when
one ends.

## A seeded order gives way as the runtime does

A task that asks with `tasks.checkpoint()` in a loop until another task
stops it hung its test under `--schedules` in a share of the seeds,
where the program never hangs: the runtime makes a checkpoint give way
once another task has waited an interval. The seeded orders run the
task of highest priority, and their two changes of priority had fallen
before the loop began, so the loop was chosen at every step for ever.
The explorer tried an order the runtime cannot produce and reported it
as a hang, the one thing an explorer must not do. tasks_give_way.to,
with a computation that ends only when cut, hung in 5 of 40 seeds; on
main's version, which ended after four thousand million turns, those
seeds took a minute or more, or printed that the task was not
cancelled.

A rule by which a task that asks always lets the others run once was
refused: in the runtime a computation passes thousands of checkpoints
before it gives way, so going on past one while another could run is a
real order, and that rule would never try it. A writer that sets a value
to 1, asks, to 2, asks, to 3, beside a reader, would show the reader
the first value only. The rule is instead the one `--schedules all`
already had, a scheduler's: no order takes the same task more than a
thousand times in a row while another can go, and then the next by
priority runs that step. Every order where a task runs ahead by fewer
than a thousand steps stays, and those dropped are the ones the runtime
drops too. The two cases now pass in every seed tried, in tens of
milliseconds in a debug build that records, and the test of the three
values sees each of them under seeds and under `all`.

A pair passing a message back and forth could keep a third task from
running without either taking two turns in a row. The seeded worker
now also counts how many times it passes the head of the runnable
queue. The head gets the next turn after a thousand passes, or the one
after that if the next priority is due. New tasks join at the back,
so every waiting task reaches the head. These counts use no clock and
draw no extra number from the seed.

In tasks_pass_the_turn.to the two tasks cannot stop until their parent
runs. With seeds `26` and `4e` the test used to reach its timeout. The
tests in `tasks/orders.rs` check that the first thousand picks stay as
chosen, the next priority still runs after a streak and three waiting
tasks each get their turn beside a pair that alternates.

## The scheduler checked as it runs

The three faults of "A task woken next to a worker that computes" were
each found by luck of a kind: the idle worker that slept beside a woken
task, by a case that waited for a message rather than a sleep; the
monitor asleep with a task in a next, by a question; the workers put
beside one another past twice their number, by a listing run again. The cases saw a program's output,
which came out right whenever the computation ended, and not what 16.14
promises, which is of time and of order. Tony asked what the debugging
tools could gain so that this would not hang on a question ("Que podemos
agregar al tooling de depuración para que esto no dependa de una
pregunta?").

`TONDO_CHECK_SCHEDULER=1` starts a thread that looks at the scheduler
every millisecond and holds those promises as six rules (language 16.14,
toolchain 7.17). It counts in its own looks, not in time: a process the
system stops, or a runner five times slower, stops the checker with it,
so a busy machine breaks no rule, as a bound in milliseconds would. It
tells a ready task by its pointer staying ready from look to look, so the
paths of a wake write nothing for it; off, it costs a worker's thread a
store as it starts and one as it ends, and the variable is read once. A
rule broken ends the program with `P0020`, which says the rule, the task
and the worker, with the scheduler's state under it, and the dump.
`P0020` is the runtime's fault, not the program's, so no `recover` takes
it, as `P0013`. Under `--schedules`, in a recorded run and in its replay,
one task runs at a time and no worker is added, by design, and it checks
nothing there.

The rules are of two kinds, and the bounds follow the kind. Two fire on a
state no delay explains: a task ready, or a timer due, while a worker
sleeps that nothing told to look; and the monitor asleep while a task
woken beside a worker waits. A thread the system runs late is not a
thread asleep, so a hundred looks is plenty. Two fire when something has
not acted yet: a worker on one task while others wait and none is free,
with none beside it; and a worker in one call of C, with none in its
place. A monitor the system runs late has not acted either, so these wait
five hundred looks, half a second at least, and the stalls of one thread
a test makes must stay under that margin. The last two are counts, with
no time in them: the workers, not counting those that stand in for a call
of C or for a task a tool holds, are never more than twice the program's
number, and, counting as gone those that must retire, never fewer; they
allow two looks, the instant one starts or retires.

What the monitor chooses at each look, to ask a task to give way or to
put a worker beside one, is not a rule. A rule over it would judge the
monitor's look from another thread, and a checker run late would see a
choice not made yet as one refused. The two choices are functions,
`asks_to_give_way` and `puts_beside`, whose unit tests hold each clause,
so that every mutant of them fails on any machine. The checker holds the
promises over time, and the tests hold the choices.

The cases run their debug step with it on unless the environment gives a
value: 33.4 and 33.8 s off, 33.9 and 34.0 s on, about 1%.
tests/scheduler.rs runs a program of handoffs, timers and a woken
computation on 1, 2 and 4 workers and holds that it breaks no rule; the
checker's own tests build a look by hand for each rule, and hold every
line of the report.

Mutation testing measured what it adds. Of the 154 mutants of work.rs,
workers.rs and foreign.rs, 141 build. The cases of tasks, workers and
channels in the debug step catch 56 with the checker off and 57 with its
first four rules on: two only with it, a worker about to sleep that marks
its domain as looked after while tasks wait there, and the watcher's
interval before a worker beside turned around; and one only without, by
chance of timing, which the test of `puts_beside` now holds on any
machine. Through everything the nightly mutation run runs, the cases'
replay step, the six rules and a case of a worker that called C before
(workers_after_c.to), 17 survive. Eleven change when a task runs and not
whether, or nothing anyone can see, and testing/mutants/explained.txt
says why for each. Six are gaps no case reaches: the retirement of the
worker put beside when the one it stood by goes idle still marked (two);
the debugger's stand-in, where no test counts the workers (two); the
watcher with tasks waiting only in the shared queue while every worker is
held; and the watcher putting a worker beside one while another is idle.

The last red of main before it, CI run 44826590974, was tasks_give_way.to
past its minute in the replay step on macOS arm64: a case sized by this
machine, four thousand million turns in a seeded order that the entry
before this one made fair. The checker would not have caught it, and is
not meant to: such a case is right about the scheduler and wrong about
time. A case that holds the scheduler waits for a word or a flag, never
for a time, and its computation ends when it is told to.

## A task started beside a worker that computes

A task that a running task starts goes to its worker's own queue, and the
first one there tells an idle worker to look. With none idle it told
nobody. A monitor that had looked once while nothing waited, and gone to
sleep, slept on: the task waited until the worker that started it stopped
computing, which for a task that spins on a flag the started one must set,
on one worker, is never. "A task woken next to a worker that computes"
woke the monitor for a task put in a next and left the own queue out, and
no model had it: next.to followed the next alone, the monitor of
watcher.to never sleeps, and wake.to has no task that computes.

The checker found it. In a run of the cases in debug with the runner's
stops (`TONDO_CASES_STALLS=4`), workers_flag.to ended with `P0020`: worker
0 on one task for five hundred looks, the task that sets the flag in its
own queue, the monitor asleep. The stops had no part in it, as the first
came at 326 ms, after the program should have ended. What it needed was a
monitor that looked before `main` started its two tasks, which a busy
machine makes likely and workers_own_asleep.to makes certain: its `main`
computes alone for 30 ms first. Before the fix that case ended with `P0020`
every time, and without the checker it hangs.

Now the first task started in an own queue with no worker idle wakes the
monitor (`watch_busy`), which watches until a worker is put beside the held
one. One of the two sees the other through the queue's lock: the monitor's
look takes it after the task is in, and sees it, or the waker reads that
the monitor sleeps after the monitor said so. next.to now starts the task
in the own queue too, with what the code does there: any worker that looks
takes it once it is old enough, one about to sleep naps for it, an idle
one is told with no rationing, and the monitor with a worker idle does not
look at own queues. With the fix the started task runs within two looks;
without it the model finds it waiting with the monitor asleep. Over the
77 rows of bench/tondo, by instructions against the compiler before it, 74
are the same, `join 1` and `tls 64x100` do 0.1% more, and none comes near
the 2% bar.

## A domain sought by nobody

The docs test hung on this machine, first in a gate's workspace step and
then in the manual session's run: docs/std/generate.to, which starts a task
for each page and runs `tondo api` from each as a child process. Seventy
tasks were ready and every one of the 32 workers slept; with the checker on
it hung all the same, with no `P0020`.

A worker that `add_worker` starts in place of one in C, or beside one held,
looks first for the tasks of a domain none seeks: `add_worker` marks it in
`SEEKING`, and handed it over through one slot of the queue, which the new
thread took as it started. The watcher adds a worker beside each held one in
one look, so two added before the first thread ran left the second's domain
in the slot and the first's marked with no worker behind it. From then on a
task made ready from outside a worker, as by a child process that ended,
returned at `enqueue`'s "a worker looks already" and woke nobody, and
`wake_idle` in that domain did the same. It takes two cache domains, as the
two of this machine's processor, and several workers added in one look,
which the watcher's workers beside held ones made common: built by main's
compiler, `tondo compiler 6bd94173`, the two programs below hung in each of
twenty-five runs. A thread of C that runs tasks while its
call waits had a second way to leave a mark: it could become its domain's
seeker and leave when its call returned, without clearing it.

Now `add_worker` gives the domain to the thread it starts, and every way out
of `work_loop` clears what its worker sought, waking another if tasks wait.
A program of two computations on two workers, so that the watcher adds two
in one look, then forty child processes, hung thirty times of thirty and now
runs every time; with every core one domain it never hung.
workers_seeking.to is that program, and gives itself two domains on any
machine with `TONDO_CACHE_DOMAINS=2`: that variable now takes a number from
2 to 16, which splits the cores in that many domains of consecutive
numbers. Before the fix it hung ten times of ten. generate.to, four at a
time with the checker on, ran sixty times without a hang.

The checker was blind to it because it believed the flags it is there to
check: a domain marked as sought counted as a worker told to look, so its
first rule never began to count. It now judges by what it sees. The first
rule is a task ready, or a timer due, beside a worker that sleeps, told or
not, for five hundred looks, since a worker told a moment ago whose thread
the system runs late sleeps too. The fourth rule reads the monitor's own
count of its looks, which it keeps with one store a millisecond on its
thread, instead of its flag, and waits as long. A seventh rule is the mark
itself: a domain marked as sought for five hundred looks while every worker
sleeps. Where some worker is awake, the first rule sees what such a mark
leaves, a task ready beside a worker that sleeps, so this rule need cover
no more. With the domain dropped by hand in `add_worker`, workers_seeking.to
ends with `P0020` where it hung.

No model had it. testing/models/tests/handover.to now gives two domains
and two workers added in one look: through one slot it finds a domain
marked with nobody behind it, and with the domain given as each is added
it finds none in sixteen states. next.to, wake.to and wake_domains.to say
in their lists that they take a mark to have a worker behind it, which
handover.to and the seventh rule hold.

## A closure of one expression is an arrow

Tony asked for one form for a closure whose body is one expression, and
chose the arrow: `x => x * 2`, `(a, b) => a + b`, `() => clock.now()` ("Ala
esa sintaxis mola"; "Estoy de acuerdo que exista una sola forma"). The
block form stays for a closure with types, modes, a result or statements,
`(value: Int): Int { value * 2 }`, and `tondo fmt` writes the arrow for
every other: a closure with no types, modes, result or `unsafe` whose block
holds no statement, ends in an expression that is not a block in braces,
and has no comments. It never writes an arrow back as a block, and puts in
parentheses an arrow that more of an expression follows, as the left side
of `??`, since an arrow's body is the longest expression after it.

An arrow's body is a place where a value is wanted. Everywhere but one it
means what the block's end meant, an `if` with no `else` included. The
exception is a `for`: at the end of a block whose closure's result nothing
states, it is a statement, which E1306 reports when its body's value is
dropped; as an arrow's body it gives its values, unless the closure must
give `Unit`, where it is the loop it is everywhere else. So
`rows.map(row => for x in row { x * 10 })` is `[[10, 20], [30]]`, while
`(row) { for x in row { x * 10 } }` stays E1306, whose hint now writes the
arrow, `row => for ... { ... }`, where the closure can be one, and
`return for` where it has types.

In a `match` guard and in a `select` operation, `=>` ends the arm's head, so
an arrow there goes in parentheses; where the guard stops before `x =>` or
`(a, b) =>`, E0004 says so in those words. `x => { ... }` and an arrow with
types or a result are E0004 too, with the block to write. The language
server shows an arrow's parameter's type as a hint it offers no edit for,
since an arrow takes no type, and the VS Code grammar marks the parameters.

The change went through every `.to` file that was formatted before: 65 of
the standard library, 41 of the examples, 19 of the benchmarks, 15 models
and fuzz targets, 3 projects and 85 cases, about a thousand closures, with
the closures written in the standard library's comments, whose examples
make docs/std, and in the specification. A file that was not formatted
before keeps its author's layout and its closures as blocks, which still
compile: rewriting it with `tondo fmt` would have changed much more than its
closures. The formatter leaves what a string interpolates as it was
written, so the closures there were changed by hand.

## One thread stopped at a time

The cases' runner stops a whole program, every thread at once, as a busy
machine stops a process (`TONDO_CASES_STALLS`). A busy machine also runs
one thread late while the others go on, which that cannot show: a worker
that took a task and has not run it yet, a monitor that read a worker's
count and has not acted on it. With `TONDO_RT_STALLS`, a seed, and the
checker on, the runtime stops one thread at a time where the seed says:
the monitor before it looks, the monitor between reading a held worker's
count and marking it, and a worker that took a task from the queue every
worker takes from, or from another worker, before it runs it. Each thread
stops three times at most, for 5 to 50 ms, far under the five hundred
looks the checker's rules leave for a thread run late, so that what the
checker judges is the scheduler and not the stop. The runner gives each
case's run a seed of its own from `TONDO_CASES_STALLS`, which only the
debug step, where the checker runs, puts to use. Off, the three places cost
a load and a branch: over the 77 rows of bench/tondo, 69 do the same
instructions and the rest move within 0.2%.

Its first runs found a bound counted in another thread's time. A snapshot
of the tasks takes itself again while a task is between the queue and the
worker about to run it, and gave up after 100 ms by the clock; a worker
stopped there, with a stop of the whole process during the snapshot's
retries, used the time up with no try made, and profile_tasks_sleeping.to
saw a task shown nowhere once in five runs. The snapshot then made a
thousand tries, about as long when the process runs and none lost when it
stands, and since 2026-12-22 waits for no worker once it stopped the world
([below](#in-a-stopped-world-every-task-has-a-place)).

It does not reach the retirement of a worker put beside when the one it
stood by goes idle still marked, which the mutation run left without a
case. The stop between the count and the mark was meant to: the held task
would end during it, and the mark land on an idle worker. But in every
case that puts a worker beside, the held computation ends only when `main`
tells it to, and `main` runs only on the worker put beside it, so the held
task cannot end before the mark; with that retirement miscounted, ten
seeds of every worker case pass. A case that reached it would need a held
task that ends by itself as the watcher marks it, which only a duration
gives. What it owes is now written once, `lets_one_go`, for that idle
worker and for the task that leaves its worker, which every case of a
worker put beside reaches: three of them hang when the retirement is
miscounted there. What no case reaches is that one call of the idle path,
named here.

## A listing is held to what it shows

The docs test held the manual's programs and what they print, and nothing
held a listing, a `$ tondo …` line and what the tool printed: five were
stale in one week, and a hand run found them. The pages now mark the
listings the test runs, and the test holds what a page quotes of a
diagnostic.

A `text listing` is a listing the test runs. Each `$ tondo …` line is split
into words without a shell, which a `|` or a `>` asks for and the test
refuses, and runs in a directory of the page's own with a cache of its own,
holding the files the page named before it; what the command prints,
standard output and then standard error, is every line up to the next `$`,
but for one blank line before it, compared without the blanks at the ends of
lines. Its exit status is not compared. `TONDO_UPDATE_DOCS=1` writes the
lines again.

A program with `file=<name>` is one a listing can name, and still an example
that compiles and whose output is held. A `diff file=<new> from=<old>` shows
a variant as what it changes, so that the page does not repeat the program:
lines with `-` go, with `+` come, and with one space are context, and what
goes, with its context, must be in the file exactly once. Without `from=`,
the file itself changes. The variant is an example too, and with `error
<code>` or `warning <code>` a wrong one, as a `tondo error` program is,
whose diagnostic a plain block after it may quote. `diff` and not
`edit`, as the runbooks write it, because GitHub colours it, and the pages
are read there.

A plain `text` block right after a `tondo error <code>` or `tondo warning
<code>` program quotes its diagnostic: each of its lines must be a line of
what `tondo check` prints for the program, in order, so a page may quote the
first line alone or the message with its excerpt. These are not written
again under `TONDO_UPDATE_DOCS`: which printed line takes the place of one
that is gone is a guess, and the failure shows the whole diagnostic.

Listings with times, sizes or dumps, and those of a project built up by
commands, stay plain `text`, held by nothing, and the pages say what they
leave out rather than mark a listing that shows less than the tool prints.

## The scheduler's state where people look

A hang that lost a wake showed only in the checker's panic, which few runs
have on: a dump, `tondo blocked`, `why` and the debugger said that tasks
were ready, never where, nor what the workers did. They now show the look
the checker takes. A ready task says where it waits, beside a worker, in a
worker's queue or in the shared queue, with the time its slot already
keeps: since it was put beside the worker, or since no other worker took
from that worker's queue, which is written when the queue fills and when
another takes from it, not when its own worker does, as that is the hot
path of a worker that starts tasks. The shared queue keeps no time, and
giving it one is a write at each enqueue, left until a measure shows it
costs nothing. The dump gains `scheduler`, the workers, each with the task
it runs, and the monitor; under a debugger's stop the times go, as the clock
ran while the program stood.

`why` calls a task a wake the scheduler lost only by looks, as the checker
does, never by the clock: a program resumed from a pause shows a task ready
for a minute beside a worker that runs it the next millisecond. A dump on
demand, taken by a thread of its own, looks again up to a hundred times, a
millisecond apart, at the tasks ready while a worker sleeps, and `lost`
names one that stayed so through all of them; a dump at a panic names none,
but at `P0020`, whose checker hands it its own count. The condition is the
checker's, without "none told to look": a flag of the scheduler left set
once hid a lost wake, and a worker truly told takes the task within a look.
`blocked` prints a line only for a task still for a second or more, and
counts the rest by place, since a server under load has ready tasks at every
instant; the JSON has them all.

## A crash report waits for no lock

CI's musl job slept for thirty minutes on `tondo test --models`, whose
program faulted at its exit and then never ended. mimalloc's destructor
faulted inside `exit`, which holds the
dynamic linker's lock while destructors run, and the report's copy of the
program, made with `fork`, waited for that lock. glibc hung the same way on
a block of C freed twice, which `free` finds with its arena's lock held.
After a fault the thread may hold any lock, of libc's, of the allocator's
or of the runtime's, so nothing on the way out waits for one without a
deadline. The copies are made with `_Fork`, which takes no lock of libc's
and runs no handler of `fork`'s, and which gives the copy its own thread
id: with a bare `clone`, an abort in the copy would signal the parent's
thread through musl's `raise`. What may meet a held lock runs in a copy
that ends at its deadline: reading the values, as before, and pruning the
dumps' directory, whose `opendir` allocates with C's malloc. The counters
list `/dev/fd` and `/proc/self/task` with `getdents64` for the same reason.
For a lock nobody foresaw, a watchdog ends the report after 30 seconds by
the fault's own signal, with a line that says so, and the status that tools
read stays the fault's. A fault inside the report ends it at once, by the
first fault's signal: the second report had waited for a `OnceLock` the
first held. macOS has only `fork`, which takes the locks of C's allocator
that a fault outside the program's own code may hold; there the dump goes
without the values of the bindings and says why, in the dump and in the
report. A trap, which C code and the system's allocator reach to end a
program on purpose, as libmalloc does on a block freed twice, is a fault
the runtime reports, in its own words and with its own status: it ended
programs on macOS with no report, and without the output they had written.

## A part read is a read only while nothing takes it

`borrowed` drops the count of an element that a function only reads, and
of a part of a plain parameter, which the caller keeps through the call. To
see a part of the element read, as `item.name` in a loop, it took a copy of
a part as a read, and a value moved out of a function by its parts broke
that: `find`'s `return item`, an option that `split` writes as copies of
the element's parts beside a `moved`, gave the caller texts with no count
of their own, and the caller let go of a text the array still held. The
models' tests of the `stop` module broke the heap that way, which a hang at
exit on musl was the only sign of until mimalloc's checks were on, and the
count was reverted. A mark is not enough to see it: `moves` drops a
`moved` with the release after it, and leaves the parts of a copy that
ends in the turn it is made in with the count and no sign of it. So a copy
of a part is a read only if it takes a count of its own at once, or if
nothing treats it, or a whole copy of it, as its own: no release, no store
or value it goes into, no return, no call that takes it, no capture, no
lending. A count that leaves through a part, marked or not, ends in one of
those places, and there the source keeps its count. Where it keeps it, a
part of a parameter tells `tondo optimizations` why.

## A program reads a text's byte by its offset

Only the library could read a byte of a text where it is; a program had
`bytes()`, which copies them all into an array. Tony asked for it ("Si no
nos cuesta mucho byteAt suena bien, la agregaría"). `text.byteAt(offset)`
is a method of `String` the compiler gives, beside `byteLength`, rather
than a function of the prelude: a prelude function would test the native's
answer for an offset outside the text, and that test would stay in a loop
where `prove` has already shown every offset within. As an intrinsic, the
read is checked against the text's length, with the panic in a cold block,
and a loop over `0..text.byteLength()` reads in place with no check at all,
which `tondo optimizations` says. It is an offset, not an index: it does
not count from the end, so a negative one panics with `P0001` as one past
the end does, with the index and the length as its data.

## A parameter moved on one way is let go of after the join

A function that takes its parameter, gives it up on one way of an `if`,
as `var copy = values` that a push then changes, and only reads it on the
other has one release after the join. The move zeroed the parameter on
its way, so that release lets go of the reference the other way holds
and of nothing on this one: the code was right. A debug `tondo` stopped
on it in its check of the MIR, which knew a parameter only as held,
released or moved. Making `moves` keep the count on such a way would have
suited the check and cost the program: the push copied the array its
caller had given away, with 9% more instructions and 8 kB on the heap
for an array of a thousand. So the check learned the state it lacked,
held on one way and moved on another, which a release ends and nothing
else may name. It rests on two facts, which its comment states: every
build zeroes a moved place, a release one, a debug one, a live build's new
code and an entry by OSR alike, as they share one code generator; and
every release finds nothing to let go of in zeros, which every local
released on a way that never assigned it rests on already. That state
joined with a way that released the parameter stays an error, as whatever
follows is wrong on one of the two. The case of the shape holds the first
fact at every push: it makes new arrays after each call, and with a code
generator made to stop zeroing a moved place it failed in every mode on the
runtime as it ships, where without them only mimalloc's own checks saw it.

## A stand-in is given back in one step with its mark

The scheduler's checker stopped `ffi_blocking.to` once on arm64 macOS CI
with `P0020`, more workers than twice those given. The runtime had none
too many: a worker back from a call of C that another stood in for took
its mark off, which the checker counts as standing in, and only then,
under the queue's lock, counted the surplus that retires the stand-in;
the checker read the queue's counts under that lock and the marks after
it. Every worker between its two steps counted as one past the bound,
and when many calls of C return together on few cores, many wait for the
lock at once. Now the mark and the surplus change in one step under the
queue's lock, the checker counts both under it, and the monitor, which
marks under it too, reads again after marking whether the call is still
in C, as the leave loads the mark only after its return: each side
writes, then reads what the other writes. A compare-and-swap of one word
holding "in C" and "replaced" would have done it without the lock on the
monitor's side, but the leave takes the lock anyway when it gives a
stand-in back, and a call nobody stood in for now pays a load where it
paid a swap. The window was shown by a stall point in it, which broke
the old code at all twelve seeds tried where five hundred plain rounds
never did: a window between two steps is found by stopping a thread in
it, not by running more rounds.

## A layout seed orders the runtime too

`--layouts` and `TONDO_LAYOUT_SEED` ordered only the program's functions,
so a change to the runtime was measured in one arrangement of the
runtime, and what the change moved there the rule could not tell from
what it did. On 2026-11-22 a change that read the scheduler's clock
straight left textkit's `frequencies of 2000 words` 4% slower past every
order of the program: 337–345 µs before, 352–360 after, with the same
instructions, 157% more misses of the first-level data cache, and none of
the changed code run. The misses were on the stack's lines, a load from
the frame, a `call`, a `ret`, across the hot functions, not on one table:
the runtime's text came out 128 bytes shorter, so all that followed it fell
in other sets of that cache, each the lines of one address modulo 4096. A
throwaway runtime with an unrelated read at each task's start ran textkit
at 320–326 µs, faster than both, at any shift of its stacks: a row can move
five percent with an edit it never runs. So the link orders the archives'
sections on ELF and their atoms on Mach-O, the runtime's functions and data
among them, by the seed too, from a stream of its own. One seed per build
orders the program and the runtime, so `--layouts n` stays n builds; the
same seed gives the same bytes; a build without one is what it was. The
program's object moves as one block, which its seed orders inside, and
thread-local data, constructors and sections bounded by a symbol keep
their places.

## A check with a value in hand delivers no other task's panic

The check after a statement that may panic asks whether the task unwinds,
and the way of an unwinding releases what the frame holds. It did not
release what the statement had just given, which is in no scope yet: a
callee that panicked leaves its result zeros, so there was nothing to
release. But the check also delivered a panic of a task of the same
`recover`, which reaches the block's task at its next check, and a passed
deadline of a `within`; then the call before it had returned normally,
and its value was dropped with its count. Every build leaked so since
`recover` and deadlines exist; it was found through a live build of
tasks_array_edges, where a closure stays a call, in one run of seventy
under load. Releasing that value on the way out of the check closed it,
but the passes took the new release for a use of the value, and the
whole measuring rule showed rows a third slower, with values leaving
their regions for the heap. So the check after such a statement, one
that gave a counted value its unwinding does not release, decided from
the same scopes and frames that way is made from, asks only whether the
task already unwinds (`UnwindingOwn`), and leaves the other task's panic
to the next check, by when the value is the frame's: the same check as
before or the one after it, inside 15.9's "a más tardar". The maintainer
wanted a task of the block that broke an invariant to be heard as soon as
it can be, so a delivery only at waits was not taken. The inliner's check
of an argument read by an index is of that kind too, and a debug `tondo`
refuses, after every pass, a delivering check with such a value in hand.

## A deadline stops a block only where a cancellation would

Asked on 2026-11-22 whether a passed deadline of a `within` should stop a
computation at its next call or only where 11.15 stops a cancelled task,
the maintainer chose the spec's words: at a wait and at
`tasks.checkpoint()`, and "un cálculo que no espera no se interrumpe: si
termina, aunque sea tarde, vale su valor" (11.17). That is what the runtime
does: only a wait that starts past the deadline, a wait whose timer for it
fires, and a checkpoint note a deadline, and the check after a call
delivers what one of those noted, never reading the clock. A case now
holds the three: a block that only calls gives its value late, one that
reaches a checkpoint past its deadline, or a wait, gives `TimedOut`. It
found that a checkpoint asked for the first time long after the deadline
compared the clock's coarse reading with the exact one read at that ask,
and missed it by up to a tick: a deadline already past at the first ask
is now past without reading the coarse clock.

## Short texts are compared in registers, not by the C library

`strings/contains 1000` took 335 or 343 instructions from one executable,
and so passed the bar of 2% by chance. `find` handed each candidate's
compare to libc, and glibc's `__memcmp_avx2_movbe`, for fewer than 32
bytes, takes a longer way whenever either address may lie within 32 bytes
of a page's end, a guess with false positives: where the needle and the
haystack's match happened to lie decided the count. Text equality,
ordering, `startsWith` and `endsWith` handed their compares to libc the
same way. They now compare up to 32 bytes themselves, by the first and the
last word of a size that covers the length, words that overlap where the
length is not twice the size, read with the first byte highest to order;
longer texts still go to libc, whose way past 32 bytes has no such guess.
The pending list named needles of up to 8 bytes; 32 is where libc's short
way ends, so every compare that took that way is covered.

## What a file says is checked before it is used

A library that reads bytes a program was given, as an upload or a
certificate a peer sent, fails with its own error on any of them: never a
panic, which ends a server, and never a loop that does not end. The
archive's readers took sizes, offsets and times from the file and added
or multiplied them plainly: a size in base 256 or a time of twelve octal
digits overflowed, a PAX size of -2048 sent the tar reader back to the
header before it for ever, and ZIP64's eight-byte numbers overflowed as
they were read. Every number they read now goes through the checked
forms, a size must lie between zero and the bytes that are left, an
offset inside the file, and a time within what `time.seconds` holds;
anything else is the archive's `ArchiveError`. Each of their loops is
shown to end on any bytes, as its turn moves past at least one block or
record or fails. A certificate's time whose fields a calendar does not
hold was read as another date without a word; it is now not read, as a
short one was not. A search in testing/fuzz reads any bytes as an
archive, so that the Nightly keeps looking.

## An input past the fuzz timeout runs again alone before it fails

On a shared machine a process can stand still for a second: mcp's test
of the search, on CI's x86-64 macOS, kept "an input ran longer than
--fuzz-timeout, 1s" as its finding for a call that only compares a
number, and the input it wanted was never found. An input that runs past
`--fuzz-timeout` now runs again, alone, in a new worker, through the
replay the reduction already used, and the attempt takes what it does
then: the timeout again, another failure, or an end in time, which is no
failure. Such an input is counted apart in the report, and the call
searches again, as at its beginning and from its corpus, with the time
left of `--fuzz-time`, since a search that ended at the stop and passed
would hide that it did not search. A
worker that ends at a timeout no longer stops its call's other workers,
which search on until the verdict. While a timeout is reduced, a
candidate that times out is kept only if it does again alone. Only the
timeout: a busy machine does not make an input hold more memory, and a
crash is the input's. A round searches again only once every call's
workers have ended, so with several calls and no `--fuzz-time` a call
whose only worker so stopped waits for the others' end; the search says
so on a line of its own, rather than restart a worker within the round,
which would change how workers are planned.

## An image's pixels are held to the image crate's bound

The image crate's `decode` holds the pixels an image declares to its
limits, 512 MiB by default, before it allocates them. The runtime took
the decoder apart to read the orientation first, and `from_decoder` then
allocated whatever the header declared: a PNG of 69 bytes declaring 65535
by 65535 held 16 GiB for seven seconds before its short data was found.
A read now applies the same bound, the crate's own default, before
anything is allocated, and says what the image declares and what a read
may hold. An image of more than 512 MiB of pixels, some 134 megapixels in
RGBA, is no longer read; whether, and how, a program may raise that, and
what bounds an archive's inflating, are the maintainer's to decide.

## A GraphQL document is read and run within bounds of its own

A GraphQL server reads documents from any client, and three shapes of one
ended or held the program. A fragment that spreads itself, directly,
through another or inside a field, recursed until the stack ended, as the
fuzz search found in its first forty seconds: GraphQL refuses such a
document ("Fragments must not form cycles"), and so does the library now,
before it runs. A document nested 100,000 deep, in selection sets, inline
fragments, lists or objects, some 800 KB, ended the stack of the reader:
past 256 levels, the default a regex's syntax may nest, it is an error of
the document. And fragments that each spread the next one twice doubled
the work at each level, some 900 bytes holding 312 MiB: fields are now
collected as GraphQL's CollectFields collects them, each fragment once
per selection set, which gives the same answer in linear time.

## A wait that a deadline ends gives back nothing

11.15 says that an operation that waited gives back nothing when its task
is cancelled, and 11.17 that a passed deadline cancels its block so. The
natives that wait on a host thread, a process's `output`, `run`, `wait`
and the rest, and the console's reads, ended their wait at the deadline
but then gave back what they had, and since a check after a call that
gives a counted value no longer delivers (the decision above on values in
hand), the statement after the call ran with it. Now every way a native
waits, the host thread's, the poller's and the runtime's futures', starts
the unwinding to the `within` or the `recover` when a deadline or a
recover's alarm ends the wait, as the check after the call would, and the
native gives back null or zeros, which nothing counts; the check after the
call then delivers at once. A task's own cancellation is left to the check
after a call that waits, which the process's calls now are, and a wait in
the cleanups of an unwinding starts nothing. What is lost is what 11.15
implies: what a process wrote before its wait ended, a line half read.
A process's pipe and a file are read on threads of the host that no
deadline ends yet; reading them through the poller is the piece that
follows.

## A call that a deadline ends waits for its stages, not their pipes

A call that waits for a process gave back nothing at a deadline, but it
still waited for the job of the host that waited for the process: the task
ended the stages and waited until the job saw them end and read their
pipes to the end, and the job wrote the output into the call's frame. A
grandchild that kept the captured pipe open held the call until it ended:
`sh -c "sleep 3 & exec sleep 5"`, read with `output()` under `within 50 ms`,
gave its `TimedOut` after 3002 ms, though the stage was dead at once. A
cancelled task that dropped a `Process` whose grandchild kept its pipe
ended 1981 ms later.

Now a cancel, a deadline or a `recover`'s alarm ends the stages and waits
until they have ended, which is at once after a kill and the grace at most
with one, and the call comes back then, without waiting for the pipes: 50
ms for that grandchild, and 250 ms for a stage that ignores `Terminate`
under `grace(200 ms)`. The job alone reaps the stages, as each ends,
before it reads what the pipes still hold; it then marks them reaped
(`process::Reaped`), and wakes the tasks waiting for that. The mark and
the list of waits change under one lock, so a task that finds the stages
not reaped is in the list before the job takes it.

The job and what ends the wait race for the task's `Wait`, whose word
changes only by a compare-and-exchange from none (`Wait::claim`): the job
claims it once its result is in the slot, a deadline, a cancel or an alarm
with their own. The first decides. The task reads the slot only when the
job claimed it; a job that lost takes its result back, drops it on its
thread and goes on alone to the end of the pipes. So the job writes
nothing into the program's memory: it gives the statuses and the captured
output, and the task makes the arrays of a `ProcessOutput` from them. A
`Process` holds a count for each job that waits for it, so a task that a
deadline or a cancel ended lets go of its own while the job reads, and the
last count, the job's or the program's, waits for the processes and frees
it. A cancelled task that drops a `Process` ends its stages and waits for
them, not for the pipes. `id()` and `signal()` read the ids beside the lock
that a job holds while it waits.

A handle that a panic's unwinding drops is the same: the unwinding
cancels what else the block owns (15.9), and a `recover` around a block
that started a command of an hour waited the hour for it as a `Join`
before it gave its `err`; a `sleep 1` dropped so took 1001 ms. Now a
release in the cleanups of an unwinding, a panic's or a passed deadline's,
ends the stages and waits for them, as a cancelled task's does: the task
claims its own wait at once, or takes the notification of a job that
claimed it first. A stage already reaped gets no signal any more, at a
release or at a cancel, since its id may name another process by then.
`Process.wait`, `output`, `check` and `cancel` still wait for the pipes
too, as they give what the pipes carried; a pipe that a grandchild keeps
open holds them until the pipes are read through the poller.

Both races have their stop. With the checker's stops (`TONDO_RT_STALLS`), a
job may stop between its end and its claim (`stalls::Point::Give`), and a
task between ending the stages and its look at the mark
(`stalls::Point::Kill`). Twelve rounds of a started process's output under
a deadline its job beats gave their value every time in eight runs without
the stops; with them six seeds of eight ended some rounds at the deadline.
Twelve rounds of a deadline that ends a stage found it reaped before the
look in none of four runs without the stops, and in seven seeds of eight
with them. Every round came back at once, and the leak check counted
nothing (tests/scheduler.rs). Taking the job's count out makes that test
fault in mimalloc, and deadline_leaves_the_job.to leak two processes.

Without `group()`, what the stages started goes on, unwaited: a grandchild
that keeps a pipe keeps the job reading until it ends, on its thread. With
`group()` the deadline ends the group, as `cancel` does, and that is how a
program ends what its processes leave.

## A started process's pipes wait on the workers' poller

A read of a started process's output, or a write to its input, waited on
a thread of the pool, where no deadline or cancel ended it: a `readLine`
under `within 50 ms` of a child that wrote its line at 300 ms gave the
line at 302 ms, and a write of a megabyte to a child that never read
waited until the child ended. Now the program's end of each pipe is
non-blocking and registered with the workers' poller, as a socket is: a
read or a write that would wait leaves its task there, a deadline or a
cancel ends the wait at once, and nothing is lost, as what the child
writes stays in the pipe for the next read. The child's end is another
open file description and stays as it was. What the pipe does not take of
a write waits in the stream, as a socket's bytes do, and goes at the next
write or flush or at the poller's event, also once the stream is let go,
after which the pipe closes; a write that finds bytes still waiting waits
for the pipe. Where the poller cannot start, the pipes are read on threads
of the pool as before. Go registers os/exec's pipes with its poller on
Linux and macOS alike; its exception on macOS is the named FIFO, whose
reader kqueue does not wake when the last writer closes (Go issue 24164),
while an anonymous pipe gives `EV_EOF` there, as the M2 showed.

A write to a child that is gone fails with `Closed`. It ended the program
by SIGPIPE, since a console program keeps the signal's default: `true`
with a piped stdin, written after it ended, ended the program with 141
before its next line. As Go does for every file but the standard output
and error, the pipe raises no signal: macOS has `F_SETNOSIGPIPE` for the
pipe, and on Linux, which has no such flag for a pipe, the write blocks
SIGPIPE on its thread and takes back the one it raised, unless one was
pending before. The standard output keeps the default, so a program whose
output goes to `head` still ends quietly.

## A gRPC call's messages are bounded one by one, not its whole body

A client stream was cut at 10 MiB in all, whatever its messages: the
server read a call's messages from the request's body, which it holds to
`Limits.body` like any other, so 1229 messages of 10 KiB failed after the
1084th with `InvalidArgument: cannot read the request: length limit
exceeded`, a code that blames the client and no word of the limit. A
stream's total is not a body: it lasts as long as the call. Now the
server lifts the body's limit for a streamed call and holds each message
to 16 MiB as its frame's length says, before gathering its bytes, which
is the bound a compressed message already had once decompressed; past it
the call ends with `ResourceExhausted` and the limit in its message. Go,
Java and .NET receive 4 MiB a message by default; 16 MiB is four times
that. A unary call of Connect, whose body is its one message, is still a
body read whole and keeps the server's limit.

## YAML's and MessagePack's nesting stops at 128 levels

A document nested 100,000 deep ended a program that decoded it: a line
of `- - - … x` in YAML, whose parser reads block nesting to any depth,
and arrays or maps of one in MessagePack, a few hundred kilobytes, which
our reader took to any depth. The decoder of a value, and of any type
that holds itself, recurses once a level, and used all of the main
task's 64 MiB at 43,644 levels. Both readers now refuse a list or map
past 128 levels, as JSON's does, with the depth in the error; in YAML an
alias counts the depth its anchor adds where it is repeated. What the
program builds deep and writes out is its own doing and is not bounded.

## A program started by its name is looked up by the runtime

Starting a child by its name took a third of a second on macOS under the
regions' checks, which every case sets, and 2 to 7 ms without them, where
by its path it took a millisecond either way. Every start sets the
child's environment, `PATH` included, and std's rule (1.98.1,
`sys/process/unix`) is then to fork and exec a program that has no `/`,
since `posix_spawnp` would look it up on the parent's `PATH`; the fork
copies the parent's map of memory, whose cost grows with its size, and
the checks set 64 TiB of it apart. Now the runtime looks the name up
itself, as `execvp` would in the child: on the child's `PATH`, an empty
or relative entry from its directory, entries where nothing may be run
passed over, the C library's own `PATH` when the child has none, and
`NotFound` or `PermissionDenied` as `execvp` says. It hands std the path,
and the start goes through `posix_spawn`: no fork, under the checks or
not. A file the system runs only through `execvp`, a script with no
`#!`, is started by its name as before: glibc's and macOS's `execvp` hand
it to the shell, and musl's, which a static build links, refuses it. And
`argv[0]` stays the name.

What still forks, by std's rule: a start on glibc before 2.24, and on
macOS one with a directory and a relative path, which the plan's name
with a `/` can give. A process group goes through `posix_spawn`'s own
attribute.

## What the library reads from outside is bounded in one form

A few bytes from outside could take a program's memory or its stack: a
line with no end, a gzip of a few kilobytes that inflates to gigabytes,
an archive, a response or an image whose header declares 16 GiB of
pixels, a document nested a hundred thousand deep. Each now has a bound,
and every bound has one form, by the maintainer's word: the call that
reads, or the one that builds what reads later, takes
`limits: <Name>Limits = <Name>Limits.Default`, a record of its module
whose fields begin with `max` and say their unit, with a `Default` that
writes each number as what it is and is changed with `with`. Where what
reads is configured by methods, as a gRPC service, its method `limits`
takes them: `App.grpc` belongs to `std.http`, which `std.grpc` imports,
so it cannot name `GrpcLimits`. A bound passed is an error that holds
the number, a variant `TooLarge(Int)` or the format's error, and shows
in one sentence everywhere: what passed it, the bound in a person's unit,
the field that sets it and the code that raises it, written by one
builder in the runtime that the library's Tondo reaches too.

The numbers: the HTTP client's whole reads, 2 GiB as .NET's, and
decompression in memory, 128 MiB, are the maintainer's, who took a line
of `readLine` at 1 MiB as proposed. The others were set under his
delegation: a gRPC message 16 MiB, four times what Go, Java and .NET take
by default, an image 512 MiB, an archive read whole 1 GiB in all until it
reads on demand; a server's body stays at its 10 MiB. The client counts a body once its `Content-Encoding` is undone, inside the
decoder, so a bomb stops at its bound and not after it filled memory.
`console.readLine` takes none: the console is the program's own input.
A line past its bound stays to be read, so a larger bound reads it from
its first byte. gzip and zstd fail with errors of their own, since
`io.IoError.TooLarge` could not say which of three bounds it was; the
regex splits `PatternLimitExceeded` into the three bounds it covered.

Nesting is `maxNestingDepth`, 128 in every format and the regex, 64 in
TOML under its parser's 80. A raised bound has a ceiling, what half of a
task's 8 MiB stack holds at what a level took in the worse of release
and debug, rounded down to a hundred: JSON 2300, CBOR 1500, MessagePack
1400, protobuf 1300, YAML 1200 (255 in flow style, its parser's),
GraphQL 1000, XML 700; TOML's is its parser's 80. A bound above it is
refused where it is used, never cut in silence. A case reads each format
at its ceiling inside a spawned task, so a frame that grows ends it. The
regex's nesting takes no stack, so it has none. A function that a
thread of C calls runs on that thread's stack, which may hold less; its
documentation says so, and a switch to a task's stack is measured later.

On 2026-11-23 the method went. It had been decided under the
maintainer's delegation, not by him; told that it was the one place that
departed from the form, he answered: "Quiero que el comportamiento sea
unificado e igual en cada parte de la biblioteca estándar." A service's
limits are now a field of `grpc.Service`, `limits: GrpcLimits =
GrpcLimits.Default`, which a service written by hand gives in its literal
or leaves to the default, and a parameter of what builds one: the
constructor generated from a `.proto`, `Health.service` and
`grpc.reflection`. `App.grpc` takes them with the service, as before, and
a message past them is refused on both sides with the one sentence that
raises it with `limits:`.

## A reduction takes out runs, and says when its time ended

The search's own test failed on an x86_64 macOS runner with an input of
31 characters saved where four brackets were expected. A reduction tried
for a text its two halves and the text without one of its first 32
characters, a round each, and every round starts a worker; that input,
three brackets at its start and one near its end, needed 27 rounds, and
its 30 seconds ended first, saving what it had reached. A wrapper that
made each worker start two seconds late made the same failure here at
will: 17 starts, 35 seconds, `"[[[ar a["` saved.

A text or a list now loses runs of its elements, of half of them, a
quarter and so on down to one, at each offset that is a multiple of the
run's length. Put in the corpus, where the search fails at once with a
variant of it, that input took 26 to 29 workers to reduce and now takes
10 or 11, and under the wrapper of two seconds it reaches the four
brackets in 22 to 27 seconds, every start of the search counted; every
element can go, where those past the 32nd could not. A reduction that its 30 seconds end says
so, in the report's text and in the JSON's `reduction_timed_out`, and
what it saves is the simplest it reached. The search's test holds the
smallest input unless the report says the time ended; a case reduces
that input, put in the corpus where the search finds it at once, and
holds how many workers replayed candidates, a count no clock decides.
A worker kept across the rounds would take the start out of each, a
larger change listed for the day rounds cost too much again.

## The inliner takes a function of cost 31

A call is inlined when its function costs at most `SMALL`, counted in the
statements and branches it runs unless it panics. That bound was 30, and
it is 31 now. At 31 it takes `json.numeral`, which `json.Value.decode`
calls and whose `Number?` it tests at once. Opened there, the test folds
into the code that makes the value, and json's `parse 1000 numbers` does
9.1% fewer instructions (time −15.7%, with the runs of four layouts from
59.88 to 64.03 µs). `parse object` does 1.5% fewer. No row of the
benchmarks or the examples does more past the bar. Programs grow by at
most 0.41% (logstat), and four don't change. Compiling costs the same:
bench/compile.to's 25 rows are within 5% of before, and the guard holds.
Four rows took 6% to 11% more time or cycles with the same
instructions: `mutex 4x1000`, `chars other`, `replace ascii` and
logstat's report. Measured
twice, each side alone in four layouts, every head's range overlaps its
base's and starts within 2% of the base's lowest: that is where the code
lies, not what it runs.

The budget was stepped before choosing: 31, 32, 36, 40 and 50, each built
and measured whole. From 32 the bytes grow faster than any row gains:
+1.7% for todo-api at 32, 2% or more in three projects at 36. At 40
`maxBy 10000` does 15.5% more instructions, and at 50 the chars rows lose
too, with sizes up to +14%. A wider budget for every call had already
been ruled out by the band from 32 to 120 measured whole: rows gained up
to 9% in instructions, three lost 22%, 72% and 95%, and the Tondo code
grew by up to 227%.

The number is a constant that happens to cross `json.numeral`'s cost, not
a design. The losses at higher budgets come from where a call is opened,
not from how big it is: `Iterator.sumBy` opened before its own calls of
`next()` leaves a call through a `fn` value in each turn of its loop, and
a loop opened into a test's body of 37 KB spills a pointer three times a
turn. The weighing of each call by what opening it buys is to take this
number's place. The maintainer approved this step alone: "vale esta bien
subir a 31 nada más".

regions/errors.to's `shouted` cost 31 and was opened into `main`, which
handles the error itself, so the case no longer held the refusal it is
there for. It now skips an empty name, which costs more. What it showed
is held by a case of its own, regions/opened_loop.to. When a function
whose loop passes a call's error on is opened into a caller that handles
it, the values each turn makes go in that turn's region. At a million
turns under TONDO_CHECK_REGIONS the peak is 16,716 KB, against 16,368 KB
at 30. The difference is the list of names, so no turn's text is kept.

## A benchmark gives its answer, and its test checks it

On 2026-11-23 a change to the optimizer made `iter filter sumBy 10000` do
73.8% fewer instructions, and nothing failed: the loop gave 0, and no row
of bench/tondo or of the examples checked what its body gave. 0 of the 90
rows did. The change was wrong, found only because its row was run as a
program and its answer printed.

`testing.bench` now gives the value of a run of its body made before the
timed ones (testing 10.4): `T` when the body cannot fail, `T ! E` when it
can. In a plain run that run is the only one; under `--bench` it is not
measured, so checking costs the measure nothing. A row reads
`assert(testing.bench("sum 1000", () => numbers.sum()) == 499_500)`, and a
wrong answer fails with both sides. `T ! Never` for a body that cannot fail
was tried and set aside: `== 499_500` then fails as a comparison of
`Int ! Never` with `Int`, and the warning on an unchecked text never fires.
The `?` that benchmarks wrote after such a body is now E1301, which says to
drop it and drops it as a safe fix; W1018 on an unchecked `String` says to
hold it with an assert. The benchmark `tondo dump test --bench` writes
discards its value and says so in a comment: the tool cannot know that a
call it lifted from a dump gives the same twice, and only an author can say
an answer is stable.

Writing this showed that `--compiler` compared rows whose test failed on
one side: the other `tondo` saved its rows whatever its tests did. A side
now saves only rows of tests that passed, a row whose test failed is not
compared, and with `--compiler` a row the other `tondo` has no measure of,
as its test failed there, is listed apart and fails the run.

Every row holds the value main's release compiler gave, and bench/go's
where it computes the same thing: 61 of the 79 rows of bench/tondo give
Go's answer, which a comment says. A large value is held by a summary, its
length and some of its parts.

## A release ends what thread knows of a payload

Thread folds a read of a known variant's payload into the local the
payload was made of. It counted a `release` of that local as a use, so
the fact outlived it: a read after the release read a local whose value
was gone. On 2026-11-23 a change that let thread follow copies made
`Iterator.sumBy` over records with a text give 0, as `l6.v1.0` became
`l25` after `release l25`. A release now forgets the payload of every fact
that names the local, and keeps the variant, which is all a test needs;
a copy of the local is no longer known as one.

Main gave no wrong answer before this, and that was today's lowering,
not a promise. Nine shapes were tried, written in `main` and as
callees opened into it: `some(x)` is built in a temporary whose
component is released after it and reaches the tested local through a
copy, which thread did not follow; a `T ! E`'s variant is the tested
local's own once elide removes the copy (`l5 = variant 0(l25)`), and
thread already reads its payload as `l25`, but nothing releases `l25`
before. Nothing keeps those two apart but how lowering writes each, so
this is what makes main sound. `tests/cases/run/released_payload.to`
holds both shapes with their answers.

## The MIR is checked for a read after a release, and a restarted frame is done with

A debug build of `tondo` now refuses MIR that reads a local, or releases
it again, after a `release` of it on a way that gives it no value of its
own between (`verify.rs`, after lowering and after each pass). On
2026-11-23 a change to `thread` that read a released local ran to its end
in a debug build and passed its benchmark as 74% fewer instructions while
it printed 0; this check stops that change at the pass that writes the
read, naming the function. A release of a local no path to it may have
assigned is no such read: a failing `assert`'s message is made only on
the way that panics and released, holding zeros, on the way that passes.

Its first run over the cases, the benchmarks, the examples and the
workspace's tests found 26 places, every one in a live build, and they
were a defect; a second run found two more of a smaller kind. A frame restarted on new code (`restart` under the
debugger) ran its cleanups, its releases and its `defer`s, and then called
its function again; that call's unwinding was made from the scopes the
frame still had, so a panic in the restarted code released the frame's
values and ran its `defer`s a second time, and a held panic went back
and released them again. A frame moved to its new code had the same flaw
where no `release` showed it: the new frame releases what it was given,
then the old frame's unwinding released it again. On main a restart whose
new code panics ran the `defer` twice and ended in SIGSEGV. Reachable only
in a live build, when the restarted or moved function panics; under a
`recover`, memory freed twice.

The calls that take over a frame are now made with nothing of it: a panic
there goes on to the frame's caller, past a frame that is done with, as
toolchain 7.10 says of `restart` ("vuelva ahí como con `return`"). The
restarted code holds its own panics, as any frame of a live build does.

The smaller kind: a panic held while a statement runs lets go of what the
statement made and starts it again, and an `assert` that then passes
releases its message's values on its way that passes, which held what was
just let go. A statement started again now zeroes each value it lets go.

Tests in live.rs hold the restart and the move that panic, a `recover` in
the restarted function, a fix that panics again waiting again, and a
panic held in an `assert`'s message. A release build makes the same code
as before (`tondo asm --all --compiler HEAD` over two examples and the
benchmarks' tests): both mends are in paths only a live build has.

The check had to learn three things the MIR cannot say by itself, each
held by a test in verify.rs: a release of a local no way to it may have
given a value releases zeros, as a failing `assert`'s message on the way
that passes; a cleared local holds zeros again, as does what a callee
that panicked was to give (`UnwindingOwn`); and a frame that comes from
the old code at a point brings, of the locals live there, those the
function itself may have there.

## A loop's head widens on what reaches it from before the loop, settled

prove learns the bounds of a function's integers by going over its blocks
until what it knows at each one settles. At the head of a loop it widens
from the third turn on: it keeps only the facts the last turn did not
weaken, so that a counter that goes up does not take a round for each of
its values. The turns were counted from the first, whatever had come into
the loop from before it then. When the code before the loop had not
settled yet, as another loop whose sum is still read after it, the head
counted its turns on what it had been given early, widened, and lost for
every round after what the settled code gives it: a counter that starts
at one is never negative.

A head now counts its turns again when what reaches it from before its
loop changes. A way into a head from a block before it in the order of
the blocks comes from outside its loop. It still ends: what reaches a head
from before its loop changes only when the blocks before it do, the code
before the outermost loop first, then the heads of the loops around it,
each of which, past its own last count, only loses facts; so a head counts
again a bounded number of times, and widens as before past the last. The
limit of 40 rounds is unchanged: past it a function proves nothing, and
the second pass, with the bounds of sums, keeps the first's facts. The
dump of the MIR says so (`TONDO_DUMP_MIR`), and `prove_unsettled.to`, fifty
loops one inside the other, holds that such a function is still right and
proves nothing.

How it was found: decision 229 asked which commit moved `collatz 10000`,
15,373,496 instructions at 8044d9ff to 16,233,133. It was 662246a4, which has a benchmark
give its answer and its test assert it: `sum 1000000`'s total, before it
in the same test, is now read after its loop, which settles later, and
collatz's loops in the test lost that their `n` is never negative, so `n %
2` and `n / 2` kept their signed forms. `prove_loop_behind_loop.to` has
that shape in a program: a sum read at the end, then collatz's loops, with
the mask and the shift that the compiler of 03c77299 does not make.

Over the benchmarks' tests and the examples' tests the change only adds
proofs, and no remark is lost: collatz's mask and shift now also in
`test loops`, and `shuffled`'s two divisions now also in `test arrays`.
The most rounds a function takes go from 12 to 19, and the mean from 3.41
to 3.67. prove has no way to keep a check it drops as an assertion, so the
proofs it adds are held by the answers of the cases, the benchmarks and
the examples' tests, in every mode of the cases.

Measured against the release compiler of 03c77299, with the whole rule
and four orders of the functions: `collatz 10000` makes 14.53M
instructions where it made 16.23M, 10.5% fewer, and 5.5% fewer than the
table's 15.37M; its time, 784.5 to 887.8 µs over the four orders, is 3%
faster past every order, and Go's row is 981 µs and 8.86M instructions.
No other row moved by more than 0.4% in instructions, and every test
passed on both sides. `sortedBy 10000` reads 5.8% slower in time past
every order, at 0.3% fewer instructions and 5.2% more cycles: its
`mergeSort[(Int, Order)]` is the change's, 64 to 67 instructions shorter
in each of its three copies, so not where the code lies, and why fewer
instructions take more cycles there is still to find. At 1.39 ms the row
stays far under Go's 3.89 ms. prove's remarks over every case of
`tests/cases/run` on both sides were not compared, nor this row on each
side alone. Six of the twelve programs are smaller, by up to 0.21%,
and none is larger. Compiling is the same: no row of `bench/compile.to
--old` moved by more than 5%, the most being `server`'s build, 1.4% more
instructions, and `--guard` passes.

## A failed check keeps its registers first, by a direct call

A dump at a check that fails shows the locals its code still held, from the
registers that `tondo_rt_keep_registers` saves in the check's cold block.
The block widened and staged the panic's values first and called
`keep_registers` after them, and on aarch64 the call went through the GOT,
whose address a scratch register takes before the call. A local that the
register allocator kept in one of those registers would be dumped with the
value written over it. `keep_registers` is now the first thing a cold block
does, and a call of the runtime that keeps every register is colocated: a
direct `bl` on aarch64, as the glue's and a latent site's already were.

It was found through another session's optimization work, PR #51 (its
commit 4dad11c9, whose change is this one): a change of allocation there
made observe's `a_release_dump_keeps_what_a_failed_check_held` fail on
aarch64. On main no program showed a wrong value: picks.to, a bounds check
that fails with `sum` and `pick` live, dumped both right on aarch64 under
Linux, with main's aarch64 tondo under emulation, and under macOS on the M2.
Whether a value is lost is the allocator's choice, so the test holds what
rules it out: every call of `keep_registers` in the program is a direct
`CALL26`, and the locals live at each failed check are where the bindings
say at that call. The allocator then chooses other registers in some of
the code that does not fail, as the cold block's values live differently:
in kvstore, eleven functions changed, each by the same number of
instructions or one to four fewer.

## A benchmark's value comes from a run after the measured ones

Since a benchmark gives its answer (662246a4), the run whose value
`testing.bench` gives came before the measured runs, and its value lived
across their loop to be given after it. In a body the inliner opens into
the test, that value took a register from the code measured:
`map filter sum 10000` went from 373,588 instructions a run to 383,522,
one more an element as its loop reloaded from the frame, and
`numbers map filter sum 10000` with it (decision 229 found the commit). The
run whose value the call gives now comes after the measured ones and is
not measured; a measured run that fails ends the benchmark with its error,
with no run after it; in a plain run it is still the only one. The test
`last` holds the order: a body that counts its runs gives their whole
count under `--bench`, where with the value's run first it gave 1 of
15,178,217.

Measured against main's tondo, d56a1d88, by instructions over every row and
example, every answer checked on both sides: `map filter sum 10000` runs
in 373,586.6 instructions, where 8044d9ff's sources with their own compiler
give 373,588.2; `numbers map filter sum 10000` in 373,645.3 for 373,589.2,
56 a run, a cost of the run and not of its loop; both 2.6% fewer than
main. No other row moved past 1%, and `callback 1000`, measured alone over
four orders of the functions, not at all. The other way, the measured loop
compiled apart so that a row's code does not depend on what else its test
holds, moves every row's base and is left to weigh with the next table.

## The numbers a panic keeps are found once for a function, over those it keeps

Main's CI went red on the musl job of x86-64 at 57ba41c7: the watchdog of
tests.sh ended the cases' binary at 1,806 seconds, with a debug `tondo
build` of yaml_tagged.to asleep in a futex, and PR #53's CI showed the same
on tensor_definitions.to. A loop of 807 builds of those cases alone on the
runner never stopped (run 45696413944); looped as the job runs them, the
cases' binary beside the testing binary, the build that outlived five
minutes was tensor_definitions.to at `--cpu x86-64-v3`, from
`vectors_at_the_level_of_avx2` (run 45709541276). Its main thread and two
workers waited in a futex, and the third computed: the code generator's
`keep_numbers`, before a panic the program wrote, ran the analysis of what
each block's end finds assigned over every block and every local, with a
vector for each block in each round, again at each of the function's
panics. That `main` has 2,491 blocks, 27 panics and 1,549 locals.

The analysis now runs once for a function, at its first panic, and
follows only the locals the panics keep, at most 64, as a mask for each
block: what costs a function is its blocks and statements. That build
takes the debug tondo 5.3 s where it took 40.4 s (its code generator
0.46 s where it took 35.5 s), and the release tondo 8.1 G instructions
where it took 64.6 G; the code that comes out is the same, listing for
listing, for the two cases and two examples, at the default level and at
x86-64-v3. yaml_tagged.to's build is not slower by this (1.23 s and 1.21 s):
main's cut on it was the binary at its limit, and that build only what ran
at the cut. In the green musl jobs before, the cases' binary took 1,099
to 1,806 seconds against the watchdog's 1,800, so the job had no margin;
in the job's container on this machine of 32 cores the binary takes
172 s with either compiler, as the test of the vectors runs beside the
cases and ends before them: past a minute with main's compiler, under it
with this one. On the runner's four cores that minute is the cases'; the
next runs say how much of the margin it gives back.

A test holds the masks to the analysis as it was, on a join where one way
assigns, a loop whose way back reaches a block before the assignment, a
parameter given at the entry, blocks nothing reaches and more than 64
locals. The project bench/compile generates has a function with an
assert at each line, as many as its units, so that the Nightly's `--guard`
fails if a function's checks cost more than its length: with main's
compiler the project of 200,734 lines did not build in 15 minutes where
the one of 26,035 took 7.8 s; with this one they take 34.9 s and 4.2 s.
The watchdog of tests.sh now writes, before it ends a binary, each
thread's call and wait and the open files of every process of its tree,
which is what told the computing worker from the waiting ones here.

## A revision's tondo is built from its own code, and a comparison names both

`tondo compiler <revision>` built every revision in one target, from a
tree `git archive` wrote with the commit's times, so cargo could find a
revision older than the last one it built already made and give that
tondo for it: three revisions of piece 1's series were one executable,
and the measures that compared them compared nothing. A revision's files
are now made newer than any build before cargo runs, cargo's word that
the executable was already made for another revision is refused, and
each tondo kept in the cache has the record of its build, its revision
and sha256, checked at every use: one without it is built again. A
comparison with another tondo, in `tondo test --bench`, `tondo asm`,
`tondo optimizations` and bench/compile's `--old`, first says which two
it compares, by revision and sha256, and refuses one tondo against
itself unless `--same` asks for it; the report of a measure keeps both
sha256s. The Nightly builds the revision before the last change to what
a release build reads, then HEAD, then that revision again in the same
cache, and fails if the last build is not the first, byte for byte, or
is HEAD's; a pair that builds the same tondo is passed over for an older
one, three times at most. bench/README.md says how a long measure of the
compiler goes, the identities first.

Of the tondos kept before, those of 5dd3268a, 03c77299 and 57ba41c7
were the same bytes as their builds in a fresh target. Numbers recorded
before 2026-11-26 against a base other than those three cannot be
checked by their executables.

## Piece 1 of another session's speed work goes in by its parts

The compiler's and the code generator's part of pull request 51 goes to
main as eighteen commits over 4e16e54e: thirteen changes of the code, each
with the case or the test that holds what it does, the mend of the dump
table one of them made slower to write, two pages and a case whose
listings the changes moved, the test owed for cases without regions, and
bench/compile's check of the clock. Each change is weighed below; this is
the whole, measured against main with both tondos built fresh by the tool
of the entry above (head b5530f8b, sha256 6b7e16d4…; base 4e16e54e,
sha256 9d61ffbc…), every row checking its answer on both sides.

Of the 90 rows of bench/tondo and the examples, in four orders of the
functions each, 23 are faster and none slower. 26 run at least 1% fewer
instructions: `chars other` 61.9% fewer, `numbers iter map filter sum`
41.7%, `iter filter sumBy` 30.3%, `sum lines` 23.1%, `countBy` 19.7%,
`parse object` 17.6%, `parse 1000 numbers` 16.6%, the two `map filter
sum` rows 13.4%, `build tree` and `groupBy` 12.6%, `count words` 12.5%;
of the examples, warehouse 7.6%, sitegen 6.4%, kvstore 5.9% and chat
5.3%. None runs more than 0.8% more (`spawn 1000`). The executables of the
examples are 1.26% smaller, the runtime's code is the same in its 1961
functions, and the generated projects build with 2.8 to 3.5% fewer
instructions in the same time. `chars ascii` runs as on main, 10.0k
instructions: the gain of the way laid out apart is lost to a copy
regalloc2 puts on the loop's way back, which is step 3's first piece.

Against Go, on default builds in the environment of 55 variables
bench/README.md gives, 65 of 77 rows are at or under Go's time, where the
table at 25ff8924 had 59 of 75, and the five rows behind that the piece
moved are under it now: the two lazy chains, the characters other than
ASCII, `countBy` and `count words`. A build's parts grow with the
generated project as on main, IR 9.4× for 7.7× the lines against main's
9.5× over three builds each; the MIR's passes take 3 to 6% longer with
what the piece adds to them, and grow no faster.

## Checks for cancellation that inlining leaves with no wait before go

When inlining opens an iterator's adapter in one round and the closures
it calls in a later one, the check for a cancellation after the outer
call stayed, though nothing that waits was left before it. Which
functions may wait is worked out again after inlining, and a check that
no wait reaches is dropped and said at its call, as the remark that names
a check dropped (`unchecked`), which `cancelled_checks_dropped.to` holds.

## `prove` moves a range by a step it bounds

A local that grows by a value whose bounds `prove` knows, as a UTF-8 step
of 1 to 4, kept no facts after the step: only a constant step moved them.
The facts now move by the step's bounds, each side by its own, and a
text's byte length is bounded by what its allocation leaves past its
header, the largest integer less 16, so a count of a text's characters
cannot overflow. `checks_say_why.to` holds it, and the guide's page on
performance and the case of the library's code at the call were written
again, as the checks they showed went.

## A map's entries and length are read in line

The entry a key found, the entry a loop is at and a map's length were
each a call of the runtime, and so was the check that a map is the only
reference before one of its entries changes in place: two calls at each
`counts[word, default: 0] += 1` besides finding the key. The code reads
them where `MapObject` keeps them, whose offsets the runtime asserts at
compile time, and checks the count as for an array, calling the runtime
only to copy a shared map. `map_entries.to` holds a shared map, a map
inside another and a `var` parameter.

## A checked count chooses what it adds

A loop that adds to a total on some turns only, as a filter followed by a
sum, kept a branch on the data each turn. Adding zero never overflows, so
`if cond { total += value }` adds `value` or zero, chosen with a
`select`, and the check runs every turn without failing where the way that
adds would not have run. This narrows the first choices' rule that a way
computing nothing beside one that checks stays a branch: for an addition
or subtraction into a value from before the branch, the check costs
nothing more as a choice. The ways are also followed through blocks with
parameters one way reaches, as the e-graph leaves them, past pure values
nothing uses, through up to 24 blocks, and a pure value both ways compute
is taken once. Measured alone, the head against the head without it,
both fresh: `numbers iter map filter sum` 20.0% fewer instructions and
`iter filter sumBy` 2.9%, nothing else beyond 0.8%.
`select_accumulations.to` holds what a choice must keep.

## A way that calls is laid out after the rest

A branch whose next block starts a way that calls, and whose other way
calls nothing, jumped over the calling way on the path that calls
nothing: the ASCII path of `String.chars` took a jump each character to
skip the decoding of the others. Such a way, reached from the branch
alone and coming back to where the other goes, is now laid out after the
function's blocks that are not cold; never the entry, nor a target of an
indirect jump, nor a way a cold block comes back into. The ranges where a
dump, a logpoint or a breakpoint finds a value were computed in the order
of the blocks and are now computed block by block: a logpoint on a line
of such a way read nothing, which `a_logpoint_reads_a_way_laid_out_apart`
holds. A call is what `MachInst::is_real_call` says, so a patchable site
is not one.

## Functions lie after their callers

With no `TONDO_LAYOUT_SEED`, a Release build lays each function after the
first that calls it, depth first from `main`, then the program's other
functions and the glue: the same order for the same program, where the
order of numbering put a function far from what it calls and moved every
function after one that was added. A seed gives an order of its own, so
`--layouts` measures the code without this order, and the order is judged
on default builds. Without the alignment below it lost: 6 rows faster and
18 slower, `chars ascii` 63% slower. With it, the default builds of the
head with and without the order: 11 faster, 8 slower, the median time
0.3% lower, and the head's default build inside or under the spread of
four random orders of the build without it on 66 of 78 rows, where that
build's own default sits on 55. The one row that stayed behind,
`broadcast 256` at 11.6 µs against 10.3–10.5, runs the same cycles on
both sides and has two speeds by the core's clock, which both builds show
pinned to one core: not the order's. The order made the dump table
slower to write, which the entry on that table below mends.
`a_release_build_lays_a_function_after_its_caller` holds the order.

## A release after a move on every way goes

A loop that took the text out of an option, a result or a record each
turn still released the local it came from, a call that found zero. A
release build drops the release of a local whose whole value, or its one
counted part, moved out on every way to the release with nothing written
to it since, and the zero the move wrote when nothing reads the local
after. It is sound for what writes a local in the MIR: no terminator
does, a `var` argument goes through a loan the analysis stops following,
a boxed part sits inside an inline value so the local is never the box,
and one that moves out leaves its box to release,
and a reload of a frame forgets all. Measured alone, both fresh: `sum
lines` 23.1% fewer instructions, `parse object` 17.6%, `parse 1000
numbers` 16.6%, `build tree` 13.0%, `reprice order` 9.7%, `decode
struct` 9.1%, `decode 100 structs` 4.1%, `json 64x100` 3.0%; `groupBy`
1.1% more. The cases run with regions, where a release the pass should
have kept leaks nothing the leaks' check sees: a mutant that took one of
two counted fields for the only one passed `moved_released.to` and failed
it built without regions, as a test now builds it. Every case built
without regions under the leaks' check is owed as a test of its own.

## A text's characters are decoded in line

A character of more than one byte was a call of the runtime, and the
iterator then decoded it again to learn how far to step. The code decodes
two, three and four bytes where it reads them, as a `String` always holds
valid UTF-8, and leaves the runtime a short text's characters and an
offset inside one; `CharIterator` steps by the first byte alone.
`chars_in_place.to` holds the first and last scalar of each width.

## Pure values nothing reads go

Inlining and splitting leave values nothing reads, as a field of a split
record the code never uses or the character a loop that only counts is
given, each with its instructions, a decoding among them. After `split`
and `borrowed`, a release build drops the assignments of locals nothing
reads, retains, releases, lends or returns, when what they compute cannot
fail or act. A binding the program named, a parameter, what a dump or a
breakpoint shows of an inlined call, and a function with points of a live
build stay as they are. Measured alone, both fresh: `chars other` 34.0%
fewer instructions; `chars ascii` 12.3% more, the same MIR but for two
dead values, as the count needs a register that survives the exit's
release call and regalloc2 copies it on the loop's way back, where the
decoding's cold call kept it in one before. That copy is step 3's first
piece: regalloc2 is not Tondo's copy, and the exit's call could keep the
registers instead. `a_loop_that_reads_no_character_decodes_none` holds
it from the machine code.

## Two tests of a range are one

`i < 0 or i >= n`, as the iterators' bounds test an index, was two
comparisons and two branches. When the second leaves the same way as the
first and `prove` knows the bound is not negative, the two are one
comparison of `i` without its sign, as a negative `i` is past every bound
then. What `prove` showed past them still holds, being reached only when
`0 <= i < bound`. The dump of the MIR marks the comparison unsigned and
says where it fused. A bound proven not negative by an early return, as
in `inside(i, limit)`, does not fuse yet.

## A product by 2 is checked by its addition's flag

A checked product by a constant tests the other factor against the range
whose products fit, which on x86-64 needs both ends as constants of 64
bits. By 2 the factor added to itself gives the product and, by its
flag, whether it overflowed. The panic's message names the factor as
before, found again on the cold path. It is built where the compiler
chooses how a product by a constant is checked, not as a `Tondo:` rule:
the test of the range is the compiler's own construction, and the e-graph
rewrites no instruction of two results. `doubled_overflow.to` holds each
side, sign and end of `Int`, `UInt` and `Int32`.

## Divisibility by a constant is tested by its inverse

`x % d == 0` by a constant that is not a power of two computed the
remainder to compare it with zero. It is now a product by the inverse of
`d`'s odd part, a rotation by its power of two and one comparison, signed
or not, for `Int`, `UInt` and the integers of 32 bits; the remainder is
still computed for any other use. A division or a remainder by a constant
other than zero, or other than -1 when signed, no longer tests the
divisor for zero nor the dividend for the least value. A unit test holds
the inverses, and `divisible_by_constant.to` every answer against
`x / d * d == x` over a range and at the ends of each type. With the
product by 2, it gives the two `map filter sum` rows their 13.4%.

## The dump table lists functions in the order they were declared

The dump table, deflated as only a dump reads it, listed the functions in
the order they lie in, after their callers since the order above: the
copies of a generic function no longer sat together and deflate searched
longer for shorter matches. On a project of 25,022 lines the part that
writes the object, on one thread, took 735 ms where it took 575, and the
build 3.6% longer by the clock with fewer instructions. The table lists
them in the order they were declared, by their numbers in the trace table,
by which a dump reads them. bench/compile's `--old` now names the build
rows whose clock grew more than 3 points over their instructions, with
the parts that grew, and fails when a part grew in both larger projects:
tried against the series without this mend, it named the four rows and
`object`, 25 to 29% longer.

## Functions and loops start on 32 bytes

Where a short loop lay decided its speed: one whose turn crossed a line
of 32 bytes was fetched in two, and a change anywhere moved every loop
after it. A Release build starts each function on 32 bytes, and the first
block of each loop that is not cold, padding the code before it with
no-ops that a jump most often skips. Measured with and without it, both
fresh, in four orders of the functions each: no row faster and one
slower, the profiler example by 6.3% with level instructions; 7 rows of
89 spread more than 10% over the four orders against 11 without it, and
17 more than 5% against 26, the median spread 2.4% against 2.8%; the
examples' executables 0.22% larger. It goes in for the spread, which is
what a measure of a change can trust, and the order above needs it.
`a_release_loop_starts_on_32_bytes` holds a loop's jump back on 32 bytes.

## A series measures each commit with its own tondo

Piece 1 of pull request 51 was measured commit by commit by hand, over a
night, and three of its revisions turned out to be one executable that
nobody had checked. `tondo test <projects> --bench --series <base>..<head>`
does it in one command, in the shape the maintainer approved. Each commit
from base to head along head's first parents that changes what a release
build of tondo reads gets its `tondo` from `tondo compiler`, with the record
of its build; a commit that changes none of it is its parent's `tondo`, said
and not built, and two revisions that give the same bytes are measured
once. A build that fails stops the series before it measures, and so does
one benchmark of each project run first with every `tondo`. Every `tondo`
measures the same sources, the projects where the command runs, once: the
measure is kept under the `tondo`'s sha256, the sources' sha256, the
options, the environment's `TONDO_*` and how many variables it has, on
which the rows that start a program depend, and the machine (processor,
kernel, C library), and a series run again takes it from there and says since
when. Only a measure whose tests all passed is kept: one that failed for
a reason of the moment would otherwise fail every later series over that
revision without running it. A step says the benchmarks that moved against the commit before, by
their instructions, half a percent or more, and their allocations and
bytes, which repeat from run to run, with their two times and no verdict;
and the size of the tests' executable. The whole, head against base in
turns with `--layouts`, judges the time, and each benchmark it calls
regressed is put down to the step that grew most what it regressed by,
its allocations, its bytes, or its instructions for its time, or to
none, when where its code lies moved it. A test that fails with a revision
leaves its benchmarks without a measure there and fails the series at its
end, naming it.

Run on 4b90a0f6..7fe55201 over bench/tondo's arrays, both `tondo`s built
fresh: `map filter sum 10000` 353.5k to 323.5k instructions (-8.5%) at
the divisibility by an inverse; run again, both measures were kept. The
Nightly runs it twice over the last change to the compiler, the second
run taking every measure from the cache. Left out until asked: the MCP
server's `test` tool, and the compile times of each step.

## Text is checked for UTF-8 a vector at a time

Where the runtime makes text of bytes it was given, a file, a stream, a
process's output, CBOR, protobuf, JSON, a URL's bytes or
`String.fromBytes`, it checks them with simdutf8 0.1.5, MIT or
Apache-2.0, rather than with Rust's own validator, a byte or a few at a
time: AVX2 or SSE 4.2 on x86, chosen as the program runs, NEON on
aarch64, simd128 on wasm32, and Rust's own elsewhere.

No row of bench/ read a large text whole. Three that do were added on the
maintainer's word of 2026-11-26, each about a mebibyte, and they decide
it. Measured in the environment of 55 variables, two rounds each, with
main's tondo and with the piece's before and after this change; Go in
six samples, whose collector, with a mebibyte allocated at each run,
moves its time from one run to the next:

| Row | Before | With simdutf8 | Go |
|---|---:|---:|---:|
| texts/fromBytes ascii | 32.3 µs, 563.9k instructions | 24.4 µs, 252.6k | 35.0 to 58.8 µs |
| texts/fromBytes other | 486.8 µs, 11.41M | 60.7 µs, 972.9k | 52.3 to 73.2 µs |
| files/readText | 538.0 µs, 11.42M | 117.8 µs, 983.0k | 140.3 to 236.5 µs |

Without it, the text of other scripts takes seven to nine times Go's time
and the file two to four; with it both are at or under Go's. Three of the
places then take the bytes as text unchecked, so
`simdutf8_answers_as_std_does` holds simdutf8 to Rust's validator both
ways, at every place of a block of 64 bytes, across a block's end and the
text's, among characters of one to four bytes.

## A child gets the system's environment while it is the program's copy

A start of a program copied the whole environment twice, the program's
copy into a list and that list into std's: about seven allocations and
three thousand instructions a variable. A child now inherits the system's
environment as it is, with nothing copied, while that is the program's
copy byte for byte, entry by entry and in order. The copy keeps the
system's entries as they were when it was read from them, and again after
`syncNative`, and a start compares them. Once the program changes its copy,
or the system's differs from it in any byte, as C code may make it, the
child is given the copy, made once and again only after a change, until
`syncNative` makes them equal again (standard library 14.3.5). Bytes and
not pointers: musl's `setenv` may put a new value where the old one was,
the BSDs' may write it over the old, and C code may write over a string it
gave `putenv`. A system environment with an entry without `=`, or a name
twice, which the copy cannot hold, is never taken for the copy. The child's
environment and the `PATH` its program is looked up on come from one hold
of the copy, so that a start beside a change takes all of one or all of
the other.

The two rows that start a program, against main and against Go, in the
table's 55 variables and in 200, as a session's shell has:

| Row | Variables | Allocations, main → now (Go) | Instructions, main → now | Time against main | Tondo/Go |
|---|---:|---:|---:|---:|---:|
| processes/true by name | 55 | 477 → 21 (47) | 173.5k → 14.3k | 5.6% less | 0.95× |
| processes/true by path | 55 | 468 → 19 (34) | 170.0k → 13.0k | 3.5% less | 0.94× |
| processes/true by name | 200 | 1,540 → 21 (47) | 647.1k → 22.9k | 14.2% less | 0.90× |
| processes/true by path | 200 | 1,531 → 19 (34) | 643.0k → 21.7k | 13.4% less | 0.91× |

A start now costs the same whatever the environment holds, and allocates
less than Go's, which copies it; the rest of its time is the kernel's
start of the child, which this does not touch.

## Piece 2 of another session's speed work goes in by its parts

The library's and the texts' part of pull request 51 goes to main as ten
commits over 525879a0, after the two mends of `--series` it showed were
needed and the three rows that read a mebibyte of text whole. Each was
measured by `tondo test --bench --series` over bench/tondo and the eleven
examples, in the table's 55 variables, each commit with its own tondo; the
whole, head a9dd4a58 (sha256 ca13170b…) against main (sha256 28c2b8e7…),
in four orders of the functions each. The tondo of the push's head, after
a comment of `series.rs` changed its words and not its lines, is sha256
4780fc8b…: of its sections only the build id and the names of its
symbols differ, which LLVM suffixes with a hash of each module and so of
its source file; every section the program loads is the same bytes. Each commit, by what the series
said it moved:

- A URL's parts encoded and texts cut by their bytes: `1000 commands` of
  kvstore 23.8% fewer instructions, `links of a page` of linkcheck 37.2%,
  notes' search 6.5% and 3,621 allocations a run to 3,221, sitegen 3.2%
  and 7,784 to 7,630, logstat 3.1%.
- A text's reader where the text is, and a line's end by memchr:
  `programs/sum lines` 27.7% fewer instructions and 5 allocations to 1;
  `net/echo` 2.1% more and `net/tls echo` 1.2%, which the commit of the
  case a block at a time gives back, a short read looking for a line's end
  byte by byte.
- Texts searched by memchr and their case changed where they are made:
  `replace other` 37.1% fewer instructions, `replace ascii` 16.3%,
  `toUpper other` 1 allocation to none and 8.4% more instructions, which
  the next but one takes back; kvstore 4.6%, todo-api 3.8%, linkcheck and
  logstat 2.9%.
- The child's environment, as the entry above says.
- The case of a text outside ASCII a block at a time: `toUpper other`
  147.9k instructions to 66.5k.
- EPERM taken as EACCES on `PATH`: nothing moved.
- A short line's end eight bytes at a time: `sum lines` 375.4k
  instructions to 299.7k.
- Fewer arrays and locks in protobuf, regex and sql: todo-api 9,221
  allocations a run to 8,916 and 6.2% fewer bytes, linkcheck's regex
  1,689 to 1,489, profiler 2.8% fewer instructions. Its fromWide, its
  query's text and SQLite's parameters were left out, as they made more
  allocations than main.
- UTF-8 checked by simdutf8, as its entry says.

The whole: of the 93 rows, every test passing with every revision, 13 are
faster and none slower: `fromBytes other` 87.5% faster, `files/readText`
77.9%, `toUpper other` 52.2%, `sum lines` 35.5%, linkcheck 34.0%, `replace
other` 30.4%, `fromBytes ascii` 26.8%, kvstore 21.5%, notes 9.3%, sitegen
5.9%, the two rows that start a program 5.6% and 3.5%, profiler 3.0%.
Allocations only fall. Two rows run more instructions, `toUpper ascii`
0.8% and `http/json` 0.4%. The tests' executables are 0.06% smaller in
all, each within 0.2%; bench/compile's 25 rows are within 5% of main's,
and its guard holds, a build growing 7.9 times in instructions for 7.7
times the lines.

Against Go, in the same environment, 70 of 80 rows are at or under Go's
time, where piece 1's table had 65 of 77: `toUpper other` from 1.05× to
0.51×, `sum lines` from 1.61× to 1.04×, and the three new rows at 0.40×,
0.77× and 0.66×. Two rows went
over, `loops/collatz` at 1.04× and `queries/iter filter sumBy` at 1.01×,
which the piece does not touch and the whole finds the same in four
orders, collatz from 750 to 884 µs among them: in this build their code
lies where it runs slower. Go's own times
moved by a median of 2.5% from piece 1's table, a dozen rows by more than
a tenth with the same instructions, as one run a row of Go gives;
docs/pending.md has the five runs that will steady it.

## The table runs Go five times, in an environment of its own

`bench/compare.to` ran each of Go's rows once, so the table's Go column
was one sample, and Go's time on a row that allocates much moved from one
run to the next with when its collector worked: the three rows of a
mebibyte gave 35.0 to 58.8 µs, 52.3 to 73.2 and 140.3 to 236.5 over six
runs, where Tondo's stayed within 2.1%. Go now runs each row five times;
the table gives their median, of the time, the allocations and the bytes,
and a row whose runs spread past a tenth gives the fastest and the
slowest beside it. Go's collector is left as it is, which is what Go
measures.

The rows that start a program move with the environment's size and with
the directories of `PATH`, as Go copies the environment at each start and
looks the program up through it. compare.to starts itself again, once, in
an environment that both sides inherit, whatever started it: `HOME` as
given, a `PATH` of the directory of the `go` it finds, `/usr/bin` and
`/bin`, then `dotnet`'s and `perf`'s where they lie elsewhere, `TONDO`,
and `TABLE_01` on of thirty bytes, 55 variables or as many as
`--variables` names, which its first line says. Started from a shell of 57
variables and a `PATH` of 20 directories, it gives the process rows the
table's 21 and 19 allocations, and Go's 47 and 34, where that shell's
`PATH` gave Go's `true by name` 63.

With five runs, Go's rows that allocate much are faster than one run said:
of the 80 rows of the table before, which gave 70 at or under Go's time, 65
are, `tasks/spawn`, `http/json 64x100` and `texts/fromBytes other` behind
by more than a tenth. The tables before flattered Tondo where Go
allocates. Two tables taken so, at 487a19d9 and at 3fd8917c, have Go's
times at a median of 0.998 of one another, three rows apart by more than
a tenth.

Rows whose run takes tens of milliseconds were to have three seconds; at
the table's one second the slowest, `maps/lookup 1000000 ints` at 40 ms a
run, takes some 24 samples within 0.9%, so every row runs on the same
second.

## Rows of large data

The rows worked on a thousand to a hundred thousand values, which stay in
the caches. On the maintainer's word of 2026-11-26, 21 more do the same
kinds of work at a size where caches, the allocator's large blocks,
regions that grow and Go's collector behave otherwise, each beside the
smaller row it scales, with its size in its name, both sides asserting the
same answer after the measured runs: `arrays/sort` and `arrays/map` of a
million; `maps/insert` and `maps/lookup` of a million ints, the second in
the generator's order; `queries/groupBy` of a million records by their
cents modulo 4096, as the customers are fewer than 4096; `texts/split
lines` (23,831 lines of 44 bytes), `replace other`, `contains` and
`toUpper other` over a mebibyte; `json/decode` and `json/encode` of a
mebibyte of 12,548 sales; `files/readLines` and `writeLines` of four;
`http/echo` and `net/echo` of a mebibyte; `hash/sha256`, `gzip/compress`
and `decompress`, `encoding/base64 encode` and `decode` over a mebibyte;
`regex/findAll` over one. Left out, as measuring a thing twice: the linear
scans the small rows already show, a lazy chain with nothing made, untyped
JSON, hex, a file written whole, which renames where Go's does not, and
the variants over TLS.

At their first table, 8 were behind Go by more than a tenth: `net/echo`
11.7×, `encoding/base64 decode` 42×, `gzip/compress` 4.0×, `base64 encode`
2.3×, `maps/lookup` 2.2×, `files/readLines` 1.8×, `writeLines` 1.4×,
`texts/split lines` 1.2×. The changes after them in this push took base64
and gzip in; what is left of each is in docs/pending.md.

## A large file is read straight into its text

`fs.readText` read a file into a buffer of the heap, checked it, and
copied it into its text: a mebibyte read was two, one of them on the heap.
A file of 64 KiB or more is now read into the text itself, built where the
caller keeps it, in its region or on the heap, by the descriptor into the
text's room by its address, and checked as UTF-8 where it lies. The text
is made on the task's thread, so it takes a second call of the host, which
waits for its work even when the task is cancelled, so the room cannot go
while the host writes it. Each call of the host makes two allocations,
for its work and its wait: the large way makes 5, two calls and the path,
where the small one makes 4, one call, the path and the buffer, which is
why a smaller file is read and copied in one call as before. With both
tondos built for release, `files/readText` takes 11.2% less time with
10.4% fewer instructions, and puts 243 bytes on the heap where it put
1,048,645.

## Base64 is read through a table

Base64 found each character's value by a search of its alphabet, and the
library reads a text twice, to check it and to decode it: a mebibyte took
32.8 ms and 605 million instructions, 42 times Go's time. Each alphabet
has a table of every byte's value, and the encoder writes three bytes as
four characters at a time: decode 1.52 ms and encode 0.54, against Go's
0.78 and 0.74, with 92.8% and 74.8% fewer instructions. Two tests hold both
to the code before them. The check and the decode stay two passes: a
native gives one value, so the bytes or the offset of what is wrong would
take an object and three natives, as gzip's do; a decode of four
characters checked at once is the smaller thing to try.

## gzip is written and read by zlib-rs

The runtime's gzip and deflate, of `std.gzip`, of HTTP's bodies, gRPC's
compression, dumps and recordings, went through flate2 with miniz_oxide,
its default backend. It now builds with flate2's `zlib-rs` feature: zlib-rs
0.6, under the Zlib licence, a port of zlib-ng to Rust with vectors, a
feature of a library the runtime has, as simdutf8 was. On `gzip/compress
1MiB` it takes 7.75 ms where it took 16.1, against Go's 3.96, and
`decompress` 0.50 where it took 0.74, against Go's 1.56. It writes more at
the same level, as zlib-ng weighs size against time otherwise, and more
than Go:

| Level | zlib-rs | miniz_oxide | Go |
|---|---:|---:|---:|
| 1 | 291,507 | 244,071 | 194,943 |
| 6, the default | 131,987 | 121,275 | 127,166 |
| 9 | 120,907 | 119,569 | 117,168 |

The default level was weighed and kept at 6: a program gets its answer in
half the time for 8.8% more bytes, and one that wants the old size asks
for 9, as small as miniz_oxide's 6 in a fifth less time. A level is the
library's own scale, and the specification promises none of the bytes it
writes. The maintainer: "Lo hacemos así". A test holds that gzip written
before reads as it did, and that what zlib-rs writes at levels 1, 6 and 9
inflates with miniz_oxide's own inflater, with gzip's checksum and size.

## Only a worker the runtime added retires

A retirement becomes owed in three ways: the task of a worker that got
another beside it leaves it, a call of C that another stood in for
returns, and a task a tool held goes on. Any worker but the main thread's
used to pay it, whichever looked first, and the main thread's worker woke
one before it went to sleep. Now each worker the runtime starts, beside a
held one or in the place of one in C or held by a tool, says so, and
only such a worker retires: the workers left are the ones the program was
given. It says so on its own thread, not in its slot, as the slots are
1,024: past them a stand-in has none, and still retires
(workers_past_the_slots.to); and a worker that starts takes the slot of
one that retired ("Take the slot of a worker that retired for one that
starts"), which may be given. Each of the three adds its worker under the
queue's lock as it comes to owe a retirement, and a thread that cannot
start is a fault of the runtime, so a retirement owed always has an added
worker alive to pay it, with no order of who pays which.

The wake goes where the retirement becomes owed: to the workers the
runtime added that sleep, and to the worker in the network's wait if it is
one, since "The given and the added workers sleep apart" (before, to every
domain with a worker asleep and to the worker in the network's wait), and
again from a worker that retires leaving more owed. A worker that lets its mark go as
its task leaves wakes them too, added or given, as it runs its next task
before it looks again. One that looks at the network's events between
two tasks, letting the queue's lock go to do so, looks again from the
top after: a retirement owed meanwhile, whose wake found it awake, is
read there rather than slept on. Not while exploring orders, recording
or replaying, where no retirement is owed and the top would turn the
clock and take the recorded signals twice in one pick: a run given its
choices asked the clock once more at every sixty-first pick, an order
more for `--schedules all` and an `at:` string of another build led
elsewhere (scheduler.rs holds it). The main thread's wake before it
sleeps is gone. A given worker is not woken for it; one that cannot pay
wakes nobody for it on its way to sleep,
so two given workers never wake each other in turn, and the tasks' own
wakes (`waking`, `SEEKING`) are not touched. The model in
testing/models/tests/retire.to holds it, with a call of C that returns
while a given worker sleeps and the added ones compute: the workers come
back to their number once the added ones come back to their loop, and
none looks again and again for nothing. It shows both mends above
needed. Without the wake at the exit of a worker the runtime added,
a stand-in marked as its computation ends lets the mark go and runs the
next one, woken beside it, with no look, while the worker put beside it
waits for the network's events with the retirement owed. Without the look
from the top after a pick's poll, a worker put beside a held one claims
the network's wait with the task queued, the one put beside the other
takes the task, and the held ones end and owe their retirements, whose
wakes find the first in its poll. The other pays one, and the first then
waits for the network's events with the second owed. In a run, a seed of
`TONDO_RT_STALLS` may stop a worker in that window, after it lets the lock
go and before it polls (`Point::Pick`). No run showed either line needed:
with each taken out alone, the sixteen workers' cases passed in debug,
plain and under six seeds of stalls, ten rounds each. What holds each is
the model's variant, and the ninth rule over the cases' runs under
stalls, which would name a retirement left owed while an added worker
rests; no test fails by itself without either.

Three threads work `until` something, and none is added. Two run only
under the explorer, a recorded run's stand-in and a call of C's thread,
and leave only as the runtime stops, as every worker does then; they owed
nothing before either, as exploring, nothing marks a slot, stands in or
steps aside, so no retirement is owed before `unload`. The third runs in
a plain run too: the main thread after a panic, when it is the only
worker, runs the other tasks' cleanups until none is left (`run_main`).
It works as a worker other than the main thread's, so before, a
retirement owed during the cleanups, by a call of C stood in for or a
held task with a worker put beside it, could take it out of its loop
with cleanups left to run. It is a given worker now, and never retires.

Two consequences a program may see. A worker put beside a held one may
outlive a stand-in while a retirement is owed, and gets none beside it
until it pays: 16.14 promises counts, not which thread leaves. And the
worker in the network's wait, which the monitor tells to look when tasks
wait and no worker sleeps, takes one of them as a woken worker does. So
while every worker computes and tasks wait, none waits for the network's
events; and once it has taken the only task that waited, none waits, the
monitor rests and puts no worker beside a held one, and no pick looks at
the network with the queue empty. The events are then read by the first
worker whose task leaves it, rather than as they come. The tell stays:
without it, a task woken beside a held worker while the only worker not
held waited for the network's events waited for their next one.

## The checker names a retirement lost

Two of the checker's rules held the count of workers: never more than
twice the program's number, those standing in aside, and never fewer than
it, those owed retirement counted as gone. Neither saw a worker too many
for good, so a case that lost a retirement hung to its bound, as
workers_seeking.to did once in 22,180 runs on arm64. An eighth rule
counts it. Every worker past the program's number is added under the
queue's lock with what it is for: a mark on a held worker, a call of C
stood in for, a task a tool holds. Each of those becomes a retirement
owed under the same lock as it goes, and a retirement takes one from
both. So, with those owed, those standing in and one for each held
worker with another beside it set aside, the workers are the program's
number exactly, and one more for two looks is a retirement lost. The
marks are read under the queue's lock with the counts. A mark on a worker
that runs nothing is not counted: a worker lets its mark go before it
sleeps, waits for the network's events or retires, and the monitor marks
no such slot. One on a retired slot is never let go, and the worker put
beside it never retires; one on a worker asleep or in the network's wait
is let go only when that worker next runs a task or idles, which a
program at rest may never do. The threads that work until something and
add to the count with nothing to show for it run only under the explorer,
a recording or a replay, where the checker does not run; the main
thread's cleanups after a panic add nothing to it.

So the rule sees a mark on a worker that runs nothing, asleep, waiting
for the network's events or retired, and a mark let go with no
retirement made owed for it. It does not see a retirement owed and never
paid, which it counts as paid and the ninth rule below holds; a stand-in
whose `replaced` stays on after its call returns, which it counts as
standing in; or a mark that outlives its task on a worker that runs on,
which it counts as a held worker with one beside it until that worker
idles and lets it go.

With the slot's question taken out of `watch_held`, before the lock and
under it, the cases' debug run under stalls ended with the rule in two
seeds of three. workers_two_held.to, seed 9031: "the program has 3
workers once those owed retirement retire, besides those standing in for
a call of C or a task a tool holds and those beside a held one, where it
was given 2", with worker 1 free and marked; workers_past_the_slots.to,
seed 52011, with 2 for 1 and the mark on a stand-in that had retired.
With the slot's question, every case passes in debug and under two seeds
of stalls. Two seeds of three, and none at a later head, where the told
poller takes `main` first, are no test that stays. A program of its own
in crates/tondo/tests/scheduler.rs holds it now: a worker held while
`main` waits beside it, run with the stop of the monitor at `Point::Mark`
that seed 114 makes last 50 ms on its first pass, which a unit test of
stalls.rs pins. The monitor leaves a file as it stops there, in the
directory of `TONDO_RT_STALLS_NOTE`, and the held task, computing, looks
for it each millisecond through a call of C, which leaves its worker held
as `fs.exists` would not. So the hold ends inside the stop whenever the
monitor's due look comes, and the worker is asleep when the monitor takes
the lock. With the question under the lock taken out, the first round
broke the eighth rule; with it, the monitor leaves a second file, of a
refusal, and adds no worker, as ten runs by hand did each. A thread of
its own makes each file: made by the monitor itself, one held it in the
kernel for over 400 ms on a busy disk, and the checker, after its five
hundred looks, blamed the watcher. A file that comes late only makes the
hold outlive the stop, or a refusal go unseen. A round whose
hold outlives the stop, as a busy machine may make it, adds one rightly
and the checker judges it: the test asks a refusal of one round in three.
A test of the checker's own counts the marks both ways.

A ninth rule holds the other half of a worker too many: a retirement
owed that nobody is woken to pay, which the eighth counts as paid. Under
the decision above, every place that makes a retirement owed wakes those
that may pay it, and a later change could add a place that does not; its
only sign in a program is a thread asleep. So a retirement owed while
every worker sleeps, for the five hundred looks the rule of a domain
sought waits, breaks it. The worker in the network's wait counts as
asleep here, as nothing but a wake ends that wait either, and an added
worker waiting there with one owed is the same loss. With the wake taken
out of a call of C's return, workers_quiet_after_c.to breaks it in
debug, three runs of three: the stand-in waits for the network's events
while the program sleeps a second, with one retirement owed. With the
wake, the case passes in every mode.

Judged so, the rule saw the fault only while the whole program rested:
one worker awake anywhere disarmed it, and a program that had workers
added is one whose workers are busy. It now judges a retirement owed
while a worker the runtime added, one of those that retire, sleeps or
waits for the network's events, as well as while every worker does,
which is implied while the count of added workers is right. The queue
counts those workers at rest under its lock, beside `idle`, as a counter
and not by slot, as a stand-in past the slots has none. In a run
without fault this is brief: every place that makes a retirement owed
wakes the added workers asleep and the one in the network's wait if it is
one under the same hold, and the woken worker pays as it takes the lock. The count
runs a step behind for a worker back from the network's wait, which
counts as at rest until it takes the lock again after waking what it
found, so the rule counts no more added workers at rest than sleep or
wait. The rule does not see a retirement owed whose only payer is in a
call of C or held by a tool, which does not rest. And it names a
wake lost only in a program quiet for five hundred looks: any other
wake, a timer's, a task's or the watcher's, ends a sleeper's wait, and
the worker then pays.

The first rule counts the worker in the network's wait as asleep too, as
the ninth does: only a wake through the poller ends that wait for a
task. Without it no rule named the hang that the tell to the poller
mends, a task woken beside a held worker while the only free one waits
for the network's events: no worker is idle, and the second rule passes
over a free slot, rightly, as a worker there beside two that hand work
to each other runs nothing it owes. With the tell taken out of
`watch_held`, workers_two_held.to ended with the first rule in debug in
three runs of three, within a second and a half, where it hung to the
cases' bound of 60 s before; with it, every case passes in debug and
under three seeds of stalls. The headline says which wait the worker is
in.

The counters gain `workers.polling`, 1 while a worker waits for the
network's events, read under the lock that `scheduler()` takes already.
workers_two_held.to's first computation held its worker 50 ms so that
the other would be waiting for the network's events before it woke
`main`: a duration that decided only whether the case ran its path, and
a path that stopped running silently is how the fault of a mark on a
free worker passed every command. It now computes until the gauge says
so; the second computation, which begins while both workers compute,
waits for nothing. The gauge also tells where the last worker of an idle
server that listens is: `total 32, idle 31` said nothing of it.

## An `if` or a `match` whose arms append grows the text in place

`x = if c { "{x}a" } else { "{x}b" }`, the natural way to write a loop
that escapes a text or builds one a character at a time, copied the
whole text at every turn: the append in place applied only when the
interpolation was itself the value assigned, and here it was an arm's,
whose value the `if` then gave to `x`. The Nightly's fuzzing of
std.template found it with an input of 17 characters that pads a number
to 501,505 in an attribute without quotes, where the escape writes each
space as `&#32;`: 11.2 s, as each turn copied what the others had
written, where the same value as text took no time. Eleven places of the
library had the shape, std.template's escapes of an attribute without
quotes and of an address among them, so that a long value from outside,
as a field of a form shown in a page, reached a copy that costs the
square of its length. That is why it went in before the scheduler's
piece of PR #51.

The assignment is now lowered as if written in each arm, `if c { x =
"{x}a" } else { x = "{x}b" }`, when an arm, or an `if` or a `match`
within one, is an append that `x = "{x}..."` grows in place; every arm's
value has the place's type or goes elsewhere; and the place is a binding
or its fields, the same before the condition and after it (13.8). Every
other assignment is lowered as before: against the compiler before it,
`tondo asm --all` finds no function of bench/tondo or of the examples
changed, their tests and benchmarks included, but the library's
instances of those eleven places. Each arm's append is then the one
the regions pass looks for, which puts the text in a region as it does
one written alone: a function that builds it in a loop for its caller
puts it in the caller's region, where "A region keeps nothing a turn
makes that the next no longer needs" left it on the heap and listed it
for Phase K, and regions/every_turn_kept.to says so now. Escaping 101,000 characters through std.template
allocates 8.2 MB, where it allocated 44.6 GB, and the fuzzed input
renders in 12 ms; appended_in_arms.to holds both, by the allocations and
the bytes, and the input stays in the fuzz store.

A text built from itself that still copies says so in `tondo
optimizations`, with what to write: one that does not start with the
text, that reads it again, that is an element, or with a value whose
`Display` could read the text as it grows.

## A timer waits for no worker that a wake for tasks took

A worker that goes to sleep sleeps until the first timer's end; one that
went to sleep before the timer was set sleeps with none, and setting it
wakes one worker, which sleeps again with the end. Since the workers keep
to the cores that share a cache, a wake for tasks goes to a worker of the
domain where the tasks were made, first. Those wakes could take every
worker of that domain that had the end, while those asleep in the other
domain since before the timer had none: nobody fired the timer until a
worker looked again, when a computation ended, or never.

A fresh review of the scheduler's piece, on its branch, found it in that
piece's routing of wakes, which adds a second such way within one domain,
a timer set while a worker the runtime added sleeps apart from the
others. The checker of the scheduler named it at once: the first program
written for it ended with P0020, "a timer has been due for 500 looks,
while a worker has slept for 509 looks". As the hole is older than the
piece, its mend went on main alone, before it.

Its age was read from runs, not from the commits' titles. A probe that
left the workers where the system put them lost all the rounds of a run
or none, by the cores its threads happened to be on, so that a bisect of
its runs named a commit that had nothing to do with it. The probe that
dated it keeps them instead: in each round five tasks meet, which puts
them on five workers, and each keeps its thread to a core, three to the
first domain, the one that holds the round among them, and two to the
second. The worker of the task that sleeps and the one it wakes as it
sets the timer are then both of the first domain, and the two wakes for
the tasks that compute take them both. With the computations bounded at
200 ms and the threads kept to cores of this machine's two caches, three
runs of 50 rounds for each revision lost no round at 2fac53cb, 42, 36 and
42 at d2007fe3, its child, which made the workers keep to their domains,
on 2026-11-12, and every round at ecaf1cf3, becd7067 and 5c6d8618. The
compilers were `tondo compiler`'s builds of each revision as cached,
named by their sha256, not built again to check it: 2fac53cb
68f58ed8f37d0dcc, d2007fe3 4b4925966584c337, ecaf1cf3 9044615a0d8d68c3,
becd7067 70f33d25557fa3f9, 5c6d8618 672519143716d1cc, the same bytes as
cf972767's, as only tests changed between them. The hole is as old as
the domains. The probe is not in the tree: it is the first form of
workers_timer_domains.to, which held durations, written in three
versions for the syntax each revision compiles, which the compiler of
the tree no longer takes. It, the script that ran it and the runs' log
are kept on the machine that ran them, under
`~/.cache/tondo-scratch/b/timer` (`real`, `real-mid`, `real-old`,
`date-real.sh`, `date-real.log`).

Now a worker that begins to wait until an end, asleep or in the network's
wait, puts that end among the queue's `ends` as it begins, under the
queue's lock, and takes it out once it holds the lock again after the
wait (`back_from_wait`), where it reads at once whether the first timer
is kept: it is while one of those ends is no later than the timer's, as
that end's worker wakes by it and fires it. Until then the end is that
worker's to answer for, as the worker in the network's wait hands out
its events and turns the host's futures before it takes the lock, and a
sleeper woken has the lock to take. If the timer is not kept, and a
worker rests to be woken, the one that came back wakes one once it has
taken a task, or as it leaves the loop (`keep_timers`): one that sleeps,
or the one in the network's wait. Both ways out of the loop do so
(`leaves`): main's once the program ended, and that of a thread that
works only until what it waits for ends, as a thread of C whose call
waits. The wake that took the workers with the end is followed by
one for the timer. A timer is left unkept by the last worker with an end
by it as that one comes back, which reads so then, or by an earlier
timer set, whose setting wakes a worker that reads it as it comes back.
With no worker at rest, the timer is not read as unkept: the wake would
go only to the monitor, which the last worker back from a sleep told
already. One back from the network's wait does not tell it, which is
older than this mend and owed with the scheduler's piece
(docs/pending.md). `back_from_wait` is `#[must_use]`, so that a way back
that drops its reading does not pass clippy.

The first form of the mend kept one end, that of the last worker to
begin waiting with an end no later than the keeper's. While a timer
waited, the keeper's coming back woke a worker though another slept
until the same end: in a server with a timer pending, each event that
ended the network's wait woke a sleeper to take that wait over, and each
task stolen after a moment's wait woke one more. A review found it by
reading, and a measure showed its size: bench/tondo's `net/echo 1x1000`
and `tasks/spawn 1000`, each with a task asleep for an hour started
first, three runs of each by the compilers of 5c6d8618 (sha256
672519143716d1cc), of that form, 6eea473e (a770f6a51af65edb), and of the
rule by every end, 4d0518c2 (a2c504d3a0d334d5), all built by `tondo
compiler` on 2026-12-09. `net/echo 1x1000` took 19.4 to 20.3 ms with the
first form, against 12.2 to 12.3 with 5c6d8618, with 72% more cycles,
16% more instructions and 167 to 264 context switches a run of 1000
round trips against 1.2 to 1.3. `tasks/spawn 1000` ran even in time and
did 7 to 10% more cycles. With the rule by every end, `net/echo 1x1000`
took 12.1 to 12.3 ms, with the cycles and the context switches of
5c6d8618 and 1.3 to 2.0% more instructions, about 200 a round trip: the
poller's end taken out of `ends` and the rule read as it comes back
with an event, and put back as it waits again. They stand, about 200 of
the 11,800 a round trip does, for even time and cycles. A cheaper form,
where the poller that goes straight back to the same wait keeps its end
in place, was not taken: it is a way back that reads nothing, which the
rule's proof, the cases and the model would each have to cover, as the
poller does not always go straight back. `tasks/spawn 1000` was even.

No row of bench/tondo set a timer, so none showed the first form's cost,
though every server has a timer pending. `net/echo 1x1000 with a timer`
does now, beside its Go twin: a task sleeps a quarter of a second at a
time until the row ends. Three runs a side with the compilers of
ced14839 (sha256 6a106c198fa7c1e5), the rule as it is but for the loop's
two ways out, which a run passes once, and 5c6d8618, on the sources of
34253f6b, took 11.90 ms against Go's 11.58, 1.03×, with 12.16M
instructions against 7.38M, and 1.6 to 1.8% more instructions than
5c6d8618. A round trip does 9.8% more instructions with the timer than
without with the mend, and 9.0% more at 5c6d8618: what a pending timer
costs it was there before; it is in docs/pending.md's rows behind Go,
with no cause until a profile gives one. The row's first form cancelled
an hour's sleep as it ended, which left that sleep's timer in the heap
for the rows after it in the same process: `net/tls echo 1x1000` ran
20.7M instructions against 19.6M once the last sleep ended by its time,
about 5% more. That a sleep cut short leaves its timer, taken by the
rule for one pending until its time, is older, and in docs/pending.md.

Over every row of bench/tondo and the examples' benchmarks, the same two
compilers by `tondo test --bench --compiler` on 2026-12-09: the examples
ran the same instructions within 0.3%. `net/echo 1x1000` ran 0.8% more
than with 5c6d8618, 0.9% more than in the table of 2026-11-27, and
`net/tls echo 1x1000` 0.4% more. `ffi/waits from a C thread 100` ran 2.0
to 2.1% more, in four pairs of runs of four: a worker that waits a
moment for a task, or until it looks again for calls of C, puts that end
among the ends though no timer waits, as that row's workers do at each
wait. It stands, at 0.87× Go's time in the table; pushing no end while
no timer waits is a candidate, in docs/pending.md. `processes/true by
name` and `by path` ran 74 to 75% more instructions than in the table
with either compiler, 0.1% apart: the environment of the run, not the
rule. Two forms read the timer: after the pick, a form never committed
(sha256 db31e59678d16e35), and as the worker comes back, as now; the
first cost 0.7% more instructions in `net/echo 1x1000` in 15 runs of 15.
`net/echo 1MiB`'s bytes take one of a few values from run to run, the
higher in 6 runs of 15 with 5c6d8618 and 7 with that form.

Two cases hold the mend, and they hold no duration: each round waits for
the shape it needs and counts it only if it came and no worker was added
meanwhile; each kind of round runs until 20 made it, and the case fails
if none of 200 did. workers_timer_domains.to keeps the five threads to
cores as the probe did. Its rounds with no end come first, then those
that start with a task waiting a minute, so that the workers asleep wake
by a later end than the timer's: a round that waited a minute leaves
that wait's timer stale in the heap, which those with no end would take
for theirs. workers_timer_network.to puts the last worker in the
network's wait, with no end, as it began before the timer, and counts a
round only if a worker was seen in that wait while the round's timer
waited. At 5c6d8618 the checker of the scheduler ends each with P0020,
in 5 runs of 5. Their first forms passed there: with four workers in one
domain, the monitor wakes a worker when none rests and a timer is due,
and where the worker in the network's wait took a task, the network's
watcher wakes one asleep when nobody waits for the network. With the
mend, 20 runs of each made the shape in 20 rounds of each kind, in 0.85
to 0.88 s and 0.46 to 0.48 s. They run on Linux alone, which keeps a
thread to a core, and with real workers, as the explorer of orders and a
replay run one; under the stops of `TONDO_CASES_STALLS` for seeds 1 to
100 every run made the shape within 24 rounds of each kind, and under
qemu's emulation of arm64 at 4 CPUs, as the Nightly runs them, 10 runs of
each did in about a second.

A third holds what the first form cost, which every test passed:
workers_timer_wakes.to counts the voluntary switches of the process's
threads over pairs of turns of 1000 round trips on loopback, one with no
timer and one with a task asleep, each sleep ending by its time, as one
cut short would leave its timer for the turns with none. It holds the
fewest with the timer at most twice the fewest without and one more for
every 20 round trips: a burst only adds switches, so the fewest of ten
is a turn the machine left alone. Its first form compared one turn of
each kind, of 2000 round trips, and failed beside a gate's cases in 4
runs of 20, and once in that gate's STATIC step, by bursts of a few
hundred switches that the load gave 5c6d8618's runtime as well, on
either kind of turn.
With the first form of the mend it then failed 10 runs of 10, with 1,645
to 1,961 switches at fewest with the timer against 19 to 26 without; at
5c6d8618 it passed 10 runs of 10, with 18 to 24 against 21 to 26, and
with the mend 10 of 10, with 21 to 26 against 18 to 27, each run in
about 1.2 s. It passed in every mode of the cases, and under qemu's
emulation of arm64 at 4 CPUs 10 runs of 10, with 70 to 140 at fewest
against 67 to 89. On CI's arm64 with musl, beside the other cases on
four cores, it then failed at 511ca0e9 with 279 at fewest against 19,
the turns with no timer quiet three times in ten and near 1,000 the
others. A sleep that ends in a turn is a firing, not a timer pending: it
wakes a worker, which waits for the network's events beside the one that
runs the echo, and under load each round trip then costs a switch until
one of them sleeps again. Here, beside four loops that spin on its four
cores, the case passed 10 runs of 10, its turns of 12 to 28 ms ending
before any sleep did; with sleeps of 5 ms ending in every timed turn, the
timed turns made 312 to 633 switches on average against 76 to 216, and
one run in five failed. A turn on that runner outlasted the sleep. A
timed turn now counts only if no sleep ended in it and the timer is
still pending after it, as a firing whose sleeper has not run yet counts
no end; each sleep lasts three times the pair's turn with no timer, 100
ms at least, and twice as many turns after a pair in which one ended, 48
at most, that pair dropped.

Beside the four loops, the case could still fail on correct code. A
probe that counted each turn's switches thread by thread ran 150 times
with each of four runtimes, interleaved: it failed the case once with
8184947e's, twice with the piece's, and with neither the piece before
its first mends nor the piece without the tell at a pick. About half the
turns of each kind made 100 switches or more with every runtime: 800
with the timer and 791 without, of 1,500 each, with 8184947e's, and 821
and 793 with the piece's. Of such a turn's switches about 115 fell on a
worker in the network's wait, 75 on workers asleep and 27 on threads
that ran, in both kinds alike. Inferred, not shown: under contention the
round trips park and wake workers in turn, at random. A run noisy most
of its time failed when its quiet turns all fell on the side with no
timer. So the pairs go on until ten are counted and the bound holds, 40
pairs at most: the first form made about two switches a round trip in
every timed turn and no quiet one, and fails after the 40, while a noisy
run needs one quiet timed turn. No verdict rests on a duration. The
first form fails it now 20 runs of 20, by the bound, each in 40 pairs
and 4.5 s, with 1,991 to 2,007 switches at fewest with the timer against
21 to 25 without; the piece passes it 10 runs of 10 alone and 10 beside
the four loops, each in 10 pairs and 1.14 to 1.18 s. At a quarter of a
core, as local.sh's stress stage gives its tests, it passed 10 runs of
10, each in 10 pairs and 1.13 to 1.36 s, and the first form failed 3 of
3 by the bound in 4.5 s, with 1,751 to 1,832 at fewest against 20 to 25;
under qemu's emulation of arm64 at 4 CPUs, 10 of 10 in 1.52 to 1.61 s,
and the first form 3 of 3 in 5.6 to 5.8 s, with 3,268 to 3,341 against
29 to 31.

Nine mutants of the rule were run against them. Leaving an end in `ends`
as its worker came back, counting an end past the timer's as keeping it,
and waking nobody after a pick each end with P0020 in a case, and the
first two fail unit tests on a `Queue`. Counting no one in the network's
wait as one to wake fails a unit test, and that test alone holds it, as
no case reaches that wake: without it a timer left unkept waits for the
network's next event, or for a worker to look again, for as long as the
others compute. The three a review named fail a unit test each: a worker
back with no end reading nothing, one taking out the last end rather
than its own, and one taking out none while no timer waits. The worker
in the network's wait reading nothing as it comes back passes both
cases: the watcher wakes a sleeper within two of its 10 ms periods, so
that with sockets open a timer may fire up to about 20 ms late, which no
case can tell from a slow machine; `#[must_use]` holds it instead. A
worker that leaves the loop without its wake passes everything that
runs: main at the program's end, or two threads of C in calls while
orders are explored, beside the one worker, as the timer one of them
sets may wake the other rather than the worker, asleep with no end, and
the other leaves as it comes back. That is read from the code and held
by the model, with no test of Rust and no case. The Nightly's mutants
take `back_from_wait`, `keep_timers` and `timer_unkept` too.

testing/models/tests/wake_domains.to gains a timer that only a worker
that looks fires, and the rule by every end at rest, as `keeps`. A
worker's end is its own until it holds the lock again, as in the code,
and a thread that leaves stands for main's way out too. With it every
run gets to the timer's task run, a property checked with no step made
fair, so that a run going round a loop for ever fails it: over 13,178
states where the wakes for tasks take the workers with the timer's end;
over 13,178 too where a later timer waits first, whose end, never
reached, keeps nothing, so that the graph is the same up to that end's
name; over 2,371 with the last worker in the network's wait with no end;
and over 169 with two threads that leave beside the worker. Without the
wake, in the first and the third, with the later end counted as keeping
it, or without the wake as a thread leaves, the check ends with the
timer due and a worker at rest with no end, or with that later end.

## A wait for another task that a deadline ends gives back nothing

A `within` whose deadline ended a `job.wait()` gave `ok` of no value. In

~~~tondo
fn waitFor(never: Receiver[Bool]): String {
    let job = spawn parked(never)
    match within time.milliseconds(300) { job.wait() } {
        ok(said) => said
        err(_) => "still waiting"
    }
}
~~~

`waitFor` gave a text that was none, and its caller died at `0x8`
printing it. The wait ended at the deadline, which marked the task, and
the native gave zeros. But the check after a wait whose value is counted
answers only for an unwinding begun (a check with a value in hand
delivers no other task's panic, above), the cancellation's check answers
only for the task's own cancel, and the `within`, ending with the mark
still set, let it go as a deadline that passed with no check after it:
the block gave its `ok` with the zeros. The natives of the library had
been mended for this (a wait that a deadline ends gives back nothing,
above); those of the tasks had not.

Past a deadline, a join of a text, an array's `wait()`, a lock's `update`
and a context's computed value crashed; `wait(timeout:)`, `receive()` and
`receive(timeout:)` gave `ok(none)`, a group's next result `ok([])`, and
`acquire()` a permit that was none, wrong values as much as the crashes;
under a `recover`'s alarm, the statement after each of those waits ran.

Now each native of the tasks that comes back from a wait a deadline or an
alarm ended with a counted value in zeros starts the unwinding there
(`panics::start_noted`), and the check after the call delivers it at
once, with nothing in hand to let go. It changes no wait, claim, timer or
wake: only what the native does once its wait came back. Every native of
the runtime that can come back so:

| Native | Gives | Counted | Then | Starts the unwinding |
| --- | --- | --- | --- | --- |
| `job.wait()`, and an array's `wait()` through it (`tondo_rt_join_wait`) | `T` | when `T` is | zeros | yes, now |
| `wait(timeout:)`, `receive(timeout:)`, `select` (`channels::select`) | `T?`; an arm's index | when `T` is; no | none; -2 | yes, now |
| `receive()` (`tondo_rt_channel_receive`) | `T?` | when `T` is | none | yes, now |
| a group's next result, `for each in group` (`tondo_rt_group_next`) | `T?` | when `T` is | none | yes, now |
| a lock, as `update`, `get`, `set`, `read`, `getOrInit`, and `tryUpdate` in a task that stops (`sync::taken`) | the guard | yes | 0 | yes, now |
| `updateWhen`'s wait for a change (`tondo_rt_sync_await`) | the guard | yes | 0 | yes, now; its guard was a binding of the frame, which the plain check followed, but the rule is by what a native gives |
| `acquire()` (`tondo_rt_semaphore_acquire`) | a `Permit` | yes | null | yes, now |
| a context's computed value (`Computed::value`) | its `Ref` | yes | the task's own | yes, now |
| `send` (`tondo_rt_channel_send`) | nothing | | | no: the plain check follows it |
| `offer` (`tondo_rt_channel_offer`) | its outcome | no | shut | no: the plain check |
| a group's `wait()` and `waitOrCancel()`, and an array's `waitOrCancel()` through them (`tondo_rt_group_settle`) | an index | no | -2 | yes, after `group_block`. Before the wait the plain check suffices |
| `Barrier.wait()` (`tondo_rt_barrier_wait`) | `Bool` | no | false | no: the plain check |
| `time.sleep`, a virtual clock's waits | nothing | | | no: the plain check |
| a live build's: a panic held for a fix (`live::wait_for_patch`), a statement held for a reload (`live::park`) | whether a fix came; nothing | no | false; nothing | no: the held panic goes on unwinding; past the statement's probe, the next check takes the deadline, as after `tasks.checkpoint()` |
| a host thread's, the poller's and the runtime's futures' waits (`io::host_cancellable`, `io::wait_in`, `http::wait`) | | | null | yes, since the decision above |
| a `spawn` within a limit, waiting for a place (`limits::taken`) | a `Join` | yes | null | yes, in `tondo_rt_spawn` |

task_waits_give_nothing.to runs each wait past a deadline, under a
`recover`'s alarm, and in time, and the join under its task's own cancel.
What a wait is for comes only once the case lets it go, after the wait
came back, and the leak check counts what the other side then made and
nobody took, a task's text, a text left in a channel. At 26451dc7, run
each in a process of its own, the shapes said above crashed or gave those
values, and under an alarm the statement after the wait ran for the join,
the receive, the group, the permit and the computed value, and the lock
crashed; the others gave what they give now.

A `spawn` that waited for a place used to start a task even when a
deadline ended the wait. The native now lets go of the body and starts
the unwinding before making a task or a join, and a task woken for a
place once it must stop takes none and passes the wake on to the next
task that waits. With every place taken, it looks once more before the
task starts: if its task must stop, or if it waited and its deadline
passed meanwhile, which no wait saw, as the place's wake claimed the wait
before the deadline's timer could, it gives every place back, each to
the next task that waits, and starts nothing. So it does in a `defer`,
whose waits a passed deadline ends, while a cancelled task's `defer`
without a `within` still takes places that are free. Even a cancelled
task's cleanup can set a deadline of its own. Where any caller can enter
a limit, the compiler tests whether a spawn that may wait gave a join,
and only where it gave none does the task stop there: it asks whether it
unwinds, when it can, under a `within` with a deadline, a `recover`, or
in a live build, then returns as a cancelled task does, through cleanups
that hold no join. Where it gave one, the frame owns it and the task goes
on to its next wait, even when it was cancelled meanwhile: a spawn whose
wait ended, or that took no place, is no wait to stop at (11.15). Asking
there whether the task was cancelled, as the compiler first did, stopped
a task at a spawn that a limit elsewhere in the program made no wait at
all. A function that starts no such task, and calls none that may wait,
keeps its code, as does a program that enters no limit; a call of one
that starts such a task is still followed by the check of a call that
may wait, as that function returns through a cancellation's way. That
check stops a cancelled caller as the call returns, even when the call
waited for nothing, as after any call of a function that may wait, which
11.15 says: the caller cannot tell how the callee returned. A callee
that said it left by a cancellation would let the caller go on to its
next wait, and is for later. A detached task takes no place, and its
spawn no test. A debug build's verifier holds every spawn that may wait
to its test before its join is used, to a branch on what the test said,
and, where it gave no join, to reading nothing of it and to asking first
whether the task unwinds, in a program that does, and in a live build
whether or not it enters a limit. The pass that gives an array room
before a counted loop reads the way with no join as it reads a
cancellation's. A live build tests every spawn as if a limit could be
entered, as a frame of older code may be within one that the new code no
longer enters, and a live reload does not run again a statement that may
wait, as one that starts a task under a limit or calls a function that
may wait: the code an entry runs again asks nothing after it, so a wait
cut short there would leave the frame a value made up. That frame stays
on its old code, and the reload says why.

tasks_limit_interrupted.to keeps the place taken until the deadline or
an alarm ends the wait. The test in observe.rs cancels the spawner once
a dump shows it waiting; tasks_limit_spawner_cancelled.to cancels it
once its spawn took a place, before its next statement, which it runs
and in which it sees the cancellation. tests/scheduler.rs holds a
spawner woken for its place before it tries again, through
`TONDO_RT_STALLS_HOLD`, while it is cancelled: it takes none, and passes
the wake on to the next task that waits, which would wait for ever
otherwise. tasks_spawn_without_a_place_goes_on.to starts a task that
takes no place in a cancelled task of a program with a limit elsewhere,
which stopped there before, and now goes on to its next wait;
verify.rs's test takes out each part of what the verifier holds a spawn
to, in a live build too, and finds it gone. tasks_limit_reserved.to
pushes the join of such a spawn in every turn of a counted loop, which
takes room for all of them before it. tests/scheduler.rs holds a spawn
where it took its places, through `TONDO_RT_STALLS_HOLD`, which holds
one pass of a stall point until the test takes away the file it leaves:
while its deadline passes, outside a `defer` and in a cancelled task's
under grace, and, under two limits, while it is cancelled. The spawn
started its task each time before, and now starts none, and the next
task that waits gets the place. Both tests let the holder go only once
`tondo blocked` shows the spawner waiting for its place, with as many
workers as the machine gives. tasks_limit_detached.to starts a detached
task in a function under a limit, in a debug build as in a release one.
tests/live.rs refuses such a statement written as a spawn, as a call of
a function that starts a task and as a call of a function value; and it
keeps safe an old frame inside a limit that a patch took out, cancelled
while the new code it calls waits for a place, which faulted on a null
join before. waits.rs checks the waits on other tasks in the runtime's
sources, including the few whose result has no count and whose plain
check can start the unwinding itself.

## The code the toolchain writes binds names of its own

A function named `first` in a module broke the decoding the toolchain
writes for a type of that module, with E1003: the derived `decode` bound
`first`, and a binding cannot take the name of a declaration of its
module (7.4). Four of the writers bound such names: serialization's
(`out`, `input`, `first`), protobuf's (`out`, `input`, `value`, `key`,
`field`, `number`, `name` and nine more), std.plugin's, in the contract's
module and in a library's entries (`value`, `error`, `bytes`, `length`,
`method`, `given`, `input`, `output` and the rest), and that of the
interfaces of C (`out`, `result`, `value`, `call`, `table`, `id`,
`found`). A module that declared any of them could not derive the code,
and the message pointed into a file the program never wrote.

Every name they bind now begins with `__`, as Reflect's and the locals of
fields already did: the toolchain's own spelling, which a program has no
reason to write. A parameter of the program's method that the written
code carries over, a contract's or an interface's, is `__param_<name>`:
an interface's entries are written in the module of the type that
implements it, which may declare a function named as a parameter that
another module chose.

Nothing refuses a program's own `__out` yet: a module that declares one
breaks the derived code as `out` did. derived_names.to holds the root
module, whose names the checker sees, tests/projects/derived_names a
module whose names the linker renames, and the plugin test a library's
entries.

## A parameter of a function the toolchain writes keeps its name

Six parameters of the functions written for a plugin's contract and an
interface of C are named by the standard library's specification, and a
caller can name them: `NamePlugin.load(path)`, `start(command)`,
`serveName(implementation)`, `answer(implementation, method, given)` and
`NameObject.of(pointer)`. A module that declared a function `path` or
`method` could not use a contract, since those parameters would shadow
it (7.4), and renaming them would change what a caller writes.

7.4 now makes the exception, as narrow as it could be: a parameter of a
function the compiler writes may take the name of a declaration of the
module, and in that function the name is the parameter. The parser marks
the functions of a written file (`FnDecl.written`); the checker does not
report E1003 for their parameters in the root module, and the linker
neither reports it nor renames, in such a function's body, a path whose
first name is one of its parameters. Nothing else changes: a parameter
the program writes still cannot take the name, as
parameter_named_as_a_function.to and the project shadowing show in the
root module and in another.

## The written code names the prelude's `Command` as no program can

`NamePlugin.start(command: Command)` takes the prelude's `Command`, the
plan of a process. A module may declare a type `Command` of its own,
which then wins in the module, and the written `start` took that one:
a module with a domain's `Command` and a plugin's contract did not
compile, and said "expected `Command`, found `Command`".

The written code now spells it `__prelude.Command`, which the linker
turns into the prelude's name, left unrenamed, only inside a function
the compiler writes; in a program's code the path names nothing and is
E1001. It holds for the ten prelude types a module may take (`Range`,
`Group`, `Command`, `Pipeline`, `Key`, `Join`, `Sender`, `Receiver`,
`ByteOrder`, `Contexts`), of which the writers spell only `Command`
today; the other prelude types they spell no module can declare. A
public alias, as `process.Command`, would have done it too, at the
price of a second name for one type in the library.

## A dump's copy takes its locks before it is made

On 2026-12-09 a panic's dump came out with no values, in a gate's run of
`a_panic_and_its_dump_keep_their_formats` at a commit that did not change
the runtime, with the machine at a load of about 70 on 32 processors. The
panic came 4 ms into the run and the dump was written 3,006 ms after it:
the copy of the process that reads the values wrote no line in its three
seconds and was ended, and the dump said only `"values": []`. The workers
had stood, as `stopped: true` said.

The copy is a fork, and in it `render` calls `tasks::standing()`, which
takes the list of the threads that run Tondo code (IN_TONDO), the list of
those in calls of C (CALLERS) and the sixteen shards of the list of the
tasks (TASKS) before it writes a line. Only the thread that forked lives
in the copy, so a lock another thread held at that moment stays held there
for ever. The stop of the world does not reach every thread that takes
them: a worker made at the first spawn adds itself to IN_TONDO when it
first runs, with no look at the stop (`first_running_here` in stop.rs),
and 29 of the 32 had not at that dump; the monitor clones CALLERS every
millisecond (foreign.rs); and a thread the stop does not reach takes a
shard when it starts, ends or lists a task. Nothing that ran showed which
it was: 7,500 runs of a program that panics, with 32 workers and more, on
another machine as it was, under busy loops and held to one processor, and
490 runs on this one gave none without values. The mend is by that
reading.

`rendered` now takes the three before the copy is made, each with
`try_lock` against one wait of 50 ms that all of them share, holds them
across the fork and lets them go on both sides, as `fork_copy` does with
the scheduler's. With them it takes what the copy takes at a free or an
allocation, which it makes from its first line: the slots of the
positions of long texts, the shards of the objects where a debug build
follows them, which every free there takes, and the chunks the threads
share for regions. In the copy they are held by its one thread, which
lets them go before `standing()` takes the lists again. They come in the
order the runtime takes them elsewhere, so that holding some while
waiting for the next closes no ring with another thread: the tasks'
shards first, which `cancel_by_id` and `abandon` hold as they take the
scheduler's queue; then the queue (QUEUE), which `standing()` reads too
since 2026-12-22, for the tasks that wait on their thread; then IN_TONDO and
CALLERS, which the queue's holders take, and whose own holders take neither a shard nor the queue; then what
a free takes, which a holder of any of those may do. The guards are kept
in arrays, as an allocation while a shard of the objects is held could
track itself in it. The wait is shared because nothing on the crash path
waits for a lock without a deadline, and fifty-one locks with 50 ms each
would make it more than two seconds and a half; 50 ms is what `soon()`
gives each of `fork_copy`'s, long for a thread that holds a list while it
pushes to it or clones it. A lock still held at the end makes no copy,
and the dump says at once in `values_left_out` which one, rather than
three seconds later nothing; after a value that broke a copy, which gave
the values before it, it says that those after it are missing.

The dump of a fault asks for those of the lists and the queue before it
reads the tasks, and lets them go: the thread that faulted may hold one
itself, and would wait for itself until the report's 30 s ended, with no
dump. When one does not come, the dump goes without the tasks and the
counters, which take the same locks, `scheduler` is `null`, and
`values_left_out` names the lock. A lock does not say who holds it, so the
dump tells by looking: one that its own thread holds is busy at every look,
and one that others take in turns is free at some. It looks every tenth of
a millisecond for 2 s, a fifteenth of the report's time. Asked for within
the copy's 50 ms with looks a millisecond apart, and with the locks only the
values need among them, the queue that six tasks sleeping a nanosecond took
in turns, on a machine with a load of 190 and more, was busy at every look
in 2 of 44 runs, and the dump lost its tasks. A build with objects asks for
their locks the same way, and `objects_missing` names the one that did not
come.
The maintainer approved on 2026-12-23 the sentence of toolchain 7.5 that
says so.

A copy that is made and still does not end in three seconds is ended as
before, but first the parent reads what it was doing: on Linux its state
and the processor time it took, in `/proc/<pid>/stat`, and in
`/proc/<pid>/syscall` the call it waits in. When that call is a futex its
first argument is the lock's address, which `tasks::lock_named` turns into
the runtime's name for it: a dump read later says which list, and so who
could have held it, where an address would say nothing. Under an
emulator, as qemu's, the calls in `/proc` are the emulator's: the call is
read only when the copy's executable is this one. The sentence goes in
`values_cut`, and `tondo dump read` gives either field, as `no values:`
when there are none and `values cut short:` when a cut copy gave some, and
so do its `locals` and `print`. On macOS there is nothing to read, and the
field says only that the copy was ended.

What a cut copy can still be found waiting for is of three kinds. Held
across its making, so that it finds them free: for a dump's copy the
shards of the tasks, QUEUE, IN_TONDO and CALLERS, and for a dump's and a
logpoint's the slots of the positions of long texts, the objects' shards
where a debug build follows them, and the chunks' lock of regions; and
the thread makes its block of diagnostics before, so that the copy's
first allocation does not take the spare blocks' lock to make it there.
Named and not held: the lists and the queue in a logpoint's copy, where a
`debug.View` may read them, or start or wake a task, as a value shows its
structure and no `Display` of the program runs there. Neither held
nor named, so that a cut copy says only the address its call waits on:
the locks inside the allocators, mimalloc's and the system's, the
collector's, which an allocation that finds no memory waits for, and
whatever else a `debug.View` takes. The copy a logpoint makes takes
none of the lists: it shows its own frame alone, without `standing()`
(for the calls of C on its stack it tries CALLERS for 50 ms at most), and what it shows runs while the other threads run, as the program at
that line would. What a free or an allocation takes is held for it as
for a dump's copy, since in a debug build every free takes a shard of the
objects: one that another thread held as the copy was made kept the copy,
and the program's thread that waits for it, three seconds. One that stays
held 50 ms now gives the logpoint no values, as a copy that gives none
did, at once; any other lock it meets held, as one a value's
`debug.View` takes, still waits until the copy's deadline, and the
logpoint shows what came.

## A logpoint's checks of a block's bindings are kept as runs

A Release build has a latent site at each line, whose call a logpoint
writes, and a binding that a line before it in its block gave a value
shows there only where that value is (89ef337c). Lowering kept one entry
for each site and each binding its block had given a value before it,
and the code generator's `fresh` looked through every site and every
label's ranges for each entry: the square of a long block's lines in
entries, the cube in time. A function of 3,000 calls, a binding and a
call on each two lines, took 73.4 s to build at 3484f297, 73.2 s of it
in the code generator, and a timer around `fresh` found 96 to 99% of
such builds in it.

Lowering keeps one run for each value now: the binding, the label of
that value alone, and the sites from the first after it to the binding's
next value or the block's end. `fresh` cuts a binding's ranges only at
the sites of its runs whose calls lie in them, found among the sites in
the order of where their calls are, and reads only the ranges of the
labels it cuts and checks. A site cuts a range only where its call lies
in it, and the calls of two sites never overlap: the sites left out cut
nothing, and cutting at the others in the order of the sites leaves each
binding's ranges as checking every site did, in the same order. The
relocations of the sites' calls, which a build leaves out, are found
among the sites in their order too, and the table of bindings that dumps
read looks a function's sites, labels and slots up by key, where it
searched its lists from the start, the square of its length again.

Every program that builds among the cases of run, the projects, and the
examples' projects and scripts gives the same bytes as before, normal
and with `--debug`, and so do the functions of 750, 1,500 and 3,000
calls, the one of 750 alone with `--debug`: a `--debug` build of it
took 3.5 GB and about two minutes, as it did before the change
(docs/pending.md), and those of 1,500 and 3,000 calls, made beside it,
took the run past the 24 GB it was given.

That function of 3,000 calls builds in 0.44 s now, and one of 6,000 in
1.14 to 1.18 s, measured before the table's lookups by key, which took
3.5% of the latter. `bench/compile.to --guard` holds it with one
function of 1,504 lines and of 12,004: by instructions, the build grew
463 times from the one to the other with the step as it was, 20.9 times
with the entries still the square of the lines, and 11.7 times now.
Three other steps still grow as the square of such a function's length,
the regions pass's `Flow::holders_in`, and Cranelift's
`VCode::extend_into_cold_blocks` and what grows in `VCode::emit`, in
docs/pending.md; until the last of them is mended the guard holds that
build to 14 times, not 10. Its counts moved less than 0.1% in five runs,
so 14 is not for noise: it leaves the steps that grow with the length
room to grow by a fifth, and a step that grew as the square and cost a
quarter of the long function's build today would cross it.

## A call past 31 is opened where a trial shows it pays, within a bound

A call is inlined when its function costs at most 31; past that it stayed
a call, whatever the call knew. "The inliner takes a function of cost 31"
left the weighing of each call by what opening it buys to take that
number's place, and asked of it a bound: what a caller may gain, checked
at each call, the calls that buy most first, a ceiling for the program,
and a remark where a call is refused.

Each call of a function that costs from 32 to 140 is now weighed once
inlining by size is done, if the call knows a constant or a variant of
one of its arguments. What a call knows is what `thread` knows there,
read from the caller by `thread`'s own reading of it
(`thread::known_arguments`): a local passed whole, that every way to the
call left holding that constant or variant. A local lent or moved, or
given to an earlier call that may change it, is not known, and a copy
carries nothing of its source, as `thread` follows none. The first form
read the caller itself, and took a local given as `var` to an earlier
call for the value it held before, and a copy for its source:
run/trial_inline_bound.to holds both, with constants, as a local set to a
variant is a copy of where the variant is made. A trial may still count
on more than the caller then folds, in three narrow cases: a callee that
assigns a parameter it takes by value, which inlining copies from the
argument, a copy `thread` does not follow when the argument is set in an
earlier block or read after the call; a variant whose payload was
released before the call, which the trial opens with a payload it reads;
and a callee that lends a parameter it takes by value, which once opened
lends the caller's local, so that `thread` follows that local nowhere in
the caller. In each the caller grows past what its trials foresaw, by at
most 8 statements before it keeps its body, as below.

The callee is opened alone in a function of one block that makes those
arguments known, and simplified as `elide` and `thread` would; what it
costs so is set against what it costs opened in the same function with
nothing known. The call is opened when what is left costs 31 or less, or,
in a loop, when it saves more than it adds, counting each allocation it
drops as 16 statements.

A caller gains at most 124 statements so, four times what inlining takes,
however large it is: a loop opened into a test of 37 KB spilled a
register three times a turn. The program gains at most 1024, or a
fiftieth of its cost when that is more. Functions are weighed callees
first, a level of the call graph at a time; within a level, the calls
that save the most for each statement they add go first, and the order of
the code breaks ties, so that two builds are the same. A caller that
opened calls is simplified at once, so that a caller of it copies what
the calls left: without that, a function that opened sixteen calls of a
match on a constant measured 858 statements and was past the ceiling for
its own caller. A caller weighs at most its first 64 calls, in the order
of its blocks, as each trial copies a function and simplifies it; a
callee's trial with what one call knows is kept once in a build for every
call that knows the same, though two callers weighed at the same time may
each make it, alike. A debug build weighs nothing, as it inlines nothing.

Within a level, the calls are taken against the rooms by what their
trials foresaw: the caller's own, and what is left of the program's, of
which each caller's first call opened holds 8 more, so that what the
caller grows always fits what is left. Once the level's callers have their
calls opened, each, simplified, is set against itself simplified with its
calls kept, as a call opened beside others, in a caller that uses its
result, may fold less than in a function of its own. A caller may grow by
what its trials foresaw and 8 more, and never past 124; past that it
keeps its body as it was, and each of its calls says why. The program's
room is then charged with what each caller that opened its calls grew,
caller by caller in the order of their index, and the next level is
weighed against what is left. A caller that keeps its body is charged
nothing, but what its trials held of the rooms is not given back within
its level: a call refused there for want of room stays refused, and says
so. Over the 690 programs below, no call was refused for want of room in
a program where a caller kept its body.

A call refused says why in `tondo optimizations`, with the numbers. Out
of a loop: "its body costs 45, more than the 31 inlining takes, and what
this call knows of its arguments folds none of it: out of a loop, a call
is opened only when what is left costs 31 or less", or "… and opened with
the copies of its arguments and result, it would cost 119 at a call that
knows nothing and 34 here: …". In a loop: "… opened here with the copies
of its arguments and result it would add 47 statements and save 0: in a
loop, a call is opened when what is left costs 31 or less, or when it
saves more than it adds", and each allocation it drops counted as 16
beside the statements. A trial's costs count those copies, which the
body's own cost does not: 119 against the body's 118, so the reason names
them for its figures to add up. Past a caller's room: "opened here it
would add 22 statements, and `main` may gain only 15 more by opening
calls: split into smaller functions, each has room of its own". Past the
program's: "opened here it would add 24 statements, past what is left of
the 1024 the program may gain by opening calls, which goes first to the
functions this one calls, then to the calls that save the most for what
they add". Past what the trial foresaw: "opened here it would grow `count`
by 39 statements, past the 37 its trial allows: in `count` it folds less
than in a function of its own", and with several calls "opened here with
the 2 other calls `main` would open, they would grow it by …". Past the
64: "`main` weighs only its first 64 calls by trial: split into smaller
functions, each weighs its own". A reason is kept by the call's caller,
the scope of its block, its place and its callee, so that two copies of
one inlined body, one opened and one refused, each say their own; a call
in a block that no way reaches says nothing. run/trial_inline.to,
trial_inline_rules.to, trial_inline_program.to, trial_inline_slack.to,
trial_inline_bound.to and, on x86-64, trial_inline_fits.to hold them, and
unit tests the 124 a caller never grows past and the fiftieth. A build of
the compiler with one rule taken out fails them, for 29 of 31 rules taken
out one at a time. Four of those fail by a panic of the compiler rather
than by a remark: without the check of the caller's room or of the
program's, the room is taken below zero, which the debug build the cases
run panics on and a release `tondo` would not; without the check of the
loans, opening a call misses a local of the callee, and without that of
the processor's features, Cranelift refuses an instruction the caller may
not run, both a panic in a release `tondo` too. The two rules that
nothing holds change no program here: the floor of 32, as inlining by size
opens every call of a function of 31 or less before a trial; and a loan's
argument taken as unknown, as with it taken for what it holds every case
says the same.

What the first form weighed and this one does not. It weighed four kinds
of what a call knows: a constant, a variant, the variant the callee gives
tested at once by the caller, and a value the caller keeps no longer than
its frame, which a region could hold; and it counted each call through a
`fn` value an opening drops as an allocation. Its distribution, over 688
programs (bench/tondo's tests, the examples' projects and their tests,
examples/scripts, the cases of run but the trial's own, and the
projects), opened 352 calls, 129 distinct by caller, callee and what each
knew. Taking each kind away alone, in a build of that form: 86 needed a
variant, 4 a constant (`chosen` three times and `formats.formatFloat`), 3
both of their two constants (`formats.formatInteger[Int]`), 2 a constant
or a variant (`rules.length`), 34 none alone, none the tested variant,
none the region, and no opening dropped a call through a `fn` value.
Those three went, and with them a step of `elide` that the trial ran and
that changed no opening.

The 34 that needed nothing are callees that cost 31 or less once
simplified with nothing known: the call knew a region's value, or a
variant that `thread` does not know there, which put it on the list, and
its callee's own cost opened it. With those reasons gone, 24 of them,
distinct by caller, callee and what each knew, stay calls, as on main:
`EnumerateIterator.next` 6, `FilterIterator.next` 5, `TakeIterator.next`
2, `encoding.urlDecode` 2, and one each of `TakeWhileIterator.next`,
`SkipWhileIterator.next`, `ZipIterator.next`, `ChainIterator.next`,
`FlatMapIterator.next`, `ActorRef.trySend`, `Result.andThen`,
`image.info` and a closure of `http.encodingFor`. Main never opened them.
Weighing a call that knows nothing when its callee costs 31 or less
simplified alone is a rule of its own, judged on its own rows, the
iterators' chains and `Iterator.sumBy` first.

Over the same programs and two of the trial's cases, trial_inline.to and
trial_inline_bound.to, 690 in all, 5,999 calls knew a constant or a
variant and were weighed, and 251 were opened, 93 distinct by caller and
callee: 246 because what was left cost 31 or less, and 5 in a loop
because they saved more than they added, `formats.formatInteger[Int]`
four times and `formats.formatFloat` once, each by the allocations it
drops: `formatInteger` by the text the runtime makes in `toUpper`, which
it drops where it knows `upper` is false, and `formatFloat` by a text it
joins and one the runtime makes, either of which is enough. Of the kinds
of allocation counted, an array, a text joined, a text the runtime makes,
a map, an array an operation makes, and a closure, the last three open
nothing here; trial_inline_rules.to has a line for each kind. 88 programs
open something, adding 30 statements at the median and 318 at most
(regions/natives_files.to); of the examples, chat's tests add 154,
todo-api 87, kvstore's tests 75 and warehouse 68. 175 callers opened
calls. 137 grew within four statements of what their trials foresaw, 17
by nine or more less, and 21 by four or more past it, of which 7 kept
their bodies: `grpc.Health.service` in three programs, foreseen 27 and
grown 43; examples/scripts/biggest.to's `main`, 29 and 39;
fs_walk_pruned.to's `main`, 82 and 102; and `sql.Postgres.start` in two
cases, 120 and 125, past 124. Outside the cases written for them, the
caller's room refused 2 calls, in fs_temporary.to's `main`, and the
program's room and the 64 none: the most calls a caller weighed was 47,
regex.to's `main`.

Where the numbers come from. 31 is what inlining takes. 140 is the
ceiling of the trial as first written, kept: each call and set of what it
knows copies and simplifies the callee once, and the ceiling bounds that
work. 16 is a starting value that the programs do not move: with the
first form, any value from 10 to 21 opened the same calls; under 10
`formatInteger` stayed a call, and from 22 it opened where it drops only
two allocations. Without it, the five openings in a loop stay calls. 124
is four times what inlining takes, room for a small function in a loop to
open a call or two, and flat because a large caller is where an opened
loop spilled. 1024 and a fiftieth bind no program measured, whose largest
growth is 318: a fiftieth is 2%, past the 0.41% that raising inlining to
31 cost, so they stop only what nothing measured did. 8 lets every caller
whose growth passed its forecast by at most 7, within 124, keep its
calls, which is where the trials' forecasts fall, and refuses the five
that passed it by 10 to 20. 64 is past the 47 of the largest caller
measured, and bounds the copies one caller makes.

What the trial costs to compile. With the first form, a release build of
tensor_definitions.to did 1.6% more instructions than main's, and
tensor_mean.to 1.4%. Reading what calls know by `thread`'s reading, over
every local of each caller and with maps hashed by SipHash, took the
first to 2.4%. That reading now follows only the locals passed whole to
the calls it weighs, and `thread`'s maps hash with the compiler's own
(`hash::FastMap`), which makes that pass cheaper for every function: 0.5%
more than main for tensor_definitions.to and 0.8% for tensor_mean.to,
counted by `perf stat` as instructions in user mode.
In perf's samples the trial's own passes take about 0.15% of a build; the
rest is the code generator compiling what the opened calls add, which is
what the trial buys. A function of 3,000 calls of a function of cost 43,
each given a local that holds a different constant, which `thread`
follows though only 64 are weighed, builds in 1,287,022,593,159,
1,287,022,983,314 and 1,288,317,078,480 instructions against
1,286,816,613,602, 1,286,819,970,841 and 1,288,118,007,742 at the base,
0.016% more; nearly all of both is an older step of the code generator,
which grows as the cube of such a function's length.

Forms not taken. The room as half the caller's cost, the first form, let a
large caller open loops in proportion, and a large caller is where they
spilled. Our own trial of 2026-11-23 copied the whole caller at each call
to weigh it, closer to what the code generator sees; it cost more to
compile, and no row was measured with it. `thread` following a copy to its source
into a local that is tested, which shrank 8 of 12 programs in that
trial, is a change to `thread` of its own, not part of this bound.
Weighing a call by eight to the power of its loops' depth gave way to the
rule above, which needs no factor. Charging the rooms with the trials'
forecasts alone, the first form, let a caller grow past them unseen.

The limit: a call inside a body that was copied is not weighed again in
its new caller, where the caller's arguments might fold it further; it
was weighed in its first caller, with what that caller knew.

The trial as first written took tests/cases/run/tensor_definitions.to
from 2.29 s at its base to 10.0 s in a release build, 83% of it in
`mir::assigned_at_end`, which looked at every block and local once for
each panic, over a `main` that the trial let grow from 2,478 blocks to
4,474. Main had already made that look once per function (0641f666), so
the step showed only on the older base the trial was written on.

## A body of HTTP all there goes to hyper in place

A request's or a reply's body of no bytes, or of bytes all there, went
to hyper boxed, as `http_body_util`'s `Empty` or `Full` behind a
`UnsyncBoxBody`: an allocation of its own for every request and every
reply. `client::Outgoing` now holds them in place, `Empty` and
`Full(bytes)`, and boxes only a stream. It says to hyper what `Empty`
and `Full` said, as hyper frames by it: an exact length, which gives
`Content-Length` (none for no bytes), and whether the body has ended,
which gives `END_STREAM` on the frame of the head in HTTP/2. Bytes that
are empty are `Empty`, as `Full` gives them no frame. A unit test holds
the two answers and the frames against hyper's own types.

A Client also makes one empty body when it is made, which every request
of its without a body passes, where each such request made one and freed
it once sent: the runtime reads an empty body and never takes nor
writes it. PR #51 had every such request share one immortal empty body,
which needed a check on every handle's retain for an object never freed;
one a Client costs a field and no check.

## A body of HTTP is read on the task that reads it

A response's body read as a stream (`body()`, `lines()`, `events()`,
`json()`) went to a thread of the pool for each read, which waited there
for the next chunk: a hop for each read, and a task cancelled as it read
waited for that chunk before it stopped, where 11.15 has it stop at
once. A read now polls the body, and the connection that brings it, on
its own task, and when nothing came the task waits.

Either body, a request's or a response's, may be read by several tasks,
as the language lets two tasks hold one Reader, and hyper's bodies keep
one waker. So a body is held by its stream alone until a read waits, and
then shared with the waits and polled with one waker that wakes every
task that waits on it (`io::Arriving`). A wait gives its task's waker
before it polls, so that a piece that comes in that poll wakes it, and
takes it back when it ends with nothing, as one kept would pile up with a
loop of reads given up and make the task's next wait an allocation. A
piece that comes as a wait polls is the next read's, also when the read
gave up meanwhile: a read that gives up takes nothing and notes nothing.

Closing a body's stream while a read of it waits ends that read at once,
as closed, and lets the body and its connection go: the rule taken on
2026-12-09 for every stream, which pipes and sockets do not keep yet
(docs/pending.md). On main a response body's close did not even return
while a read waited.

A connection polled on a reader's task may let go of a stream, as the
file a request's body was sent from; closing it may wait, and a task
must not wait in the middle of a connection's poll, so `Turning::run`
holds what each poll lets go and closes it after, on a thread of the
pool. A read from a library's call on its C host's thread first moves its
task off that thread, as a wait does: polling there left tokio's and the
runtime's thread-locals on a thread the library does not own, which kept
it loaded.

## A request's head leaves hyper's read buffer

While the target and the header values hyper parsed are slices of its
read buffer, the buffer cannot be taken back in place for the next
request, and hyper allocates another of 8 KiB. A request of HTTP/1 with
no body now has its target and its uncommon header values copied into
one small allocation, and its common values made static, before hyper
reads again: http hello 1x1000 went from 19.78 MB to 11.59 MB a run, at
2.7% more instructions for the copy. A request with a body keeps its
head where it is, as the body's bytes follow it in the buffer; so does
one of HTTP/2, whose head is no slice of a buffer the next reuses, and a
target of a whole URL, as a proxy is sent, or of only an authority, as
`CONNECT`'s, which has no path and query for the copy to start from. A
unit test holds each of these against a buffer it checks is let go.

## multer gets a form's end a poll after its last bytes

multer 3.1, looking for a form's first boundary, polls the body a second
time within one `poll_next_field` and, at the body's end, fails with
`IncompleteStream` before it looks at the bytes it just took: a form
whose last bytes came with the body's end failed. The server's reader of
a form (`form_reader`) gives the end a poll after the data it came with.
The first of multer's two polls takes what the body has until it waits,
so the last bytes and the end must both come between the two: hyper,
which ends a body of a known length in the turn of its connection that
sends its last bytes, sends them so only when another worker polls the
connection in that moment. No case brings that race about; a unit test
drives the order, with multer alone failing it. Nothing is reported
upstream now.

## A thread looks its stack up only while memory is sampled

A memory profile left out what the host's futures allocate, as a
server's connections, polled on a worker's own stack outside any task:
the sampler knew only a task's stack. A thread now looks its own up while
memory is sampled, before it polls them, and the threads of HTTP's
runtime as they start; never in the allocator, where glibc's answer
allocates. Only then, as on glibc the main thread's lookup reads
/proc/self/maps, in 34 to 76 µs, and another thread's takes 1.5 µs, where
starting and joining one takes 26. What is still allocated with no
stack, as a thread does as it starts, counts in the profile as
`<unknown>` instead of being left out.

Outside a task the walk starts where the allocation is: no compiled code
is above there, and the search that finds a task's code under frames
without frame pointers could only find a word that a call left. No test
can hold that, as no program puts such a word there.

That search takes a return to compiled code only where the chain of
frame records from it holds to the stack's end: each returning into code,
compiled code's or that of an object the program loaded, and linking to
the next past it within the stack, up to one whose frame pointer is 0, as
the trampoline's and those of the frames that start a thread are. It
searches above the frames the chain from the allocation reaches, as a
word left among them would link to them. A return that a call left in a
frame of the library, which had not written over it, otherwise started
the walk at a record of no frame: a debug build of a program that
profiles every allocation while the host's futures run on its main task
gave 124 such stacks, whose addresses a replay did not repeat. A test of
the next record or two still took such words, as a frame that had gone
links to others that have gone too; over every case of a debug build,
the whole chain took none, and kept more frames of compiled code.

Code there is an address of a segment that runs, of the executable or of
a library it loaded, and on Linux for arm64 one that follows a call, as a
return does: a `bl`, a `blr`, or one of the calls that authenticate their
target first, `blraa`, `blrab`, `blraaz` and `blrabz`. GNU ld on arm64
keeps read-only data in the segment that runs, as CI's native runners
link the runtime's tests and as Debian builds its libraries, where lld,
which links them across, and tondo's own linker keep it apart: there a
word into a constant counted as code, and the search's test took a
record whose chain ended at one. About 1 in 64 such words still follows
what reads as a call, whose byte before it is a `bl`'s first, 0x94 to
0x97, and counts as code; the chain must hold past it too. A segment that
runs and cannot be read, as `--execute-only` links one, is taken whole,
as before, since its instructions cannot be read. On x86-64 GNU ld keeps
data apart too, since 2.31 (`-z separate-code`), and macOS's sections of
code hold only code: there the segment alone says it.

The trampoline's record, the first of a task's stack, returns into
nothing a call left: on x86-64 nothing wrote beside it, and on arm64 its
address is the trampoline's own, which follows no call. So it ends the
frames the chain from the allocation reaches, whatever is beside it, as
it ends a chain that holds, and nothing above it is searched: on arm64
Linux its frame keeps registers there, 96 bytes from the top, which the
search's test places a record among. A record left between the runtime's frames
and it, whose chain went on through a closure's frame to it, was
otherwise taken for a call of compiled code: on x86-64 since the whole
chain was asked for, and on arm64 once the trampoline's address was no
return. On x86-64 a record at that place with a frame pointer of 0 is
the first whatever is beside it, where a word that was not code refused
it before: nothing writes there on a task's stack, and on a thread's own
the test is that much looser than it was.

A walk ends at the trampoline's record without the address beside it. On
arm64 that is the trampoline's own, where `switch` went, which is no
return: read as one, the byte before it is another function's, and every
task's stack had one frame too many at its root, `shown::value` on macOS
and an address on Linux.

## What a request allocates is held by a test

PR #51's server and client part took 19, 19 and 23 allocations off a
GET read whole, a POST of 64 bytes and a reply with two headers of its
own, which only the benchmarks' rows showed. tests/http.rs builds a
server and its client in one program, in release, and counts what 200
exchanges of each allocate, on one worker, less what reading the count
allocates: a total 50 or more away from 200 times the count fails, so
that an allocation every few requests shows too. In 60 runs on glibc and
musl the totals moved by 4 at most, and by 11 once in the runs before;
on more workers a wake that meets a poll otherwise adds a few dozen, and
the read's own cost about 170. By commit, as the test's program counts
them with the compiler of each, leaving out those that moved no count:

| Commit | GET | POST | Reply with headers |
|---|---|---|---|
| main (5c6d8618) | 52 | 66 | 63 |
| A body all there in place | 51 | 64 | 62 |
| Common header values static | 48 | 61 | 59 |
| A reply's headers where the handler's array holds them | 45 | 58 | 52 |
| A request's method, URL and headers where the program holds them | 38 | 51 | 45 |
| Whether a body passed its limit kept with who answers | 36 | 49 | 43 |
| A body read whole in one chunk as it came | 34 | 47 | 41 |
| One empty body a Client | 33 | 47 | 40 |

It is held on Linux, where glibc and musl give the same on x86-64, and
glibc on arm64 the same again: 6,601, 9,400 and 8,000 in 200 under
qemu, the POST 9,403 once in five runs. macOS allocates more, as there
the first lock of a mutex allocates the system's, and is not held: on an
M2, 7,383 or 7,384, 11,400 or 11,401 and 8,800 in 200 in five runs,
some 37, 57 and 44 a request.

Against main, by the whole rule, http hello 1x1000 went from 49,000 to
30,000 allocations and from 20.54 MB to 11.49 MB a run, in the same time
with 2.9% fewer instructions; hello 64x100 from 313,953 to 192,387 and
from 131.4 MB to 73.6 MB; json 64x100 from 454,528 to 301,269, 32%
faster; tls 64x100 from 378,589 to 263,588; echo 1MiB from 123.5 to
106.3 allocations. The rows behind Go in bytes stay so: hello, both
rows, at 11.49 MB and 73.6 MB to Go's 6.47 MB and 50.0 MB, and echo
1MiB, at 10.97 MB to 4.54 MB. net echo 1MiB, at 5.18 MB to Go's none,
stays behind too, and its bytes are the run's, not a commit's: across
main and the thirteen commits the series was measured at, none of which
touches its code, it read 5,177,806 three times and between 5,570,723
and 5,767,182 the other eleven, and the whole rule's run of the last
read 5,177,806 again. The rows the commits' messages give are that
series' run, each against the one before it.

## A group lets go of the joins it holds

A group's last reference freed every join added to it, whatever else
held one. `waitOrCancel()` and `cancel()` of an array of tasks add to a
group joins the array keeps: the loop over the array retains each, and
`group.add` takes that reference over, so that both hold it. When the
array went after the group, its release let go of joins already freed,
taking one from the first word of each block. A thread keeps up to 64
freed blocks for its next spawns; past those, the block was mimalloc's,
whose first word is the next free block, and the free list then pointed
a byte before one. mimalloc crashed on it when it next gathered the
page, most often as the program ended. CI showed it on aarch64 musl, as
`http_client_empty_body` killed in `_mi_page_free_collect` after its 64
tasks; it is older than the series that case came with.

So the group's last reference cancels and finishes each task as before
and lets go of its own reference only: whichever of the group and the
array goes last frees the join. `free_join` has no other caller but a
join's last release. A tuple's `waitOrCancel()` and `cancel()`, which
the compiler writes, let go of a tuple that is a temporary or a local
before the group is made, so that the group holds the only reference
to each join. A tuple that a function takes as a parameter is its
caller's until the call returns, and holds them beside the group as an
array does: a debug build of `tasks_tuple_parameter` lets the group go
first, and the caller's tuple after it. The callers of `group.add` in
the standard library add a `spawn` of their own, which nothing else
holds.

`tasks_wait_or_cancel_rounds` gathers 200 tasks fifty times; main's
`tondo` crashed it in each of 20 runs, linked dynamically or
statically, and the mend in none. `tasks_cancel_rounds` stops them with
`cancel()`, whose array a release build lets go before the group and a
debug build after it: built for debugging, main's `tondo` crashed it in
each of 20 runs, either way linked, and the mend in none.
`http_client_empty_body`, run with the cases' environment on x86-64,
crashed 9 times in 3,000 and, statically linked, 168 times in 3,000,
and 42 in 524 with the `tondo` from before the HTTP series; with the
mend, 0 in 3,000 each way.

A task whose `recover` had ended when it panicked leaves its panic in
its join, for whoever waits for it (15.9). `job.wait()` gives it there.
A group's waits take a value of zeros from such a task instead, and the
panic goes on where the join is freed: while the group's last reference
freed every join, that was inside the wait's call, within the `recover`
around it. Once the group let go of its own reference only, a join that
a parameter's caller held gave its panic where the caller let go of the
array, outside that `recover`, after `waitOrCancel()` had given a value
of zeros for it, or `cancel()` had ended.

So the group's last reference takes the panic from each join it lets go
of and goes on with it there, as freeing the join did before, whichever
reference to the join is the last: taken from the join, it goes on once.
`recover_tasks_cancelled_in_a_parameter` cancels, inside a `recover`,
the tasks of an array that a function takes as a parameter, one of which
panicked after its own `recover` ended, and prints the panic it stopped,
as main's `tondo` does. With the group letting go of its own reference
and nothing more, it printed `cancelled` and the program ended on the
panic, built for debugging, where the array goes after the group, or
live. The same with `waitOrCancel()` printed `values [0]` and ended so,
built for release or for debugging; no case holds it yet, as a live
build of it leaks with main's `tondo` the array that the wait returns
(`docs/pending.md`). `recover_group_panic_while_unwinding`
unwinds from one panic through a group that holds another: `recover`
gives the first, and the other is reported as suppressed (15.7).

The rest is as on main and owed, in `docs/pending.md`: a group's waits,
and `select`'s, give a value of zeros for such a task rather than its
panic, and `group.next()` gives `some(0)`; and the group's release is
not a point after which compiled code looks for a panic, so that one set
there can run on past its `recover`, a live build leaks the value the
wait returned, and a second is dropped.

## The server reads a body its program did not read

A handler that answers without reading the body of an HTTP/1 request,
as one that redirects, let hyper read what came with the head and close
the connection on the rest. A client still sending the body, as a stream
is sent, in chunks, met the closed connection as a reset, and often
before it had read the response: `http_redirect_url` failed on CI with
`error writing a body to connection: Broken pipe` for its stream's 307,
76 times in 2,000 runs built with the system's `cc` and 61 with
tondo's linker, 16 at once. Go's client fails so too, against this
server, 16 times in 1,000: it gives the error when the write's failure
comes before the response. Go's server reads up to 256 KiB of a body its
handler did not read, so that the connection stays open, and against it
neither client failed in 1,000 runs.

So the server does as Go's: when the program lets go of a request whose
body of HTTP/1 it did not read, a task reads up to 256 KiB of it, within
the body's time, and the connection takes the next request; past that,
it closes as before. HTTP/2 ends a stream on its own, and needs none.
`http_redirect_url` then passed 2,000 runs of 2,000 either way, and
Go's client 1,000 of 1,000.

## A debug build keeps each binding where the debugger reads it

A build with `--debug` of one long function took minutes and gigabytes
where its release build took a tenth of a second: one function of 750
calls, each `t += pick(c, n)` with a local of its own, took 61.8 s, 383.7
billion instructions and 3.8 GB at 0132ceeb, about its length to the power
2.7, 84% of it in regalloc2's backtracking allocator. The allocator was
not the cause. The probe at each line stored the value and the address
of every binding of the function where the debugger reads them, and loaded
each binding held in a variable back, so that what the debugger changed
there was what the code read next: the code grew as the lines times the
bindings, and each call had every binding live across it. Such builds come
from `--debug` in `run`, `build` and `test`, `--record`, `tondo debug`, the
DAP and the MCP's `debug_start`, and the cases' debug and replay modes; a
plain `tondo test` builds for release.

A named binding held in a variable now lives in a slot of its own in a
debug build: it is stored there where it is defined and loaded from there
where it is read (`FnCodegen::copies`), so that a probe copies nothing and
what the debugger's `set` writes is what the code reads next. A binding
that points to its value has its address written into the debugger's table
where it is defined, and every other binding's address, and each captured
one's, is written once where the function starts. The probe says the line
and nothing else. Release builds, and those with the tables of dumps, keep
their code: `tondo asm --all --compiler HEAD` over bench/tondo and every
example, programs and tests, said a release build makes the same code as
0132ceeb's.

Built with `--debug`, by instructions, at 0132ceeb and now: the function
of 188 calls 13.43 G and 0.79 G; of 375, 65.86 G and 0.94 G; of 750,
383.7 G and 1.27 G, in 0.14 s and 164 MB; of 1,500,
2.07 G; of 6,000, 10.42 G, in 0.96 s and 672 MB. `bench/compile.to
--guard` builds its one function of 1,504 and of 12,004 lines with
`--debug` too, bounded at 10 times as the others: it grows 8.2 times,
1,268.7 M to 10,412.7 M. A probe that copied every binding again would
grow it as the square of the length.

Cranelift's single-pass allocator was tried first, alone: the function of
750 calls built in 4.2 s, 52.2 G and 1.67 GB, that of 1,500 in 23.7 s and
6.5 GB, that of 6,000 past 40 GB, and the allocator took 3.4% of the
profile of the 1,500; the rest was the size of the code. On the code as it
is now, it did fewer instructions up to 375 calls (0.89 G against 0.94 G)
and more from 750 (1.30 G against 1.27 G; for 6,000, 23.03 G and 1.53 s
against 10.42 G and 0.96 s), so `--debug` keeps the backtracking one.

The debugger reads each frame as before, and better. Every case of
tests/cases/run under `tondo debug --json`, the same script of steps and
`locals` in each frame, run twice with 0132ceeb's compiler and once with
this one: 270 cases stopped at the same 16,192 places with the same
values, 8 differed only where the base differed from itself, and 32
differed, each where the base was wrong or by chance. A caller's frame
showed the copy its last probe had made rather than its value:
evaluation_order.to's `b` as `[1, 2, 3]` where it held `[2, 3]`,
function_forms.to's `error` as `InvalidIndex` where it held `InvalidData`;
in 13 cases the base ended with 3, a fault while reading such a copy, where
this one ends with 0. A frame was read with the bindings of another
function of its name, as the closures of a function, the instances of a
generic and the defers of a function share it: call_once.to's
`invoke[closure fn()]` was shown with another instance's capture, and the
first defer of defer.to's `early` was compared with the second. The rest
moved by chance: a time in an archive's header, a count of allocations
that moves from run to run, the order of other tasks. No case ended with 3
here.

The debugger found a caller frame's function by its name, a fault older
than the mend, which turned its garbage into a crash. It finds it now by
its code: the debug table gives each function its number among the
program's functions (`C`), and the return address finds that number in
the table of the code; a live build's patch, whose code that table does
not number, is still read by name. A test in tests/observe.rs holds it,
`a_frame_of_a_closure_shows_its_own_bindings`. Of the runtime's functions, 21 change,
the debugger's, whose `Function` holds that number; 346 others change only
in the numbers of their labels of constants.

The debugger's tests pass: those of observe.rs, those of the debugger in
cli.rs, mcp.rs and testing.rs, and every case in the debug and the replay
modes. `tondo test --debug` over bench/tondo and the examples runs as many
instructions or fewer, 1,219.1 M before and 1,214.8 M now for bench/tondo,
and builds as fast or faster.

## A replay gives a profile back whole

On 2026-12-10 `profile_memory_host_main.to` failed its replay on arm64
macOS in CI's debug replay job, at d2f09229: the replay met a
`clock_gettime` where its recording had the `isatty` of the last
`println`, 8,506 probes after the start. A recorded run and its replay run
their tasks in a seed's order, where a task gives way after every call that
may wait, as each call of the closure a `filter` is given, and every
sixty-first time the worker drives the HTTP runtime, which reads the clock
and polls the network. The case filters the lines of its memory profile,
so the number of times it gave way before its `println` was the number
of those lines; and the profile was each run's own. What it sampled came
from where the run's code and allocations were, which a replay has
elsewhere, and from what the recording itself allocated. On Linux, a copy
of the case that printed its profile showed stacks of `http.deliver` and
`main` in the recorded run where its replay had `http.bound` and the
growth of a spawn's registry, and that replay ended at its first `println`.

Only the samples of processor time were kept, as the entry of 2026-11-03
says. Now every profile the program makes is kept as the program receives
it, its pprof and its folded text: of memory, tasks, waits and processor
time, and those `Profile.since` makes. The replay gives it back. It makes
its own first, as the recorded run did, so that the hash maps and the
calls after it come as they came; the samples of processor time are no
longer kept apart. The runtime reads its executable's table of symbols
outside the program's calls, wherever a profile or a fault first needs it,
so a replay reads the file itself and the recording no longer holds it:
the case's recording went from 4,975,576 bytes to some 353,000 on Linux.
observe's `a_replay_gives_watches_and_profiles_back` prints a memory
profile whole; before, its replay ended at a `write` the recording had
elsewhere. The case and a copy of it that prints its profile then gave
the same output in every replay, 170 here and 280 on an M2.

## The test of a request's allocations keeps the least of three windows

`a_request_allocates_what_it_did` failed in CI's musl job at d2f09229: "a
POST of bytes: 47 expected, 47 found (9457 in 200)", 57 over 200 × 47
against a bound of 50, a line that hid what failed. Its program, built by
the `tondo` of 8c7b6cb7, 2ade32e5 and d2f09229 and run in turns, 320
times alone and 320 at 15 at once each, put a POST's 200 past 200 × 47 by
up to 44, 50 and 59: the same at the three, older than the server's read
of a body its handler left (0d65473b), whose task never starts for a body
the handler read, as `bytes()` takes it: a build that counted them
started none in 960 runs, each POST let go with its body taken. The
memory profile of every allocation in the POST's window, in runs 20 or
more over against runs at 2 or less, put the difference in `Wait::new`
under the server's `connection_next` and `request_read`: `io::wait_in`
makes a `Wait` for each round of a wait, and a wait that a wake ends
before what it waits for is there, as the next request or its body a
little late, takes another.

Timing only adds such allocations. So each shape counts three windows of
200 and keeps the least, which an allocation every few requests still
raises in each, and the bound stays 50. Its lines say each total, how far
it is from 200 times its count and whether within the bound: "a POST of
bytes: 9457 in 200, 57 over 200 × 47, past the bound of 50". The new
program, built by the `tondo` of 8c7b6cb7 and d2f09229, came at most 10
over in 1,280 runs, half of them 16 at once. One `Wait` for all the
rounds of a wait is a row of docs/pending.md, to weigh against the rules
of waits and wakes.

## A benchmark says what else counted while it ran

A program that reads its metrics counts for the tools from its start
(standard library 14.25), and so pays at every allocation: a region's
value goes the slow way, through the sampler of the memory's profile.
`bench/tondo` read its metrics in one test, to know a timer was set
before the row that measures the echo of lines while one waits, and
from then on every row of the project ran so: with main's compiler at
8c7b6cb7, `trim` took 561 instructions a run where it takes 326 without
that read, `toUpper ascii` 1,626 where it takes 1,410.
Nothing said it: a comparison of two compilers on that project had it on
both sides, and the rows compared with Go's only looked slower.

That row now waits on a flag its sleeper sets as it goes to sleep, and a
short sleep. And `tondo test --bench` says, in a note at the end of its
report and in `hooks` of the JSON's `bench`, each hook besides the
benchmark's own that was on while one ran, what turned it on and where:
the place of the program that reads its metrics or starts sampling its
memory, the variable of the environment that asked for the tools, the
leak check or a budget, or a profile of memory asked of `tondo test`.

## Each process is killed before its group

`kill_all` signalled a group, then each of its processes. A group's
signal may reach its members one by one, and a leader signalled after
its child could run once more when the child died: `process_groups.to`
failed once in CI on arm64 macOS with a shell that said `Killed: 9` of
its `sleep` and ended with 0. Each process is now signalled first and
the group after, in `kill_all` and so where a grace ends in `stop_all`,
which costs nothing and closes that sequence, whether or not it was the
one: the failure was never seen again, in 31,000 runs of the shell and the
case on an arm64 Mac. A unit test holds the order.

## A replayed write longer than its buffer ends the replay

A replayed `write` gave back the count its recording wrote. When the
program went another way and wrote less, the standard library cut its
buffer at that count and panicked, `range start index 52803 out of range
for slice of length 49735`, without a word of where the run diverged. A
replayed `write`, `writev`, `pwrite`, `pwrite64`, `pwritev`, `send`,
`sendto` or `sendmsg` whose recorded count passes the bytes it is given
now ends the replay there, as a call the recording does not have does:
`the replay ends here: the program writes 6 bytes where the recording
wrote 600`. Such an end comes inside the write, and to standard output
it comes with Rust's buffer of it taken: the replay now ends through the
C library's `exit`, which runs what the runtime registered for the end,
where Rust's took that buffer again and panicked, `RefCell already
borrowed`. A test replays a recording whose write of six bytes says 600.

## A live process's manifest is known by when it started

Once a patch went in, the toolchain kept the process's manifest as
`<build>-<pid>.json` and read it before the build's own. Nothing removes
it when the process ends, so a later process of the same build with the
same pid, as the first processes of every container have, read the slots
of the one before, and a call in it said `the program is not a live
build`: on 2026-12-09 the local CI's loops failed observe's
`a_call_in_the_replay_of_a_test_changes_nothing` in 15 runs of 16 so. The
runtime now gives when its process started, in nanoseconds since the
epoch, in its `live` answer, and the manifest is
`<build>-<pid>-<started>.json`: one that another process left is never
read. A slot with no code says so, `slot 12 of the live build has no
code: no patch of this process filled it`, where it said the program was
not a live build. A test puts an earlier process's manifest under the pid
of the next, which evaluates as before.

## A build slower among the cases is built again alone

The gate's step of build times failed main-mends' gate on two cases built
in 1.89 and 1.69 s against 0.92 and 0.81 by main's tondo, which built
alone, ten rounds each, took no longer than main's: the step's own
builds had raised the load from 5.7 to 74 on 32 cores. With
`TONDO_CASES_BUILD_AGAINST`, a case whose build among the others takes
more than a second and twice the other compiler's is now built again once
they are done, alone: ours, theirs, and ours again. It fails only if the
shorter of its own two is still more than a second and twice theirs, and
its line gives both measures. CI's build-times job runs the same test.

## The check of leaks ends what the client's connections leave

A program whose `main` returned while a request's body was still on its
way could end with 99 under the check of leaks, `1 object(s) leaked`: the
future of the client's connection, run at the workers' turns, held the
body's stream, and nothing polled it again. Against a server in another
process that keeps its connections, a client that posts two streams of
five bytes and ends at once leaked in 156 runs of 2,000, 16 at once, 31
with one worker and 29 with two. Wherever such a future was left, in 35
runs of 2,000 with the workers by default and 38 with two, it was still
there 500 ms later, made ready and in the list of the workers' turns,
with no worker to take it: the main thread leaves the loop once `main`
returns, and the wake of a future made ready off a worker can reach none
(docs/pending.md, owed with the scheduler's piece). Other workers, which
still run then, turned such a future now and then; with one worker,
nothing does, and a body that never ends leaked in every run. A recorded
run left one more thing: the read of a stream that is not a pipe is work
its one worker does between its tasks, and that work, never done once
`main` returned, held the stream as well.

A program that ends sends nothing more, as Go's does not. So when the
leaks are checked, the end of the program ends the futures `detach` runs
that are still turning, after the tasks, as it ends the contexts' values
and the channels of signals, and drops the work left to a recorded run's
worker; both let go of what they hold. The futures are listed only while
the leaks are checked: any other run pays one branch for each
connection. The runs against the other server leaked in none of 2,000,
in each of the four ways. `http_body_sent_at_exit.to` holds both ends
with one worker, posting the zeros of `/dev/zero` to a server that
answers 307 and keeps the connection without reading them. Built by
main's `tondo` it leaked in 100 runs of 100, in release and recorded, and
now in none of 100 either way; with the futures ended and that work kept,
its recorded runs still leaked in 16 of 20.

## A wait on the HTTP runtime lets go of the task's `Wait` before it wakes it

`a_request_allocates_what_it_did` failed in CI at 7da5355c in the least
of its three windows: "a POST of bytes: 9469 in 200, 69 over 200 × 47,
past the bound of 50". The entry before this one put the excess in rounds
of `io::wait_in`. Who called `Wait::new` in the profiles it was drawn
from says otherwise: in every one of them the server's read of a body and
the client's send called it 200 times, and the server's wait for a
connection's next request did not call it in the runs 1 over or less, and
called it 4 to 30 times in the runs 29 or more over. A task keeps the
`Wait` it waited with for its next wait when nothing else holds it
(docs/speed.md, C). The server's task reads a body through `http::wait`,
whose `Done`, on the runtime's thread, notified the task and only then
let go of the `Wait`, as a struct's fields drop after its `drop`. When the
wake let the task run before that thread went on, as on a few cores,
where a thread that is woken takes the core of the one that woke it, the
task came to its wait for the next request with the `Wait` still held, and
made a new one.

`Done` now claims the wait and lets go of it before it wakes the task.
Nothing reads the `Wait` after that: `notify` reaches the task through
its pointer, which `Done` read from the `Wait` while it held it. This
entry had `Done` mark the end before its notify, which let a task go on
before it was notified: the next entry says why, and in which order
`Done` notifies and marks the end now. testing/models/tests/let_go.to
finds the new `Wait` of the old order.

The test's program, built by 7da5355c's `tondo` and by this one's, ran on
one worker pinned to cores with taskset: 30 times on 2 cores, 30 on 4,
and 120 four at once on 2. The least window of a POST went past 200 × 47
by at most 3, 1 and 43 at 7da5355c, and by 0 in every run of this one.
In 20 profiles of the POST's window on 2 cores, the server's wait for the
next request made 1 or 2 new `Wait`s in 5 of them at 7da5355c and none in
any of this one's. The GET and the reply with headers went up to 5 and 6
over at four at once on 2 cores, with either `tondo` alike. This machine,
pinned, did not reach CI's 69: four at once on 2 cores came closest.

The row of docs/pending.md about one `Wait` for every round of a wait
goes: its ground was the reading this entry corrects. In its place, a row
for `tondo profile show --callers`: only who called `Wait::new` told the
runs apart, which took Go's `pprof -peek`.

## Done notifies the task before it marks the end of its wait

A review of the entry before showed that a task can leave a wait that
`Done` has claimed before `Done` notifies it. Its park returns on any
notification the task holds, and `block_fully` then leaves once the wait
is claimed; and two places leave a task a notification that is for no
wait it is in. `io::wait_in` returns when its future is ready without
claiming its `Wait`, so a wake during that poll leaves the task notified,
and a waker the future kept may notify it later, in whatever wait it is
in then. `live::park` may be let go between putting its wait in the list
and reading the barrier, and then not wait. `http::wait` goes on once
`Done` marks the end, which `Done` did before its notify: the task could
go on, end, and its `Task` be freed or given to another task before
`Done` notified it through its pointer. The order before the entry before
had that window too, between its claim and its notify; the entry before
made it wider, across letting go of the `Wait` and the lock of the end.

`Done` now claims, lets go of the `Wait`, notifies, and only then marks
the end. A task that a stray let out of the wait waits in `http::wait`
for the end, so it is still there when the notify reaches it, and that
notify is one more stray, which a wait that loops on its claim, as
`block_fully` does, takes as nothing. A task notified as it should be
waits for the end only if the runtime's thread stops between the notify
and the end, which comes right after it. testing/models/tests/let_go.to
now gives the task a stray at any time: in this order the task never goes
past the end while `Done` owes its notify, in 351 states with a cancel
and a deadline that may claim first, and its next wait is still the one
it kept; in the order of the entry before, and in the one before that, it
goes past. Every wait that counts on its task staying parked until what
claimed it notifies is to be checked against such strays: a row of
docs/pending.md.

## The worker back from the network's wait tells the monitor of a timer

A timer that fell due while every worker computed could wait for a task
to end. A task made ready off a worker, with one worker in the network's
wait and none asleep, wakes that worker (`wake_one`), which came back,
took the task, and told nobody, where the last worker back from a sleep
tells the monitor (`watch_busy`). The monitor, parked with no end since
before the timer was set, as nothing waited then, slept on, and nothing
fired the timer until a task ended or waited, never if those tasks spun
waiting for the one asleep. workers_timer_monitor.to makes it with two
threads of C, one whose sleep wakes the worker in the network's wait and
one that starts a task that computes, which that worker takes: at
8184947e, in a first form of the case whose main computed for 3 s at
most, its sleep of 300 ms took 2,952 ms in five runs of five, and ended
as main stopped computing. The case holds an order now, not a time: main
and the task compute until the sleep ended, a round counts if the task
computed as it did, and code that leaves the timer to a task's end keeps
main computing until the runner's cap. The task starts once the worker
is back in the network's wait, so that its wake goes there, and each
round sleeps twice as long as the last, six rounds at most, 18.9 s
together. With the tell turned off at the piece's head, 20 runs of 20,
one at a time, ran to the runner's cap; with it, 10 runs of 10 made the
shape in the first round, its sleep of 300 ms taking 401 ms. At a
quarter of a core 10 runs of 10 made the shape in the first round, in
0.47 to 0.52 s, and under qemu's emulation of arm64 at 4 CPUs in 0.59 to
0.60 s.

That worker now tells the monitor as it comes back, under the queue's
lock, when no worker sleeps, no end keeps the first timer, and the
monitor parks with no end or past the timer (`timer_unwatched`). Each
look of the monitor records under the same lock what it parks until if
it parks after it: the first timer's end when nothing waits, no end
otherwise (`monitor_until`). Telling it at every return with none
asleep, as the way back from a sleep does, would wake it at every event
of a server whose workers are all busy while a timer waits, two
switches of a thread each, which workers_timer_wakes.to counts; read
so, it is woken once for each timer. A monitor parked until a later
timer's end is told too: told only when it parks with no end, it slept
past the timer (testing/models/tests/timer_monitor.to, whose third test
holds that, and whose second the code before).

A worker at a pick, with tasks in the queue, holds the network's wait too
and looks at its events, back at once, with no end among those that keep
the timers. A timer set then wakes that look, not the monitor: back with a
task to take, it tells the monitor as one back from the network's wait
does (the model's fourth test). Only the model holds it: the timer would
have to be set between the worker's claim and its look, and the stall at a
pick (`TONDO_RT_STALLS`) comes where a seed says, with no note a test
could wait for.

Waking the monitor from `wake_one` instead, when it wakes the worker in
the network's wait with none asleep, would wake it for the timer's own
wake too, before any task holds that worker, and leave out a task the
worker finds on its own as it comes back; the way back is where the
worker knows it holds nobody's end.

## The given and the added workers sleep apart

A retirement owed woke every worker asleep and the one in the network's
wait, as only a worker the runtime added pays it and which of them slept
was not known: each given worker so woken looked, found nothing and slept
again. In a program whose calls of C hold every worker, as many as its
cores, each round of returns woke all the others for one or two
retirements. Now the workers the runtime added sleep on condition
variables of their own, one for each domain beside the given workers'
(`READY_ADDED` beside `READY`); the queue counts them asleep in each
domain (`added_in`) and says whether the worker in the network's wait is
one (`poller_added`); and the wake for a retirement wakes only those, every
added worker asleep and that one. The wakes that end the program or the
runtime wake both.

A wake for tasks goes, under the queue's lock, to a given worker while the
domain's count holds one, else to an added one (`asleep_in`). The counts
hold a worker woken until it takes the lock again, so such a wake may go
where none waits while one sleeps in the other place, which one condition
variable never did. The worker woken first then stands for it. Back under
the lock it looks: it takes `waking` and a task, and wakes another if
more wait, tasks or the host's futures, whether it was woken to seek them
or for another reason, as a retirement's wake or its timer's end; or it
retires and wakes one. What it leaves waits for its next look, or for the
monitor, which counts the host's futures as it counts tasks (`tasks_wait`)
once no worker rests. A thread that leaves the loop instead, one whose end
came or `main`'s once the program ended, wakes one while anything waits:
a task in the queue, in a worker's own or next to one, a timer, a future
of the host, or a recorded run's signals, which wait for a worker's turn.
One whose end has not come sleeps a RECHECK at a time, which no wake ends,
and a wake that came as one ended, before the lock was its again, reached
nobody: back under the lock, it looks if anything waits. Before, a thread
that left woke one only as the seeker or to keep a timer it left unkept,
and `main`'s still did until this was reviewed: a task that a worker that
retires left in the queue, or a future of the host, was lost while another
worker slept, with one place to sleep as with two; a thread whose RECHECK
ended looked at nothing but its end; a worker woken for another reason
took a task and passed nothing on, so that a future of the host made ready
as it came back waited, the added worker asleep, for that task to end or
wait, which a task that computes does not; and where a wake was passed on
or looked for again, a recorded run's signals did not count. No run is
known to have lost one: threads with an end work exploring orders, as a
recorded run does, where the runtime adds no worker, and after a panic
with one worker, there or with `TONDO_WORKERS=1` or one core, where the
monitor may add workers beside the main thread; and `main`'s leave, once
the program ended, comes while its end waits for the other tasks' cleanups
or for their memory to be freed.

The models hold both. retire.to wakes the added workers that rest, for
89,457 states where waking every one at rest made 92,802; a wake that
reaches only those asleep, not an added one in the network's wait, leaves
the retirement owed in the four shapes with sockets, and one that reaches
only the given ones in every shape. wake.to has a variant for the code as
it is since "Only a worker the runtime added retires" (`Change.apart`):
added workers that alone retire and that a retirement wakes, two places to
sleep, counts that hold a worker woken until it is back, and what comes
from outside: a stray wake as a signal's, a task made ready by a thread of
its own, a timer due, a task a worker that retires left in the queue, and
a future of the host made ready (`poll_soon`). It holds where it starts as
Wake.tla does (4,803 states; 192 with the call of C that never returns),
and where `main`'s worker and an added one sleep and a stray wake comes
before each of the other four (27, 101, 27 and 14 states), shapes in which
the counts send the second wake where none waits while the added worker
sleeps. With `main`'s worker leaving as a thread that works until
something, none is lost (12, 22, 10 and 8); as that thread woke one only
as the seeker or to keep a timer, the task from outside and the timer
were kept, and the task a worker that retires left, and the host's
future, stayed with the added worker asleep. A thread that sleeps a
recheck at a time and comes back under the lock with work to look at
looks (13, 17, 13 and 11 states, as the four come while it sleeps, and
11 as a recorded run's signals do); as it looked only at its end, each
of the five stayed with none to take it. And
a future of the host counts as work where a task does: the first worker
woken for a task from outside, with the future made ready as it takes the
task, wakes the next for it (77 states, with the call of C that never
returns); counting only the tasks, it left the future waiting and the
added worker asleep, as a leaving thread did. So does a worker woken for
another reason, by a task a worker that retires left or by its timer's
end, the future made ready as it comes back, and its task then computing,
which the monitor does not watch while the added worker rests (108 and
207 states); passing a wake on only as the seeker, it left the future
waiting. Only the model holds it: the future would have to be made ready
between the worker's wake and its look under the lock, where no stall
point lies. A recorded run's signals are work too, for a thread that
leaves (8 states) as for one back from a RECHECK; counted by neither, they
waited with the added worker asleep.

The cost is held by `bench/workers`, rows of the runtime
alone, judged against the `tondo` before a change and never against Go,
as no Go program does the same work. Its `a round of stand-ins` holds
every worker in a call of C, lets every call return and waits until the
workers are back to their number, 32 on the machine it was measured on,
one a core. Against the `tondo` before this change (9e833283, sha256
afdbb29e…), the change's own (47f4a4b8, 9120750f…) ran 11.5% fewer
instructions and 23.3% fewer cycles over four orders of the code, in the
same time, which the round's waits make; each alone ran 797.5 thousand
instructions a round for 889.7 thousand. The program the row was taken
from, 300 rounds six times on each side under `perf stat`, counting the
program's own instructions, ran with 16 workers 200.3 million
instructions for 215.3 million and 230.2 ms of processor time for 316.1,
and with 32 workers 249.7 million for 284.7 million and 346.7 ms for
557.2: medians, whose ranges do not meet. The row sees the slots taken
again too: "Take the slot of a worker that retired for one that starts"
(c5ea7a00, e40406fe…) took it from 2.76 million instructions a round
(0be45f1a, 2bc7af8a…) to 899.0 thousand. The `tondo` before "Only a
worker the runtime added retires" cannot run it: in each of three runs,
some hundreds of rounds in, a retirement was lost, and the round, whose
workers never came back to their number, failed after its ten seconds.

The worker back from the network's wait passes no wake on as one back
from a sleep does; as the seeker, as it leaves, for a timer it left
unkept, or when `more` says the queue holds more, it does as before, and
for a future that a turn of its queued it wakes one that sleeps as its
turns end, when the counts say one does, as every worker does ("A turn
that queues a future of the host wakes one"). As "Pass on a wake from
any wait" first made it, it read every worker's count of tasks and the
host's at each return that took a task for none of those, which in
bench/tondo's echo rows is each round trip: against main (8184947e,
sha256 282d581c…), the branch's head then (39fc7cf3, 160d1c60…) ran 3.4%
more instructions on `net echo 1x1000` and 3.0% more with a timer, in
the same time. The counts never hold that worker at rest, so `wake_one`
sends it a wake only when none rests: for a task in the queue, which it
takes or `more` counts; a future of the host, which `poll` turns as it
comes back; a timer, which it fires or keeps; or a recorded run's
signals, which it takes at its look; and the monitor's word to look
comes only while none rests. The network's events, a return with nothing
ready, as an interrupted wait or the end of the program, and, for one
the runtime added, a retirement's wake bring it back whatever the counts
say: what the events woke it takes itself, and the retirement it pays. A
worker that comes to rest after it looks first. wake.to holds it with
`Change.network`: the wait claimed where a worker would sleep, the wakes
`wake_one`, a retirement and the monitor send it, the events and a bare
return, and the way back, the turns with the lock let go and the lock
taken again. With the pass-on or without, no task is lost: without it
15,008 states from Wake.tla's start, 278 with calls of C that never
return, and, from `main`'s worker in the network's wait beside one that
runs a task and then each event from outside, 1,577 to 104,498 states,
236 to 7,367 with such calls and 34 to 2,701 with tasks that compute;
with a third worker asleep beside them, 25 to 20,257, and 34 to 9,215
with tasks that compute. A wait that drops the wake `wake_one` sends it
leaves each event with none to look. Over four orders of the code,
against main, "Pass no wake on from the network's wait" (1fb0247e,
696ec5cf…) runs 0.9% fewer instructions on `net echo 1x1000`, 1.0% fewer
with a timer and 0.6% fewer on `tls echo 1x1000`, in the same time, and
the http rows within 1%; against 39fc7cf3, 4.2%, 3.8% and 2.3% fewer.

## A turn that queues a future of the host wakes one

A turn of the host's futures may queue another: HTTP/2's stream after
its connection's turn (`Streams::execute`), a connection of the client
that `server::detach` starts, or a future that wakes itself. On a
worker, `poll_soon` puts it in the host's list and wakes nobody, as the
worker turns the list again before it waits. But it may take a task
first, and the task may compute: back from the network's wait with
events that make ready a task and a future, the worker turns the future,
whose turn queues another, takes the lock again and pops the task,
neither the seeker nor back from a sleep, so it passes nothing on; the
monitor watches no worker held while one rests, and another sleeps. The
future waits for that task, for good if the task never waits. Main
(8184947e) has the same path, as has the look at the network every 61
picks; "Pass on a wake from any wait" closed it by chance, reading the
host's list at each return, and "Pass no wake on from the network's
wait" opened it again.

`turn_host`, when it turned any and the host's futures still wait, now
calls `wake_idle`, which wakes one that sleeps when the counts say one
does and none seeks. Every worker turns them there: at the top of its
loop, at its look under the lock before it would sleep, and back from
the network's wait; when none waits, it costs one load. It narrows the
wait and does not close it. `wake_idle` reads the counts without the
lock, so a worker about to sleep that looked at the host's list before a
turn queued the future sleeps past the wake; with none idle it wakes
neither the worker in the network's wait nor a parked monitor; and a
future that a task queues, not a turn, still wakes nobody. Those, with
what wake.to leaves out of them, are owed first in the scheduler's
follow-up series (docs/pending.md, the wakes for the host's futures). A
pass-on as the worker takes its next task, as the review proposed,
carried whether it turned any through `work_loop` and the result of
`poll`, which moved the loop's code: over four orders of the code,
against "Pass no wake on from the network's wait" (1fb0247e, 696ec5cf…),
that form ran 1.2% more instructions on `net echo 1x1000`, 1.3% more
with a timer and 0.8% more on `tls echo 1x1000`, where this one runs the
net and http rows within 0.2%.

wake.to holds it as far as its steps go: a turn may queue a future
(`Phase.Turns`), the lock is taken again after the turns
(`Phase.Turned`), and a worker whose turn did so wakes one in a step of
its own before any other (`Worker.wakes`), the look at the counts and
the wake as one. From `main`'s worker in the network's wait beside one
that runs a task that computes and a third asleep (`besideThen`), with
events that make ready a task and a future, no task is lost in 1,883
states; with a turn that wakes nobody (`Change.turnSilent`), the model
finds the path above. No test of the code shows it yet: the runtime's
unit tests run no scheduler, which runs only in a compiled program, and
the stops that open a race in a run (`stalls`, toolchain 7.17) have none
on this wake's path; one in `turn_host`, between the turns and the wake,
is part of the row owed.

Over four orders of the code, against main (8184947e, 282d581c…), the
branch with it (7b05f92a, afbdd2de…) runs 0.9% fewer instructions on
`net echo 1x1000`, 1.0% fewer with a timer, 0.5% fewer on
`tls echo 1x1000` and the same on `net echo 1MiB`, in the same time; the
http rows within 0.4%, but `http echo 1MiB` at 1.5% more, a row whose
instructions read 1.2% fewer against the same main at 9aeac39a, in the
same time; and bench/workers' round of stand-ins 70.6% fewer, 3.4%
faster.

## A task goes on from a wait only once its claim is delivered

Decision 392. A task left a wait as soon as its park returned and the
wait was claimed, and a park returns on any notification the task holds,
which could be one meant for no wait it was in. `io::wait_in` returned
when its future was ready without claiming its `Wait`: a wake during
that poll left the task notified, and a waker the future kept could claim
that wait and notify the task at any time after, even once the task had
ended. `live::park` could be let go before it waited. With such a
notification, a task went on once its present wait was claimed, before
the claimer notified it: what the claimer hands it, as a channel's value
written after the claim, could still be on its way, and the notify could
reach a task that had ended, its `Task` freed or another's. Most of the
runtime's claims notify after letting go of a lock, so all had the
window; the entry before closed it in `http::wait` alone.

A claim is now a `Claim`, which its claimer delivers: it notifies the
task, then marks the wait delivered, a bit beside the claim's index in
the wait's word, and touches neither after. `block_fully` leaves a wait
once it is delivered, and reads what the claimer handed it after the
mark. A task notified before the mark, as one let out by a notification
its earlier wait left, spins until the mark, then gives its thread up
between looks, as the claimer waits for nothing in between. Giving it
up, the task leaves Tondo code, as a task that waits on its thread does.
Otherwise a claimer short of memory inside an allocation between its
claim and its delivery, which waits for the collector, would wait for a
stop of the world that waits for the task, which waits for the claimer,
until the stop's timeout; a unit test holds that a stop goes on while a
task waits for a delivery. A task's own claim, as a cancelled task's in
`parked`, goes from nothing to delivered in one compare-and-swap.
`notify` is the delivery's alone, so nothing but a claim notifies a
task. `CANCELLED` and `DEADLINE` are now below 2^62, as an index takes a
bit more.

A delivery touches the task and its wait only before the mark: the
compare-and-swap of the task's state, the clock's note of its wake, and
its push where a worker takes it, next to this worker, in its own queue
or in the shared one, under that queue's lock. After the mark it pays the
wake that push owes, which touches only what every task shares: the
monitor's watch, an idle worker's wake, the shared queue's sleeper or the
network's wait, the queue of a task the pushed one replaced next to this
worker. A task pinned to its thread is set running before the mark, and
the condition its thread waits on, and, where one worker runs the tasks
in a given order, the network's wait its stand-in may be in, are told
after it; a task that was running is only marked notified. The wake came
before the mark at first, and a worker already awake took the task while
its claimer was in the system's call that woke another, and gave its
thread up waiting for the mark: http's `echo 1MiB` made 1,013 calls of
`sched_yield` where the code before made none. Only a delivery pays its
wake apart; every other caller of `schedule` and `enqueue` pays it at
once, as before, until the scheduler's consolidation makes every
producer's wake one.

An operation that claims several waits at once, as a channel's close, a
lock's release to its waiters, a join's end or the virtual clock's step,
delivers every claim before it pays any wake, and a wake of the shared
queue is chosen under the queue's lock and made after it, so that the
wakes of a batch take no lock one of them holds. A wake may let a
recorded run's baton go: a pinned task's wake, under `--schedules` or in
a recorded run, ends the network's wait its stand-in may be in, by a
write the replay's wrappers saw as the program's, which let the baton go
and took it again with the batch's other claims undelivered, where a
thread that takes the baton next may wait for one of them. The poller's
wake is now the runtime's own (`replay::Outside`), never recorded and
made again in a replay as it was made: what the network's wait then
returns is the program's, recorded where that wait is, so the recording
is the same. The timers, which deliver under the queue's lock, and a
cancelled join, under its spin lock, paid that wake there before decision
392 too. A checked build faults where a wake is paid with a claim
undelivered, and a unit test pays a batch of two pinned tasks' wakes.
For the same reason a lock's release reads how long its waiters waited,
and `TONDO_WAKES=1` stamps a wake, outside the recording, as both come
between a claim and its delivery.

A task that waits past its spins for a delivery leaves Tondo code, and
keeps on its runner where it stands, from a frame that lives while it
waits, as a stop of the world keeps it: a dump, or a stop of the
debugger's as a live patch makes, reads its frames there and not from
its last switch. A task's kept wait, reused once nothing else holds it,
is ordered after the drop of its last other holder with a fence, as
`Arc::get_mut` orders the spare waits. Two faults older than delivered
waits were found beside it: a task moved off the thread of its C host
stayed there when it was already notified, and now takes the same state
and moves; and a reload that claims a task's wait read the task after it
let go of the set of tasks, which may free it meanwhile, and now claims
with the set held and delivers after.

Three exits give a wait away and leave without `block_fully`, and each
ends it as `Wait::leave` does: the task claims the wait itself or, when
another claimed it first, waits for that delivery, so nothing notifies
it of that wait once it left. `io::wait_in` does so when its future is
ready, and a waker the future keeps then finds the wait claimed;
`live::park` when the barrier was let go before it waited; and
`io::host_cancellable` gives up at once with its own claim as cancelled.
Every other wait, a channel's send, receive and `select`, a join, a
group, a limit, a lock, `updateWhen`, a semaphore, a barrier, a
context's computed value, a sleep, the virtual clock, a process's reaping
and a panic held for a patch, gives itself away only after the check
that it must wait failed under the same lock, and then blocks.

Between a claim and its delivery, a claimer lets go of the lock it
claimed under, writes what it hands, records for the tools, or takes a
short spin lock, as a join takes its group's; it never parks, switches
tasks or waits for the baton, and a task that waits for a delivery holds
no lock. The runtime's unit tests, and a runtime built with
`TONDO_RUNTIME_HEAP_CHECKS=1`, which the Nightly runs the cases, the
examples and the models with, count each thread's claims not delivered,
and fault if one is left where the thread parks, a task switches out, a
thread waits for the baton, or a task waits for a delivery; a `Claim`
dropped undelivered faults there too. The count is read and changed by a
function never inlined, as `worker` is: `block_fully` parks in a loop,
and its task may go on on another thread, whose count is the one to read;
inlined, the loop kept the count's address from before the switch, and
fs_watch.to faulted in 7 runs of 10. A release pays nothing for it. So
a task that waits for a delivery never waits for a claimer that needs
its worker. With one worker, as `TONDO_WORKERS=1`, `--schedules`, a
recorded run and its replay have, a task of that worker delivers its
claims before it switches out, and `--schedules` changes tasks only at a
switch: the claimer a task waits for there is another thread, of the
pool, the HTTP runtime, the timers or a tool, which needs no worker. In
a recorded run or a replay, a thread of C that runs the program holds
the baton from its claim to its delivery, so none is between the two
while the task that waits holds the baton.

testing/models/tests/deliver.to gives a task a ready future whose waker
may wake it then or later, a wait on a channel that a sender and a cancel
may claim, and its end: in 103 states every claim is delivered before the
task goes on, it reads what the sender handed it, nothing touches it or
its wait after it ended, and the worker a claimer's wake chose never
finds the wait undelivered. The task itself may run before the mark, and
spin in `until_delivered`: the notify publishes it, and a worker that
seeks work, a worker's next place, the task's own worker that finds it
notified as it switches out, or a pinned task's look again may take it
before any wake; the model lets its park come there. A delivery that
marks before it notifies, a ready future's wait left unclaimed, and the
code before, which left a wait once claimed, each break it; one that
wakes a worker before it marks lets that worker take the task and wait
for the mark. In let_go.to the task now leaves once its wait is
delivered and `Done` uses `Wait::fire`, in 452 states, and when it goes
on its wait is delivered and no cancel or deadline owes it a delivery;
the deadline's timer lets go of the wait before it delivers, as the code
does. With delivered waits, the end of an HTTP wait may come before its
delivery.

How long a task waits for a delivery was measured at ec1fe96f, with a
count kept for the measure alone, over the rows tasks, runtime, http and
net of bench/tondo on two cores (`taskset -c 2,3`), three rounds alone
and three beside four loops that spin on the same cores. Of about 199
million deliveries, a task found its claim not yet delivered 9,152 times,
4,798 of them past the spins, and waited 2.3 ms at most alone and 4.9 ms
beside the loops, its claimer's thread taken off its core between the
notify and the mark. All the while the task's worker runs it, so no
deadlock is judged, which takes every worker at rest; and the scheduler's
check (`TONDO_CHECK_SCHEDULER=1`) lets a worker stay on one task for 500
of its looks, a hundred times that window. No run reported a deadlock or
a task blocked. The cases passed too with every 200th delivery held 1 to
20 ms between its push and its mark: at 9bd5757d, 212 waits found their
claim not delivered, the longest for 42 ms on a loaded machine.

At ec1fe96f, against 35e9b1d9, `tondo test bench/tondo --bench --compiler
35e9b1d9 --regression-by instructions` found no row with more than 0.4%
more instructions, the network's echo rows with 0.7% fewer, and the same
allocations. In time one row moved: http's `echo 1MiB`, 16.5% slower in
one run with 0.8% fewer instructions, and 7.7% slower over four orders of
the code, 642 to 673 µs, with 0.1% more. Its delivery woke a worker
before the mark then, and the row's executable made 1,013 calls of
`sched_yield`, 47 waits for a delivery out of 18,435 having given their
thread up. With the wake after the mark, at 9bd5757d, it made none, and
no wait found its claim undelivered in 27,069 deliveries. Over eight
orders of the code on each side, the http rows at 9bd5757d read the same
as 35e9b1d9's: `echo 1MiB` 649.5 µs, from 631.1 to 668.9, with 0.9% more
instructions, and the other four within 1% in time and 0.5% in
instructions; 4e2c8034, the wake still before the mark, read the same
too, 633.4 µs from 551.4 to 655.5, so the 7.7% over four orders did not
hold. Measured alone under `perf stat`, the row's executable took 0.3%
more cycles at 9bd5757d than at 35e9b1d9, 700.1 µs a round against 698.7.

## Trim reads whitespace in Tondo

`trim`, `trimStart` and `trimEnd` without `characters` called two
natives: `textNative.untrimmed`, which read the first and last
characters, then, when one was whitespace, `textNative.trim`, which
scanned the ends again and copied what was left. A native is a call the
compiler cannot see into. The scan is now written in Tondo:
`whitespaceRange` reads the bytes at each end the call asks for with
`textNative.byteAt`, while they are ASCII's whitespace, and gives where
the text starts and ends without them; `trimmed`, small enough to be
inlined where `trim` is called, gives the text itself when there is
nothing to take off, and otherwise cuts it there with
`textNative.betweenWithin`, so that the cut goes in the caller's region,
as the native's copy did. At a byte past ASCII at an end,
`whitespaceRange` hands the rest to `unicodeRange`, which reads the
character there whole with `textNative.scalarAt`, asks
`Char.isWhitespace`, and steps over it by the length its first byte
gives, from the start, or back to its first byte, from the end. The two
are apart so that the scan of ASCII calls nothing: with the call to
`isWhitespace` in its loop, the function kept five registers across it,
saved and restored at every call, and both rows of `texts/trim` took 53
instructions more. `untrimmed`, and the path of the native `trim` that
took whitespace off, are gone.

`betweenWithin` is `between`, the same function of the runtime, at
offsets known to start characters of the text, so that the length in
bytes of what it gives is `end - start`. Only the prelude calls it.

Other forms were built and set aside, measured by the same debug `tondo`
on the two rows of `texts/trim` in a project of their own, whose numbers
compare only with each other (main: 331 and 341 instructions). The form
of the second pull request on trial inlining, which scanned and cut in
one function, `trimWhitespace`, of cost 78, stays a call, as the trial
finds that opening it would add 96 statements to save 8; and as it
returns its cut beside the text it was given, the cut goes on the heap,
an allocation of 67 bytes a call: 408 and 413. The scan in two small
functions, one for each end, is copied by inlining into `trimmed`, which
then costs 103 and stays a call itself: 305 and 310. The scan of ASCII
alone, handing a byte past ASCII to the two natives in `trimmed`, gave
294 and 303, but the natives made `trimmed` cost more than 31, so that
only a trial opened it, and a caller with no room left kept it a call.
And ASCII's whitespace as the bits of a mask, `b <= 32 and
(0x1_0000_3E00 >> b) & 1 != 0`, as the runtime tests it: the shift kept
both of its checks, of an amount below zero and past 63, though the byte
was shown to be 32 or less, and the rows took 55 instructions more. This
form gives 280 and 289.

A text with nothing to take off, as most are, is seen before any loop: a
byte of ASCII past the space at each end the call asks about returns
`(0, -1)`, and the scans give `(0, -1)` too when they took nothing, so
that `trimmed` tests one number and does not measure the text again.
Without it, a trim with nothing to take off cost more than main's native
check of the two ends: `examples/kvstore`, which trims each command's
line and its parts, took 2.1% more instructions than main, 2.79M against
2.73M for a thousand commands; with it, 2,719,617 against main's
2,730,441. By release compilers, in a project of its own, main, the scan
without the early return and with it: a trim with nothing to take off,
128, 147 and 123 instructions; `trimEnd`, 114, 132 and 116; and the two
rows of `texts/trim`, which take whitespace off, give back part of what
they gained, 308, 276 and 293, and read, 318, 152 and 169. Asking first
in the loops whether a byte is past the space spared 8 on a text with
nothing to take off before the early return, and cost padded texts 5
after it, so the loops ask about whitespace first.

## A text only measured is its length

`line.trim().isEmpty()` and `line.trim().byteLength()` made the trimmed
text only to read its length. Once `trimmed` is inlined, the text they
measure is a local that holds, on one path, the text given, and on the
other, the cut `textNative.betweenWithin(text, start, end)`, joined
through the copies that inlining leaves. A pass after `thread`,
`measured`, finds such a local: a temporary text whose every use reads
its length in bytes, or copies it to another such, or counts or lets it
go. It becomes an `Int`: where its value is a cut, `end - start`, and
the cut is not made; where it copies another text, that text's length;
where it is a literal, the literal's; and where a call makes it, the call
stays and its text is measured and let go at once, after the check of a
panic that follows the call when there is one.

It reads nothing of what a text holds or how it is laid out, neither its
bytes nor its capacity nor where they lie: the length of a cut comes from
the offsets the prelude gives `betweenWithin`, which start characters of
the text, whatever the text is made of. A local the program names, as
`let trimmed = line.trim()`, stays a text, as the debugger shows it, and
so does one a function returns, passes on, or keeps in a value.

`tondo optimizations` says it at the call that is measured, as a remark of
the kind `frame`, the one for what a function makes without the heap:
"measures without copying". In a project of its own, measured by the same
debug `tondo` as the forms of the trim above, `texts/trim read` takes 154
instructions instead of 289, and nothing of a region; `texts/trim`, which
reads the trimmed text, is unchanged at 280.

## Code no way reaches is emptied, and not spoken of

`trim()` without characters is inlined with `none`, and `thread` decides
the match on it: the arm that trims by characters is left in blocks no way
from the entry reaches. The passes after `thread` went on working on those
blocks, and `tondo optimizations` told where the native's text went and
that a check for a panic followed it, in every trim of a program, of code
that never runs. A call that the inliner had opened in an arm a constant
then cut off still said that it was inlined.

After `thread`, and after each pass that follows it, the blocks no way
reaches are emptied and end in `unreachable` (`mir::cut_off`), so that no
pass works on them or speaks of them. What the passes before said of them
is forgotten by place: a remark whose place is in the code that goes, and
in none of the code that stays, goes too. A place is the span of a
statement, of an index or of a panic, or of a call inlined there, each in
its inlined scope; a remark of the library's code copied in two places is
kept while one copy stays. Before `thread` nothing is emptied: `inline`
weighs each function by its code as it is, and what it opens is not this
change's to move.

The passes after `thread` see less code, so that what they decide can
change: in tests/cases/run/remarks_of_code_that_runs.to the loop of
`longest` holds 27 statements for the unroller, where it counted 29. The
case holds the rule: neither the native's region nor its check is told at
`line.trim()`, nor anything of the arm of `main` that a constant `none`
cuts off, while what runs there is still told. Two listings of the manual
lost lines that were of such code: the native's region at `name.trim()`,
and the text that `formats.formatNumber` makes with zeros, in a block of
`label` that no way reaches.

Four cases held a rule by a remark of such code, and now hold it by code
that runs. In trial_inline_rules.to, the call of `vast`, a function past
the trial's ceiling, passed `Mode.A`, whose arm a guard opens, so that the
call left never ran: it passes `Mode.B`. In regions.to and
regions/texts_room.to, the calls of `digits` and `label`, which call
themselves, took constants, and the call left after inlining's rounds was
in an arm that the constant cut off: each takes a value the compiler does
not know, and prints the same. In library_code_at_the_call.to, the region
of a trimmed text is the cut's, `textNative.betweenWithin`.

## A release that may give a task's panic is a point that may panic

Decision 387. A task's panic goes on in whoever waits for it, or, when
nothing waited, where its last reference is let go of (15.9). The
release of a join or a group was not a point after which compiled code
looks for a panic: `may_panic` was false for a release, and codegen
compiled a check right after one as a plain jump, as after an
instruction that cannot panic. A panic given there ran on with the code
after it: past `group.cancel()` and out of its `recover`, lost when a
second came, or carried by a `return` out of a `recover` to the caller's
next statement. The waits did not give it either: a group's waits and
`select`'s took a value of zeros for a task that panicked,
`group.next()` gave `some(0)`, and in a cleanup `job.wait()` read zeros
for its value, which crashes for a `String`. A review of 2026-12-10
listed these, as did `docs/pending.md`.

So, in a program with a `recover`, the release, `clear()` or `empty()`
of a value that may hold a task is a point that may panic, and so is the
end of a `recover` left by `return`, `break`, `?` or `fail`: the check
follows each. What may hold a task is read from the type, and, for a
function value or a reflected box, from whether the program captures or
boxes such a value. A way out lets go of what it holds one value at a
time, each taken off its scope before it goes, so that a panic one of
them gives unwinds through the rest once; it lets go of what is inside
a `recover` before it leaves it, so that this `recover` stops a panic
given there; and the value it was giving goes with the unwinding. A
`defer` run where its scope ends as code goes on is followed by the
check too: its panic prevails over the way out that ran it (13.7).

The MIR's check holds it: after lowering and after each pass, a
statement that may call a function of the runtime that may give another
task's panic, named in one table, `RETHROWS`, is followed by the check
on the way that goes on.

The waits give the panic, taken out of the join so that it goes on once:
`group.next()` gives `none` with it; `wait()` ends at the first panic in
the order the tasks finished; `waitOrCancel()` at the first failure,
error or panic, cancels the others, and gives a panic among them before
the error; `select` on a task or a group gives it. A group counts its
panics and errors as its tasks finish and looks for them only while a
count is above zero, so that `next()` taking an error no longer hides a
panic after it, and a group none of whose tasks failed pays a compare.
Once a panic goes on, the release of a group or of a join's last
reference cancels the tasks still running rather than waiting for them,
and a second panic is reported as suppressed (15.7), never dropped.

Decision 395: in a cleanup, a wait that meets a task's panic reports it
as suppressed and ends that cleanup, as a panic of the cleanup's own
does (15.7), and the other cleanups run. It went on with zeros before,
which are no value for a `String`, an array or a record, and a test
pinned that with no decision behind it; no type has a value to give in
their place. The panic of a task of one of the waiting task's `recover`s
goes to that `recover`, whose alarm also ends the wait; in a cleanup it
waits there until a wait takes it, or the `recover` reports it as it
ends, rather than being reported and dropped at the cleanup's next
check.

The maintainer approved saying both in the language specification: in
11.12, that a panic of one of a group's tasks ends `wait()`,
`waitOrCancel()` and `next()` as 15.9 says, the first in the order the
tasks finished, and that `waitOrCancel()` cancels the others first; in
13.7, beside the rule that a cleanup may wait, that a wait meeting a
task's panic reports it as suppressed and ends that cleanup.

Where the last reference to a task is let go of decides where its panic
goes on, and inlining can move it: a `Join` given to a function as a
parameter is let go of in the callee once the call is inlined, and in
the caller when it is not. Which is right is a question of the language,
left in `docs/pending.md`.

The cases hold each fault, each failing before: a line run after
`cancel()`, a panic lost behind an error, `some(0)` from `next()`, a
crash or zeros read by a wait in a cleanup, a deadlock on a second panic
and on a panic after `next()`, a panic carried out of a `recover` by a
`return` or by a `defer` that ends there, `select` reading zeros, and a
leak in a live build. In tests/cases/run/recover_task_in_cleanup.to the
cleanup that met the panic no longer goes on, and a second one runs.

The rule's first gate failed on examples/chat, where no case had led it:
a `defer` whose function gives itself a second with `within`, inlined
into the cleanup of a function that holds a task. The rule took the
code after that `within`'s catch as code that goes on, and asked for a
check after the release in the cleanup. The way after the catch of a
`recover` or a `within` is now the way where it was entered, and
tests/cases/run/recover_within_in_a_cleanup.to holds it. A new rule of
verify.rs runs over examples/ before its gate.

## A text's layout is described once

The runtime makes a text, and the code generator, the reader of cores and,
through the runtime, the debugger and the dumps read it: a word whose sign
is set holds up to seven bytes, and any other is the address of a header
of three words, its count, its length and its room, with its bytes after
it. Each wrote those numbers down itself, and a change to one reached the
others only if whoever made it found them. The draft of PR #53 marked a
part of another text by a bit of its header's room, which the runtime and
the code generator were taught to read and the reader of cores was not:
a core showed the part's pointer as its bytes, and every check passed, as
none read a dump of such a text.

`crates/tondo-runtime/src/text_layout.rs` now says it once: where the
header keeps its count, length and room and where the bytes start; the
count of a text nothing frees, and the marks of one of a region and of a
piece; how a short text holds its length and its bytes; and the room of a
text made in a frame. The compiler reads the same file by `#[path]`. The
runtime checks its header against it as it compiles, and takes its marks
and its reads of a short word from it; the code generator takes its
offsets, its marks and its short words from it, and so does the reader of
cores. A test, `a_dump_and_a_core_show_every_form_of_a_text`, builds a
program that holds a text in each form a binding can have: a short one, a
literal, one made in the frame, one of a region, a piece of a region's
room of pieces, one of the heap and a piece of a block of the heap. It
asks `tondo optimizations` that each is made so, and reads each back from
the runtime's dump and from a core read without the runtime. A text put in
place before a loop is a local of no name, which no dump shows.

Nothing a build makes changed. The `tondo asm --all` of this tree with
the counter of the next entry, against that of main at 157ebdec built as a
release, says the same code of each of the 685 cases of `tests/cases/run`
that compile here, of every example that builds alone, textkit by its
tests, of `bench/tondo`'s tests, 264 functions, 409 instances of the
standard library and 493 pieces of glue, and of the runtime's 2,016
functions, once the names of their constants are set aside, but the three
that report a benchmark, which the counter changes, and its new
`tondo_rt_cut`.

## A benchmark counts what cuts of texts make

Whether a slice, a trim or a split should give a part of its text instead
of a copy turns on how many of the texts they make allocate, and where.
No tool said: a benchmark's row counts allocations, and the pieces of a
split share one. `TONDO_CUTS=<file>` in the environment of `tondo test
--bench` now has the build that counts a run's regions also call the
runtime after each slice, `between`, trim, split, `lines` and `words`,
and write each benchmark's counts of a run by cut: the texts of seven
bytes or fewer, which allocate nothing, those longer in a region and their
bytes, and those longer on the heap and their bytes. The call is in that
build alone, whose identity says so: the build that is measured, and every
other, makes the same code as before.

The benchmarks of `examples/`, counted so: in a run, slices, `between` and
trims made 1,059 texts longer than seven bytes in regions, which go when
their turn or call ends, and 930 on the heap; the pieces of splits,
`lines` and `words`, 3,280 in regions and 855 on the heap. Most are in
logstat (2,000 pieces of `words`), notes and sitegen; chat, profiler,
tabulate and warehouse make none.

## A block the heap's check freed is unreadable

A block of the heap touched after it was freed shows late and elsewhere.
The group that freed the joins an array still held (`A group lets go of
the joins it holds`) crashed inside mimalloc, most often as the program
ended, 9 times in 3,000 runs of `http_client_empty_body`, and each report
named whatever touched the memory last. `TONDO_HEAP_CHECK=1` in a program's environment,
or `tondo test --heap-check`, makes the first touch the failure. As the
lifetimes' check does for regions, the runtime sets apart, as the program
starts, an area of address space that costs no memory until a block is in
it, and gives each block pages of its own from it, one after another,
never the same addresses twice. A block that is freed is mapped again
unreadable, its memory given back, and the stack that freed it is kept
beside its pages. The handler of the fault then says how far into the
block the touch was, the block's size, the stack that touched it and,
under `freed at`, the one that freed it; a block freed twice faults the
same way at its second free.

A pattern written over a freed block and checked when the block is given
again was the other way, and is weaker. It finds a write at the next
allocation, without the code that wrote, and what reads the pattern may
take it for data. A freed page that is never given again and faults on
touch names the writer at its first write, for the reason the lifetimes'
check gave.

The runtime keeps blocks to use again on lists of its own: the blocks of
tasks that ended, groups, and the readers and writers of JSON. To the
heap they were alive, so a stale use of one touched memory the check
could not see. Under the check those lists keep nothing. Each list's
bound is now the room of its vector, which a thread makes as it first
keeps one, and none under the check; a test against the room spares the
push its own. Groups and JSON's readers and writers make the whole room
at once, a few words. The blocks of tasks make the room a first push
made, 4 of their 64, and grow it as the thread keeps more: making all 64
at once cost 480 bytes more on each C thread that waits for a task, as
`ffi waits from a C thread 100` showed, 5,908 bytes an operation against
5,422. Keeping a block tests only the room, 8 instructions where the
bound made 9, and a vector full under its bound grows in a function
apart; with 64 kept, a block goes to the heap 3 instructions later than
it did. The row is back at main's bytes, 5,415 an operation against
5,430.

What the check shows is a touch of a block the heap freed. A spawned task
lives in its join's block, which the heap frees once the task has ended
and nothing holds the join. A notification that reaches such a task after
it ended, as one a task carried into another wait could before `A task
goes on from a wait only once its claim is delivered`, touches that
block, and under the check stops the program there, with the waker's
stack and the one that let the join go. It does not see what lives elsewhere: a task's stack, which the
runtime keeps for the next task; a region's memory, which the lifetimes'
check covers; and what C code takes from an allocator of its own.

Each block alive holds a page, 16 KiB on Apple's processors, and a
mapping of the system's, and each allocation and free calls the system.
So the check bounds the blocks alive at 65,536, which
`TONDO_HEAP_CHECK_BLOCKS` raises, and says once on stderr that the blocks
past it go to the allocator unchecked, as it says of an area it could not
set apart or a mapping the system refused. The table where the pages
keep their stacks is left out of a core file, which otherwise held its
gigabytes of zeros: a test whose child faulted took 24 s writing them.
Both variables have their rows in the table of 7.17 of the toolchain's
specification, and `tondo test --heap-check` its rule in 10.1 of the
testing specification, which the maintainer approved on 2026-12-11.

Without the variable it costs nothing on any way a program runs. The
allocator already reads a word of hooks at each call; the check is one
more bit in the tests it made for a budget and for a watch, and what it
does is in functions of their own. A first version sent the budget's
subtraction there too. The usual way kept its instructions, but not what
was inlined around it: LLVM weighs a call far above an atomic
subtraction when it chooses what to inline, the runtime kept out of line
about a hundred functions that main inlined, and `kvstore`'s row ran
0.88% more instructions. So a free does the budget's subtraction where
it did and sends only a free watched or checked apart, one call where
the watch made two; an allocation makes one call where the budget's was,
which gives mimalloc's way back the block or none. `tondo asm --runtime
--all --compiler` against main gave the retains the same code.
Allocations and frees run the same instructions in the same order on
their way without hooks, the tests taking `0x21` and `0x22` where they
took `0x1` and `0x2`. What grew is the code apart, 856 instructions, and
the check's own code: `chat` is 8.01 MiB against 8.00, and `todo-api`
13.46 against 13.45.

`kvstore`'s benchmark of a thousand commands, measured three times on
each side against main, runs without a budget 2,720,352 instructions an
operation against 2,719,878, 474 more in 2.72 million, in the same time.
`tondo asm examples/kvstore --tests --all --compiler` gives its own code
the same as main's, and the runtime's functions on its way run main's
instructions there: the 474 are registers and immediates chosen
otherwise where the runtime's code moved. With a budget
(`TONDO_META_MEMORY`) it runs 2,758,142 against 2,746,415, 0.43% more, 8
instructions an allocation, which is what a call apart costs at least;
its time is within the runs' spread. The rows of `ffi` run main's
instructions within 1% and allocate main's bytes.

With the mend of that group taken out, `tasks_wait_or_cancel_rounds`
under the check stopped at its first touch in each of 20 runs with the
same report: `main`, at line 16, letting go of a task that
`waitOrCancelTasks` had freed through `tondo_rt_group_release`, into
which the runtime inlines the free of the join. Without the check each
of 20 runs crashed on a null pointer, at line 15 in the 18 that named a
line, saying nothing of where the memory had gone. `heap_check_freed`
lets go of a box twice from C and holds both stacks of the report.
Every case passes under the check, 939 in 119 s on 32 processors against
110 s without it, and the Nightly's heap job runs them so after its
others, where the cases with mimalloc's checks take 11 minutes.

## No thread-local's address outlives a call that may switch its task

`tondo asm --runtime --thread-locals` reads the machine code of the runtime
this `tondo` links and lists each use of a thread-local's address made
before a call that may switch the task to another thread, with the
function, the thread-local, the call and its path to `tasks::stacks::switch`.
It fails on a use the runtime's state does not allow, and on an allowed one
the code no longer has. The allowed ones, each with the state that keeps
the task on its thread, are a list in `crates/tondo/src/thread_locals.rs`,
and `tests/switches.rs` runs the command on every job of CI.

A task that waits may go on on another thread, and the compiler, which
knows nothing of that, takes a thread-local's address once in a function
and uses it after the call: on x86-64 Linux the runtime is position
independent, and LLVM keeps the address `__tls_get_addr` gave across
calls. The count of claims not delivered (decision 392), read inline in
`block_fully`, was the count of the thread the task had left, and
fs_watch.to faulted in 7 runs of 10 with the runtime's heap checks.
Reading the source cannot show this, as where the address is taken is the
compiler's choice: the check reads what it made. It is a command, as
Tony decided, so that it runs on the runtime any `tondo` links, as `asm
--runtime` does, and says where and why.

What it reads: the runtime's own objects in its archive, function by
function, following registers and the frame's slots from where an address
of a thread-local is made (`__tls_get_addr`, a TLS descriptor, the
thread's pointer and an offset, Mach-O's calls of a TLV) to where memory
is read or written through it, over every path of the function. A call may
switch when what it calls reaches `stacks::switch`, except through
`tasks::work::run`, which switches into a task and returns on its own
thread. A call through a pointer is followed as the next decision says; a
call of a function that never returns ends the path; and a jump through a
table goes to the places nothing falls through to and no branch reaches,
as the cases of a table are, since joining every place after a jump made
paths that cannot run together.

What it found on x86-64 Linux, each read through functions never inlined
since, as `worker` and `undelivered` are:
- `tondo_rt_debug_line` read the debugger's `SHOWING` after `live::park`:
  a task that went on on another thread while the one it left showed a
  value passed its breakpoint. `sync::waited` read it after its wait,
  through `calling_here`.
- `process::spawn` and the drop of a process's streams read `HELD`, the
  list of the poll a thread runs, after a wait: a stream let go there went
  into the list of a poll the thread left behind ran.
- `tondo_rt_test_members` made a set of the tasks alive after each test's
  sleep with the keys of Rust's hash maps, a thread-local of the thread the
  task had left, which may have ended since.
- `block_fully` and `tondo_rt_main` used `replay::INSIDE` where the
  callers kept the task on its thread; read through functions too, that
  no longer rests on the callers.
- Every operation of the streams, the network and HTTP inlined `block_on`,
  which sets tokio's `CONTEXT`, for the thread with no task that `wait_in`
  and `http::wait` serve, beside the task's wait: only the path with no
  task used the address, which the machine code does not show. In
  `http::block_outside`, never inlined, the address is taken where it is
  used, and its own uses are the one allowed, as it runs on a thread with
  no task, which no call switches.

What it found on AArch64 alone, where the compiler inlines other functions
and keeps other addresses, none of them a read on the wrong thread:
- `tondo_rt_main` read `HELD` and the keys of Rust's hash maps after its
  tasks had run. The main thread runs its loop with no task, so it is the
  same thread. What it does at the end is `end_main` now.
- The scheduler's checker had the keys of its maps in the function that
  makes the report, whose dump runs the program's code. Its thread runs no
  task either. The looks are in `watched` now.
- On macOS a dump took the address of `heap::QUIET` before the program's
  code ran, in a register that holds the task by then: the check joins a
  path that a fault takes with one that it does not. `Quiet` reads and sets
  it through functions now.

All three are functions never inlined rather than allowed uses: an allowed
use must be in the runtime of every platform, or it is refused there as no
longer in the code. A build of the runtime with `TONDO_RUNTIME_FAST` inlines
otherwise too, so only the runtime that ships shows such a use, on each
platform.

## A call through a pointer that may switch goes through an entry the check knows

The thread-local check took a call through a pointer for one that does
not switch, and that was not so: the program's code, which the runtime
calls through pointers, may wait, and so may some of the runtime's own
closures and trait objects, as a stream's host or a release of what an
epoch retired. Following every such call to every function it could
reach made 3840 functions switching and 64 uses stale, most through the
allocator, which nothing switches in: too coarse to read.

So the runtime names its calls through a pointer that may switch, and
the check holds it to that:
- every call into the program's code goes through a type of
  `compiled`, called only through a method never inlined; retaining,
  hashing, comparing and visiting a value run code the compiler made
  that counts or reads, as `Equatable` cannot be written by hand and
  `Key` implies it, and are called directly;
- every call of the runtime's own through a pointer that may run the
  program's code or wait goes through a function of `indirect`, never
  inlined: a stream's host, a turn of the HTTP runtime's futures, the
  garbage of an epoch and of the cycle collector, the debugger's work on
  a held task, a native object's drop;
- the check seeds every function of `compiled` and `indirect` beside
  `stacks::switch`, and follows a function loaded from the table of
  addresses (the GOT) to the call through its register;
- a function whose address is taken, in the data of the archive or by
  code that does not call it, and that may switch, is refused unless a
  list names the state that keeps it safe: the entry it is called
  through, or the thread with no task it runs on.

Drop glue in a vtable is the one call left unseen: dropping a boxed trait
object calls it through a pointer, and whether it runs the program's
code depends on the value, which the machine code does not show. The
check counts it and does not follow it, a limit written in 7.19 with a
row in docs/pending.md.

What it found besides, each a fault on main and read since through a
function never inlined:
- the panic a task stages (STAGED), read after showing the task's
  contexts through the program's `Display`, or after the debugger stopped
  the task on the panic: either may wait;
- whether a thread is the program's in a replay (PROGRAM), and the entry
  a replayed directory listing gives (ENTRY), read after the baton is
  taken, which at the end of a recording stops the task for the debugger;
- the epoch's participant and depth of a shared map, queue or stack
  (EPOCH), kept from before the release of what an earlier operation
  retired, which may wait for a task's handle, to the next pin.
- `net.listen` bound its socket in the poll of the future that looks the
  host up, and binding leaves a window of `--schedules` where the task
  gives way: another task's poll ran inside the one left there and ended
  first, and two tasks that listened at once aborted with tokio's context
  out of order. The lookup alone waits now, and the binding comes after.

### The 38 pairs

With every call through a pointer taken for one that switches, after the
runtime's mends of decision 393, 38 functions kept a thread-local's
address across one. Each was read to what its calls through a pointer
reach:
- calls only of library functions loaded from the GOT, none of which
  switches: `cycles::collector`'s shim (BUSY), `SharedStack::push`,
  `checker::start`'s shim (KEYS), `tondo_rt_spawn` (SPARE_BLOCKS),
  `collect_for_memory` (BUSY), `debugger::stopping::render` and
  `rendered` (QUIET), `diagnostics::allocated` (BLOCK), `live::settle`
  (KEYS), `regions::leave` (KEPT), `replay::take` (HOLDS),
  `inspect::snapshot` (KEYS), `panics::with_staged` (STAGED, after its
  mend), and `heap::objects` (TRACKING), whose `call r11` is std's
  `Mutex::wake` kept in a register;
- `diagnostics::freed` (TRACKING) calls itself, in its own section, with
  no relocation;
- the compiler's glue, which counts or reads: the key comparing and
  retaining of `tondo_rt_shared_map_exchange`, `_get`, `_insert` and
  `_remove`, and the element retaining of `tondo_rt_shared_queue_get`,
  `_pop`, `_snapshot` and `tondo_rt_shared_stack_get`, `_pop`,
  `_snapshot` (LOCAL);
- vtables and tables of the archive, which the taken check now covers:
  the regex crate's strategies in `tondo_rt_regex_find` (THREAD_ID,
  ERROR) and `tondo_rt_regex_replace` (ERROR); memchr's chosen function
  in `tondo_rt_str_replace` (REPLACING); std's table of the system's
  error functions in `files::settled` (KEYS) and the HTTP exchange;
  tokio's wakers and tasks, hyper's and rustls's trait objects in
  `Exchange::start`'s closure, `tondo_rt_http_accept`'s, `http::drive`,
  and `grpc::connect`'s and `grpc::exchange`'s closures (CONTEXT, tokio's
  thread-local, which those keep on the HTTP runtime's threads); the
  image decoders' trait objects in `tondo_rt_image_read`'s closure (KEYS);
- `try_spawn_thread::begin` (RUNTIME_THREAD) calls the work a thread
  starts with, on that thread before it runs any task;
- `cycles::collect` (BUSY) visits through the compiler's glue, and
  released the garbage it found through a raw call: it now goes through
  `indirect::run`.

On arm64 macOS the check then refused 214 uses: there a crash dump shows
the task's contexts in the process itself, so `runtime_fault` may switch,
and through it the failure to start a thread and the allocator. A
function that never returns makes no caller one that may switch, as the
runtime is built with `panic=abort` and no caller goes on after it.

What it costs, every row of `bench/tondo` measured by instructions
against main at 157ebdec, and again at bb881b78, where it lands: the
median row the same, and one row past 2%. `ffi/callback 1000` runs 5.0%
more, as a callback calls the program's code through `compiled::Run`,
one call more of its 147 instructions; its time is no more, its cycles
fewer, and it runs at 0.35× Go's time: a cost accepted.
`net/echo 1x1000` ran 2.1% more against 157ebdec, over the path of the
network's waits, two fifths to half of it in setting and restoring
`HELD` through a function never inlined, twice a poll. `holding` uses
`HELD` directly, with an entry of `ALLOWED` for `io::polled`: a poll
switches its task only in a recorded run or while exploring orders,
which run every task on one worker, so it goes on on the thread whose
`HELD` it set. The row runs 1.6% more instructions than main at
bb881b78, in 500 rounds of it, and 1.1 to 1.3% more than 157ebdec, where
Tony chose that route on 2026-12-11, against the row at 2.1% more; its
time is the same over four orders of the code. The rest is the calls
through `indirect` and the functions never inlined along the wait.

Three rows the measures showed were mended. `texts/join 100` showed
each element through a call of `compiled`, 11.7% more instructions:
`Show::each` shows them all in one, and it runs 5.4% fewer than main.
`files/writeLines 4MiB`, behind Go's, took 2.4% more: a stream's write
with no buffer is `write_now`, apart, and a write's wait is `run_apart`,
cold and apart, as the code that waits, which this decision changed,
took the registers of a write that only gathers. It runs as many
instructions as main, and `files/readLines 4MiB`, whose reads keep the
wait inlined as their path in place is the shorter so, 0.4% more.
`ffi/waits from a C thread 100` took 1.9% more, 96 instructions a wait:
`replay::Outside`, which a task that waits on its thread, as one called
from C, enters on every wait, set and restored `INSIDE` through two
calls never inlined, also in a program that records nothing. Only a
recording or a replay reads `INSIDE`, so `Outside` leaves it alone
without them, and the row runs 1.0% more, 54 instructions a wait, in
cycles 4% fewer.

An `adrp` gives a page only and takes no address; an entry of
`ALLOWED_TAKEN` is stale only when it names no function of the runtime,
as Mach-O takes addresses that ELF loads from the table of addresses.

The maintainer approved on 2026-12-11 the sentences of toolchain 7.19 on
what the check reads, what counts as a use and what it does not follow,
and the guide's.

## The thread-local check is held on each target's own machine code

After the previous decision landed, the check refused eight places on
aarch64 Linux, in the glibc runtime and the musl one alike, that it
found nowhere on x86-64 Linux or on macOS. On aarch64, LLVM reads the
thread's pointer once in a function (`mrs xN, tpidr_el0`) and keeps it,
or a slot of the frame that holds it, across calls, where x86-64 and
Mach-O take the address again at each read. Three things followed.

A memory operand that adds the thread's pointer and a thread-local's
offset is a use of that thread-local, named by it. `io::polled` restores
`HELD` with `str x24, [x23, x22]`, both registers kept across the poll.
The check named that use by the pointer, so `HELD`'s entry in `ALLOWED`
did not match it.

A value given to a function that never returns is not a use, and a call
to one ends the path. The runtime is built with `panic=abort`, so such a
function ends the program. In `dump`, the thread's pointer reached
`alloc::raw_vec::handle_error` through a slot that another path uses for
a size. The check knew which of the runtime's own functions never
return. The ones outside its objects, which it does not read, are named
in `ENDING`: Rust's that end the program on a failure, and C's ends of
the process. The check does not follow what such a function reads
through a stale address before the program ends.

`dump`'s other two places were real. The keys of its JSON's hash maps
(`RandomState`'s `KEYS`) were read through the thread's pointer kept
from before the program's code that the dump runs: the Show of the
tasks' contexts and of the failures nobody read, either of which may
switch the task. Now `dump` only gathers, and `written`, never inlined,
builds the JSON on the thread the task is on by then. The other way was
to make that code unable to move its task, with an entry of `ALLOWED`
for `dump`. That would change how the program's code behaves during a
dump, only to keep one function's machine code as it is. The split
changes nothing the program sees.

A `tondo` checks only a runtime of its own architecture, as its
disassembler decodes that one alone. A change to the check or to the
runtime's thread-locals therefore runs `local.sh`'s emulated stage
before its push, as AGENTS.md says.

## A library's late turn starts no HTTP runtime after its stop

A library's stop ends the HTTP runtime before the workers leave, and a
worker that has not left yet may still take a turn that a wake queued:
a detached client connection's `Turning::turn`. That turn entered the
runtime through `http::runtime()`, which started a second one, which
nothing ended. Its worker, started with std's `spawn`, registered the
destructors of its thread-locals under the library's handle, and glibc
kept the library loaded, for that life and the ones after it.
`a_body_read_from_a_thread_of_the_host_lets_the_library_unload` failed
so about 3 times in 1,000, as often before the thread-local check
landed as after. A
shim over the test's own host listed, at each dlclose that left the
library loaded, that worker's two destructors, tokio's context and
std's spawn hooks, and its start under `Turning::turn`. When the worker
had not yet registered them, glibc unloaded the library under the
thread, and the host crashed.

In a library, a turn now enters only a runtime that runs
(`http::running()`). With none, it ends its future, which waited in the
runtime that ended, and lets go of the connection. A program never ends
its runtime and still starts it at its first use: its turn adds only
the check of `LIBRARY`. Under the shim, 3,000 runs a side, the test's
own host left the library loaded or crashed 5 times before the change,
and never after it. Which ends first at a library's stop, the
workers or the HTTP runtime, and what of the host's futures is still
queued then, are left to the change that rewrites the end of the stop.

## One switch runs the checks that need no rebuild

A crash can be a value read after its block was freed or after its
region ended. A hang can be a cycle of locks, a lost wake or a worker
that slept with work ready. To check all five without first guessing
which, run the same executable with `TONDO_CHECKS=1`, or its tests with
`tondo test --checks`.

The runtime sets the five existing switches when it reads the environment
at startup. Each hook still reads just its own setting. The checks take
precedence over individual settings, including the test runner's warning
for locks. The limit on live heap blocks still applies. A chosen task
order, recording or replay still turns off the scheduler check. The
switch itself chooses no order, stalls no thread and records no run.

The cases run a separate pass with `TONDO_CASES_CHECKS=1`. A warning
that heap blocks or regions went unchecked fails the case even when its
output and exit status match. Taking locks in both orders fails with
`P0019` before the two tasks in `panic_deadlock_locks.to` can deadlock.
Its ordinary run still checks `P0013` and the exact graph of who waits
for whom.

## SQLite reports the write that just ran

SQLite keeps the last insert id across updates and its row count across
schema changes. Both can belong to a previous user of the connection.
Even an id equal to the previous one can be new, and zero is a valid id.

The authorizer identifies the target as SQLite prepares a statement.
The update hook confirms an insert into that target as it runs. A trigger
that can insert into the same table makes the two indistinguishable, so
the driver gives no id in that case. A caller that needs a particular
key can query with `RETURNING`.

The classification stays with a cached write. SQLite can prepare again
after a schema change, and a virtual table can prepare writes of its own.
Only a change in the statement's reprepare counter replaces its target.
In a batch each statement starts afresh and the last one supplies the
result, even when it only changes the schema (standard library 14.37).

## Bound the shift a decimal exponent can request

A short exponent can ask an addition to align numbers far apart or
the formatter to produce thousands of zeros. Both a literal and
`Decimal.parse` therefore accept exponents from −10,000 through 10,000.
The coefficient can still have as many digits as the author writes.
The literal checker reads the same bound as the parser so a number the
compiler accepts cannot fail at run time for exceeding that bound.

## Keep the zeros of a decimal power in its scale

Parsing `1e10000` used to compute a large integer. Printing it divided
that integer back into digits. A signed count of places now keeps the
coefficient at one. Display appends the zeros and `scale()` still gives
the number of fractional digits.

Equality compares the fields, so every path into a decimal removes
factors of ten, including decoding an integer. Zero always has scale zero.
Scale arithmetic uses `Int128` before narrowing. A comparison can often
decide the order from the gap alone. For division, a terminating quotient
needs at most as many places as the denominator has bits, even when the
caller requests many more.

## A driver keeps one row for queryOne

A caller asking for the first row used to pay for every row twice in
SQLite, once in the runtime and again in the driver. MySQL and PostgreSQL
also kept the whole result. `Operation.QueryOne` tells a driver and its
middleware how many rows to keep. Middleware that matches every
`Operation` must add a `QueryOne` arm. It can handle it like `Query` if
it needs only the first row.

The driver reads until the end. Stopping at the first row could hide a
later error or leave unread replies for the next caller. Adding `LIMIT`
would change the SQL and could change what it does. An incomplete read
costs the connection. A caller that needs to inspect the other rows in
middleware uses `query`.

## A transaction lends its connection for one callback

A copy of the database passed to a callback could outlive the callback
and read another transaction on the same connection. Each callback and
savepoint now has its own lease. A call is the whole public call: it
enters before middleware and leaves after its rows are read. Its `next`
still gets in while its statement runs, even once the callback ended,
because the transaction waits for that call. A saved `next` cannot outlive
the lease. A single atomic count closes admission and tracks outstanding
calls. The last call signals completion without waiting on the transaction
owner, even during cancellation.

Child tasks may use the lease. A semaphore serializes driver calls on the
connection. A savepoint needs exclusive access because a statement by a
sibling would otherwise become part of it.

The pool holds the permit until the transaction has ended or the
connection has been discarded. A rollback in a defer gets a private
five-second deadline so it can still wait after cancellation or an outer
deadline. Leaving that block restores the caller's deadline. A lost
acknowledgement can mean a commit succeeded, so the pool retires the
connection and never retries the commit. Replacing the sole connection
to a SQLite database in memory would silently create an empty database.
Its old handle reports the loss instead.

A driver's call can outlive that deadline, as when middleware refuses a
boundary while a child is still inside `next`. Closing the connection
under the call would race with it, and waiting would hold the permit for
as long as the server is silent. The owner marks the checkout as retired
and leaves. The call closes the connection when it returns. SQLite's
connection closes explicitly, because an expired handle can keep the
native object, its transaction and its file lock alive. Waiting for the
calls of a refused boundary, rolling back and saying goodbye have five
seconds each, so a silent server can hold a failed transaction, and its
permit, for about fifteen.

Cancellation cannot interrupt SQLite's own calls. The task sees it only
once the call returned, so the connection keeps the last answer for the
cleanup, and a cancellation no longer costs the database in memory. A
wire driver interrupted in an exchange has no answer to give, and its
connection is discarded.

SQLite can end a transaction under the callback, on a conflict with `OR
ROLLBACK` or from a trigger. Each later write would then commit by
itself, and stay if the callback failed. After each statement the
transaction asks SQLite whether it is still open. Once it is not, no
statement runs, there is nothing to commit or roll back, and the error
names the statement that ended it. It gives the start of its first line,
as a migration is one statement and a whole file. The connection is sound
and returns to the pool.

These guarantees cost instructions. Against 158e1b90, before the leases:

| Row | Instructions | More | Microseconds |
| --- | --- | --- | --- |
| Pooled SQLite, `SELECT 1` | 19,808 to 19,992 | 0.9% | 7.48–7.56 to 7.39–8.87 |
| Pooled SQLite, insert with parameters | 21,689 to 21,825 | 0.6% | 8.10–8.16 to 8.22–8.87 |
| Pooled driver that does nothing, query | 10,154 to 9,821 | 3.3% fewer | 0.81 to 0.73–0.74 |
| SQLite in a transaction, `SELECT 1` | 18,609 to 21,173 | 13.8% | 7.42–8.39 to 8.64–9.03 |
| SQLite in a transaction, insert with parameters | 16,237 to 18,749 | 15.5% | 8.38–8.44 to 8.43–8.60 |
| Driver that does nothing, query in a transaction | 8,191 to 10,402 | 27.0% | 0.59–0.63 to 0.81 |
| SQLite, empty transaction | 21,336 to 26,614 | 24.7% | 13.61–14.47 to 14.58–15.03 |
| SQLite, transaction of one query | 39,410 to 47,247 | 19.9% | 19.28–20.33 to 22.01–22.47 |
| Driver that does nothing, empty transaction | 5,933 to 10,970 | 84.9% | 0.38 to 0.70 |
| Driver that does nothing, transaction of one query | 14,037 to 21,288 | 51.7% | 1.09 to 1.58–1.69 |

The times are the range of two orders of the code, with SQLite in memory.
They move by more than some of the differences, so the instructions are
what to compare.

The cost is accepted because of what it buys: a call that outlives its
callback cannot reach another transaction, a cancelled task gives its
connection back or closes it, and no commit is taken for done, or for
undone, when it is not known. With a driver that does nothing it is about
0.3 microseconds in an empty transaction, and 0.5 to 0.6 in one of a query.

The first form of the leases cost far more, 28,916 instructions in that
empty transaction, for how it was written and not for what it holds. What
copies share is now behind one `Ref` each, a session's state, a lease's and
a database's pool. A copy of a session or a lease counts one thing, where a
lease's counted fourteen, and one of a database counts three, its pool, its
middleware and its lease. The pool keeps a connection's session from one
transaction to the next, as a transaction gives it back only once every
call it let in has left. A drain makes the channel it waits on only when it
finds a call.

Without middleware nobody can keep `next`, so BEGIN and COMMIT go to the
driver without a lease. With it they need one: an empty transaction of
that driver behind one middleware that only calls `next` runs 19,631
instructions, where it ran 9,454 before the leases.

## Canonical JSON can fail

Signing a document requires the same bytes from every writer. In
canonical mode the JSON writer orders names by UTF-16 code unit and
rejects a repeated name before it can replace an earlier value. It uses
the shortest round-tripping digits from `zmij` with the decimal point and
exponent that ECMAScript specifies. The same rules apply to a number
written directly and to one inside `Raw`.

Even an exact conversion to a double can change the integer the shortest
text names. For example, ECMAScript writes 2^60 as `1152921504606847000`.
Except for a `Float`, compare the exact input with the number in the
output. Comparing digits and powers of ten handles fractions and exponents
without expanding them. A change of value fails with `Range`, as does a
non-finite float. Ordinary JSON keeps writing non-finite floats as `null`.
`encode` and `finish` therefore return `String ! JsonError`. A canonical
stream writer validates the entire document before sending bytes. Its
`flush` and `encodeTo` report the first encoding or I/O error. Snapshots
use ordinary JSON text and retain their existing format.

## A directory given to `fmt` need not be a project

Formatting depends only on the syntax of each file. A directory can be a
single module, a set of scripts or a whole project, so `tondo fmt src` starts
at `src` and takes its immediate `.to` files, tests included. Descending into
subdirectories is explicit (`--recursive` or `-r`). The walk shares the
project reader's exclusions to keep it out of build output, vendored code,
hidden entries and symbolic links. Sorting each directory argument's files
by path keeps the output of `--check` (`-c`), `--compact` and `--json`
independent of filesystem order.

## An access log chosen once per server, from the status the runtime sent

`App.accessLog` (issue #57) writes a line for each request:
`GET /files 200 480µs`. The status in it is the one the client got, and
only the runtime knows that one: a file's `206`, `304` and `416` are
decided in `respond_entity`, and a status that is not valid becomes a `500`
where the response is built. Middleware sees neither, nor the `500` of a
panic, which `answer` recovers outside the pipeline. So the runtime keeps
the status it sent where it kept whether it sent one: `Answering.answered`,
a flag stored once for each response, became `Answering.sent`, the status,
0 before it. It is still one store, of a value the response holds, and
`cancel_if_gone` reads `0` where it read `false`. Only the log reads it,
through `requestStatus`.

A server without the log runs the code it ran before. The choice is made
once, in `serving`, as it starts: a log has its own `serveLogged`
and `converseLogged`, copies of `serve` and `converse` that spawn
`answerLogged`, which reads the monotonic clock, runs `answer` as it is and
writes the line in a `defer`. A parameter of `serve` or `converse`, a
function to call or a check of the log, would have changed the code that
answers each request without one, which the issue asked to keep free of
any check, clock, allocation or write. The copies are under thirty lines.

A client that leaves before its response, or a server that closes the
connection when its grace passes, cancels the handler's task, whose `defer`
writes the line with `-`: no status went out, and the number nginx uses for
it, `499`, is not HTTP's. `Reply.events` sends its events from the task
that answers, so its line comes when they end and says how long they took;
the other replies are ready when their status and headers go to the
connection, which sends the rest of a stream or a file after.

The task that answers a request writes its line, so an `output` that takes
its time delays the response and the next requests of its connection, and a
request cancelled while it waits loses its line, as any wait of a cancelled
task ends at once. A task of its own for the log would need a queue with a
bound and a rule for when it is full; `std.log` in a handler costs the
same. A file's `writer()` gathers its lines, as `io.Writer`s do, so the
program flushes it or sends standard error to the file.

The path is written with each byte outside ASCII as `%XX`. As it arrived, a
client could put U+009B in the line, which starts a sequence of a terminal,
or U+2028, which some viewers take for the end of the line. HTTP's library
refuses the control characters of ASCII in a path and in a method, over
HTTP/1.1 and HTTP/2, which the test that sends every byte holds, so none is
escaped here.

The issue also asked whether a spinner of `std.cli.progress` should show
each request in flight on a terminal. It draws on standard output and
checks that one, writes `label: count` when it is no terminal, and starts a
task for each spinner; an example's middleware could not show the status
either. The log writes plain lines everywhere.

## The editor runs nothing in a folder before it is trusted

The extension started `tondo` as soon as a folder was open, trusted or not,
and took the executable from `tondo.path`, which the folder's own
`.vscode/settings.json` could set. A repository could so run a program of
its own when someone opened it to read it. Even the right `tondo` runs what
a project holds, its generators among it.

The extension now says to VS Code that its support of an untrusted folder
is `limited`: colours, snippets and icons, which are data, and no process.
Not supporting such folders at all would have taken the colours away from
who only wants to read. When the folder is trusted everything starts in the
same window. `src/process.ts` is the only module that starts a process and
asks for trust before it looks for the executable, so a new feature cannot
forget to; a test refuses `child_process` anywhere else.

Trust alone is not enough, as many turn it off. `tondo.path` and
`tondo.via` are settings of the machine, which a folder cannot give, and
only an absolute path is taken, from the setting or from `PATH`: a relative
one names a file of the folder open. Whoever set `tondo.path` for one
workspace moves it to the user settings or to a VS Code profile.

## A path from outside the program is resolved below a directory held open

A path that comes from outside the program, as a request's, or a name an
archive's extraction, a dump's sources or a package's files give, is
opened below a directory chosen for it, through
`crates/tondo-runtime/src/confined.rs`, which the runtime uses and the
compiler includes: the directory is opened once, by its own path, and
each path below it is resolved by the system from that handle, with
`openat2` and `RESOLVE_BENEATH` where Linux has it and a component at a
time with `O_NOFOLLOW` elsewhere. That is cap-std's work, which
`confined.rs` uses rather than writing it again, as security code is
used here and not written anew.

A check of a path's spelling, or of where its links lead, followed by an
open of its name cannot keep a path inside: the open resolves the name
again, and a link or a directory replaced between the two takes it
elsewhere. A handle resolved below the directory stays the directory it
was, and a path resolved again meets the link that replaced it.

A relative link whose resolution stays inside the directory is followed.
An absolute link is refused, even one that names a place inside, as is a
link whose resolution leaves the directory for a step, `../root/x`, and a
`..` that leaves it: the operation fails as `PermissionDenied`, and what
serves the path answers as for one that is not there. A path refused for
its spelling, before any of this, keeps its own answer. The maintainer
chose this on 2026-12-12, and cap-std with cap-fs-ext as the one way for
both the runtime and the compiler.

`crates/tondo/tests/common/confinement.rs` is the table of places a path
below a directory can lead: files, links inside and out, relative and
absolute, chains, dangling links, `..`, directories to list and places to
write, and a parent replaced by a link that leaves between a resolution
and its use. Each user of `confined.rs` runs it with its own reading of
the outcomes, and checks that what lies beside the directory kept its
names, bytes and modes. Against paths joined by name, as before, every
row that should be refused reads, lists or writes outside it.

cap-std, with cap-fs-ext, adds twelve crates to the runtime on Linux and
ten on macOS, among them rustix.

## A recording holds the calls cap-std makes below a root

A replay gives back what each call of the C library gave in the recorded
run, and ends where the program makes another call than the one recorded.
On Linux rustix makes its calls of the system itself, so the calls cap-std
makes below a root would go past the recording, and the replay of a
program that makes them, as one that extracts an archive, would end at the
first. The runtime takes rustix with `use-libc`, so that its calls go
through the C library as the runtime's others do, and the replay has
wrappers for those cap-std makes that it lacked: `mkdirat`, `symlinkat`,
`readlinkat` and `renameat`; `faccessat`, which cap-std calls as it
resolves a `..` itself, as it does on macOS and on Linux where `openat2`
is missing; and `fstatfs`, which it asks of `/proc` before it sets
permissions through it on Linux. The change of a mode there, and
`openat2`, go through the C library's `syscall`, whose wrapper records
them already.

rustix also looks up functions with `dlsym` and calls what it finds, where
the linker's redirection does not reach. The wrapper of `dlsym`, which
gave the wrappers of `statx`, `copy_file_range` and `getrandom` on Linux,
gives on macOS those of `renameat`, `unlinkat`, `linkat`, `utimensat`,
`futimens` and `faccessat`. What else rustix looks up so, on Linux
`renameat2`, `memfd_create`, `syncfs`, `prlimit64`, `preadv64v2`,
`pwritev64v2`, `epoll_pwait2`, `setns` and `getauxval`, and on macOS
`renameatx_np`, `preadv` and `pwritev`, nothing the runtime reaches calls:
a use of one needs its wrapper and its name in that lookup first.

A replay that answered `openat2` with `ENOSYS`, so that cap-std resolved a
component at a time with calls the recording already held, was weighed and
not written: with `openat2` recorded, nothing needs it.

`crates/tondo/tests/confinement.rs` records the extraction of each archive
of its table in a debug build. It checks that the recording holds the
calls of `openat2` on Linux, and replays it in a directory that holds only
the program and the recording. A release build's extractions run under a
filter of system calls that makes `openat2` fail: none of them extracts,
so an ordinary run still resolves with `openat2`. `archive.to` and
`natives_archive.to` run in the replay of the cases on both systems.

A build of the workspace, as `cargo test --workspace` and
`cargo clippy --workspace`, gives the compiler's cap-std `use-libc` too,
as cargo unifies a crate's features among the packages it builds
together; `cargo build -p tondo` does not. The calls and their flags are
the same either way.

The C library costs about 105 instructions more for each file an
extraction writes: a program that extracts 256 files 200 times does 0.8%
more instructions and 4.7% more cycles in user space, and its time, which
the kernel takes most of, moves by 0.2%, within the spread of its runs.
The benchmarks of `bench/tondo` were not run for it: only cap-std uses
rustix in the runtime, only an archive's extraction reaches cap-std there,
and no benchmark extracts one.

## An archive is extracted below its directory, its links last

`Archive.extract` opens `into` once and writes every entry below it through
`confined.rs`, after a plan of the runtime, `files/extract.rs`, has checked
them all: a path that would leave by its spelling, an entry below a link of
the archive, whatever the case of its letters, as a disk that ignores case
writes through it, a link to an absolute target or one that leaves by its
spelling, and a tar's hard link stop it before anything is written. The
last entry of a path is the one written, as in a tar, and a zip's entry of
the directory itself, `./`, which `create` writes, adds nothing. Each
directory an entry goes in is reached from the root a step at a time,
opened without following a link: a link already in `into` on the way is
refused even when it stays inside, so that what is written lands where its
path says. A file goes through a temporary file given its permissions and a
rename, which replaces a link at its name rather than write through it.

An entry below a link of the archive is found ignoring case on every
system, as a disk of macOS resolves a path: on Linux this refuses an archive
that would have been safe there, as one with a link `Up` and a file
`up/new.txt`, so that the same archive extracts the same way everywhere.
Which of two entries with one path is written compares the paths exactly,
as a tar does.

Links come last, in passes: each is published, as a link renamed over its
name, once its target resolves inside through the links that do; one that
would leave, even for a step, stops it, and one that no pass resolves, as a
target that is not there or links that name each other, stops it too. A
link that waits on others goes through each of them when it resolves, so the
passes are as many as the longest chain, which the system's bound on links
in one resolution caps. Then every link published is resolved again, as a
later one can replace a link an earlier one goes through, and one that no
longer stays inside is taken out, whatever stopped the extraction; last,
each directory gets its permissions, the deepest first, so that a directory
that forbids writing is still filled. Permissions keep `0o777` of what the
archive says: the setuid, setgid and sticky bits are dropped. A tar's
devices and FIFOs are not read, as before, and a zip entry whose mode says
it is one of them gives a plain file of the bytes it holds.

`extract` makes no hard links. Making them safely, below `into` and never
through a link, needs a kind of `EntryKind` for them, which is the public
API: a tar that holds one stops `extract` with its own message before
anything is written, and making them is a line of `docs/pending.md`. Tony
approved the sentences of 14.36 that say this on 2026-12-12, with the
setuid, setgid and sticky bits dropped.

The table `EXTRACTIONS` of `crates/tondo/tests/common/confinement.rs`
drives the runtime's tests of the plan and a test that writes each row as a
tar, a tar.gz, a tar.zst and a zip, as those that can hold it, and extracts
it with a program; both check what lies below the root, beside it and
outside it. A second test reads `files/extract.rs` and `std.archive` for
every line that reaches the disk by a path and holds them to a list that
says why: of the extraction, only the runtime's creation of `into`, before
it is held open.

## A dump's names of files are used only below the places they belong

The table of where a program's sources came from, and the files its frames
name, travel with a dump, a recording or an executable, which may come from
another machine. The tools joined those names to the project, the cache, a
dependency's checkout and a recording's copies as they were, and
`tondo source` wrote what it fetched under the commit and the name the table
gave. Now a name is used only when a build gives such names, `roots::clean`:
relative, with no empty, `.` or `..` part, and no `\` or NUL. A line of the
table whose prefix, directory or commit is not one is dropped when the table
is read, a commit being the whole name of one, as a build writes it. Each
file is read below its directory through `confined.rs`, which the compiler
includes from the runtime, so that a link there that leaves is not followed.
What is fetched is kept in the cache's `sources`, which only its user reads,
under the SHA-256 of its repository, commit and path, or for a file of the
standard library that of its text, so that a cache of the same version never
gives old text. It is read without following a link and written through a
file of its own and a rename. `git clone` takes `--` before the URL; which
transports `git` may use is left as it is, as a decision of its own.

`tondo dump test` reads the function's file and writes, restores or removes
its test below the directory it runs in. A frame of the task it reads whose
file is outside that directory, by its name or through a link that leaves,
stops it before anything is read or written, rather than being passed over
for the next frame, as a file that is only missing, as the standard
library's, still is: a dump from anywhere never gets the test of another
function written here.

A program that runs here gives its names as they are, and they are the
user's own: in a session that launches or attaches to a program here, the
editor and the debugger get the path a script outside a project was run by,
as `/tmp/a.to` or `../x/a.to`, which `roots::clean` refuses, and a file
reached through a link, as in a project whose `src` links to a directory
outside it, as before. Only a replay and a dump, which may come from
anywhere, are confined: a name a build gives is read below its directory,
and otherwise a replay shows the recording's copy of it, read below the
recording, and a dump its name alone. One function of `debug.rs`,
`source_for_editor`, decides it for every place that shows a file: the
editor's frames, breakpoints, steps' effects, targets to step into and
disassembly, and the lines `tondo debug` prints under a stop, `line_text`
and `source_line`. Tony approved the sentences of the toolchain's
specification that say this on 2026-12-12.

The table `NAMES` of `crates/tondo/tests/common/confinement.rs`, with
`COMMITS`, drives `roots.rs`'s tests and a test of `tondo source`, of
`tondo dump test`, of the editor's frames of a dump and of a link put where
the cache keeps a file. A test runs a script named by its path in each of
the three sessions, another a project whose `src` links out of it in a live
session and in a dump of the same build, and `tondo dump test` is given a
dump whose innermost frame is outside, by its name and through a link, and
whose next one is here. A last test reads `roots.rs` and the functions of
`debug.rs`, `dap.rs` and `observe.rs` that take such a name for every line
that reaches the disk by a path, and holds them to a list that says why: the
read of `Roots::find` in a live session among them, a file of a program that
runs here.

## The files a package names are read below the package

A package names files the build reads, in its `tondo.toml`: the provider of
a trait and a generator's program and inputs. It also names them in its
code: the files its program embeds and the templates they include. The
build joined the manifest's names to the package's directory and read them
by path, for the analysis and for the cache keys of `tondo run` and
`tondo test`. `std.embed` checked that a path led inside the package by its
real name, then read it again by path. `embed.files` walked its directory
following every link in it.

Now a manifest's name is held to `roots::plain` when the manifest is read:
relative, with `/`, and no empty, `.` or `..` part and no `\` or NUL. This
applies to the project and to its dependencies alike. Any other name is an
error at its line, which says to move the file into the package, or to make
its directory a package and depend on it. Tony chose this on 2026-12-12. A
`deps::PackageFile` keeps the package's directory and the name together,
and every read of the file goes through `confined.rs` below the package. A
link there is followed while it is relative and stays inside. A file that
is not regular, as a FIFO, is an error found without waiting on it. A
missing input, or one that is not a file or that a link takes out of the
package, is `E2106`. The cache keys read the same files the same way,
through `driver::Input`.

`embed::resolve` reaches its name below the package first, and gives a
`PackageFile` named by its path with no link on the way, which the
templates and the cache keys also use. `embed.files` walks below the
package. A link to nothing, or an entry that is not a file, is passed over
as before, and a link out is an error that names it. Tony approved the
sentences of the toolchain's, the language's and the standard library's
specifications on 2026-12-12.

The tables `PACKAGE_FILES` and `EMBEDDED` of
`crates/tondo/tests/common/confinement.rs` drive a test each: the files a
manifest names through `tondo check`, `tondo expand` and `tondo run`, and
those a program embeds through `tondo check` and `tondo run`. A guard reads
`deps.rs`, `embed.rs`, `templates.rs`, `meta.rs`, `driver.rs` and the cache
keys' readers for every line that reaches the disk by a path, and holds
each to a reason.

## Only the signing has the keys

The step of CI that packed `tondo` for macOS had the certificate and the
notarization key in its environment, and it also compiled `tondo`. A build
runs the build scripts and macros of every dependency, so any of them
could read the keys. On a pull request the step left the certificate
empty, but gave the other four secrets whenever GitHub did, as for a
branch of this repository.

`dist/package.sh <target> build` compiles, `dist/sign-macos.sh` signs and
notarizes in a step of its own, the only one with secrets, on a push
alone, and `dist/package.sh <target> pack` checks that the result compiles
and runs a program, and packs it. With no step named, `dist/package.sh`
does the whole, for someone who packs `tondo` by hand, and gives the keys
to the signing alone there too. The pack holds what it held.

The steps of a job share its machine, so this keeps the keys from what
runs in a build, not from something a build leaves behind for a later
step. Signing in a job of its own would do that, at the cost of another
macOS runner on each push.

Every workflow says `permissions: contents: read`: the caches and the
artifacts use a token of their own, so no job needs more. A test,
`tests/workflows.rs`, refuses a secret anywhere but in the signing step,
and a workflow that does not say, for all its jobs, that the token only
reads.

## A cleanup's grace holds only the panics of the recovers around it

In a `defer` of a cancelled task, a `within` gives its waits until its
deadline (11.15, 11.17), and the panic a task of a `recover` ends with
waits for that `within` to end, as the cancellation does: a cleanup that
must send what it holds is not cut short by a sibling's panic. That hold
took every panic, also that of a `recover` entered inside the `within`,
whose block then ran on past its task's panic, against 15.9; and a wait
for the very task that failed gave zeros, as no check took its panic.

Each `recover` now keeps how many `within`s its task ran as it entered
it. The grace holds only the panics of the `recover`s around the
`within` that gives it: one entered inside it stops at its next check or
wait, as outside, whether the panic came before that wait or during it. A
wait for a task whose panic went to a `recover` of the waiting task, by
a join, a group or a `select`, has no value to give: under grace it
takes that panic, as it does in a cleanup, and the `defer` ends there.

within_grace_holds_the_alarm.to holds the sibling's panic until the
`within` ended, with the sibling's place of a limit as the sign that its
panic was delivered, since a task gives its places back only after that.
within_grace_failed_join.to waits for the task that failed, which gave
`sibling 0` before; within_grace_inner_recover.to no longer runs on past
its task's panic.

## What a defer undoes is not left between being done and its defer

What counts itself in with an atomic and then registers the `defer` that
counts it out could be left in between. Under a `recover`, a check for
an unwinding follows each statement that may panic, and it also takes the
panic of a task of that `recover` (15.9). A scalar atomic's operations
had it too: with that panic there, the check after `compareExchange`
unwound with the count made and no `defer` to undo it. A transaction of
`std.sql` whose call was counted so waited for it for ever.

The check after an operation that writes asks now only whether the task
itself unwinds, as after an `add` that overflows, and leaves the panic of
another task to the next check, as the one after a call that gave a value
nobody owns yet does. A `load` keeps its check whole: it has nothing to
undo.

A loop may wait with nothing but such an operation, as a lock that spins
does, and the task that would end its wait may be the one that panicked.
So a `compareExchange` that fails, and a `swap` for the value that was
there, which change nothing, take that panic themselves. A loop that waits
only by adding and taking back, with nothing in it that asks, goes on, as
it does when its task is cancelled.

Two more operations of the library are undone by the `defer` that comes
next and by no value's release, and their check asks the same: the labels
`profile.withLabels` puts, which stayed on the task after its `recover`,
and the memory of `ffi.allocate`, which was lost. A permit, a file or a
connection goes back when its value is released, on every way out.

The release of a value that may hold a task has a check as well, for the
panic that task may have ended with. A function value may hold one as soon
as some closure of the program captures one, so a call counted through a
handle taken out of an option was left when the option's copy was let go
of, before the caller's `defer`. After the release of a counted copy the
check asks the same now. Most often what it was copied from still holds the
value; when it does not, the release gives the panic of the task that goes
with it, and the check sees it, but for one that a `recover` of the task
already has, which waits for the next. After any other release the check
stays whole: `spawn` has none, so in a loop that only starts tasks and
lets them go it is the only one. A loop that lets go of copies alone
asks no longer, as it never did in a program without such a closure.

A call of a function has no gap in a build that ships: a panic of the
callee goes to the unwinding itself, and a call that returns is followed
by no check. A live build calls through the function's place and needs
one, which took the other task's panic as the function returned, with its
count made and the caller's `defer` still to come. It asks only whether
the callee unwinds now, for a deadline that passed as for a panic.

A panic still stops the block as soon as it can, at the latest at its next
wait or its end. recover_atomic_then_defer.to has the panic there at each
of these operations, in the block and in a function it calls, and
recover_count_then_release.to at the release, with the loops that must
still stop.

## A library's end closes the runtime of HTTP to the threads that use it

The runtime of HTTP was given as a `&'static` and built whenever there was
none, and a library's end freed it while threads that are neither tasks
nor turns of the host's futures could still wait in it or ask for another:
a process's feeder and forwarder, a job of the I/O pool, the collector. A
process that read its input from a connection that sent nothing kept the
end waiting for good, as the feeder's read waited in the runtime for a
wake that only the workers' poll gives, and the workers had gone.

Those threads now go through `http::using`, which lets them in until the
end closes it, and through `http::outside` when they wait in it. The end
closes it once the library's tasks have ended and the turns of the host's
futures are closed, before the workers leave: it lets none in after, tells
those that wait to stop, which ends their waits as a cancel does, and
waits for those inside while the runtime and the workers' poll still run.
Then it frees the runtime once, and a later start opens it again. What a
refused thread does, a read the end stopped, a body's frame that fails, the
drain of an unread request skipped, no code of the program sees: the
program's tasks have ended by then.

Nor does the console's input start a read once the end has begun. A
process's feeder whose input is the console gave the pool a read of it
there, which no gate counted, and the sixth round of the heap check's
reviews ran what came of it: with its thread refused once after the last
drain, the read stayed queued and the console stayed marked as read, so
that a read after the library started again waited for good, at the
input's end too; between the drains, the second drain started its thread,
which waited on a silent input, and the end with it; given its thread
after them, the end's join waited on it. Main ended the host where the
thread was refused. The read now gives up as its wait would. It reads
whether the end has begun under the pool's lock as it queues its job,
after it delivered the output: the end begins before its first drain takes
that lock, so a job queued is queued before that drain, which waits for
it, and none after. One queued before still holds the end while its input
is silent: the first drain here, and on main, by its code, the join of the
runtime's threads.

What the end stops fails with a kind that no reader asks again on,
`Other` (`io::STOPPED`): the read of the console once the end has begun,
and a wait of a thread that is neither a task nor a turn, which only the
end ends. `Interrupted`, which a cancel gives, says to ask again, and the
readers of zstd and gzip do, ruzstd's `read_exact` and flate2's loops over
a header and a trailer, where a read the end stopped gives it again at
once: the seventh round of the heap check's reviews found a feeder over
`zstd.reader(console.stdin())`, a frame begun, spinning at full CPU at the
end, where main read the input's end and the reader failed, and one over
zstd of a silent `io.pipe()` spinning where main waited. The other way,
that the readers' source turn every `Interrupted` into a kind they do not
ask again on, would also end the spin of a cancel that stops long work,
the branch `c1-1-b`, but would change for every reader what a call that a
signal interrupted means, which they rightly ask again on.

The admission is a count with a mark, the same `Gate` that closes the
turns of the host's futures, and not a lock. A lock's read side would be a
read-modify-write at each use in every program, where a program never
ends its runtime: there `using` reads whether the runtime is a library's,
a load and a branch, and counts nothing. Five places ask. Two of them,
the waits of a thread that runs no task, are off the tasks' paths; the
other three are on them as well: a body's pieces as a task reads them, a
client's deadline, and the drop of a request whose body was not read.
`tondo asm --runtime` of the first of those, the server's
`poll_piece`, against the commit before gives a program 11 instructions
more at each poll of a body's pieces: the load and two branches on it, a
register cleared and a jump, and two registers more saved and restored.

Nothing is inside the runtime as `http::stop` takes it away and frees it.
The program's tasks have ended by then; the turns of the host's futures
closed before the sweep, which waits for the turn inside and lets none in
after (`a_librarys_end_waits_for_the_turn_inside_and_lets_none_after`);
`http::close` shut the other threads out
(`a_closed_runtime_ends_its_waits_and_lets_none_in`); and a library's
workers never drive the runtime, which only a recorded run does
(`http::driven`). What its drop wakes as its driver ends queues nothing for
workers that have gone: the sweep ended every future of the host first,
and the wake of one that ended is not queued
(`an_ended_future_is_not_queued_by_its_wake`); one listed before it ended
is let go of once the threads are joined, and its count with it
(`a_librarys_end_lets_go_of_the_hosts_ready_futures`), so that the next
life starts with none (`the_end_of_a_library_ends_the_host_futures_it_left`
runs a task in it).

## A library's end gives the host back its handlers of signals

A library that waited for signals, as a server's `wait` does, put its
handlers on `SIGINT`, `SIGTERM` and `SIGQUIT`, and on those a program asks
for, and its end left them there, in code the host then unloaded, with
the thread that read them still running. The thread is now one of the
runtime's, which the end joins, and the runtime keeps each handler it
replaced the first time in a library's life. The end puts them back, waits
for the handlers of the runtime's that are running, which count
themselves, and ends the thread. A handler that runs after the handlers
were given back, for a signal that came before, raises the signal again,
which comes to the host's handler once this one returns. A library called
again after its end catches them again, and its signals reach its tasks as
in its first life. The handler of a fault, which the trace gives back at
the end, waits for the same count.

What the count cannot see is a handler the system entered before the end
gave the handlers back and that has not counted itself yet, or one that
has uncounted itself and not returned. In the build that ships, on
x86-64, the runtime's handler runs 7 instructions before its count and 6
after it, and the handler of a fault 11 before. A fault that is the
host's, which that handler hands to the handler there was before, is
uncounted before it does, as that handler may never return: about 25
instructions to its call, the host's handler's own run, and 11 after it.
A handler cannot count itself before its first instruction runs, and the
system does not say which threads are inside one, so that window stays,
and docs/pending.md holds it.

## A library's end lets go of the connections left with bytes to send

A connection whose writing stream let go of it with bytes the socket had
not taken holds itself until they go, and then ends its writing: a
program that writes and returns has its bytes sent. To a peer that reads
no more, in a library, that connection outlived the library's end, its
socket among those the workers' poll of the next life would watch. A
library now lists those connections, and its end, once nothing of the
program writes, ends their writing and lets them go, with what the socket
had not taken, as a program's exit loses it. A program lists none: its end
is its process's.

## A close that may wait runs on a thread of its own

The streams a poll lets go of close after it, on the I/O pool, as closing
may wait. Those that may wait for as long as what they write to takes, a
writer of gzip or zstd and a `Tee`, which write their last bytes as they
close, each became long work of the pool in the third round of the heap
check's reviews: queued first, such a close could take the pool's last
thread of short work and wait there on a close behind it, which then had
no thread; it was not sure of a thread of its own, as a thread takes the
job at the front; and each left a thread in the pool for good, past its
bound, or ended the process when the system gave none.

Such a close now runs on a thread that runs it alone and ends with it,
which the drain of a library's end waits for, and the poll's other closes
go first, in one job. A reader's close takes no thread, as it never waits
itself; what a close lets go of, as the stream a reader of gzip read,
closes after the poll's others, and on a thread of its own when it may
wait, so the reader's close never waits on it. A burst of closes that may
wait starts a thread for each, for as long as each waits.

A thread the system refuses for a close ends the program, as for any job
of the pool, as on main. The fourth round had a refused start leave the
close in the queue, for a thread that frees or the drain's, and the fifth
found what that does outside a library's end: nothing else starts a thread
for that queue, so the close waited for good, and with it what waits on
it, as a writer over the pipe whose reader it holds; and a later job,
which counts on a thread that starts as on one that is idle, was left
queued behind the refused start. Ending the program keeps the rule of
the pool: a job queued has a thread idle, or one that starts, for it. At
a library's end, which must not end its host, the drain owns the queue
instead: once the end of the host's futures begins, a job refused a
thread waits there, and the drain starts threads for the jobs queued, or
runs them itself. It drains again after the runtime of HTTP closes, for
what the threads that are neither tasks nor turns gave the pool after the
first drain, as the closes of what a process's feeder let go of. The
drains own the queue until the last one returns, which it marks under the
lock that a refused start takes to give the start back: a job refused a
thread after it, as a close that such a thread gives as the end joins the
threads, ends the program, as on main, rather than wait in a queue that
no drain will look at, which the sixth round of the heap check's reviews
found. The mark goes as the library starts again.

A close that may wait whose own thread the system refuses goes to the
pool as long work: with no thread of the pool idle, it asks for one past
the bound of short work, and the program ends when the system refuses
that one too. As short work, it asked for none once the pool's 64 threads
were busy, perhaps on what it would close, and waited behind them for
good, as on main, which queued every close as short work; the sixth round
of the heap check's reviews found it.

## A library's end asks the system for a thread for a second

A library's end needs threads: to end the host's futures off the host's
thread, to free the runtime of HTTP on one of its own, and for the jobs
its drain waits for. The system may refuse one at its limit of threads,
and the end asked again each millisecond, without end, or ended the host.
It now asks for a second, on the monotonic clock, as a thousand tries a
millisecond apart are longer on a machine under load or an emulator, and
only for a refusal at the limit of threads (`EAGAIN`): another, as a lack
of memory or a permission, would come again, and it does without at once.
A refusal that is no limit held for good passes as soon as a thread under
that limit ends, in milliseconds, and refused for a second, the limit is
held by threads that do not end, as the library's own that wait, which
asking longer would not free. Past it, the end says on the standard error
what it does instead, and does it on the thread that ends the library: it
ends the host's futures there and frees the runtime there, which may keep
the library loaded while that thread lives, and the drain runs the jobs
queued there, one after the other, where one that waits on a job behind it
waits for good. Ending the host would end a process that had too many
threads for a second; the end goes on and says what it gave up. The end of
the host's futures asks for no thread when none of them still turns, which
their list, which keeps those that ended until it fills, did not tell
before.

The second begins at the first refusal, not at the first ask, so that a
start slow to be refused still asks again, and it is each shortage's own:
the drain's while ends when no job waits without a thread, as when a
thread of the pool took the job refused one, and a later shortage asks
for a second of its own rather than run its jobs on the drain's thread at
once, where one that waits on a job queued with it would wait for good.
The tests hold and move the clock of the end rather than wait the second
out.

## A wait for a task that ended with no value ends too

A `within` in a `defer` of a cancelled task gives its waits until its
deadline (11.15). The end of the program cancels every task, so also the
one such a cleanup waits for, which then ends with no value. The wait
gave zeros for it, with nothing to say that they were none, and the code
after it went on: a text of them was a fault, on `SIGTERM`, after a
panic that no `recover` stops and as a library stops. An `Int` was 0, and
a `Unit ! E` said `ok`.

A join now says that its task ended with no value, and a wait that finds
it so, for a task, an array or a tuple of them, a group or a `select`,
ends as one that a cancellation ended, within the grace too: that `defer`
ends there and the next ones run. The waiter is most often cancelled as
well; one that is not, as a task that the `defer` started, is cancelled
by it, since the code after the wait has nothing to go on with.

A task that gives `Unit` lacks nothing when it is cancelled. Its wait says
that it ended, which is so, and the cleanup goes on: waiting for the
workers and then flushing is the common way to stop. The other way, the
same for every type, would have been simpler to say and would have lost
that flush.

cleanup_waits_as_the_program_ends.to, cleanup_waits_after_a_panic.to and
a test of a library that stops faulted before, and
cleanup_stops_workers_then_flushes.to holds the flush.

## What only the way that panics makes goes with that way

A failing `assert` makes its message on the way that panics, and so does the
check that one call lends no element twice. Both kept the message among the
values of the whole statement, which releases them when it ends, on the way
that passes too. Without a `recover` nothing shows: the way that passes finds
no message, and the other ends the program. With a `recover` around it in a
loop, the statement runs again after a failure, and the turn that passes
released the message of the one that did not, a second time.

The message now belongs to the way that makes it, as what the right side of
an `and` or an arm of a `match` makes always did. The other mend was to zero
such a value once released, a store on the way of every panic for what no
other way may read; and the way that passes would still release a value it
never has. Now it does nothing: a loop with an `assert` in it makes no call
for it any more, where it made one or two a turn.

The check of the MIR refuses both programs as soon as they are lowered, in
every build of a debug `tondo`. No case had shown it since none ran an
`assert` that fails under a `recover` in a loop.

## A recording keeps what each look for a deadlock found

With every task waiting, a deadlock is one only if no thread of C may call
the program back, which the runtime judges by the threads the system lists
beside those it knows. A thread of the runtime counts itself as it begins,
so one made and not begun yet is taken for one of C's, and the worker looks
again a tenth of a second later. A recording kept the system's list, but
the counts it was set against were the replay's own. Once a library's end
joined the thread that takes the signals, that thread counted itself so
too: a run whose thread was slow to begin looked twice, and its replay,
which has no such thread, said the deadlock at the first look, where the
recording goes on, and ended there.

The recording keeps the answer of each look, with none of the calls behind
it, and the replay takes it: it looks as many times as the run did, and
where a thread of C calls late it waits for its call. On macOS the count
of threads was in no recording, and each look was judged anew.

A task that waits inside a function C called keeps its thread, and in a
recorded run another stands in for the worker meanwhile. Both looked for
a deadlock, the thread that waits outside the recording, as it has no turn
in it: one that it said, the replay did not have. Only the thread that
stands in looks now. A deadlock another thread says still names the line
where such a task waits, which was "a call to C" unless its own thread
said it: the frame it waits in is kept with it.

- Counting a thread as it is made, before it begins, was refused. The
  runtime could then know more threads than the system lists, and one of
  C's would be hidden: a deadlock said where there is none.
- Leaving the signals' thread out of the counts, as it was before, would
  mend that thread alone: any other the runtime starts is made and begins
  at two moments.
- A recording runs the executable it carries, so those made before replay
  as they did.

`a_replay_looks_for_a_deadlock_as_many_times_as_the_run` holds the thread
of the signals between its making and its first step, and fails without
either half of this;
`a_replay_waits_for_a_thread_of_c_that_calls_late` has a thread of C call
after several looks.

## A look for a deadlock names the threads it knows

With every task waiting, a look set the number of threads the system lists
against a number of its own: the runtime's that had begun, those of C that
waited for a task, and those from before the program. More listed than
known was a thread of C that may call. The two numbers are of two moments.
A worker that ended between them left the list and stayed in the count, so
a living thread of C took its place, and the program ended in `P0013` while
that thread was about to call. `workers_wake_apart.to` did so 21 times in
1,500 on one core, and 140 in 150 with 5 ms between the two numbers; so did
the runtime before the entry above.

The look names the threads it knows, by the number the system lists them
under, and a thread of C's that may call is one listed and not known. Each
says so of itself where something was kept for it anyway: one the runtime
started in the record that joins it, one of C's that waits in its own block,
with a store in place of the count it kept. Only the look gathers them. A
program that calls no C pays nothing for it but its threads' numbers, asked
for once as each begins, and a call of C's takes no lock nor memory more,
but for one lock of its own when it waits in a drawn order or a recording.
The known are read first: one that ends meanwhile hides nobody, and one
that begins is not known yet, so the worker looks again. That closes four
ways in which a living thread was taken for none:

- a thread of the runtime that ended during the look;
- one from before the program, as a library's constructor makes, that ended
  since: its number stayed in the count for good, and every later look was
  one short;
- a thread of C whose call ended and that had not run yet to leave the
  count of those waiting, which a drawn order or a recorded run met: the
  end of the call takes it from the known now;
- a list the system refused, as at the limit of descriptors, which read as
  one with nobody.

Linux gives a fifth. `/proc/self/task` leaves out a living thread when the
one before it ends as it is read, which 42 to 56 passes in 20,000 did with
threads ending all the time. Nobody may call is said only by two lists that
agree: the one that ended is in the first or the list was whole, and the
second does not have it.

When the system gives no list, a program that never called C, nor exports a
function for it to call, has no thread that may call it, and its deadlock is
said as before. Any other waits:
not to know is not to know of nobody. After five seconds it says so once on
its standard error, with the system's error, and goes on waiting, since a
thread of C may still wake it and to end it would be the fault this mends.

- Counting ours, asking the system and counting ours again, with a number
  of begins and ends, closes the first way alone. The thread from before
  the program ends with nothing the runtime sees, and a list that misses
  one is missed between two equal counts too.
- One list of the known, under a lock, was written first and refused: each
  call of C's that waits took it twice.
- A system's number may be given again to a new thread once all the others
  were used. The runtime's threads and those of C that wait leave the known
  before they end; only one from before the program could be mistaken so.

`a_worker_that_ends_during_a_look_hides_no_thread_of_c` holds a worker at
its end and has the look's own opening of the list let it go. In
`a_thread_of_c_that_calls_twice_is_waited_for_in_any_order` main ends the
thread's first call and waits again before that thread runs. They,
`a_thread_from_before_the_program_that_ended_hides_none` and
`a_program_with_no_descriptor_left_waits_for_a_thread_of_c` fail every time
without this.

## A tree of the disk, and what std.http serves and takes, stay below their directory

Every operation of a tree of the disk, `fs.disk`, goes through
`confined.rs` from the tree's directory: reading, an entry, whether a path
exists, listing, writing, making directories and removing. The tree's own
directory, which the program named, is asked as any path of the
program's, and is made with what is made below it.

`sub` of a disk's tree is a tree whose paths leave neither its directory
nor the tree it is of: the runtime opens the directory the program named,
then that of each `sub` below the one before it, and the last is the root
of what is asked. The name given to `sub` is often data, as a user's
folder or a theme, so it is held to the tree as any path is: a link that
stays is followed, and one that leaves is `PermissionDenied`. A name that
leaves by its spelling, as `../x`, gives a tree of any kind whose
operations are all `InvalidName`, as 10.5 says of such a path, where it
gave the whole tree before. `FileSystem.directory` gives a path for other
programs, which is no boundary.

`std.http` takes a tree's directories from a private operation of
`std.fs`. The standard library is one package: its modules call each
other's private operations, though a field stays its module's. A program
cannot: the checker knows the library by the files the toolchain reads
for it, not by a name.

`App.files` sends a disk tree's file opened below the directory when it
sends it, through a payload of `std.http`'s own, so that a parent replaced
between the handler's reply and its sending leads nowhere outside.
`App.uploads` writes a `PUT`'s body, a resumed one too, and each file of a
multipart `POST` below its directory, and so a body that a middleware
gives on, which replaces the file at once unless it resumes one. A path
whose links would leave answers `404`, as one that is not there, and one
that leaves by its spelling keeps its `403`: the first is what the disk
says, the second what the request says. A final link to a folder inside is
followed to its `index.html` or its listing, as a path through it already
was. The maintainer approved the sentences of 10.5 and 14.24 that say this
on 2026-12-12.

The table of `crates/tondo/tests/common/confinement.rs` gains, for its
reads, the entry each path is, index files in its layout, and the trees
that `sub` makes, one below another too, and every user runs it: a program
over a disk's tree, `App.files` over a disk's tree, an overlay and a `sub`
with each kind of request and a parent, or the directory of the `sub`,
replaced before the sending, and `App.uploads` with a `PUT`, a resumed
one, both with a body given on too, and a multipart `POST`. A test of
`crates/tondo/tests/confinement.rs` reads `server.rs` and the sources of
`std.http` for every line that reaches the disk by a path rather than
through a directory held open, and holds them to a list that says why each
path is the program's, not a request's: a new one fails there until it
says so.

## What a package says reaches the programs that fetch it as data

`git`, `curl`, `tar` and `unzip` bring a dependency here, and read what a
manifest and `tondo.lock` say of it as data, never as options of theirs.
One module, `fetch.rs`, starts them for `deps.rs` and `roots.rs`. An
address goes behind `--`, a `rev` behind `--end-of-options`, which `git
rev-parse` knows since 2.30, a tag and a branch below `refs/`, and a
commit is checked to be a whole one. `curl` takes the address as it is
written, not as a pattern of several.

A pin names a directory of the cache, so `tondo.lock` takes only what
`tondo` writes there: a commit of 40 or 64 hexadecimal digits, or a
SHA-256 of 64. Any other, as `HEAD` or an abbreviated commit, is an error
at its line that says to delete the lock. An archive whose one entry is a
link is refused, as the link would be taken for the package's directory.

`tests/fetching.rs` puts stand-ins of the four programs on `PATH`, which
write down what they are given, and checks that no value of a manifest, a
script or a lock is where one reads its options. It also holds every start
of the four in the sources to `fetch.rs` or to a reason.

## A dependency's address is one git or curl reaches by itself

Some addresses, as `codecommit::…` or `s3://…`, `git` gives to a helper
program that the address names, and `curl` reads the schemes it was built
with. The addresses a dependency may have are a closed list. A `git`
address is `https://`, `http://`, `ssh://`, `git://` or `file://`,
`user@host:path`, or the path of a repository of this machine. A `url` is
`https://`, `http://` or `file://`, and a redirect leads to `https://` or
`http://` alone. An address or a revision that is empty, starts with `-`
or has a control character is refused too. Each is an error at its line
that says what to write, before any program starts.

Someone else writes the address of a dependency, and of the dependencies
of that one, and a helper program on `PATH` is code that the person who
builds did not choose to run for it. A closed list can be opened later
without breaking anyone, while the reverse cannot. Decided on 2026-12-22,
with the sentences of section 4.1 of the toolchain's specification.

What it refuses that worked: a `url` with no scheme, or by `ftp` or `scp`,
and a repository by `git+ssh://`, `ftp://` or a helper of git's. For
`git+ssh://`, write `ssh://`. With a repository that only a helper
reaches, as AWS CodeCommit's `codecommit::` or one in `s3://`, clone it, or
vendor it in the project, and depend on it with `path`. The sources that a
dump names are brought through the same check, so one in such a repository
is not fetched.

## A thread that ends lets go of what it gave back

What the runtime keeps for a thread is given back by the destructor of a
key of POSIX threads. A destructor of another key may run after it and call
the program: C code often keeps a value for each thread so, and lets it go
through a function of the program. The thread still pointed to what it had
given back: its lists of waits, of locks and of the host's futures, freed;
its runner and its record of calls into C, which serve the next thread. The
call used them, and as the destructors go round they were freed again.

Eight threads of C at once, each calling once and again from a key's
destructor, a hundred times over, ended in a fault or never in 54 runs of
54; two threads, once each, in 2 of 400. One in some thirty of the first had
no fault: the allocator's list had become a loop, and a thread that ended
went round it for ever. With one thread at a time none was seen.

The thread now forgets all of it before it gives it back, so a later call is
given its own, which the next round of the destructors gives back. None of
the 1,300 runs of the same programs failed.
`a_call_as_a_thread_ends_finds_nothing_it_gave_back` holds it. macOS empties
a thread's variables before these destructors run, so the fault is not there.

## Threads a look for a deadlock took for others

A look names the threads that cannot call the program back, and takes any
other for one of C's that may ("A look for a deadlock names the threads it
knows"). A review of it on 2026-12-22 found threads named wrongly.

**In a PID namespace under its parent's `/proc`.** `gettid` gives a thread's
number in the process's own namespace, and `/proc/self/task` those of the
namespace that mounted `/proc`. A program run by `unshare -Urpf`, or in a
container given the `/proc` of its host, knew none of its own threads, and
its deadlocks were never said. A thread's number is read from
`/proc/thread-self`, which is numbered as the list is, once a thread and in
a microsecond where `gettid` takes a quarter of one; from `gettid` where
that link cannot be read, as before Linux 3.17.
`a_deadlock_is_said_in_a_namespace_of_other_numbers` gives the threads such
numbers.

**Held by another task as its call ends.** In a drawn order or a recording,
the thread of C whose call waits runs the program's tasks meanwhile. One of
them may call C, be called back and wait there, which holds that thread
under it; then the thread's own call ended, and that took the thread from
the known, though it stood there still, and every later look found one of
C's that may call. A thread now counts the waits that hold it, its call's
and those of the tasks that wait on it, and may call once none does.
`a_thread_of_c_held_by_another_task_as_its_call_ends_hides_no_deadlock` runs
twenty orders of it.

**From before the program.** Every thread there was at the start was taken
for one that cannot call, since an emulator has threads of its own ("Under
qemu"). A library's constructor may start one too, which waits to be asked
and calls the program then: it ended in `P0013` while that thread was about
to call. Only the thread the program starts on is known now, and the others
only under an emulator. On Linux that is told by `/proc/thread-self/exe`,
which qemu leaves to name itself while it answers `/proc/self/exe` with the
program; on macOS the system says that Rosetta translates the process,
which has a thread of Rosetta's beside the program's.

- Under an emulator a constructor's thread is taken for the emulator's
  still: nothing the system says tells one from the other.
- A tool loaded into the program that keeps a thread, as a profiler's,
  makes its deadlocks wait, as the specification has it for any thread the
  runtime did not start.
- To trust the first threads until the program calls C was refused: a
  function C calls by its symbol needs no call first.

`a_thread_from_before_the_program_is_waited_for` has a constructor's thread
serve the program.

**With a function C calls by its symbol.** With no list of the threads, a
program that never called C was said to be in a deadlock, as only a call
gives C a function to call. One that exports a function gives it with no
call: a constructor's thread that was about to call it found the program
ended in `P0013`. The generated `main` tells the runtime whether the program
exports any, and such a program waits as one that called C does.
`a_program_that_exports_a_function_waits_for_c_with_no_call_first` holds it.

**A future of the host's listed.** One that is ready is listed for a
worker's turn, and its wake then takes the scheduler's lock to wake a
worker. A look that had the lock meanwhile, or one from a task that waits in
C, which never read the list, could say a deadlock with that turn owed. A
look finds none while any is listed.
`a_future_of_the_host_listed_is_no_deadlock` holds it.

**The host in a recorded run.** There the worker drives tokio, which has no
thread, so nothing said that a future of its had not ended unless a task's
wait counted it. A server's grace and what cancels a gRPC method as its
client goes are counted by nobody: a program that stopped a gRPC server and
waited for what the method said as it was cancelled ended in `P0013` in
every recorded run. While tokio has a future that has not ended, a recorded
run looks again, as it does with a thread of C, and as any run does with
tokio's threads.

- The price is a deadlock left unsaid in a recorded run while a server or a
  client's idle connection is open, as in any run, or while a child process
  lives that the program detached, whose end is waited for there too: any
  other run says that one, as it waits for the child on a thread of its own.

**As the thread of C stops running the tasks.** In a drawn order or a
recording, the thread of C whose call waits is one worker more while it
runs the program's tasks. A worker that looked meanwhile saw one at work and
slept, and nobody looked once that thread left, so a deadlock was now and
then never said: in 117 of 1,080 runs of the test below on three cores
under load, and in none now. The thread has a worker look again as it
leaves, as the end of the host's work does.
`a_thread_of_c_held_by_another_task_as_its_call_ends_hides_no_deadlock`
runs it.

**One reported already.** Several workers may find a deadlock at once, and
one reports it while the others stay where they are. In a recorded run the
one that reports lets the baton go as it writes, and one of the others took
it, found the deadlock reported and stayed with it: the run said `P0013` and
never ended, its recording lost, in 66 of 736 runs on one core. It lets the
baton go first. The test of a thread held by another task records twenty
runs of it on one core.

**The host's threads stay unnamed.** After one request over HTTP no
deadlock is said, on Linux as on macOS: tokio's threads stay, and a look
takes them for ones that may call. To name them was written, and refused by
its review: it judges a program by what is counted of the host's work, and
not all of it is. A handler of a server that `stop` cancels tells `main` as
it goes, and `main`, waiting for that, ended in `P0013` in 26 of 40 runs of
a gRPC server and 6 of 20 of an HTTP one, on one core in all 20. The two
errors are not alike: a deadlock left unsaid leaves waiting a program that
was lost already, and one said of a server that works kills it as it stops.
`docs/pending.md` has what must be counted first;
`a_server_that_stops_is_no_deadlock` runs both servers.

- The thread that lets a reload's barrier go after thirty seconds stays
  unnamed too: it wakes the tasks held there after it says that the barrier
  is gone, and nothing counts the moment between.
- The thread that watches a fuzzing worker's inputs wakes no task, so to
  name it would judge nothing wrongly. But an input that waits for good
  would end the worker in `P0013`, which `tondo test` reports as a crash
  with no input, where the watch's `TIMEOUT` keeps the one that did it.

## A task's panic stops at the recover of its own block

The panic of a task stopped at the innermost `recover` its block's task
was running. When that was one inside the block, it gave `err` with a
panic that was none of its code's, and the block the task belonged to
went on and gave `ok`. A server showed it as the wrong failure: a handler
whose own task panicked while a GraphQL field was read answered `200`,
with that panic told as the field's.

The specification now says whose it is (15.9). A panic of the code of a
block stops at the innermost `recover`; a task's stops at the one of the
block that started it, and those inside that block unwind as the rest of
it does, also around a wait for that very task. Each panic a `recover`
receives keeps which one it is, and an inner one passes it on as it does
a deadline (11.17). With one there for each of two nested blocks, the
inner is given first, and the outer's waits for the next check, rather
than being reported as suppressed and lost.

A wait for a task whose panic its `recover` already has gives the panic
too, a copy. The runtime took the task that waits to be the one that ran
the `recover`, and left the panic to its next check. In another task, no
check took any: the code went on with zeros, which for a `String` or an
array is an address that is not there, and the program crashed. So it did
in a cleanup that waited for the very task whose panic was unwinding.
Groups counted no failure in such a task. A copy is told once: a task of
the same block that ends with one adds nothing to its `recover`, and in a
cleanup it ends that `defer` without being reported as suppressed.

The tasks of a block are inside it, so a `recover` in one of them does not
stop the panic of another that it waited for, nor does one between the
two: it unwinds, and the block's gives it, once. Each `recover` that has
tasks keeps the one around it for that, until it ends, so that a `Join`
kept for later keeps no more than the `recover` that has its panic. A
`detached` task belongs to no block, so what it kept of that one is not
followed once it is let go.

Two costs, accepted. A `detached` task that waits for such a task with no
`recover` of its own ends the program, though the panic was recovered
elsewhere: it asked for a value that does not exist, and the other choice,
to leave it waiting for its block to cancel it, would leave a task outside
that block waiting for ever. And the `err` arm of a `recover` that undoes
something and calls `resume()` does not run for the panic of an outer
block's task, as it never did for a cancellation or a deadline: what must
always run goes in a `defer`. The guide and the manual say so with both
forms, and `Database.transaction` rolls back in one.

testing/models/tests/recover.to holds the rule, and finds each of the
five faults when it is put back.

## A defer holds a task's panic as it holds a cancellation

The panic of a task of a `recover` stopped the block's task also inside
its `defer`s, when they ran on an ordinary exit. A cleanup that needed no
wait was left at its first check, so what it gave back or counted out was
not. A `within` in it gave its waits their time only against a panic or a
cancellation that came before the `within`: one that came during it cut
them, and a rollback sent to a database was abandoned. The same cleanup
was whole or not by when another task failed.

In any `defer`, that panic now does what a cancellation does (11.15). What
needs no wait is done; a wait that needs one ends at once, and that
`defer` with it; the waits of a `within` go on until its deadline; and the
panic goes on when the `defer` ends. A `within` in a `defer` says that its
waits have grace as it starts, whether or not anything asks the task to
stop yet. Each `recover` keeps how deep in cleanups it was entered, which
tells the ones around a `defer`, whose panics wait, from those entered in
it, whose panics do not. With one of each there, the one that does not wait
ends the wait, whichever came first. The `within` of a `defer` that runs
inside that of another gives its waits its own time, and the other has its
back as it ends.

That also mends a `recover` entered in a cleanup while a panic unwinds: it
gave `ok` when a task of its had failed and nobody waited for it. It gives
that panic, reported too, as every panic in a cleanup is (15.7).

The end of the program still waits for the `within` of a cancelled task's
cleanup alone. A `defer` with a long deadline in a task that nobody
cancels must not make every program that fails wait that long.

defer_holds_a_task_panic.to, within_cancelled_while_it_waits.to,
recover_in_a_cleanup_of_a_panic.to, within_in_a_deeper_defer.to,
defer_after_its_own_recover.to and cleanup_wait_ends_for_another_panic.to
hold it.

## Every defer of a cancelled task runs when one panics

A cancellation runs a function's `defer`s one after another, with no
check between them, as nothing there was thought to unwind. When one
panicked, its panic was up while the next ran, whose first check ended it:
what that one gave back or counted out was not, and so with all the ones
after it, those of the callers too. The specification says that the others
run (13.7), and they did when the function ended any other way.

The panic of a `defer` waits now for the function's others, as one that
unwinds waits for the cleanups on its way, and goes on when they have run.
That of another of them meanwhile is reported as suppressed. A build that
ships has the same code: the start of a `defer` asks one thing rather than
another, and the rest is done when a cancelled function returns. A live
build runs a frame's `defer`s too, before the frame or a statement starts
again, and tells the runtime there that they have run.

cancelled_defers_all_run.to holds it in one function, in its caller and in
a cleanup that is cut, and a test of the live builds in a frame that
restarts.

## A panic in a block that a cancellation leaves stops there

A cancelled task leaves the block of a `recover` through its `defer`s, and
a panic may come meanwhile: a task of the block ends with one, or a
`defer` does. It passed the block's `recover` and those around it, since
the cancellation was leaving them all, and ended in whoever waited for the
task. For a detached one it ended the program with 101, as when a server
stops and cancels its handlers, from inside the `recover` written against
that.

The specification says now that it stops at that block all the same
(15.9). Nobody reads the `err`, so it is reported as suppressed and the
cancellation goes on, as with a deadline that leaves the block, and as a
panic during another's unwinding is told (15.7). It is told once: in a
cleanup that already holds a panic it was told as it came. The same is so
of a block in a cleanup that the end of the program cuts short, at a wait
for a task that ended with no result. After SIGTERM, a panic of another task
of that block ended the program there, before its other cleanups ran.

The cost: whoever cancels a task no longer gets that panic, only standard
error has it. Two others were weighed. To let it go on, as before, keeps a
program that ends from inside its own `recover`, against the rule that a
task's panic stops at the block it belongs to. To give the `err` and run
the code after the block, as a `return` does, would have a cancelled task
go on with ordinary code after it began to end (11.15).

Without a `recover` in the task the panic goes on as before, to whoever
waits for it. recover_left_by_a_cancellation.to,
recover_left_as_main_ends.to, recover_left_told_once.to,
recover_left_as_a_cleanup_is_cut.to and sigterm_task_panics_in_a_cleanup.to
hold it.

## The `within` of a cleanup is respected whole as the program ends

A program that a panic or a signal ends gives its cleanups five seconds,
and a `within` that one of them entered, its own time (11.11, 11.15). That
time counted only where the cancelled task could be seen in a wait that
grace holds. A cleanup that waited for a job it had cancelled,
`within time.seconds(30) { job.cancel() }`, was cut at five seconds, as
that wait is one that nothing ends. And the time that counted was the
deadline alone, for good: the program ended there wherever the cleanup was,
so what followed the `within`, or handled its running out, was lost, and
one that gave ten minutes and ended at once kept alive for the ten a
program whose other cleanup never ended.

A `within` that a `defer` enters has now all its time, whatever the task
does in it, and what is left of the cleanups has five seconds from its end.
The maintainer chose both. The five seconds after it are for the rest of
that cleanup, the next one, or the cleanup of another task that waited for
this one. Of several, the one that ends last counts.

Each task says until when in a word of its slot in the registry: the latest
deadline of the `within`s its cleanups are in, and five seconds; when one
ends, the same from what is left, or from now. One entered past the
deadline of another around it has no time of its own, and still leaves the
five seconds, from then. The thread that ends the program reads the words
with no lock, as a thread that stopped might hold it, and at a pace, as the
time may shorten. The words are made when a cleanup first enters a
`within`: a program that never does has none and runs the same code. Two
others were weighed. A deadline kept in the task itself takes a lock to
read from another thread, or a rule for when the task may be freed. One
word for the whole program cannot shorten when one of several `within`s
ends.

Two limits stay. A task that never waits and calls in a loop a function
with a `within` in a `defer` puts the end off each time, as it did before:
only a second signal ends that program, also after a panic, where the first
one changes nothing. And a `within` entered once the five seconds are over
comes too late: the program has ended.

cleanup_waits_for_a_cancelled_job.to, which the replays run too,
sigterm_waits_for_a_cancelled_job.to, cleanup_goes_on_after_its_within.to,
cleanup_next_after_a_within.to, cleanup_two_withins.to,
cleanup_waits_for_one_with_a_within.to, cleanup_handles_its_time_out.to,
cleanup_time_is_the_latest.to, cleanup_without_within_is_cut.to,
cleanup_within_past_a_deadline.to and cleanup_ends_at_a_second_signal.to
hold it.

## The cleanups of a panic that ends the program run as any other `defer`

A panic that nothing recovers does not return through its frames: the
runtime calls the cleanups that are left, from where the panic was. It
called them bare, with all that those frames had entered still on the
task:

- The `within`s stayed. The deadline of one that the panic left, in a
  cleanup or in the body, held the next cleanup, which lost the time of its
  own `within` or, with a long one, kept a program that ends alive.
- Nothing said that a `defer` ran. In a task that was cancelled meanwhile,
  as when a second one panics after a first, a `within` gave no time, and
  the first call that might have waited ended the cleanup, also one that
  only took a free lock.
- A panic inside a cleanup, where the first had left a `recover`, was not
  reported, and ended the cleanups after it.

A task with no `recover` where a wait gave it the panic of a task of
another's `recover` ran none of its cleanups. The specification asks for
all of them (11.11, 11.15, 13.7), and they had it where a `recover` stops
the panic or a cancellation ends the task.

Each cleanup is now run as a `defer`: it does what needs no wait, has the
time of a `within` it enters, and a panic of its own is told as suppressed
and ends it alone. Before it, the `within`s it was registered outside of
end, as they do where a panic unwinds; those it was registered inside hold.
To tell them apart, a `within` keeps how many cleanups the task had when it
was entered, a store as it is. The other way round, the level of the
`within`s kept by each `defer`, costs every `defer` that runs, and was
left.

One limit stays: the locks and the contexts of the frames that the panic
left are not given back, as they are where a `recover` stops it. A cleanup
that takes a lock the panicking code held panics with `P0014`, and one
registered outside a `with` reads the context set inside it.

A task that a cleanup starts and leaves to the end of its block is waited
for, as in an ordinary exit, and not cancelled, as where a `recover` stops
the panic: it was so for the first panic of a program, and what such a
cleanup does would be lost.

The `recover`s of those frames end before the first cleanup, also for one
registered inside them, and the one that the task belongs to stops nothing
more of it. A cleanup that panicked was otherwise ended by a `recover` that
would never have it: after `testing.skip` inside a `recover`, nobody told
of it, and the test was reported as skipped, though a panic of a cleanup
prevails over a skip. The panic of a task of such a `recover` goes on in
whoever waits for that task (15.9), whether it came before the end or after
it: a cleanup may recover it, or end with it, and then it is told. With
nobody waiting it is lost, as it was.

What those frames unwound from is over as well. When a `defer` panicked as
a deadline unwound, the cleanups after it still ran as those of that
unwinding, and a task that one started was cancelled. A panic on its way to
a `recover`, in a cleanup of which `testing.failNow` ends the test, is told
as suppressed, as that `recover` never has it.

panic_leaves_the_within_of_a_cleanup.to,
panic_leaves_the_within_of_the_body.to, cleanup_is_cut_after_a_panic.to,
panic_as_the_program_ends.to, panic_second_runs_its_cleanups.to,
panic_as_a_deadline_unwinds.to and recover_elsewhere_runs_the_cleanups.to
hold it, and for tests `a_skip_hides_no_panic_of_a_cleanup`,
`a_panic_is_not_told_for_whoever_waits_for_it`,
`a_skip_treats_the_panic_of_a_job_the_same_before_and_after` and
`fail_now_in_a_cleanup_tells_the_panic_it_ends`.

## The time of the cleanups counts from the panic that ends the program

A program that a panic ends gives its cleanups five seconds (11.11), but
they began once those of the task that panicked had ended. One of these
that waited for what never comes, or took long, kept the program for as
long as another task ran: a server went on, its panic reported, and whoever
would have started it again did not, as the process had not ended.

The time now counts from the panic, and is one for the cleanups of every
task: what those of the task that panicked take is gone for the others. It
starts once the panic is told, its dump written and the debugger's stop
over, just before the first cleanup, for a panic of the task itself and for
one that a wait gives it from a task of another's `recover`. A `within`
still has all of its time, and what is left of the cleanups five seconds
after it.

The other tasks are cancelled where they were, once the cleanups of the one
that panicked have ended. Until then the program does not count as one that
ends for the look for deadlocks: a cleanup that waits for what no task can
give is told at once, with where each task waits, as it was.

When that task's cleanups do not end, the thread that ends the program
cancels the others, once the time of those cleanups is over: the five
seconds, or their `within` and the five after it. Without it the others went
on working, and each `within` of an ordinary `defer` of theirs gave the
program its time again, so that a server never ended. The jobs that such a
cleanup started, and waits for in its `within`, are other tasks too, which
is why its own time comes first. That has a cost: with a long `within` in
that cleanup, the others go on working until it is over. A recording keeps
that moment as it keeps a signal, at a turn of the worker, and a replay has
it there.

From when they are cancelled the others have what is left of the five
seconds, and one second at least, for a cleanup to reach its `within` or do
what is short. One of the task that panicked, which waited for what a
cleanup of theirs gives, has that second too.

What follows a `within` has its five seconds in a task that unwinds for
good: cancelled, or with a panic that ends the program. In one that goes on,
what follows the `within` of a `defer` is code as any other, and leaves no
time. Nothing cancels a task whose own panic ends the program, but a signal
and the report of a deadlock of a test's virtual clock: not the end of the
function that started it, `main`'s too, nor another panic. It unwinds
already, and time alone bounds its own waits. So a program in which one of
them never ends may last five seconds past the last `within` of the others,
where it could end as soon as they do: from outside, a cleanup that hangs and
one that is about to go on look the same.

A cleanup that waits for a task it cancelled has the time of that one's
cleanups too, for as long as it waits, and that of the one which that one
waits for in turn. So a job that it started before the wait goes on
meanwhile, and one that the next cleanup starts, and waits for, has the
five seconds that follow the `within` of the task waited for. The word that
says the time of the waiting task names the other, whose own is read each
time, rather than a copy: a `within` of half an hour that ends after a
second leaves five seconds, whatever its task does next. As a task ends it
leaves that rest to whoever follows it, and to the end of the program, and
takes it out of its place, which another task has next: in a server that
goes on serving, the time of its requests is not that of the task that
panicked. The end still waits once for what is left of those that ended
before it, five seconds at most.

Three limits are left. When two tasks panic, the jobs that a cleanup of one
started are cancelled with the other tasks once the cleanups of either have
ended, or those of the first have had their time, also the jobs that it
waits for in a `within`: the `within` holds its own waits and not the tasks
it waits for. To leave out what these cleanups started would leave a
detached job of theirs with nobody to cancel it, and cut one that computes
with no second to clean up. A cleanup that cancels several tasks, as those
of a group, waits for them one after another, and has the time of the one
whose turn it is: not that of another still in its `within`, nor what is
left of one that ended before its turn. A `within` of its own around them
holds what it waits for there, when no other task panics. To follow all of
them would take a list of tasks in each word, which the thread that ends
the program would read while it changes, for a cleanup that also has a job
in flight. And a cleanup that waits for the value of a job that the end
cancelled gets none: that cancels its task, as anywhere (11.15), so the
plain waits of its cleanups end at once from there, and those in a `within`
do not.

The clock does not run while a debugger holds a task of the program: stopped
in a cleanup for longer than that, one goes on to its end. It ran before
too, for the cleanups of the other tasks. A `pause` that finds every task
waiting stops none, and the clock runs on.

With no thread to be had for the clock, the cleanups of the task that
panicked run without one, and the end of the program asks again, as it did.

A cleanup may hold the output, as it writes where nobody reads: the thread
that ends the program waits a second for it, where it waited for good. Once
every task has cleaned up, the output that is left waits for its reader, as
at the end of any program.

Two ends stay as they were. `testing.skip` runs the cleanups of its task
with no limit but that of the test, which `tondo test` holds. And in a live
build, which holds a panic for a patch, the time counts from where the task
ends without one.

panic_cleanup_that_never_ends.to, panic_cleanups_share_their_time.to,
panic_of_a_job_whose_waiter_never_ends.to, panic_cleanup_has_its_within.to,
panic_cleanup_shares_its_work_out.to, panic_ends_a_program_that_goes_on.to,
panic_cleanup_waits_for_another_s.to, panic_others_clean_after_its_time.to,
panic_cleanup_after_a_job_it_cancelled.to,
panic_cleanup_after_a_job_that_ends_in_time.to,
panic_cleanup_starts_a_job_after_another.to,
panic_cleanup_enters_a_within_late.to, panic_of_two_tasks_with_a_within.to,
panic_of_a_job_its_starter_lets_go_of.to,
panic_cleanup_has_a_job_in_flight.to,
panic_cleanup_after_a_within_that_ended.to,
panic_cleanup_with_others_time.to,
panic_no_cleanup_ends.to and panic_cleanup_deadlock.to hold it. For the
debugger, `a_debugger_holds_the_time_of_the_cleanups` and
`a_pause_that_stops_no_task_holds_no_time` do, and for the output
`a_cleanup_that_nobody_reads_does_not_keep_the_program`,
`the_output_left_after_a_panic_waits_for_its_reader` and
`the_output_left_past_the_time_waits_for_its_reader`.

## A server's `stop` has its `grace` in a `defer`

`Server.stop(grace)` waits for the requests that a server has, up to
`grace`. In a `defer`, which is where it is written, a panic that ends the
program cut that wait at the five seconds of the cleanups (11.11), however
long the `grace` that it names.

`stop` now waits inside a `within` of its own `grace`, so it has all of it,
as any cleanup that says how long it needs. The server closes what is left
when `grace` is over, and `stop` still waits for that end after it, so that
outside a `defer` it returns when it did, with the port free. Inside a
`within` of the caller's, the nearer of the two deadlines holds.

After a signal it has nothing to wait for: the end of the program cancels
every task, the handlers too. Handlers that outlive that would be a design
of their own, and the one that drains on a signal is there: `App.listen`, or
`Server.wait` after `start`, take the signal themselves. The documentation
of `stop` says so.

http_stop_in_a_defer_after_a_panic.to holds it.

## A call evaluates its operands before putting them in parameter order

In `make().show(b: second(), a: first())`, the receiver comes first,
then `second()`, then `first()` (5.12). The checker used to bind only
the two named arguments and leave `make()` in the call. A `defer`
rejected the resulting block, even though its last expression was a call.

When the orders differ, the checker now binds the receiver and the supplied
arguments in written order. A loan keeps its place. The indices, map
lookups and region bounds are fixed at that point, so the call can still
check for overlap and write through to the original collection. In an
ordinary call, a shared read of an affine value leaves its owner in place;
a `defer` or a `spawn` takes it into its captures, as the next entry says.

Only the final call uses parameter order. For `defer` and `spawn` the
checker replaces that call with the construction of its captures. The
operands still run in the enclosing scope. If one fails, no cleanup or
task has been registered. The cases `named_order`, `named_borrow`,
`named_defer` and `named_defer_errors` exercise these rules.

## What a call reserves while its other operands run

A call runs its operands in the order they are written, and the default of
an omitted argument after all of them, in the order of the parameters
(5.12, 11.3): a default can panic, and a panic must not come before an
argument that was written. A loan argument is reserved from its turn until
the call returns (16.3), save the shared reads below. `check_loan_overlap`
holds those reservations for a loan and for the receiver a built-in
operation lends as a method's `var self`, and `check_compound_target` for
the target of `op=` through a field, an element or an entry, which is
reached before its value and written after: each is reserved at its turn,
and a later operand that moves, replaces or lends exclusively what one of
them reached is `E1403`. The steps of one
place count as operands too, so an index or a key that changes what the
steps before it reached is `E1403`, as in `bump(mut a[1][shrink(var a)])`
and `m[1, default: []].push(replace(var m))`. User methods already
followed this rule, and it holds for arrays, maps and records alike. The
repair is the one the message gives: compute the operand that changes the
value into a binding first.

A `mut` loan of a region changes elements of its array, which keeps its
length, and moves none, so it counts as the change of an element at an
unknown index and not of the array: `xs[0:2] = shift(mut xs[2:4])` and
`bump(mut xs[0:mark(mut xs[1:2])])` are valid, while a region that may
overlap a reserved one, or the target of an `op=`, is still `E1403`
(`region_loans`).

A whole binding's `op=` is not reserved: its location does not depend on
its value (13.8), and the operator reads it before the value (5.12), so
with `n` at 1 and a `bump` that sets it to 10 and gives 2,
`n += bump(var n)` leaves 3. A binding a closure captures is such a
whole binding too, though the closure reaches it as a field of its
environment. Lowering copies the old value first where the value
writes the binding, and where the place has an index and the value may
act or fail, so that `xs[5] += mark()` fails with `P0001` before `mark`
runs, as `xs[5] = xs[5] + mark()` does; every other `op=` compiles as
before (`compound_whole_binding`, `indexed_operand_turn`). An `op=` that a
trait computes, as `wallets[next(var at)] += fee` with `Additive`, reads its
place and then writes it, so it holds every index and key of the place
first, in order: each runs once (17.10), and none reads what the value
changes.

A plain `=` into a field, an element or a map's entry reaches its place
before its value runs too (13.8), so the value, and the key of an entry the
`=` inserts, cannot move, replace or lend exclusively what holds that place:
`p.x = reset(var p)`, `xs[0] = grow(var xs)`, `m[1] = wipe(var m)` and
`m[1, default: p].x = wipe(var m)` are `E1403`. The checker used to leave
`=` out, and an `=` through an entry reached with `default:` then stored
into the wrong entry or faulted. Only what holds the place counts, the
origin that 13.8 names, not the place itself nor what lies beside it: the
`=` overwrites its place without reading it, so `xs[0] = bump(mut xs[0])`,
`p.x = bump(mut p.y)` and `p = P { x: reset(var p), y: 0 }` stay valid. A
map's entry that the `=` inserts is reached after its value, so
`m[2] = bump(mut m[1, default: 0])` stays valid as well, even when the
entry that it lends makes the map grow, while
`m.insert(2, bump(mut m[1, default: 0]))` is `E1403`. The two differ by
rule: a call reserves its receiver at its turn, before its arguments run,
and an `=` reaches an entry it inserts only after its value. A multiple
assignment holds each of its places before the value, and is checked
against them as written, whose constant indices tell rows apart:
`(grid[0][0], other) = (extend(var grid[1]), 2)` stays valid, as
`grid[0][0] = extend(var grid[1])` does. One that goes through a map's
entry, `(m[k, default: [0]][0], n) = (advance(var k), 1)`, is `E1411` as one
that is an entry already was: the entry is found, or added, only as it is
written, by then with another key. Nor may an index change what holds a
place before it: `(grid[0][0], other[shrink(var grid)]) = (1, 2)` is
`E1403`, as every index runs before the first place is written. The cases
`assign_origin_changed` and `assign_origin_kept` hold both sides.

A slice is part of its array, so an `=` or an `op=` into one is held to
the same rule: neither its bounds nor its value may move, replace or lend
exclusively the array or what holds it, as `xs[0:2] = regrow(var xs)`,
`grid[0][0:1] = regrid(var grid)` and
`m[1, default: [0, 0]][0:cut(var m)] = [5]` would, and the value of its
`op=` may not change an element of the slice either, as
`xs[0:2] += raise(mut xs[1])` would. A region's bounds run after its
steps, as an index runs after the steps before it, so a bound that
changes the array they reached, or what holds it, is `E1403` as well,
whether the region is shared or not: `row(mut grid[0][0:shrink(var grid)])`
and `peek(ref xs[0:grow(var xs)])`. e6000e86 compiled all of these.
Through a map's entry reached with `default:`,
`m[1, default: [0, 0]][0:1] = empty(var m)` and
`m[1, default: [0, 0]][0:cut(var m)] = [5]` wrote through the saved
position of an entry of the map that the call had emptied, and faulted in
Release and in Debug. The other forms are memory-safe, since the store
checks its bounds against the array that is there by then, and the same
rule refuses them. An `=` into a slice may still change an element of
its array, which it overwrites or leaves as it is, and a region's bound
may change an element of another row (`assign_origin_kept`). Its bounds
are fixed with the place, before the value runs, as its indices are:
`ys[0:n] = widen(var n)` writes the slice of the `n` it read, where
e6000e86 read `n` after the value and failed with `P0006` when the
lengths then differed.

Among shared operands, only a region is reserved. A shared region,
`ref xs[a:b]`, keeps its origin and bounds and is reserved from its turn
as an exclusive loan is, whether or not the call also lends its array
exclusively (16.4): a later operand that replaces the array or changes it
in place, as `peek(ref xs[0:1], replace(var xs))`, is `E1403`, and one
that lends an element the region leaves out, at a constant index, is not
(`shared_region_reserved`, `shared_region_order`). A run-time index
beside a reserved region is refused, as beside an exclusive loan:
`peek(ref xs[0:1], bump(mut xs[i]))` is `E1403` whatever `i` is, as
`take(mut xs[0:1], bump(mut xs[i]))` is. Where the call lends
the array exclusively too, the region, `SharedRegion`, becomes a view only
after every operand ran and every bound was checked, a step of 0 among
them, and the overlaps are checked last; where it
does not, the region is the slice made at its turn, which the reservation
keeps from changing before the call: `both(ref grid[99][0:1], ref
grid[0][0:mark()])` fails before `mark` runs, and with a `mut` or `var` loan
of any part of `grid` beside them it fails after (decision 458,
`shared_region_order`). A shared read of a whole value, a
field or an element, as `ref x`, `ref xs[i]` or a plain `self`, is a read
at its turn instead, and is not reserved: a later operand may change what
it read, and the call sees the value of its turn. A slice given as a
plain `self` is such a read as well, before the dot or as the first
argument of `Total.plusTotal(xs[0:2], …)`: it is the copy made at its turn,
never a view nor reserved, so `xs[0:2].plusTotal(grow(var xs))` sums the
elements of its turn, and a method that also lends a part of `xs`
exclusively does not see what it writes there (`slice_receiver_turn`).
A call where such a read overlaps an exclusive loan of the same call
whatever the indices is still `E1403`, as `both(ref xs, mut xs)` and `element(ref xs[0], mut xs)`
are (`ref_overlap_errors`); where the overlap depends on an index known
only when the call runs, nothing checks it, no `P0004` either. So
`overwrite(mut xs[i], ref xs[j])` with `i = j` reads the element before it
is overwritten, in either written order (`named_affine_alias`), and
`mix(mut xs[0:2], ref xs[i])` reads `xs[i]` before the region is lent,
inside the region or outside it (`shared_element_beside_region`). The
maintainer chose this boundary; reserving shared elements as well would
refuse what `named_affine_alias` accepts. 16.3 states it, with the `E1403`
of a provable overlap, in a sentence the maintainer approved on
2026-12-12, placed after the rule inside an argument so that that rule's
«Lo mismo» keeps its referent.

An ordinary call and a deferred or spawned one differ in what such a read
does to an affine value. An ordinary call reads its receiver or a `ref`
argument without taking it. A `defer` or a `spawn` keeps its operands in
its captures past the statement, so the captures take them as moves, as
they do when the call is written in order: a later use of the owner is
`E1401`, and a loan given that way is `E1406` (11.11, 13.7).

The saved operands of a call make an `Arguments` block, which is not a
`Block`: `defer` and `spawn` keep its statements in the enclosing function
and replace only the call that ends it with the construction of their
captures. An operation the compiler does in place, as `lock.read(...)` or
`sender.close()`, has no call to replace, so `defer` and `spawn` wrap it in
a closure, `invocation`, which takes the receiver, as the call resolves
it, and the arguments at once and runs the operation later; a deferred one
is checked as a cleanup. One that changes its receiver in place, as
`xs.push(x)`, would need a loan that outlives the statement, so it is
`E1410` under `defer` and `E1609` under `spawn`.

Inlining keeps a loan's checks where the source puts them. The bounds of
an element lent by index are checked at its turn when a later operand may
fail or has effects, and before a guard's test when the inliner opens the
first lines of the callee as a guard; the copied body receives the address.
A body is inlined only where the loans it takes can stand for the places
lent, so not where it indexes by one or binds one whole (`loans_misplaced`);
lowering reads a loan used as an index into a local of its own, which keeps
such bodies open to inlining.

A place is reached by one rule, whether it is read, lent or the base of a
region: its indices and a region's bounds run first, left to right, then
its steps are checked, and all of it before the next operand runs. So
`row(mut grid[99][0:mark()])` prints `mark` and then panics with `P0001`,
as `grid[99][mark()]` does, and so does
`row(mut grid[99][0:mark()], mark())`, whose second `mark` never runs;
`row(mut grid[99][0:1], mark())` panics before `mark`. An indexed loan
after a region, as `three(mut grid[99][0:1], mut other[77], mark())`, has
the region's base checked first. Once every operand has run, the call
checks the bounds of all its places, in order, then the steps of its
regions, and only then whether two of them overlap (16.4), so `P0004`
never stands for a bound that failed (`loan_bounds_order`). Several regions
of one origin are the exception 16.4 makes: their bases, indices and
bounds all run, left to right, before any of their bases is checked, so
`pair(mut grid[99][0:1], mut grid[0][0:mark()])` prints `mark` and then
fails with `P0001`. An operand of another kind that may act has the bases
of the regions before it checked first, and so has a region of another
origin. An origin is a binding and the fields before the first index or
key: two bindings are of two origins, in a closure that captures them too,
and so are two fields of one record, while `tables[99].left` and
`tables[0].right` are of one, as `grid[99]` and `grid[0]` are
(`hir::Place::apart`, `region_origins`). Arguments named out of the
parameters' order follow the same rule in the order written: their places
are recorded one by one, and `CheckLent` checks each where the rule says.
Until 2026-12-12 a region whose call had a later operand that acts checked
its base before its own bounds ran (`indexed_operand_turn`).

## A `defer` block cannot change what it captures

A `defer` block is a closure made when the `defer` runs: it takes a copy of
each `Copy` value it uses, and an affine one into itself (13.7). Assigning
a captured binding, changing a captured value in place, as `xs.push(x)`, or
lending it as `mut` or `var` changed only that copy, which the block drops
when it ends: `defer { n += 1 }` compiled and left `n` as it was. The
maintainer chose to refuse it, `E1410`, at the statement that makes the
change, with the fix the call form gives, to write it where the scope of
the `defer` ends, and a second one, to keep the value in a `sync.Mutex` of
its type, which the block shares. A `let` capture gets the same error and
not `E1411`, whose `var` would not help. The check is made where any
closure learns that it changes a capture, so a change under a `for` or a
`within` of the block is found too (`defer_block_changes_capture`). A
`Ref` is no such place: its value never changes (16.10), and assigning
`captured.value` in any closure is now the `E1411` that says so, where it
was `E1102`, a `Ref` with no field `value`.

13.7 now also says what the checker has done since affine values came: a
block takes an affine value it uses into itself, as a deferred call takes
its argument, and its binding is no longer available. It said before that
a block could not capture one, a sentence from when every value was
`Copy`.

A handle is not such a copy. An operation of a value whose type is a handle
of the runtime acts on the runtime's object, which the block shares, as
with an `Atomic`, a `Mutex` or a `Ref`, or was given, as with a `Sender` or
a `Group`. So `defer { counter.add(1) }` and `group.next()` in a cleanup
stay valid (`defer_block_shared_handles`, `recover_group_next_in_cleanup`).
Only the handle's own operations count, the «sus operaciones» of 13.7:
assigning the binding that holds a handle changes the copy, and so does
lending it as `mut` or `var` to a function, which may assign it, as
`fn renew(c: mut sync.Atomic[Int]) { c = sync.Atomic(0) }` does, so
`defer { renew(mut counter) }` is refused too. The second fix of the
error, for a handle, is to change the object it refers to through its
own operations, as a `sync.Mutex` of a handle would add nothing.

## A function's trace takes its file from the declaration

The trace table saves one file per function and one per inlined call.
Its runs of machine code need only a line and an inlining scope. Taking
the file from the first instruction with a line let a single misplaced
read rename every line that followed. A loop over `padded.trim()` could
put the whole of `main` in the prelude.

Each trace now takes the file from the declaration of the body it
compiled. The compiler checks after lowering and every pass that each
source site belongs to its scope's file. A constant, default or annotation
copied into a body takes the location of that use throughout. The test
and early return copied into a caller as a guard take the call's site.
The test runner has no source of its own. Each test keeps its file.

When a length or a string moves out of an inlined call, the preheader gets a
synthetic instruction. The original use keeps its source site. Assigning
the call site to the new instruction would give a logpoint an extra hit
before the loop runs.

The release loop in `tests/observe.rs` checks the program and the inlined
library through logpoints, a breakpoint, a dump, both CPU and memory
profiles, a trace and a panic report.

Compiled templates keep a source scope for each file they expand. If
a page overrides a block in a layout, the panic report shows the line
of the page, the tag in the layout and the call that compiled the
template. Both builds check that order in `tests/cli.rs`. A migration
generated for live reload has no source. Its checks and copied defaults
leave the source site empty, since offset zero belongs to the first file.

## What a frame that moves may read

A frame that moves to the new code brings the bindings that are live
there. One it had given away counted as live, as its scope still lets go
of it, and held zeros. An edit that took out `consume(mine)` and sent on
`mine` below then read those zeros, and the program ended in a fault.

Each point of a live build now says two things of a binding whose type is
not `Copy`: that some path gave it away by then and did not assign it
since, and that the code from there on only lets go of it. A frame stays
on the old code where the new code reads, or would convert, a binding that
may be gone, and `reload` names it. It moves with one that the new code
only lets go of, as letting go of zeros does nothing. Then the new code
holds a binding that is gone where its own text says that it has a value,
so the reload writes that in the manifest of the process, and the next one
finds it. The debugger's `goto` asks and writes the same.

The answer is for every frame at a statement: one that took the branch
that keeps the value stays too. Looking at the value as the frame moves
would tell them apart, but zeros are also a value, as `none` is, and
`reload` could not say beforehand which frames stay.

Running the `let` again was the other way out, as a reload does for a
binding the old code lacks. It would make a second channel or a second
task that the rest of the program does not know.

## A constant is evaluated where it is declared, whatever it is inside

A tuple, record, variant or collection is a constant when its parts are
(6.5), so what would panic in one of them is `E1903` as it is alone, at the
operation that would panic and whether the program reads the constant or
not. The arguments of annotations are evaluated the same way, and so are
the initial values of contexts, whose constant fields never fail (11.16). A
checked conversion that fails gives its `err`, which is a value:
`Int8(300)` is a constant.

The default of a parameter or a field is evaluated too, but one that would
panic stays as it is written, and panics in each call or literal that
leaves it out: a default runs there, after the arguments written (11.3).

The checker evaluates the typed expression as the program would run it: a
`Float32` rounds as one, and the right side of `and` or `or` is evaluated
only when the left asks for it, though it must be made of what a constant
can be. A named function with its type arguments is a value, and naming it
does not run it. The maintainer allowed one as the default of a parameter
and of a field too (decision 444). A generic one needs every type parameter
known, written or said by the type expected, and the error writes the
missing ones out. A method, a variant with data or a newtype named where a
function is expected, as `String.toUpper` (11.7), is a constant as well:
the closure it stands for captures nothing. A closure written out is not.
One without captures passed for one, an empty record in the checker, and
calling it ran the body of another function (`constant_unsupported`).

A constant of a newtype or a `Byte` keeps its type wherever it is used.

A live build does not give a new field of a value alive a default that
holds a function: the function's number is another in the compiled program.
`reload` says so and leaves the frames on the old code, rather than give
the field `none` or `[]`, which is not its default.

## Two keys of a literal are the same when their values are

A map literal that repeats a constant key is `E1116` however the keys are
written (10.12): `[2: a, 1 + 1: b]`, a tuple, a record with its fields in
another order, a variant or a newtype. The error points to the first of
them too. Before, only two literals written as numbers, texts, characters
or booleans were compared, and the last value stayed without a word. What
is known only as the program runs is left to it, as is a key that would
panic. `W1011`, for a set, compares the same way.

## An integer constant takes the integer type expected when it fits

`const Port = 80` is an `Int`, and `let port: UInt16 = Port` compiles, as
`let port: UInt16 = 80` does. The compiler had done so since an early
change to `tondo bind`, which writes constants of C, and 8.6 did not say
it: it let no integer narrow but a literal. The maintainer kept it (decision
475), as the value is known when the program is compiled, so nothing can be
lost: one that does not fit is `E1102` with its value.

Declaring the constant's type changes nothing, `const Port: Int = 80`. The
type is taken where a literal takes it, so also in `UInt16?` and in a union
with one integer. An operand has no type expected: a constant widens there
as any other number (18.7). A binding made from a constant is a variable.

A constant of a newtype or a `Byte` keeps its type, since what they say is
that the number is not any number.

## A transaction that the server ended goes on nowhere

Decisions 468, 470 and 471. SQLite's transactions already failed after the
database ended one under its callback. In MySQL a deadlock undoes the whole
transaction and a definition commits it, and in the three a callback may
send a `COMMIT` or a `ROLLBACK` itself. The connection then committed each
later write alone, and they stayed though the callback failed. The next
statement and the transaction now fail in the three, naming the statement
that ended it, and what the statement left open in its place is rolled back.

What tells it is the database's own word and never the text of the
statement, which a comment, a string or a procedure would fool.

- SQLite says after each statement of a text whether a transaction is open,
  and the connection keeps until its next run that none was: a `BEGIN` later
  in the text would hide it. Its commit hook would not do, as SQLite calls it
  only when the transaction wrote something, and a `COMMIT; BEGIN` after reads
  went unseen.
- PostgreSQL says it after each text, and its tags say the rest: a `COMMIT`,
  so also `COMMIT AND CHAIN`, or a `ROLLBACK` with a `BEGIN` after it that
  gave no warning that a transaction was open.
- MySQL says it with each result and nothing with an error. A failure is
  asked about with a ping, before the next statement, the commit or the
  return to a savepoint, so that a callback that passes its error on pays
  nothing. The other way, a list of the errors that end one, changes with the
  server's settings, as a wait for a lock does. A ping cut short leaves an
  answer on the way, and the connection is closed. Middleware does not see
  the ping, which is no statement of the program.

A definition in a MySQL transaction is so an error, that says to run it
outside. The error of the statement itself arrives as it is: a deadlock that
is passed on is still a `Conflict`, to be tried again.

`ROLLBACK AND CHAIN` in PostgreSQL and MySQL, and `COMMIT AND CHAIN`, `BEGIN`
and `START TRANSACTION` in MySQL, begin another transaction with nothing to
tell it by, and are limits that the specification says. MySQL 8.4 tells them
with `session_track_transaction_info`, but it takes a `SET` on each
connection, after which a proxy may stop sharing its own: everyone who uses
one would pay for that mistake.

sql_tx_commits.to holds SQLite's, sql_tx_mysql.to MySQL's with a server that
answers as it does and counts the pings, and `tests/sql.rs` both servers'.

## A migration that commits by itself is recorded after it

Decision 469. `migrate` runs a file and writes its row in one transaction,
which a file with a definition in MySQL, or with a `COMMIT` of its own in any
of the three, has ended by then. Such files worked, and go on working. The
row goes in the transaction that the file leaves open, as SQLite's usual
`COMMIT; PRAGMA foreign_keys = OFF; BEGIN; ...` does, so that both stay or
neither; and in one of its own when it leaves none. A file that ends with its
own `ROLLBACK` and no error ran whole as it is written, and is recorded.

One that fails after it committed is not recorded, stops the files after it
and says that part of it stays. One that committed everything has a window:
if the process ends before the row is written, the next run applies it again.
Writing the row first would only turn that around, into a row for a file that
was never applied. Such a file is written to run twice, as with `CREATE TABLE
IF NOT EXISTS`, and the specification, the guide and `migrate`'s own
documentation say so.

sql_migrate_ends.to holds each kind of file, and `a_migration_and_its_row_are_one`
ends the process between a file and its row.

## The scheduler says when a test left tasks

Decision 472. A test's end gave the tasks it left a hundred looks, one
each millisecond, to end, and failed the test if one was still there. That
counts the machine's time and not the task's: one woken by the test's last
line, which only had to run to end, failed the test on a machine that did
not run it in time.

The end now asks what the scheduler asks to tell a deadlock, with the task
that asks and its worker left out: whether anything can still change what
the others do. While a task can run, it and those that wait for it are
waited for; once nothing can, those left stay there, and the test fails at
once, with no margin. A timer is time that the program asked for, so only
one due within 100 ms is waited for: a task that sleeps longer is one that
the test left.

A wait for the network or the system may end at any moment, and nothing in
the program says when, so while there is one, in any task of the program,
the end cannot say that the others stay. It waits until a cap, a sixth of
`--timeout` and ten seconds at most, which only bounds a hang and leaves the
test most of its time: at the timeout itself the worker is ended from
outside, and no task would be told. A task that never stops running is told
at the cap too, now with where it runs.

## The public API shows what may be left out

Decision 476, the first half of what issue 64 asks as D8. `tondo api` drew a
record with private fields again from the names and types of the public ones,
so the default of a public field went unseen, and `tondo api --diff`, which
compared those texts, called its removal compatible. Who wrote the literal
without the field no longer compiled.

The text shows now what another module may leave out: the default of a public
field, as it is written; `// private fields, each with a default`, as only
then may another module write the literal; and `{ ... }` after a trait's
method with a body, which an `impl` may omit. The second names no private
field and no value: it is a property of the type, and nothing said it.

The comparison reads tokens and not lines. It leaves out comments and how a
list is wrapped, and holds what may be left out apart from its value. A change
breaks unless all it does is let one leave out more, or give another value to
a default or a constant. Such a change is still shown, as the program of who
uses it may do something else, with `breaks` false. Some that a consumer may
survive count as breaking on purpose: a new parameter with a default changes
the type of the function where it is used as a value, and a new field or a new
method of a trait may meet a pattern or a name of theirs.

`a_change_of_the_api_breaks_who_no_longer_compiles` compiles a consumer before
and after each change, beside what the comparison says. A text that loses
something loses it from both sides, and only the compiler can tell.

It reads the text of one target and resolves no names. What needs that waits
for the versioned model of the API that the issue asks for, in
[what is pending](pending.md).

## The compiler's digests are the `sha2` crate's

The compiler names with SHA-256 its diagnostics, the archives of
dependencies, the `tondo` a comparison is made with, a test's shard, what
the store of tests keeps and the pages of a Mach-O's signature. The code
was its own, fifty lines of plain Rust, right and slow: a debug `tondo`
does not optimize its own code, and took 42 seconds of processor over
its own 465 MB, which each comparison of two compilers reads. Seven tests
that compare them spent nearly all their time so.

`crates/tondo/src/hash.rs` now calls `sha2`, which the runtime uses for
`std.hash` already, at the version the lock had: `tondo` links ten crates
more, and the lock gains none. The profile of a debug build optimizes
every dependency, so the same file takes a quarter of a second. The
maintainer chose it on 2026-12-22 (decision 474), as cryptography is used
here and not written anew.

The digests are the same bytes, and so every name and format made from
them. The old code and the crate were set against each other over every
length up to 1,100 bytes, the lengths around larger blocks and `tondo`
itself before the old code went, and a test holds known digests on both
sides of a block's edge and of a million bytes. The seven tests, one at
a time on a shared machine, went from 720 seconds to 57.

A release `tondo` goes from 91,200,576 bytes to 91,632,472: 17 thousand
of them are code, and nearly all the rest is one more copy of the
guide's text, of which it held three, as a constant is written again in
each part of the compiler that uses it. Its clean build takes as long as
it did, 1,112 seconds of processor against 1,185.

- Optimizing the compiler's own crate in a debug build, or its module
  alone, was not taken: a profile's setting is of a whole crate, and each
  change to the compiler would then take longer to build.
- Reading a file by parts into the digest, rather than whole, was left
  out for now: the time went to the digest, not to the reading.
- The key of the runtime's build in `build.rs` stays a 64-bit FNV. It
  names a directory of this machine and is not a digest of SHA-256.

## A replay does not make the dump of a crash again

A recorded run that ended in a panic or a deadlock stopped, in its replay,
at the dump: "the program calls `write` where the recording has `close`".
The run and the replay each made the dump as the program's work, and its
text holds addresses, samples of the memory and the state of the
scheduler, which are others every time. Its length was another too, and
the replayed `write` gave back the recorded one. The cases record with
`TONDO_DUMP=off`, which makes none, and a memory fault's dump was apart
from the recording already, so nothing showed it.

The recorded run makes the dump apart (decision 482), and the recording
keeps what the run says of it in the error output, as it keeps a profile:
where the dump is, why there is none, or the dump itself with
`TONDO_DUMP=stderr`. The replay says the same, leaves no dump and does not
run `TONDO_DUMP_COMMAND`. What it says is kept even with `off`, as
nothing, so a recording replays under any `TONDO_DUMP`, which
`tondo debug` takes from its own environment and not from the recorded
one.

Two things of a crash show in the run alone: what `TONDO_DUMP_COMMAND`
prints, and the runtime's line when that command cannot start, fails or
takes too long. The command runs apart from the recording, and the replay
does not run it.

- Leaving the dump out of the recording, and out of the replay with what
  is said of it, would have been smaller, and the replay would then not
  show all that the run wrote.
- Making the dump again in the replay, apart as in the run, was not taken:
  it would leave one dump for each time a debugger goes back, which runs
  the replay again, and read the values of the program in a copy, which a
  replay with threads of C cannot make.

## In a stopped world every task has a place

A reload, a dump, the debugger and a profile of the tasks stop the world and
ask where each task is. A task that a worker took off a queue and had not
run was in no queue, on no thread and in no wait, so the snapshot asked
again, a thousand times 100 µs apart, and then gave it no frame. A machine
that leaves the worker unrun for longer gets that answer, and with the
worker held there it comes every time, after 155 ms:

- A reload that changes the shape of a type looks for the frames that keep
  values it cannot convert, and refuses while there is one. It did not see
  those of the task just taken, and patched the program over them, where a
  value of one shape may reach code made for the other.
- A profile had a task with no frame, which `profile_tasks_sleeping.to` met
  five times in a month, four of them in CI.

There is nothing to wait for. A stop of the world ends once no thread is in
Tondo code, and a thread leaves it in the middle of a task only where it
stands still, calls C or waits for a call of C's own. Each of those now says
the task's place before it leaves. So in a stopped world a task at none of
them has switched out, and its place is its last switch, however late its
worker comes: it is `ready` there, or where it was spawned if it never ran.
The snapshot of a stopped world is taken once and waits for no worker.

- **What a pause says.** A thread that paused in the middle of a task, for a
  profile of its own, a dump, a stop of the debugger's or a logpoint's hold,
  did not say where, and was shown nowhere, or at its last switch with the
  registers of then: 150 profiles that three tasks took at once had 149
  tasks with no frame. It says its task and frame now, and takes them back
  once it is in Tondo code again and not before.
- **Whose call of C.** The task in a call of C was written only while a tool
  watched the program, as it cost each call: with none, a profile the
  program took of itself showed that task nowhere. The call already leaves
  the frame that made it, which lies on its task's stack: that says whose it
  is, and no call writes it.
- **The innermost place.** Inside a function that C called back a task may
  wait, stand still or call C again, and is at two places at once: the lowest
  on its stack is where it is. Before, the call of C was taken first, so a
  wait under `qsort` was shown at `qsort`, and a reload did not see the
  frames below it.
- **Through C.** A walk by frame pointers ends at, or passes, the function
  that called C where C was built without them, as most Linux systems build
  their library. The walk of a task's stack goes on there at the call its
  thread keeps, for a profile, a reload, a dump and the debugger alike, when
  another thread looks at the task. The stack a running task takes of itself,
  as in a panic's report, its own line of a profile or a fault's dump, is
  still walked by frame pointers alone, and ends or skips there (pending).
  The registers of a frame found so are not known, and a dump leaves out the
  values that were in them.
- **A task's own collection.** With one worker a task collects by itself at
  a safe point, and letting go of the garbage may wait for a task whose
  `Join` it held: the task switches out, which a pause does not allow, as its
  thread would keep saying that it stands there. The pause ends with the
  collection's stop, and the task is back in Tondo code before it lets go of
  anything. For a few hours of that day it was out of Tondo code there with
  no place said: a stop that is no collection's, as a reload's, did not wait
  for it and found it where it last switched out, and the reload went in
  under a function it must refuse.
- **What a reload still refuses.** A call from a thread of C whose stack's
  bounds the system does not tell, or whose thread was not found in time as
  another kept the list; and a task inside more nested calls of C than the
  eight a thread keeps, whose last ones are not known. The reload refuses
  each saying which, and `tondo run --watch` starts the program again as on
  any refusal, rather than leave it on the old code. The maintainer approved
  on 2026-12-23 the sentence of the toolchain's specification that says so.
- **With the world not stopped**, as when a task computes with no point to
  stop at, the thousand tries stay, and a task may still be shown as running
  with no frame: nothing then says that its worker did not run it meanwhile.

Refused: a word for a task taken and not run. The snapshot would tell it
from one ready only by a store at each switch, which every program would pay
for a moment only a tool sees.

## A thread that leaves the loop wakes another for whatever it leaves

One turn in 61, a worker puts the next task of its own in the queue that
every worker takes from, and tells nobody: it looks there next. The main
thread leaves the loop instead when it finds that the program ended. It
woke another worker then only if it sought work or came back from a wait,
so a task it had put there itself stayed, with every other worker asleep.
A program whose `main` returns lost nothing: it waits for its detached
tasks first, and that wait runs what the queue holds. After a panic that no
`recover` stops, the end only waits for the others: the cleanup of that task
never ran, and the end took its five seconds. With two workers and `main`
panicking 30 turns after it started the task, 18 of 50 runs in Debug and
21 of 50 in Release ended so.

It now wakes another while anything waits, whatever it did before: its own
task, one that yielded, those that a timer or a poll of the network made
ready as it looked, or a timer whose end it kept. That is one wake at most
as a thread leaves, and none when nothing waits. Telling another at every
61st turn would have cost each program a wake that is almost never needed.

The checker of the scheduler had told it once, under load, as a task of
cycles_through_groups.to ready for 500 looks. The model of the wakes
(testing/models/tests/wake.to) let the main thread leave only from its
wait; it leaves from its look too now, and the rule as it was fails there
from each of its starts. `TONDO_RT_STALLS_HOLD` holds a worker at that push
(`own`), and `main_leaves_no_task_it_put_in_the_queue` in
crates/tondo/tests/scheduler.rs ends a program there. How many turns `main`
takes decides whether it is caught, so it is a test with a hold and not a
case.

## A worker that was called may be late

`TONDO_CHECK_SCHEDULER=1` ended a program with `P0020` when a task was
ready, or a timer due, for 500 looks while a worker slept. It asked nothing
about that worker, so one that the scheduler had called, or whose own time
to wake had come, counted as a wake lost when the system took over half a
second to give its thread a core. A thread held 0.9 s as it comes back from
its sleep ended workers_timer_network.to so in every run, and held 0.3 s in
none; that case, which keeps each worker to one core, had ended so once in
1,000 at a load near 90, though that this is what happened then is not
proven.

The queue now counts, where each worker sleeps, those that a wake was sent
to and that are not back, and the checker reads that count and the end that
each worker waits until. A task or a timer that no worker was called for
keeps its 500 looks. While one called is not back, or one's time has passed,
it has 5,000, and the headline says so. The limit stays, as a wake that
reached nobody leaves its worker called for good; a flag of the scheduler's
left set (`SEEKING`) hid a lost wake once, and still counts for nothing
here. Raising the 500 for every task would have told a lost wake five
seconds late, after the programs that end sooner. That is still so where a
worker is called, or its time comes, at least once in every 500 looks for
other work: the 500 begin again each time, and a wake lost there is told at
5,000. A retirement owed goes by the same two limits, as the worker that is
to pay it is always called, and only a call to one of those that retire
counts for it. So does a domain marked as sought while every worker sleeps,
as the one that seeks may be the one called: held 0.9 s, it broke that rule
too. The three ask one place (`Left`), so that a rule to come does not
forget it.

Some late threads are still told as a lost wake, so a report of that kind
under a very loaded machine may be one of these:

- One that the system stops between making a task ready and calling a worker
  for it. Nobody is called yet, so what the checker sees is what a lost wake
  leaves, and the task keeps its 500 looks.
- A worker back from its sleep that the system stops before it takes the
  task, while another sleeps. It counts as called no more, and that it looks
  is only in `SEEKING`, which counts for nothing here.
- The monitor, late as said below, when the task that waits was started and
  not woken: the checker allows for it only with a task beside its worker.

The last two are pending. So is a wake that is lost in truth, which the
checker tells rightly: a task that gives way at a checkpoint goes to the
shared queue with nobody told, and waits there for all that its worker's next
task computes, though another worker sleeps, when the wake for that next task
came within 100 µs of the one before and was left out.

The monitor is a thread too. Where a worker is held by a task or in a call
of C and none sleeps, only the monitor puts another beside it or in its
place, and three rules gave it 500 looks to act. Held 0.9 s before one of its
looks, it broke each of them, and a fourth: a task woken beside a worker that
computes, with another asleep, has often only the monitor to call that one,
as the wakes for such tasks are rationed, and the report said that the
scheduler had lost a wake. The four wait 5,000 looks while the monitor is to
look, awake or past the end it parked until, and has not for 50. The 500
begin again when it is back, and the 5,000 do not, so a monitor late now and
then hides nothing for longer. A monitor that looks and does nothing, or sleeps
with nobody to call it, still has 500, as it is then the scheduler that did
not keep its word. The 50 tell the two apart: the monitor sleeps a
millisecond or more between two looks, so ten of the checker's with none of
the monitor's say nothing yet.

The report says the same of any rule broken: how many workers were called
and are not back, whether a worker at rest was to wake for the timer that
is due, and that the main thread left as the program ended, which was
missing from its list of workers.

## A tool keeps what it knows in ordered maps

The replay of a program that took one lock while it held another, and then
served HTTP, stopped in the middle: "the program calls `recv` where the
recording has `shutdown`". The Rust library asks the system once for the
keys of a thread's hash maps and adds one to them for each map made, and
Tokio takes from those same keys which branch of a `select!` goes first. The graph of
the order of locks, which a recording does not keep, made its maps in the
replay alone, and so did a crash's dump in the run alone: each moved the
calls of every server after it, though nothing had walked the map.

What the tools make on the program's thread, as the graph of locks, the
waits and wakes, the dumps, the views of the tasks, the trace, the races
and the debugger, is in ordered maps, which take no key. The rule is wider
than the order of a walk: a tool that may look in a run and not in its
replay makes no hash map with random keys there at all.

A recording keeps, as the main task ends, the keys its thread would give
to one map more. Where the tests ask for the report of leaks, a replay
that would give others says that a tool made a hash map; the cases'
replays, which keep the waits and wakes though their runs do not,
and the tests that replay with the tools and without them fail then.

The addresses of a replay are not those of its run, as the system places
the memory of each. What goes in the order of addresses, as the
collector's cells, may then go in another order in the replay.

- A fixed key for the maps of the tools was not taken: an ordered map asks
  for nothing to remember where one is made, and none of them is large.
- Refusing hash maps in the whole runtime, with a lint, was not taken:
  those the program's own work makes are the same in both.

## The code after a `recover` is reached from anywhere in its block

The analysis of what has moved took the block of a `recover` as any other: the
state after it was the state at its end. A block that never ends, as
`recover { panic("x") }`, left none, and the rest of the function was taken as
code no way reaches: no use of a moved value was refused there, and no move
was told to the lowering, so a channel closed later in a debug build than in a
release one. A value that the block had moved before it panicked could be used
after it: safe code that sent on such a `Sender` ended in a fault. So did one
that a block moved back only past the place where it panicked.

What the block gave away, anywhere in it, may be gone in the code after it,
and what was gone before it may still be, as the block stops where a panic
finds it. A `within` that catches its deadline is the same. It is `E1401`, as
on any other way that joins, and the rule of 8.10 that asks for it is the one
already written: a binding is there on every way that reaches its use.

## A count goes only where nothing between it and its release could need it

A release build dropped the count of what is copied out of an array or a
parameter and only read (`borrowed`, since 2026-11-14), on the grounds that
its array stays. To know that it stays is to know every name the array has
and everything that may let go of it, and the pass missed five ways: a copy
under another name that was changed or sent; a function that takes its
argument; a context's value, which goes with the block that gave it; a `var`
parameter, which is the caller's place; and a count taken under one name of a
value and let go under another, as `some(given) ?? other` leaves. Each read
freed memory or let go of a value twice, in ordinary programs, and one printed
a text of another array in place of a name.

That pass is gone. `pairs` drops a retain with its releases only where what
runs between them, on every way, is on a short list: copies between locals,
reads, arithmetic that counts nothing, and jumps. Nothing on it lets go of a
value, writes one that others see, waits or calls, so whoever held the value
at the retain holds it at the release, and the pass asks neither who that is
nor under which name. What is not on the list keeps the count, a new
operation of the MIR too.

It gives the chains the first pass was written for all that it gave: `iter()`,
`filter` and `sumBy` over records stay at 150.2 thousand instructions for ten
thousand of them, where they take 335.1 with no pass at all, and the chain
over numbers at 160.3 thousand, where they take 170.4.

- Mending the first pass was tried: it was made to ask which statements only
  read what holds the element, under each of its names, and the fifth way was
  found in the mended one.
- A check of the MIR, in a debug `tondo`, that what holds a copy with no count
  outlives it was written beside that mend, and is not kept: it refused right
  code, whose count is taken under one name and let go under another.

## The heap on x86-64 takes addresses of 48 bits (2026-12-23)

A program that loaded a library Tondo built ended now and then with `memory
allocation of 51 bytes failed`, only in the Nightly's job that runs x86-64
under qemu on an arm64 host. mimalloc finds the page of a block in a map
that covers the addresses a program may have: 47 bits on x86-64, where the
kernel gives none higher unless asked. qemu gives the program the host's
own, and an arm64 kernel's have 48. A page above the map is refused, which
the program sees as no memory.

It showed in libraries alone. A program's first block goes at an address
mimalloc suggests, a low one. A thread that calls a library which another
thread loaded has no heap in the library's own mimalloc yet, which then
suggests none, and the system chooses. A block aligned by luck is used as it
is, and any other is asked for again at a fixed low address, which the first
copy of the library still holds when a second one is loaded.

On Linux the map covers 48 bits on x86-64 as on arm64 (`bits.h` and
`page-map.c`, marked `Tondo:`). It is 2 MiB more of addresses reserved in
each copy, of which only what is used takes memory. Neither kernel gives
more than those bits unasked, also with five levels of pages on x86-64 or 52
bits on arm64, and mimalloc suggests none above 32 TiB. macOS keeps 47: it
puts memory far below, for a program of x86-64 under Rosetta too, where 40
GiB asked for in turn ended below 48 GiB. To have mimalloc always suggest a
low address was the other way: one that is taken would still leave the
choice to the system.

A trial on an arm64 host, with x86-64 under qemu (run 51394393292 of CI),
loaded the library 15 times in each of four ways. Opened on another thread
than the one that calls it, no program of the 15 with the old map ended in
its time, and all 15 with the new one did, each with a block past 47 bits.
Opened on the same thread, all 15 ended with either.
`the_heap_takes_memory_past_47_bits` asks the allocator for its map, as no
x86-64 processor's kernel gives such an address by itself.

## A server's stop waits for the handlers of its WebSockets

`Server.stop` promises to come back when every open connection closed. The
runtime counted a connection until its upgrade and handed the socket off,
and the handler ran on, counted by nobody: `stop` returned with it still at
work, and one that outlived the grace was never told to end.

An upgrade is now counted from its request until its handler returns and its
socket is closed, in the same count as the open connections, so the wait and
the grace are the ones there were. Once the grace passes, the task of each
handler that still talks is cancelled, as the handler of a request is: its
wait ends and its `defer`s run.

- The count goes with the socket and not with the task that answered the
  request, which ends at the upgrade.
- An idle WebSocket holds `stop` for its whole grace, as a stream that never
  ends does, since nothing tells its client that the server goes. To send it
  a Close as the drain starts is a change of what a client sees, and is not
  made here.

`http_stop_websocket.to` stops a server with a handler that ends within the
grace, and with one that does not.
