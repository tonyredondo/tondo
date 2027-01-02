# Editors and agents

The same `tondo` that compiles is the language server, the debug adapter
and the MCP server. An editor or a coding agent talks to that one binary,
so what it shows is what the compiler knows, at the version that is
installed, with nothing else to install or keep in step.

- [Setting it up](#setting-it-up)
- [The language server](#the-language-server)
- [VS Code and its family](#vs-code-and-its-family)
- [Other editors](#other-editors)
- [Coding agents](#coding-agents)
- [The MCP server](#the-mcp-server)
- [Runbooks](#runbooks)
- [Every command as data](#every-command-as-data)
- [The shell](#the-shell)

## Setting it up

```sh
tondo setup
```

`tondo setup` checks that `tondo` compiles and runs a program and that its
MCP server answers. Then it writes the Tondo skill for Claude Code and for
the agents of the Agent Skills standard, registers `tondo mcp` with Claude
Code and Codex, for those that are installed, and installs the extension in
VS Code, VS Code Insiders, Cursor, VSCodium and Windsurf, for those it
finds. Each line it prints says what was done, and when it stops, its last
line says what is missing and how to get it. Running it again updates
everything, and `tondo setup --json` says what is set up, as data.

## The language server

`tondo lsp` speaks the Language Server Protocol over standard input and
output.

| | |
| --- | --- |
| Diagnostics | as you type, for the whole workspace, each with its quick fixes and a link to what its code means |
| Completion | which writes the import of a module it names; in an `import`, the modules there are |
| Navigation | definition, type definition, implementations, references, call and type hierarchies, symbols |
| Reading | hover with documentation, signature help, inlay hints of types and parameters, semantic highlighting |
| Rename | of a name everywhere, and of files and folders with their imports |
| Refactors | change a signature, move a declaration to another module, inline a call, extract a trait, group parameters into a type, make a function a method and back |
| Formatting | of a file or a selection, with the imports a file lacks added and those it does not use removed |
| Tests | each test and suite with a lens to run or debug it, and how many tests reach each function |
| Files of one system or architecture | `name_linux.to`, `name_macos.to` and `name_arm64.to` are all checked, wherever the editor runs |

The refactors are checked by compiling: one that would leave the program
with an error is not offered as done.

## VS Code and its family

The extension, in [`editors/vscode`](../../editors/vscode), adds the rest
of the toolchain to the editor:

- **Run and debug** with F5 over `fn main`, a script or a test, through
  `tondo dap`: breakpoints with conditions, hit counts and log messages,
  the variables of every frame and task, a stop where a panic happens, and
  an array of records shown as a table.
- **Backwards.** In a replay, *Why Does It Have This Value?* on a variable
  goes to the line that gave it, *Where Does It Come From?* follows the
  chain back to what the program read, and a bar shows every value a
  binding took over the run.
- **Tests** in the Testing view, with coverage in the margin, *Test in
  Every Order* for a test that starts tasks, which offers to debug the
  order that failed, benchmarks against a baseline, and fuzz tests.
- **Live builds.** A program takes in what is saved and keeps running, and
  beside each line the editor shows the values it last produced.
- **A running program.** *Add a Logpoint to a Running Program*, *Show What
  a Running Program Waits For*, and profiles shown beside the code, each
  hot line with its share. A profile saved before, as *Profile Test*
  saves them in `target/profiles/`, opens from the Explorer as its flame
  graph and table of functions; where another editor takes the file,
  *Open With… → Tondo Profile*.
- **Dumps and recordings** open as debugging sessions. *Write a Test From
  a Dump* writes the test that fails as the dump did, and *Find the Commit
  That Broke a Test* bisects with it.
- **Projects.** *Tondo: New Project* makes one, and *Tondo: Get Started*
  walks through installing, running, debugging and testing.

In a folder you have not trusted, which VS Code opens in Restricted Mode,
the extension runs nothing: files keep their colours, snippets and icons,
and a shield in the status bar opens the page that trusts the folder. Then
the rest starts, in the same window. `tondo` waits for that because it runs
what a project holds, its generators and its tests among it.

It finds `tondo` on `PATH`, in `~/.cargo/bin` or in `~/.local/bin`, and the
setting `tondo.path` names another, by its absolute path. That setting and
`tondo.via` are read from your own settings and never from a folder's. For
one project's own `tondo`, make a VS Code profile with its `tondo.path` and
open the folder with it. An editor of the family that `tondo
setup` did not find takes the extension with `<editor> --install-extension
<file>`.

## Other editors

Any editor with an LSP client can use `tondo lsp` for `*.to` files. In
Helix, `languages.toml`:

```toml
[[language]]
name = "tondo"
scope = "source.tondo"
file-types = ["to"]
roots = ["tondo.toml"]
language-servers = ["tondo"]

[language-server.tondo]
command = "tondo"
args = ["lsp"]
```

In Neovim:

```lua
vim.filetype.add({ extension = { to = 'tondo' } })
vim.lsp.config('tondo', { cmd = { 'tondo', 'lsp' }, filetypes = { 'tondo' }, root_markers = { 'tondo.toml' } })
vim.lsp.enable('tondo')
```

`tondo dap` is the debugger for any editor that speaks the Debug Adapter
Protocol. It does not leave the editor without an answer: a request the
program has not answered in 10 seconds fails with `the program has not
answered for 10 seconds; the session goes on, and ends when the program
does`, and attaching to one that stays silent says `the program does not
answer the debugger`. Starting a program may take up to a minute on a busy
machine; the editor can leave meanwhile, and the program then ends with it.

A dump frame shows only a name if the build did not list the local file.
The debugger opens local files and verified cached copies by default.
For a trusted build, start the adapter with `tondo dap --fetch-sources` or
enable `tondo.fetchSources` in your user settings. Git may use your credentials
with repositories the build names. To fetch just one file, run
`tondo source src/main.to --from app.dump --fetch-sources` instead. Turn
the setting off before opening an unfamiliar build. A cached or downloaded
file must match the build's hash, even at the recorded commit. If the build
names no repository for a local file, `tondo source` can still show the
local copy and tell you whether it changed.

## Coding agents

Tondo was designed with models among its authors, and that shows in the
language before it shows in the tools: few ways to say a thing, signatures
that carry the whole contract, one layout, and errors that say what to
write. The tools then make each step of an agent's work a call that
returns data.

| An agent needs | Tondo gives |
| --- | --- |
| To learn a language it was not trained on | `tondo guide`, a topic at a time, with examples that compile; `tondo guide pitfalls`, the mistakes that habits from other languages cause |
| To know an API without reading its source | `tondo api <module>`, declarations and documentation without bodies; `tondo api --search` |
| To know whether what it wrote is right | `tondo check --json`: a code, a range and a message that says what to write |
| To repair it | `tondo fix`, and the `fixes` of each diagnostic as edits |
| To spend fewer tokens | `tondo fmt --compact`, the same code in about 15% fewer tokens; `tondo api`, a module without its bodies |
| To run a program safely | the `run` tool, with input, a timeout, and a panic as data |
| To find a bug | the debugger as tool calls; a recorded run to ask `why` of |
| To prove a change | `tondo test --affected`, `--schedules all`, `--bench --against` |

`tondo guide --skill` writes the skill that `tondo setup` installs: the
rules of the language and the commands, on a page a model reads at the
start of a session.

## The MCP server

`tondo mcp` serves the toolchain over the Model Context Protocol, on
standard input and output. `tondo setup` registers it; any other client
runs it so:

```json
{ "mcpServers": { "tondo": { "command": "tondo", "args": ["mcp"] } } }
```

By default, the `source` tool can read local files and verified cached
copies. For a session with trusted builds, start `tondo mcp --fetch-sources`
and set `fetch_sources` to `true` on the individual call. Git may then use
your credentials with the repository named by the build. Restart without
the flag to withdraw permission. The registration above grants none.

Each tool's result comes as text for the model and as data, the JSON of
the matching command. Paths are relative to the server's directory, and
lines and columns count from 1.

| | Tools |
| --- | --- |
| Writing | `guide`, `api`, `api_diff`, `check`, `unreached`, `fix`, `refactor`, `format`, `compact`, `expand`, `explain`, `graph` |
| Navigating | `definition`, `references`, `implementations`, `calls`, `hover`, `complete`, `symbols`, `rename` |
| Projects | `new_project`, `add_dependency`, `remove_dependency`, `update`, `clean`, `bind`, `target_pack`, `setup`, `version` |
| Building and running | `build`, `run`, `test`, `test_bisect`, `doc_test`, `model` |
| Programs that keep running | `run_start`, `run_output`, `run_input`, `run_stop`, `reload`, `eval`, `values` |
| Debugging | `debug_start`, `debug`, `debug_stop`, `debug_compare`, `source` |
| A running program | `ps`, `counters`, `requests`, `blocked`, `logpoint`, `trace`, `profile`, `dump` |
| Failures | `dump_read`, `dump_test`, `dump_diff`, `dump_group`, `dump_trend`, `dump_issue`, `dump_report`, `dump_redact`, `dump_core` |
| Performance | `optimizations`, `asm`, `profile_show` |

Three things make it more than the commands under another name:

- **A program's input and a limit.** `run` takes `args` and `stdin` and
  ends a program that runs past `timeout`, so an agent cannot hang itself
  on a program that waits for a key.
- **Programs that keep running.** `run_start` gives a session for a
  server. `run_output` gives what it printed since the last time it was
  asked, in whole lines, and `run_input` writes to its input. After an
  edit, `reload` changes its code while it runs and keeps its state, where
  starting it again would lose the situation the agent was looking at. A panic in a session does not end the program: the task
  waits, and the next `reload` starts that function again.
- **A debugger with no terminal.** `debug_start` gives a session, on a
  program, a test in the order that failed, a recording or a dump, and
  `debug` sends it one command and returns the answers, the events and
  what the program printed.

## Runbooks

`tondo guide runbooks` is what to do when something goes wrong, step by
step, with the tools of `tondo mcp`: why each step, and what it gives.

| What you see | Topic |
| --- | --- |
| A program panics or crashes, or you have a dump of one | `runbook-crash` |
| A failure must not come back: a dump to a test that fails | `runbook-regression` |
| A program or a test does not end or does not answer | `runbook-hang` |
| You change a running program, without starting it again | `runbook-live` |
| A program does not compile | `runbook-compile` |
| A test fails sometimes, or tasks race | `runbook-flaky` |
| A value is wrong and nothing says where | `runbook-debug` |
| A request of a server is slow | `runbook-slow-request` |
| A program is slow, or a change may have made it so | `runbook-performance` |
| Memory keeps growing | `runbook-memory` |
| Failures come from many machines, or must be shared | `runbook-production` |
| You want to find the inputs that break a function | `runbook-fuzz` |
| You change code and must show it works | `runbook-testing` |
| Code allocates more than it should | `runbook-allocations` |
| A failure happened once, and running it again does not bring it back | `runbook-once` |
| It worked before: which commit broke it | `runbook-bisect` |
| A test fails in CI and not here | `runbook-ci` |
| You rename, change a signature or delete what other code uses | `runbook-change` |
| A program runs and you want to know what it is doing | `runbook-running` |
| A program asks, draws or reads keys, and there is no terminal | `runbook-terminal` |
| You port code from another language: the method | `runbook-port` |
| You port code from Go | `runbook-port-go` |
| You port code from C# | `runbook-port-csharp` |
| You port code from Rust | `runbook-port-rust` |
| You port code from Python | `runbook-port-python` |
| You port code from TypeScript or JavaScript | `runbook-port-typescript` |
| You port code from Java | `runbook-port-java` |
| You port code from C++ | `runbook-port-cpp` |
| You port code from Swift | `runbook-port-swift` |
| You port code from Kotlin | `runbook-port-kotlin` |

Every step of the runbooks runs in the tests of the toolchain, so what
they show is what the tools give. They are written for a model, and a
person in a hurry reads them the same way.

An agent reaches them by itself: the server's instructions name the index,
and a result that leads somewhere names its runbook in `next`. A person
starts one with the server's prompt, `runbook`. Its `topic` is a runbook's
name after `runbook-`, and its `case` is what there is to start from: a
dump, a process, a test, an error or what happens. In Claude Code a
server's prompt is a command:

```text
/mcp__tondo__runbook crash dumps/app-1.dump.json
/mcp__tondo__runbook port-go
/mcp__tondo__runbook
```

The first opens the turn with `runbook-crash` and that dump, the second
with the runbook for porting from Go, and the third, without a topic, with
the index to choose from. Other clients show a server's prompts in their
own way, or not at all.

## Every command as data

With `--json`, a command writes one JSON object with its result, and
nothing else on standard output. Each has a `format` that names it and its
version, so a tool knows what it is reading:

```text
$ tondo version --json
{"backend":"cranelift","features":["json","graph","test-events","test-exact-many","test-watch","test-coverage","test-bench","test-fuzz","profile","optimizations","asm","size","timings","lsp-tests","lsp-lenses","explain","new","add","fix"],"format":"tondo-version-0.1/1","ok":true,"target":"x86_64-linux","version":"0.1.0-dev"}
```

`features` says what this `tondo` can do, for a tool that must work with
more than one version. A diagnostic, in `tondo check --json`:

```json
{
  "code": "E1102",
  "file": "src/main.to",
  "id": "diag:ec96ed2eb23f70347d75b3722df485a8d4848d69671737078bc8ba0dabd8fca3",
  "message": "expected `String`, found `String?`, which may be `none`: give a fallback with `value ?? fallback`, handle it with `match`, or pass it on with `?` in a function that returns an option",
  "module": "words",
  "range": {
    "start": { "byte": 344, "column": 27, "line": 15 },
    "end": { "byte": 348, "column": 31, "line": 15 }
  },
  "fixes": [],
  "related": [],
  "severity": "error"
}
```

`tondo test --test-format events` writes a line for each result as it
comes, for a tool that shows progress, and `tondo test --json` the whole
report at the end ([Testing](testing.md#reports-for-people-and-for-ci)).

## The shell

`tondo completions bash`, `zsh` or `fish` prints what the shell needs to
complete `tondo`'s commands and options. `tondo help` lists the commands by
what they are for, and [Every command](commands.md) has each with its
options.

Back to [The toolchain](../toolchain.md).
