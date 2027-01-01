# The MCP server

`tondo mcp` gives an agent the whole toolchain as tools of the Model Context
Protocol, over standard input and output. `tondo setup` registers it with
Claude Code and Codex for every project; any other client runs it so:

```text
{ "mcpServers": { "tondo": { "command": "tondo", "args": ["mcp"] } } }
```

Paths are relative to the server's directory, lines and columns count from
1, columns in characters, and each result comes as text for the model and
as data (`structuredContent`), the JSON of the matching command. A program
that panics or fails in `main` gives `panic`: its code, message, data,
source and stack, as data.

## Writing code

1. `guide`, the overview, then the topics it names; `pitfalls` before
   writing much.
2. `api` before calling what you have not used: `search` finds what does
   a job, then `api` with a declaration (`std.http.Client`, `String`,
   `Option`) gives a type, its methods and an example that compiles, which
   every type of the standard library has; with a `module` (`std.http`,
   `prelude`, a module of the project), all it declares; `list` names the
   modules. `hover` and `complete` work at a place of a file.
3. Write, then `check`: each diagnostic has an id and says what to write.
   `fix` applies the safe repairs until none is left, or those chosen by id.
4. Give `format` a list of files or directories in `files`. With `check`
   it reports what would change. Give `compact` a file or directory in
   `file` to see the code in fewer tokens. Both take `recursive` to include
   subdirectories.
5. `run` or `test`; `explain` says what a code of an error or a panic means.

Tools: `check`, `fix`, `format`, `compact`, `expand`, `api`, `guide`,
`graph` (modules, files and imports), `optimizations` (what a release build
inlines, makes without the heap and checks, place by place; `function` and
`kind` keep a part of it, and `tests` reads the tests and benchmarks), `asm` (the
machine code of a function, under its lines, and with `clif` Cranelift's
IR; `all` every function, `compiler` what another tondo makes
differently, and `same` when the two are one executable), `size` (what an executable weighs, by part and by function, and
with `against` what changed), `explain`, and
`model`, which checks a
state machine of the program, a function `fn(state: S, event: E): S`, with
no model to write (`tondo guide models`).

## Navigating

