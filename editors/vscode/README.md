# Tondo for VS Code

Everything `tondo` offers an editor, in VS Code: the language server, the
debugger, the tests, live builds, and the tools of `tondo mcp` for agents.

It needs the `tondo` executable: `sh dist/install.sh` from Tondo's
repository installs it, and this extension in the editors it finds. The
extension finds `tondo` on `PATH`, in `~/.cargo/bin` or in `~/.local/bin`;
the setting `tondo.path` names another, by its absolute path. The status
bar shows its version and the system programs run and are debugged for, or
says that it is missing or older than the extension, and opens the Tondo
menu. *Tondo: Get Started* walks through installing it, making a project,
running, debugging and testing it.

## A folder you have not trusted

`tondo` runs what a project holds: its generators and tests, and `git` and
`curl` for its dependencies. So in Restricted Mode, where VS Code opens a
folder you have not trusted, the extension starts no program. Files keep
their colours, snippets and icons, the commands of Tondo are hidden, a
`.pprof` file says that it opens once you trust the folder, and the status
bar shows a shield that opens VS Code's page to trust it. Once you do,
everything starts in the same window.

With `security.workspace.trust.enabled` off, VS Code takes every folder as
trusted, and so does the extension.

## What it does

- **Projects**: *Tondo: New Project* makes one, with a program and a test,
  and opens it.
- **Editing**, from `tondo lsp`: diagnostics as you type, those of the
  whole workspace too, with their quick fixes and a link to what their
  code means; hover; go to definition, type definition and
  implementations; references; call and type hierarchies; how many tests reach each function; group parameters
  into a type, extract a trait, make a function a method and back, inline an
  alias, delete what nothing uses; change a signature,
  move a declaration to another module and inline a call, checked by compiling;
  rename, of
  files and folders too; completion, which writes the import of a module
  it names, and in an `import` lists the modules there are, each standard
  one with what it offers; signature help; inlay hints of types and parameters; symbols;
  folding and smart selection; semantic highlighting; *Run* and *Debug*
  over `main` or a script; and formatting, of a selection too, on save by
  default, when the imports a file lacks are added and those it does not use
  removed. *Tondo: Format a Folder…* checks or formats the `.to` files on
  disk or shows their compact form. Choose *Include subfolders* for the
  whole tree. Tondo skips hidden entries, symbolic links, `target/` and
  `vendor/`.
- **Files of each system and architecture**: `watch_linux.to`,
  `watch_macos.to`, `signals_unix.to`, `checksum_arm64.to` and
  `poll_linux_x64.to` carry a badge with their target (`L`, `M`, `LM`, `X`,
  `A`, and a system with an architecture as `Lx` or `Ma`), never greyed
  out, since tondo checks every target: an error of another one shows as
  `on macOS: ...` or `on arm64: ...`, its files are read as that target
  reads them, and go to definition offers each target's declaration. Their
  breakpoints stay unverified with the reason, and their tests show without
  a run button.
