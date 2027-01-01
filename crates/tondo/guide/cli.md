# The command line

`tondo` is one binary: compiler, runner, test runner, formatter, language
server, MCP server, debugger and profiler. `tondo help` lists the
commands by what they are for, `tondo help <group>` what each command of a
group does, as `tondo help performance`, and `tondo help <command>` or
`tondo <command> --help` gives a command's usage; `tondo help --all` every
usage. A path is a `.to` file or a project, a directory with `tondo.toml` or
`src/main.to`; without one, the current directory.

## Start

```text
tondo new shop                    a project: tondo.toml, src/main.to and a test
tondo init [<dir>] [--name <n>]   make a project of a directory that exists
tondo setup                       ready Claude Code, Codex and VS Code-like editors
tondo version                     this tondo's version, target and backend
tondo completions zsh             what bash, zsh or fish completes of tondo
```

## Write and check

```text
tondo check [<path>]              diagnostics only, each with its code and repair;
                                  of a project, of its tests too once its code is right
tondo fix [<path>]                apply the compiler's safe repairs until none is left
tondo fmt app.to src              format app.to and the .to files directly in src
tondo fmt --recursive src         include subdirectories (-r)
tondo fmt -c -r .                 check the tree without writing it (--check --recursive)
tondo fmt --compact <file|dir>    print the same code in about 15% fewer tokens
tondo explain E1102               what an error, warning or panic code means
tondo model apply                 write and run the test of a state machine, with no model to write
tondo expand [<path>]             what each `derive` wrote
tondo api std.http                a module's declarations, docs and examples
tondo api std.http.Client         one type, its methods and example: also String
tondo api --search base64         declarations by name and docs, std's included
tondo api --list                  every module: std, the project's, dependencies', internal aside
tondo guide [<topic>]             this guide; --list names the topics
tondo graph [<path>]              modules, files and imports; --dot or --mermaid
```

`tondo fmt` takes files and directories in argument order. Within each
directory it takes regular `.to` files in path order, including tests and
files for other targets. It skips dot names, symbolic links, `target/` and
`vendor/`. An empty directory succeeds. `--check` fails if any file needs
formatting. `--compact` also accepts `-r` and leaves the files untouched.

When `tondo fmt` sorts imports, the file's opening comment stays at the
top even without a blank line. A `// tondo: allow` directive and the
comments between it and its import move with that import, even across
blank lines. A comment inside an
expression or declaration header that no list or block takes goes above
the smallest unit that contains it.

Every diagnostic says what to write. `tondo check --json` gives them as
data, with spans and, for many, `fixes` as edits; `safe` ones are what
`tondo fix` applies.

## Run and build

```text
tondo run app.to -- --port 8080   compile, cache and run, with the program's arguments
tondo app.to a b                  the same for a script; `#!/usr/bin/env tondo` works
tondo run --watch                 run again, or reload in place, as the files change
tondo run --live                  a live build: `tondo reload <pid|name>` changes its code
tondo build --output app          a native executable; --static, --strip, --debug
tondo build --target aarch64-linux
tondo build --library             a C library, lib<name>.so and .a, with its header
tondo target pack                 this machine's target, for a tondo elsewhere
tondo bind lib.h --library z      extern declarations for a C header
```

`run` keeps its build in the cache by the files it reads, so a second run of
the same code starts at once; `tondo clean` empties the cache, and
`tondo clean --list` says what it holds. Nothing goes from its directory but
what has a name that the cache gives, and `clean` says what it left. The builds
it keeps hold 10 GB at most, the least recently used going first, and
`TONDO_CACHE_LIMIT=40G` gives them more.

## Test

```text
tondo test                        every test of the project
tondo test --filter parse         tests whose ids contain `parse`; --glob, --exact <id>
tondo api --diff v1.2              what the public API lost, changed or gained since a commit
tondo check --unreached            the code neither main nor a test reaches
tondo check --docs                 what is public and has no /// (W1010)
tondo check --performance          what a loop costs that the compiler cannot take away:
                                   a copy (W1009), contains on what it pushes to (W1023),
                                   removeAt(0) (W1024), a pattern compiled each time (W1025)