`definition`, `references`, `implementations`, `calls` (incoming, or with
`direction: outgoing`), `hover`, `complete` and `symbols` (a file's, or
with `query` the project's) take a `file`, `line` and `column`; `rename`
also a `new_name`, and rewrites the files.

## Projects

`new_project` makes one (`init` for a directory that exists),
`add_dependency` adds one from a `path`, a `git` repository with `tag`,
`branch` or `rev`, or a `url` with its `sha256`, `remove_dependency` takes
one out, and `update` fetches them again.

## Building, running and testing

- `build`: an executable, or with `library` a library for C; `static`,
  `debug`, `target`, `link`; `timings`, here and in `check`, `run` and
  `test`, where the build's time went.
- `run`: builds and runs with `args` and `stdin`, and ends a program that
  runs past `timeout`, 60 seconds by default.
- `test`: `filter`, `glob` or `exact` choose tests and `list` lists them;
  `schedules: "all"` runs each test in every order of its tasks that differs;
  `models` only the tests that check a model; `coverage`; `update_snapshots`; `bench` with `baseline`, `save_baseline`
  or `against` a git revision, and `max_regression`, judged by time or with
  `regression_by: "instructions"`; `layouts`, how many orders of the code
  to measure in; `fuzz` with a number
  of seconds; `flags` takes any other option of `tondo test`.
- `doc_test` checks a Markdown document's examples, `bind` writes extern
  declarations for C headers, and `target_pack` this machine's target.
- `clean` empties the cache of builds, `setup` sets up agents and editors
  again, `version` says which `tondo` this is, and `dump_plugin` writes the
  command for lldb or gdb. `profile_show` reads a profile already written,
  and with `asm` gives the instructions of its hottest function, each with
  its share.

## Programs that keep running

`run_start` starts one, a server or anything interactive, and gives a
session; `watch` reloads it as its files change. `run_output` gives what it
printed since the last time, in whole lines, `run_input` writes to its input (`close` ends
it), `run_stop` ends it, `eval` says what an expression gives in it, on the code as it
is now, `values` what each line of a file left, and `reload` changes its code while it runs,
keeping its state: a session's, or a `tondo run --live` program's by
process ID or name. A change it cannot make in place says to start again. In a session a
panic does not end the program: `run_output` shows it, the task waits, and the next `reload`
starts that function again.

## Debugging

`debug_start` debugs a `.to` file or project (built with `--debug`), a
debug executable or a running debug build, also one on another machine or
in a container with `via` (`ssh host`, `docker exec -i box`, where `tondo`
is installed too), or one test of a project with `test`, its id as `test`
lists it, and gives a session; with
`live`, `reload` changes its code where it stopped. `debug` sends it one
command and gives the answers, the events and what the program printed:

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

`locals` lists what the stopped line can use: its bindings, what a closure
captured, and those of the functions it is written in that are on the
stack, as a test's suites, each with where it is from; `context` the
program's contexts and the `with` that set each field. Conditions, `print`,
`watch` and the `{}` of a message take expressions: bindings and their
parts, literals, arithmetic, comparisons, `and`, `or`, `not`, and
`length()`, `isEmpty()`, `isSome()`, `isNone()`, `isOk()`, `isErr()`,
`contains()`, `startsWith()` and `endsWith()`; they read values and never
run the program's code. In a live build, a breakpoint's condition is
compiled instead, and may call the program's functions:
`break src/main.to:12 if isLate(order)`. A condition that fails, as one that
panics, does not hold, and the debugger says so the first time. One may wait,
and the other tasks go on. A cancel or a deadline ends that wait and the
condition fails, and the program stops where it would have without it. One that
waits for good ends when its breakpoint is taken out, or the debugger leaves,
and its task goes on; one that computes for good does not. In a
recorded run and in its replay, one that waits, prints, uses the network, or a
file or a database that is open, or starts or signals a task or a process, fails: use a
logpoint to print there.
`watch` stops on the line after the one that
changed the value, in its frame or a call it makes; `catch error` stops
where an error starts, a `fail` or a `?` on what the standard library
failed with. `children` gives a page of a large value's parts from
`start`. Steps go over the standard library's code unless `steps all`,
and one that leaves a function says what it `returned`. `tasks` lists the
tasks that wait too, whose frames `task 2` and `stack 2` show, and `blocked`
says who waits for whom. One that a busy machine has not run is `on its way to
a stop`: ask again. One that is `not begun: it waits for a worker` starts once
the program goes on: asking again does not change it.
`record` keeps each line the tasks run with its bindings, which `back`,
`forward` and `reverse` go through while the program is stopped.
Of a value longer than 4 KiB it keeps the start: `why` and `timeline` give the
lines that changed it, and what they say is not known of its parts or its
length, a replay knows.
`snapshot` gives a stop at once: why, every frame with its bindings
(`changed` where a value changed), where the task was spawned, the other
tasks and the last lines run; `until 30` runs to a line, and
`back until total > 10` finds where a value went wrong in the history.
`run` with `record` keeps a run in a directory, and `debug_start`
with `replay` debugs it again, the same each time: a failure that happened
once, with its time, input and files. There `back`, `reverse` and
`why total` go back to the program as it was: `why` finds the line that gave
a value its value, in whichever function or task changed it, and its `causes` say where each binding that line reads
got its own, to ask `why` of next. `timeline total` lists each value it took
and the line that gave it, `ran app.to:12 total` each time that line ran,
and in a replay `seek <probe>` goes to any of them. In a replay, `origins
total` follows `why` back over the run, each cause with its own, to what
the program read: the autopsy of a failure. `first total > 100` and
`last total > 100` go to the line after which it held, over the run, and
`diff 120` says what changed since probe 120, task by task.
A value longer than 4 KiB shows its start, with a `hash` of the whole beside it:
two with one start and another `hash` are not the same value. Where `diff` and
`debug_compare` find such a pair, the binding has `"past": true`. A value too
deep to be written whole ends in `<more>` and its `hash` is null: where what is
shown of it is the same, the binding has `"unknown": true`.
With `last`, as `5m`, `run` keeps only the end of what `record` records, held
for an hour on this machine when the run fails.
`debug_compare` takes two recordings of the same build, as one that passed
and one that failed, and says where they part and why.
`debug_stop` ends the session and its program.

## Observing and profiling

`ps` lists the programs started with `TONDO_DIAGNOSTICS=1` and the debug
builds; `counters`, `trace`, `dump` and `dump_read` look into one by
`program`, its process ID or name, and with `via`, as `ssh host`, they and
`ps` and `reload` reach one on another machine or in a container.
`dump_read` with the view `why` says what went wrong, as far as the dump can
tell, `locals` or `print` what a frame held, of any build, and `find` where a
text is; `dump_core` makes a dump of a core of the system; `dump_test` makes a test of a failure in a dump, or with `bench` a benchmark of the call with its values, also of a recording's call of a `function`, and `test_bisect` finds the commit that broke it, or with `bench` and `max_regression` the one that made a benchmark slower; `dump_serve` writes the failures of a directory as a page, `dump_issue` one as an issue, `dump_report` a page and `dump_redact` a dump to share; `blocked` says what a running program waits for, and `requests` what each of its requests did, task by task; `dump_diff` says what changed between two dumps, and `dump_trend` what
keeps growing over a directory of them, and `dump_group` which failures they
are. `logpoint` shows what a line of a running program holds as it goes by, without
stopping it, at a `place` as `src/main.to:12`, with `text` to say there, `if` for the
times that count and `stop` to hold that task alone; `debug_start` on a running Release build sets real breakpoints, which stop one task. `source` looks for a file of a build
here or in the verified cache. For a trusted build, start the server with
`tondo mcp --fetch-sources` and set `fetch_sources` to `true` on the call to
`source`. Git can then use local credentials with the repository the build
names. Without either permission, the tool cannot fetch from Git. `profile` profiles a `path` it runs, a
running `program`, a `test` or the benchmarks (`bench`), as `cpu`,
`instructions` (Linux, which a busy machine does not move), `memory` or `tasks`, and gives the functions and the program's lines that
take the most, each with its code and, under it, what a release build made of it, as
`optimizations` says it.

## Resources

`tondo://guide/<topic>` is a topic of the guide, `tondo://skill` the
overview as an agent skill, and `tondo://api/<module>` a standard module's
declarations. `tondo://guide/runbooks` lists what to do when something goes
wrong; a result that leads somewhere names the next tool in `next`.

The prompt `runbook` gives a person the runbooks: in Claude Code,
`/mcp__tondo__runbook crash target/core.dump` asks the agent to follow
`runbook-crash` from that dump. Its `topic` is a runbook's name after
`runbook-`, and without one the agent chooses from the list.

The runbooks go through the tools on a program, step by step, and every step
runs in the tests of the toolchain: a crash, a dump made a test, a hang, a
test that fails sometimes, a failure that came once (`record` and `replay`),
the commit that broke something (`test_bisect`), a test that fails only in
CI, a value that is wrong, a slow request, slow code, code that allocates,
memory that grows, a program that runs (`counters`, `logpoint`), failures of
many machines, fuzzing, every kind of test, a change to a running program, a
change across a project (`rename`, `refactor`), a program of the terminal, and
porting code from Go, C#, Rust, Python, TypeScript, Java, C++, Swift or
Kotlin (`runbook-port`).

`api_diff` says what a project's public API lost, changed or gained since a commit,
on every target it runs on, and which of it breaks who uses it; of a module under
`internal`, only the types that a public signature gives out. `api` leaves out those
modules of a dependency. `unreached` says what code neither `main` nor a test reaches.

`refactor` changes a signature, moves a declaration, groups parameters, extracts a
trait, makes a function a method or the reverse, inlines an alias or a call, or deletes
what nothing uses, refused if the program would not check.