- **Running and debugging**, from `tondo dap`: *Run* and *Debug* over
  `fn main`, in the editor's title bar, or with F5 on any Tondo file, which
  runs its project or the file alone as a script. Breakpoints with
  conditions, hit counts and log messages; stepping; the variables of every
  frame and task, opened field by field; watches and hovers of paths like
  `user.name`; changing a value; a stop where a panic happens, before it
  unwinds; *Restart Frame*; *Show as Table* on an array or a map of
  records, a table that sorts by its columns and filters its rows;
  *Why Does It Have This Value?* on a variable or the code, which goes back
  to the line that gave the value, in a replay or with `"record": true`,
  and offers to ask the same of each value that line read; *Where Does It
  Come From?*, in a replay, the whole chain back to what the program read;
  *Go to When a Condition Holds*, the first or the last time in the run;
  *Compare with Another Moment*, what changed since another probe;
  frames open local files or verified cached copies. To fetch missing files
  for a trusted build, enable `tondo.fetchSources` in your user settings
  before starting the debugger or opening the report. Git may use your
  credentials with repositories named by the build. Turn this off before
  opening an unknown build. A workspace cannot enable it.
  *Open Dump Report* shows all a dump says beside the code, with places that
  open, and while it is open a hover says what its frames held;
  *Add a Logpoint to a Running Program* shows what the line of the cursor holds
  in a running program, in a panel, without stopping it; *Stop a Task of a Running Program
  Here* a breakpoint of that task alone, in a build without probes; *Show Failures From
  Dumps* marks in the code where the dumps of a directory fell, and the locks
  they found taken in orders that can deadlock; *Debug a Dump* opens a core of the
  system too, and *Read a Core of the System* one whose program is elsewhere;
  *Write a Test or a Benchmark From a Dump* a test that fails as the dump did, or a
  benchmark of the call with its values, *Find the Commit That
  Broke a Test* when it came, *Write a Failure as an Issue* and *Redact a Dump* what to
  share; *Run the Tests a Change Reaches*; *Run the Tests Looking at the Order of
  Locks*; *Show What a Running Program Waits For*;
  *Compare Two Dumps* and *What Keeps Growing Over Dumps*, what changed between
  dumps of a program and what grows over them;
  *Compare Two Recordings*, where a run that passed and one that failed part
  and why;
  *Open Disassembly View* and *View Binary Data* on a binding, whose bytes a
  live program lets you change; and a long search of a replay shows its
  progress and can be cancelled;
  *Show Its Values
  over the Run*, every value a binding took, from which line, on a bar of a
  replay whose marks take the program there; beside each line run, with
  `"record"`, what it changed the last time; *Show What the Tasks Wait For*
  in the call stack's menu, the tasks as a graph that points at who holds
  what each waits for; with `"followChildren": true`, each program it
  starts in a session of its own, which a debug build of Tondo waits for;
  and *Debug a Dump*, which opens a dump of a crashed program at its tasks
  and stacks.
- **Live builds**: *Tondo: Debug Live* starts a build whose code changes
  while it runs: saving a file puts its new code in, keeping the program's
  state (Edit and Continue). *Tondo: Run Live* does the same in a terminal.
  While one runs, the status bar says *Live*, and after each change what
  became of it: applied; applied, but with frames that finish on the old
  code; not applied because the files do not compile, while the program
  goes on with its old code; or needing the program started again, which
  Run Live does by itself and Debug Live offers.
- **Tests** in the Testing view: every test and suite of the workspace's
  projects, with buttons beside them in the editor, each result and what it
  writes shown as they come. A failure shows its message on the line that
  failed, a comparison as a diff, and its stack; *Debug Test* runs one test
  alone under the debugger. Tests appear as you write them, before the
  file is saved, a new project's too; *Run Tests Continuously* runs again
  those that a saved change can affect, and *Run with Coverage* shows which
  lines, functions and ways of branches the tests ran. A snapshot that
  differs offers *Update Snapshot*. The examples of the workspace's
  Markdown documents are there too, checked by `tondo doc-test`. The
  *Benchmark* profile measures the tests that call `testing.bench`: each
  benchmark's time, spread and allocations go to its output, and the
  report opens beside the code, compared with a baseline when the settings
  give one. *Why It Fails Sometimes*, on a test, runs it until it passes and
  fails, and says where the two runs part. A test that calls `testing.fuzz` is searched with *Fuzz Test*,
  beside it in the Testing view and in the menu of its button in the
  editor, until its notification's Stop or `tondo.fuzz.time` seconds: how
  the search goes shows in the test's output, and an input that fails, as
  small as it still fails, in the failure, with a link to its file in the
  project's `fuzz/` store, which every run tries from then on. Each kind
  of test is marked, beside its name and at the end of its line in the
  editor: `⏱ benchmark`, `🔎 fuzz`. What a test says of itself with
  `testing.tags` shows beside its name too after it runs, as
  `component=users, kind=integration`, and in its output.
- **Modules**: the *Tondo Modules* view shows each project's packages,
  modules, files and imports, from `tondo graph`; *Show the Module Graph*
  writes it in Mermaid.