tondo optimizations                what a release build inlines, makes without the heap
                                   and checks, place by place; --kind heap, --function
tondo optimizations --against main what it makes differently from a git revision
tondo optimizations --tests        the same of the tests and benchmarks; asm --tests too
tondo size                         what the executable weighs: its parts, the functions
                                   that weigh most; --against main what changed
tondo build --timings              where the build's time went: phases, files and
                                   functions; check, run and test take it too
tondo asm sum                      the machine code of a function, under its lines, with
                                   what a turn of each loop runs; --clif its IR,
                                   --against main what changed
tondo asm --all --compiler <tondo> the functions another tondo makes other code of;
                                   --rules, in a tondo built with them, Cranelift's rules
tondo asm --runtime tondo_rt_array_push   a function of the runtime; --compiler HEAD, its diff
tondo asm --runtime --thread-locals   the addresses of thread-locals the runtime uses
                                   after a call that may move its task to another
                                   thread; fails on one not allowed, or on an
                                   allowance that matches none
tondo compiler HEAD~1              the tondo of a revision of tondo's repository, built once;
                                   --compiler takes a revision as it takes a tondo, says
                                   both by their sha256 first, and refuses a tondo
                                   against itself: --same compares them anyway
tondo test --bench --compiler HEAD~1   the benchmarks, against what that tondo measures
tondo test --bench --series main..HEAD   each commit of a change to tondo against the
                                   one before, then the head against the base
tondo test --affected main         the tests that reach what changed since a commit
tondo run --watch --tests          reloads on each change, and runs the tests it reaches
tondo eval app "total(order())"    what an expression gives in a running live build
tondo eval app "queue()" --every 1 and again each second, compiled once; --count ends it
tondo values app app.to            what each line left, with nothing stopped
tondo test --bisect v1.2 --filter parse   the first commit where a test fails; with --bench
                                  --max-regression 5, where a benchmark regressed
tondo test --watch                again, the tests a change affects, as files change
tondo test --coverage             with the lines, functions and branches that ran
tondo test --bench                the benchmarks (testing.bench), --against main
tondo test --fuzz --fuzz-time 30  search for inputs that fail a testing.fuzz test
tondo test --update-snapshots     record snapshots instead of checking them
tondo test --report junit=out.xml one or more reports: json, junit, lcov, markdown, html
tondo doc-test README.md          check the Tondo examples of a document
```

A warning you accept stays out of the list with a comment on its line or above
it, which says why:

```tondo
// tondo: allow W1004: the name C gives this type
pub alias CUShort = UInt16
```

Without a reason it is an error, and when its line stops giving the warning
`W1019` says to remove it. `tondo check --json` lists what it silenced in
`silenced`.

`tondo guide testing` says how to write tests, suites, snapshots, benchmarks
and fuzz tests.

The check of `tondo asm --runtime --thread-locals` does not follow an address
kept in heap memory (storing it is already a use), in floating-point or vector
registers, or in a slot of the frame whose address is taken. A call through a
pointer counts as one that may switch only through the runtime's `compiled` and
`indirect`, which its calls into the program's code and its own that may wait
go through (decision 397); a function that may switch whose address is taken is
refused unless a list names what keeps it safe. The drop of a boxed trait
object, which its vtable gives and which may run the program's code by the
value, is counted, not followed.

## Dependencies

```text
tondo add json --git https://example.com/json.git --tag v1.2.0
tondo add util --path ../util     also --url <archive> --sha256 <hash>, --dev;
                                  what an address may be: `tondo guide projects`
tondo remove util
tondo update                      fetch again and rewrite tondo.lock
tondo clean --all                 the fetched dependencies too
tondo clean --list                what each part of the cache holds, emptying nothing
```

## Observe a running program

A program started with `TONDO_DIAGNOSTICS=1`, or a debug build, can be
observed by its process ID or name. A separately started program and its
tools take the same independent 256-bit `observe` and `control` capabilities
through an inherited descriptor named by `TONDO_DIAGNOSTICS_FD`; `ps` and
`counters` need only `observe`, while the other tools need `control`. `tondo`
gives programs it starts random capabilities automatically:

```text
tondo ps                          the programs there are, and those that do not answer
tondo counters api --interval 1   the runtime's counters and the program's own
tondo trace api --duration 5      what its tasks do, for Perfetto, and a profile
tondo profile api --cpu           where it spends its time; --memory, --tasks,
                                  --instructions (Linux), which load does not move
tondo profile -- ./app arg        a program it starts, until it ends
tondo profile show cpu.pb.gz      the functions and lines that take the most; --lines,
                                  each with what a release build made of it; --html;
                                  --asm, the hottest function's instructions with their share
tondo dump api                    its tasks, where each is, counters and live memory
tondo blocked api                 who waits for whom now
tondo logpoint api app.to:12 "order {order.id}"   what a line holds as it goes by
tondo logpoint api app.to:12 --if "total > 100" --dump d.json   the whole program, that time
tondo logpoint api app.to:12 --stop 60   a breakpoint of that task alone, in a Release build
tondo logpoint api app.to:12 --request /orders   only in the tasks of that request
tondo dump read api.dump why      what went wrong, as far as it can tell
tondo dump read api.dump stacks   the tasks by the stack they share
tondo dump read api.dump requests the HTTP and gRPC requests, each with its timeline
tondo requests api                what each request did, through every task it started
tondo dump read api.dump events   what it did last, with TONDO_DUMP on
tondo dump read api.dump find id  where a text is, in values, stacks and contexts
tondo dump read api.dump tasks    read a dump, as a crash leaves in ~/.cache/tondo/dumps
tondo dump read api.dump locals   the bindings of a frame; `print user.name` a part
tondo source lib/x.to --from a.dump  a file as the build had it, from its repository
tondo dump diff a.dump b.dump     what changed between two dumps of a program
tondo dump group dumps/           the dumps by the failure they are, the most frequent first
tondo dump group dumps/ --since v1.2   the failures new after a commit
tondo dump issue dumps/ 8517      a failure as an issue, in Markdown
tondo dump serve dumps/           the failures as a page here, up to date as dumps come
tondo dump report a.dump          all of it as one page of HTML; --output a file
tondo dump redact a.dump b.dump   a dump to share, without what the program held
tondo dump core core.123          a core of the system as a dump; --executable, --output
tondo dump core 4211              the core coredumpctl has of that process
tondo dump test a.dump            a test that fails as the dump did, with its values;
                                  --bench, a benchmark of the call with them
tondo dump test run.rec --bench --function parse
                                  the benchmark of the call of parse that ran the most
                                  lines in a recording; --at <probe>, the one there
tondo dump trend dumps/           what keeps growing over dumps: a leak, by its line
```

## Debug

```text
tondo debug app.to -- arg         break, step, locals, print, stack, tasks
tondo debug --test <id>           one test, as `tondo test --list` names it
tondo debug --live app.to         and `reload` the code where it stopped
tondo debug api                   a running Release build: breakpoints stop one task
tondo debug --via "ssh host" app  a program on another machine, where `tondo relay app` joins it;
                                  ps, counters, trace, profile, dump and reload take --via too
tondo dap                         the same for an editor, with the Debug Adapter Protocol
```

## Editors and agents

```text
tondo lsp                         the language server an editor starts
tondo mcp                         the MCP server an agent starts: see `tondo guide mcp`
```

## Output for tools

`--json` makes a command write one JSON object with `format`, as
`tondo-check-0.1/1`, `ok` and its result; `tondo test --test-format events`
gives a line per result as it runs. `--diagnostic-format json` gives the
diagnostics of `run`, `build` and `test` as JSON on standard error, and a
program run with `TONDO_PANIC_FORMAT=json` writes its failure as data. A
command exits with 0 when it did what was asked, 1 when its result is a
failure (diagnostics, a failing test), 2 for a usage error and 3 when
something stopped it.