- **Profiles**: *Profile* over `main` runs the program under `tondo profile`
  in a terminal, until it ends or is stopped; *Profile Test*, the flame
  beside each test in the Testing view and in the menu of its button in
  the editor, profiles the tests chosen, or what benchmarks measure. A
  test needs a millisecond of processor for a sample: fast code is
  profiled through a benchmark. Each
  hot line of the program then shows its share at its end, as `🔥 64.4%
  (94ms)`, and the flame graph opens beside the code. Open a saved
  `.pprof` in the Explorer or with *File → Open File…* to see the flame
  graph and functions table again. *Profile Test* saves its files in
  `target/profiles/`. If another editor opens the file, choose *Open
  With… → Tondo Profile*. The viewer is read-only. *Show a Profile…*
  also accepts pprof files named `.pb.gz` or `.prof`. *Clear the Profile*
  clears the hot lines. *Show the Hot Instructions of the
  Profile* opens beside the code the instructions of the function that
  took the most, each with its share.
- **Optimizations**: *Show the Optimizations* tells, from `tondo
  optimizations`, what a release build makes of the program of the file
  open: the end of each line says what costs there, `⚙ allocates`, `keeps a
  check` in a loop or `a call stays`, and over the line is everything the
  compiler did there, what it inlined, made without the heap or stopped
  checking, and why it did not. Saving tells it again; *Clear the
  Optimizations* takes it away. *Show the Machine Code of This Function*
  opens beside the code what `tondo asm` says of the function at the
  cursor: its instructions under the lines they are of. *Show What the
  Executable Weighs* opens what `tondo size` says of the program: its parts
  and the functions that weigh the most.
- **Running programs**, those started with `TONDO_DIAGNOSTICS=1` and debug
  builds: *Attach* picks them by name; *Watch a Running Program's
  Counters* shows them in the *Tondo Counters* view as they change; *Trace
  a Running Program* records it and opens the timeline in Perfetto; *Dump
  a Running Program* shows where its tasks are and what holds its memory.
- **Tasks**: check, build, run, test and run live. Check and build read
  the diagnostics of `tondo` as data into the Problems panel, with their
  ranges.
- **Agents**: VS Code's agents get the tools of `tondo mcp` (check, fix,
  run, test, debug, reload and the rest) without any setup.

## Settings

- `tondo.path`: the `tondo` executable, when it is not found by itself, or
  the directory it is in, as a download's folder: an absolute path, where
  `~` is your home. Changing it starts the language server again.
- `tondo.via`: the command that reaches programs on another machine or in a
  container, as `ssh host`.
- `tondo.reloadOnSave`: whether a live build takes in its files when they
  are saved or change (on by default); off, *Tondo: Reload* does it.
- `tondo.run.args` and `tondo.run.env`: the arguments and the variables of
  the programs run or debugged from the editor without a `launch.json`,
  and of the tasks; a `launch.json` gives its own `args` and `env`, and with
  `last`, as `"5m"`, it runs recorded in a terminal and a run that fails is
  replayed from the end it kept (`hold`, `recording`).
- `tondo.test.args` and `tondo.test.env`: what `tondo test` takes in the
  Testing view, as `["--jobs", "4"]`, and the tests' variables.
- `tondo.bench.args`: what the *Benchmark* profile adds to `tondo test
  --bench`, as `["--against", "main", "--max-regression", "5"]`.
- `tondo.fuzz.time`: how many seconds *Fuzz Test* searches for; `0`, the
  default, until it is stopped.

`tondo.path` and `tondo.via` name programs to run, so they are read from
your user settings, or from those of the remote machine, and never from a
folder's `.vscode/settings.json` or a `.code-workspace` file, which come
with the repository. A relative path is not taken either, in `tondo.path`
or in `PATH`: it would name a file of the folder open.

If you set `tondo.path` for one workspace, VS Code now ignores it there.
Move it to your user settings. For a `tondo` of its own in one project,
make a VS Code profile (*Profiles: Create Profile…*), set `tondo.path` in
that profile's settings and open the project's folder with it: VS Code
remembers which profile a folder uses.
