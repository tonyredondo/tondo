# The standard library

`import std.x` brings a module; `tondo api std.x` shows all it has, and
`tondo api std.x.Type` one type with its methods and an example that
compiles, which every type has. The prelude needs no import: methods of
`String`, `Char`, `Int`, `Float`, `Option`, `Result`, `Array`, `Map`, `Set`,
ranges and iterators (`tondo api prelude`, or `tondo api String`).

```text
std.console    print, println, eprintln, readLine, the streams
std.cli        the command line read into types, with help; styles, tables, progress, questions
std.io         Writer, Reader, Buffer, pipe, copy, multiWriter: streams of all kinds
std.fs         read and write files, walk, glob, watch, metadata, links, temporaries, trees
std.archive    zip, tar, tar.gz and tar.zst: read, write, extract
std.image      PNG, JPEG, GIF, WebP: resize, fit, fill, crop, rotate, colors, pixels, write
std.embed      files of the package kept in the executable, read when it compiles
std.model      a design checked in every order of its steps, before any code
std.path       join, parent, fileName, extension, clean, relative, glob patterns
std.env        args, environment, directories, processors, hostname, what was built
std.cpu        what the processor has beyond the build's level (`cpu.has`)
std.plugin     a trait with `@plugin.Contract` loads from a library or a program: `NamePlugin.load`, `.start`, `serveName`
std.cpu.x64    one instruction each: CRC32C, `pdep`, `pext`, AES, `pclmulqdq`, from an `_x64.to` file
std.cpu.arm64  one instruction each: CRC32C, AES, `pmull`, from an `_arm64.to` file
std.simd       vectors: `simd.Vector[Float32].load(ref values, at: i)`, `+ - *` per lane, `sum`
std.os         the system's error number, `os.Errno`, which a C function fails with
std.os.linux   Linux's calls with C's names, and `syscall`, from a `_linux.to` file
std.os.macos   macOS's calls with C's names, from a `_macos.to` file
std.os.unix    descriptors that close as they go, read, write, poll, terminals, mappings
std.process    run programs and pipelines, capture output, signals
std.time       Duration, sleep, now, dates and their calendar, time zones, strftime formats
std.json       encode and decode any type, navigate dynamic JSON
std.toml       the same for TOML documents, with dates
std.yaml       the same for YAML (a safe subset), one or many documents
std.messagepack  the same for MessagePack bytes, and a writer in parts
std.cbor       the same for CBOR (RFC 8949), deterministic if asked
std.xml        the same for XML, with attributes and text by annotation; trees
std.protobuf   Protocol Buffers from records whose fields carry numbers, proto2 and proto3
std.serialization  the protocol every format shares, for custom encodings
std.csv        CSV rows and records, streaming and whole
std.log        a logger with levels and fields, text or JSON lines
std.diagnostics  the program's own counters, which `tondo counters` shows
std.http       HTTP client and server, WebSockets (`tondo guide http`)
std.mcp        Model Context Protocol servers from a value's methods
std.graphql    GraphQL servers from your types, with introspection (`tondo guide http`)
std.grpc       gRPC servers and clients of the services of `.proto` files (`tondo guide http`)
std.template   text and HTML templates, compiled or loaded (`tondo guide templates`)
std.sql        SQLite, PostgreSQL, MySQL: queries, rows, migrations (`tondo guide databases`)
std.net        TCP, UDP and Unix sockets, TLS, names, IP addresses and networks
std.acme       certificates of Let's Encrypt, obtained and renewed by a server itself
std.url        URLs and relative links: parts, resolving, the query
std.regex      regular expressions, with `(?i)` flags and replacing by a function
std.text       Unicode normalization, categories and scripts, and the order of each language
std.encoding   Base64, hexadecimal, URL text, HTML escaping
std.gzip       gzip, whole or as streams; std.zstd the same for Zstandard
std.hash       MD5, SHA-1, SHA-2, HMAC, in parts; FNV, xxHash, MurmurHash3
std.crypto     passwords, sealing with a key, signatures, PEM keys and certificates
std.random     seeded and entropy generators
std.uuid       UUID v4, v5, v7, as text in every format
std.format     a text builder, formats chosen at run time, numbers and plurals per language
std.math       floating-point math, exact decimals, big integers, gcd and lcm
std.sync       Mutex, Atomic, shared collections, rate limits, retries (`tondo guide tasks`)
std.validate   rules on the fields of a type, which reading checks: lengths, bounds, patterns
std.executor   pools that bound work, actors with a mailbox (`tondo guide tasks`)
std.tasks      a limit on a block's tasks, a checkpoint where a computation may be stopped (`tondo guide tasks`)
std.reflect    values by name at run time (`tondo guide meta`)
std.ffi        C types and memory (`tondo guide ffi`)
std.testing    what a test tells the runner (`tondo guide testing`)
```

## Exact decimals

Use `let price: math.Decimal = 19.99` for an exact decimal. For text,
`math.Decimal.parse("1.2e-3")?` gives `0.0012`. `+`, `-` and `*` keep every
digit, so a long chain of products grows: `round` between them bounds it, and
a scale past `Int` is a panic. Each sign can appear once.
A single underscore may separate digits. The exponent must be between
-10000 and 10000, inclusive. For a larger shift, write the number in full.
An invalid literal gives `E1102` and invalid text gives `MathError.NotANumber`.
The value keeps no trailing zeros in its coefficient. `1e3` and `1000.00`
are equal, both print as `1000`, and `scale()` gives zero for both.

## Files, JSON and processes

```tondo
import std.console
import std.fs
import std.json
import std.process

pub type Config = { name: String, port: Int, tags: Array[String] }

fn main(): !(fs.FsError | json.JsonError | process.ProcessError) {
    let config = Config { name: "api", port: 8080, tags: ["web"] }
    fs.writeText("config.json", json.encode(config, pretty: true)?)?
    let loaded: Config = json.decode(fs.readText("config.json")?)?
    console.println("{loaded.name}:{loaded.port}")

    for line in fs.readText("config.json")?.lines() {
        console.println(line)
    }
    let output = process.command("ls", "-l").output()?
    console.println(output.text()?)
    let pattern = "con fig"
    let found = $(ls -la | grep {pattern} > found.txt).status()?
    console.println("{found.code}")
}
```

`$( )` writes a command as a shell would and runs no shell: the compiler
splits it, so `{value}` is one argument whatever it holds, `{...values}` one
for each element, `'...'` text as it is and `"..."` a string; `|`, `<`, `>`,
`>>`, `2>` and `2>&1` join and redirect, and `NAME=value` first sets a
variable. What a shell expands, as `$HOME`, `*` or `&&`, is an error that
says what to write. `process.command(program, ...arguments)` takes them
apart, and `process.shell(line)` runs a real shell. `run()` fails with
`ProcessError.Failed` when a stage ends badly; `text()` and `lines()` give
what it wrote, without the new lines at its end, and fail so too;
`status()` and `output()` give the status as a value.

Ctrl-C, `kill` or `docker stop` cancel the program, with nothing to write:
every wait ends, the tasks run their `defer`s, and it ends with 130 or 143;
a second one ends it at once. `process.signals(process.Signal.Hangup)` gives
a channel of the signals named instead, which no longer end the program, and
`child.signal(process.Signal.Terminate)` sends one to a process it started;
`process.signal(pid, signal)` to any other. A command started with
`.group()` has a process group of its own, so `cancel()` also ends what it
started, as the tests `go test` runs; the terminal's Ctrl-C then reaches
only the program. `.grace(time.seconds(10))` cancels with `Terminate` first
and `Kill` only after it, and bounds the wait for output a descendant keeps
open. `process.which("git")` finds a program as a shell does,
`process.splitWords(line)` and `process.quoted(words)` split and write
command lines as a shell does, `.invokedAs("go")` gives a child its
`argv[0]`, which `env.invokedAs()` reads, and `command.exec()` becomes
another program.

A process that still runs ends with the program that started it, at once, when
that ends by `process.exit`, a deadlock, a panic or a signal; `child.detach()`
lets it go on. So a program that writes its output to a pager, with
`console.setOutput(child.stdin())`, closes that input and waits for the pager
before it calls `process.exit`. An output that the program put itself has five
seconds to take what is left.

`env.user()` and `env.system()` say who and where the program runs, and
`env.processors(physical: true)` counts the machine's cores.
`env.configDirectory()` and `env.cacheDirectory()` are where a program keeps
the user's settings and what it can make again, and `env.build()` what it
was built from, for a `--version`: the `version` of `tondo.toml`, the git
commit, the target and the packages it uses.

Any record or enum encodes as JSON when its fields do; `json.Value` handles
JSON of unknown shape. The same types read and write every format:

```tondo
import std.console
import std.time
import std.toml

type Server = { host: String, port: Int, tls: Bool? }
type Config = { name: String, started: time.DateTime, servers: Array[Server] }

fn main(): !toml.TomlError {
    let text = """
        name = "app"
        started = 2026-10-23T08:00:00Z

        [[servers]]
        host = "localhost"
        port = 8080
        """
    let config = toml.decode[Config](text)?
    console.println("{config.servers[0].port} {toml.parse(text)?.find("name")}")
    console.print(toml.encode(config with { name: "copy" })?)
}
```

TOML has no null: a `none` field is left out when written. A `time.DateTime`
is written as RFC 3339 and a `time.Duration` as it displays, `1h30m` or
`250ms`, and both read back exactly.

A field's annotations hold in every format. `@name("user_id")` gives it
another key, `@ignore` leaves it out, and it must have a default or be
optional, and `@omitNone` leaves it out when it is `none`, where JSON and YAML
would write `null`; on a type, `@omitNone` does it for all its optional
fields. Reading gives a missing field its default, or `none` when it is
optional. `@name("in_progress")` on an enum's variant names it the same way.
An error of reading says what it expected, what is wrong and where, and never
quotes the value: "expected an integer that fits `Int8` (-128 to 127), found a
larger number at $.age". An `impl Decode` of yours keeps to it with
`input.mismatch(first, "a temperature, as `21C`")`.

A tuple is a list, and a union is the member it holds, with no tag, so
`Map[String, Int | String | Array[String]]` is a JSON object of mixed
values. Reading a union takes the first member that reads the value: the
other members by their names, then floats, then `String`, then a format's
`Value`. `Int | Float` reads `3` as an `Int`, and `Status | String` reads as
a `String` a text that is no variant.

Use `json.encode(value)?` or `out.finish()?` to get JSON text and pass on
a `json.JsonError`. For RFC 8785 use `json.encode(value, canonical: true)?`.
It sorts names by UTF-16 code unit and rejects duplicate names.
Canonical JSON writes a `Float` in ECMAScript notation. It rejects
non-finite numbers and any `Int`, `Number`, `Decimal` or number in `Raw`
whose value would change when written, such as `2^60` or
`0.10000000000000000001`. Write such a number as text. In canonical mode
`encodeTo` and `flush` check the whole document before writing to the
stream. Stream failures have kind `Io`.

`json.encode(value, htmlSafe: true)?` escapes `<`, `>` and `&`, for JSON put
inside a `<script>`. Text with several values one after another, as `go list
-json` writes, is `json.parseAll(text)` or `json.decodeAll[T](text)`, and
`for each in json.values[T](stream) { let value = each? }` reads them as they
arrive.

A YAML key `<<` merges the maps of its anchors into its own. A tag of a
value's own, as GitLab's `!reference [.setup, script]`, is
`yaml.Value.Tagged(tag, value)`: the other methods of `yaml.Value` read the
value, a type decoded from it reads the value, and `encode` keeps the tag.
To change a
config file a person wrote, `yaml.load` keeps its text: `set` changes or
adds a value and leaves the comments, the order and the styles as they were.

```tondo
import std.console
import std.yaml

fn main(): !yaml.YamlError {
    var doc = yaml.load("# The service.\nport: 8080   # where it listens\n")?
    console.println("{doc.find("port").andThen(node => node.comment)}")
    doc.set("port", 9090)?
    doc.set("limits.memory", "512Mi")?
    console.print(doc.text())
}
```

`doc.find(path)` also gives the value's line and column, and
`doc.writeTo(out)` writes the text to a stream without copying it. A node
also says its `kind`, its `style` (`Plain`, `Literal`, `Flow`…), its `tag`
and its `anchor`; `doc.insert(path, index, value)` puts an item in a
sequence and `doc.remove(path)` takes a value out, both leaving the rest
of the text as it was. A path,
there and in the `find` of every format's `Value`, has keys and indices,
`items[0].name`, and a key with `.` in quotes: `jobs[".setup"].script`.

XML writes a record as an element and each field as a child, unless
`@xml.Attribute` or `@xml.Text` make it an attribute or the element's text;
`@xml.Name` names an element. An `Array` is elements of one name, with no
wrapper. Reading skips what the type lacks; `xml.parse` gives a tree when
the shape is unknown. No DTD or entity but the predefined ones is read.

```tondo
import std.console
import std.xml

@xml.Name("rss")
pub type Feed = {
    @xml.Attribute
    version: String
    @xml.Name("item")
    items: Array[Item]
}

pub type Item = {
    @xml.Attribute
    id: Int
    @xml.Text
    title: String
}

fn main(): !xml.XmlError {
    let text = xml.encode(Feed { version: "2.0", items: [Item { id: 1, title: "Tea & cake" }] })
    console.println(text)
    let feed = xml.decode[Feed](text)?
    let root = xml.parse(text)?
    for item in root.children("item") {
        console.println("{feed.items[0].title} {item.attribute("id")} {item.text()}")
    }
}
```

Protocol Buffers, the format of gRPC, is a record whose fields carry
numbers, `@protobuf.Field(n)`, and an enum whose variants do,
`@protobuf.Value(n)`, with `Unrecognized(Int32)` to keep numbers it does
not know. A field with a default is not written while it has it, as
proto3's zeros; one without a default or `?` is required, as proto2's.
`encoding:` picks `ZigZag` (sint) or `Fixed` (fixed, sfixed) for an
integer; a `oneof` is an enum whose variants carry `@protobuf.Field(n)`,
held in a `T?` field without a number. A `.proto` file among the sources is
such a module: `src/api/user.proto` is `import app.api.user`, whose
messages are records (`user_id` is `userId`, `Outer.Inner` is
`OuterInner`), whose enums drop their prefix (`STATUS_ACTIVE` of `Status`
is `Status.Active`) and whose services are gRPC's (`tondo guide http`).
`protobuf.toJson(message)` and `protobuf.fromJson[T](text)` follow proto3's
mapping to JSON, as Go's protojson does: lowerCamel names (`protoNames:
true` for the `.proto`'s), 64-bit integers as text, an `Any` with `@type`.

```tondo
import std.console
import std.protobuf

pub enum Status {
    @protobuf.Value(0) Unspecified
    @protobuf.Value(1) Active
    Unrecognized(Int32)
}

@protobuf.Name("users.v1.User")
pub type User = {
    @protobuf.Field(1) name: String = ""
    @protobuf.Field(2) scores: Array[Int32] = []
    @protobuf.Field(3) status: Status = Status.Unspecified
}

fn main(): !protobuf.ProtobufError {
    let bytes = protobuf.encode(User { name: "Ada", scores: [3, 4], status: Status.Active })
    let user = protobuf.decode[User](bytes)?
    console.println("{user.name} {bytes.length()} {protobuf.pack(user).typeUrl}")
}
```

## Command lines and the terminal

A record is a command: its fields are options, `--kebab-case`, and with
`@cli.Argument` positional arguments; an enum is subcommands, one a
variant. The `///` documentation is the help, which `-h` shows.

```tondo
import std.cli
import std.console

/// Builds and serves static sites.
pub enum Site {
    /// Builds the site.
    Build(Build)
    /// Serves the site.
    Serve { port: Int? }
}

pub type Build = {
    /// The site's directory.
    @cli.Argument
    source: String?
    /// Where to write it.
    @cli.Option(short: "d")
    destination: String = "public"
    /// Writes the drafts too.
    drafts: Bool
}

fn main() {
    match cli.parse[Site]() {
        Site.Build(build) => console.println(cli.markup("[green]✓[/] built into [bold]{build.destination}[/]"))
        Site.Serve { port } => console.println("serving on {port ?? 8080}")
    }
}
```

- A field's default is the option's when the line leaves it out, and the
  help shows it, as `<secret>` for a `@secret` one, whose value no error
  quotes either;
  `@cli.Option(default: "1m")` writes one as the line would.
- `Bool` fields are flags, `T?` optional, `Array[T]` repeated, enums
  without data a choice, `time.Duration` written `30s` or `1m30s`;
  `cli.parse` ends with 2 and the usage on a wrong line,
  `cli.parseArgs(args)` gives the error instead.
- `@cli.Option(env: ["DD_API_KEY", "DATADOG_API_KEY"])` reads the first of
  those variables that is set when the option is missing; the help shows
  them.
- A command's options also work after its subcommands: `app run --verbose`
  as `app --verbose run`.
- An `Array[String]` field with `@cli.Rest` gets what the command does not
  read, as written, to pass to another program: what follows `--`, options
  it does not declare and extra arguments.
- `cli.markup("[bold red]x[/]")` gives a text that styles a block and
  returns to the style before; it writes nothing, so print it:
  `console.println(cli.markup("[red]no[/]"))`. Interpolated values are text,
  and a wrong style is a compile error. No codes off a terminal or with
  `NO_COLOR`.
- `cli.table(rows, columns: ["Name", "Age"])` gives a table to print of
  arrays, as `[["Ada", "36"], ["Grace", "120"]]`, with `columns` as headers
  and no type to declare; of records, `cli.table(users)` makes a column of
  each field, and `columns` picks and orders them. Columns of numbers go to
  the right, and a cell can come from `cli.markup`.
- Everything that draws is text, which nests: `cli.panel(text, title:)`,
  `cli.rule("Details")`, `cli.beside([a, b])` side by side,
  `cli.tree(value)` of any value, `cli.bars(pairs)`, `cli.breakdown(pairs)`,
  and `cli.table(rows, title:, border: cli.Border.Rounded)`, whose cells can
  have several lines; `cli.Border.None` makes a table a grid. Widths count
  the columns a character takes, and `@secret` shows as `<secret>`:
  `console.println(cli.panel(cli.table(rows), title: "Today"))`.
  `cli.calendar(2026, 11, marked: [date])` draws a month,
  `cli.json(value)` any value as colored JSON, and `cli.figlet("Hello")` big
  letters. A full screen is panes: `cli.Pane.rows([...])` and
  `Pane.columns`, each `cli.Pane(text, title:, size:, ratio:, border:)`,
  `follow: true` to show a log's last lines, and `screen.draw(size)` gives
  exactly that many rows of that many columns, for `live.show(...)`.
- What moves is a live region at the bottom of the output:
  `cli.progress("Building", total: n)`, or without a total a spinner that
  turns by itself, `say` to change its text and `finish(failed: true)` to end
  with `✗`; `cli.Live()` and `live.show(text)` for any text. What the program
  prints goes above it, and off a terminal it writes its last text once.
- `cli.ask`, `cli.confirm`, `cli.choose`, `cli.chooseMany`, `cli.secret`,
  `cli.completions[Site](cli.Shell.Bash)`. On a terminal `choose` moves a
  mark with the arrows, and `chooseMany` marks each with Space;
  `search: true` filters them by what is typed, as fzf does; from a pipe
  each question reads a line, `1,3` for several, so a script can answer it.
  If the terminal cannot hide what you type, `cli.secret` warns you and
  returns `""` without reading. It also returns `""` at the end of input.

A program that draws the screen itself takes the terminal: keys as they are
pressed, not shown, and the terminal given back as it was when the value
ends, through a panic too, and while Ctrl-Z suspends the program. The
questions work the same while it is held: nothing to switch or restore.
The channel from `Terminal.keys()` closes when you release the terminal
or when the terminal disconnects, even while a question is open.

```tondo
import std.cli
import std.console

fn draw(size: cli.Size, at: Int) {
    console.print("\u{1b}[2J\u{1b}[H{"─".repeat(size.columns)}\nitem {at}\n")
}

fn main(): !cli.TerminalError {
    let terminal = cli.Terminal(screen: true)?   // fails without a terminal
    let keys = terminal.keys()
    let sizes = cli.redraws()                    // a new size, or back from `fg`
    var at = 0
    var size = cli.terminalSize() ?? cli.Size { columns: 80, rows: 24 }
    draw(size, at)
    for {
        select {
            let key = keys.receive() => match key {
                some(cli.Key.Up) => at -= 1
                some(cli.Key.Down) => at += 1
                some(cli.Key.Char('q')) | some(cli.Key.Escape) | none => break
                _ => {}
            }
            let resized = sizes.receive() => match resized {
                some(new) => size = new
                none => break                    // the output is no terminal
            }
        }
        draw(size, at)
    }
}
```

## MCP servers

Each `pub` method of a value is a tool, its `///` the description; with one
record parameter, the record's fields are the arguments, their `///` in the
schema. `@mcp.Resource(uri: ...)` and `@mcp.Prompt` make resources and
prompts.

```tondo
import std.mcp

/// Small arithmetic.
pub type Calculator = {}

pub type Sum = {
    /// The numbers to add.
    numbers: Array[Int]
}

/// Adds numbers.
pub fn Calculator.add(self, input: Sum): Int {
    var total = 0
    for number in input.numbers {
        total += number
    }
    total
}

fn main(): !mcp.McpError {
    mcp.serve(Calculator {})?
}
```

- `mcp.serve` speaks over standard input and output; `console` goes to
  standard error meanwhile. `mcp.handler(value)` serves the same on a route
  of `std.http`.
- A `T ! E` that fails is the tool's error, with its `Display`; a panic too,
  and the server goes on. The errors of the standard library, as
  `fs.FsError`, show as their message.
- The value can hold what is no tool's business, as the `fs.FileSystem` it
  works on or an `http.Client`. A `pub` method whose arguments or result
  cannot cross as JSON is the error E1912, where it is: make it private.

## Files in the executable

`std.embed` reads files of the package when the program compiles and keeps
them in the executable, which then needs nothing next to it:

```text
import std.embed
import std.fs
import std.http

const Help: String = embed.text("help.txt")          // a UTF-8 file
const Logo: Array[Byte] = embed.bytes("logo.png")    // any file
const Site: fs.FileSystem = embed.files("public")    // a directory, but hidden files

fn main(): !http.HttpError {
    var app = http.App()
    app.files("/", Site)          // from memory; "/" is index.html
    app.listen(port: 8080)?
}
```

The path is a literal, relative to the file that writes it, inside the
package. A link on the way, or under the directory `files` reads, is
followed when it is relative and stays inside the package; an absolute one,
or one that leaves, is an error. `Site` is a tree of `std.fs` that only
reads: `Site.readText("css/site.css")`, `Site.list()`, `Site.walk()`. A
changed file rebuilds `tondo run` and reloads `--watch`; `tondo graph` shows
what each module embeds.

## A design, before the code

`std.model` goes through every state of a design, or of a state machine of the
program, in every order of its steps, and says what breaks what must hold, step
by step: `tondo guide models`.

## The network

```tondo
import std.console
import std.net
import std.time

fn handle(connection: net.Stream): !net.NetError {
    for {
        match connection.readLine(timeout: time.seconds(30))? {
            some(line) => connection.write("echo {line}\n")?
            none => break
        }
    }
    connection.close()?
}

fn serve(listener: net.Listener) {
    for connection in listener {
        // A failure ends that connection only: dropped on purpose.
        _ = spawn detached handle(connection)
    }
}

fn main(): !net.NetError {
    let listener = net.listen("127.0.0.1", 0)?
    spawn detached serve(listener)
    let stream = net.connect("localhost", listener.address().port, timeout: time.seconds(5))?
    stream.write("hello\n")?
    console.println("{stream.readLine()?}")
    stream.close()?
    listener.close()

    let socket = net.bind("127.0.0.1", 0)?
    socket.sendTo("ping".bytes(), socket.address())?
    let (packet, from) = socket.receive(timeout: time.seconds(1))?
    console.println("{packet.length()} bytes from {from}")
}
```

- A server goes over its listener with `for`: with no descriptors left in the
  process it rests and goes on, where `accept()` fails at every call.
- `spawn detached` serves each connection in a task nobody waits for; a
  plain `spawn` in the loop would wait for each before the next (`W1013`).
- `connect` resolves the name and tries each address; `connectTls(host,
  port, trust: "ca.pem")` verifies the certificate, and `listen(host, port,
  tls: net.Tls.files("cert.pem", "key.pem"))` serves TLS. A protocol that
  starts plain and asks for TLS, as PostgreSQL's, goes on with
  `stream.startTls(host)`.
- Every call that waits takes its own `timeout:`; there is none otherwise.
  `reader()` and `writer()` give the connection as `std.io` streams.

## Limits on data from outside

What reads data from outside the program stops at a bound, and fails with
an error that says how to raise it. The bound is always `limits:`, a record
of the module named for it, changed from its `Default` with `with`:

```tondo
import std.console
import std.gzip
import std.json

fn main() {
    let deep = "[".repeat(200).concat("]".repeat(200))
    let deeper = json.JsonLimits.Default with { maxNestingDepth: 256 }
    console.println("{json.parse(deep).isErr()} {json.parse(deep, limits: deeper).isOk()}")   // true true

    let packed = gzip.compress("a".repeat(1000).bytes())
    match gzip.decompress(packed, limits: gzip.GzipLimits.Default with { maxOutputBytes: 100 }) {
        ok(data) => console.println("{data.length()} bytes")
        err(gzip.GzipError.TooLarge(most)) => console.println("more than {most} bytes")   // more than 100 bytes
        err(error) => console.println("{error}")
    }
}
```

- The error is its module's, holds the number (`TooLarge(Int)`, or the
  format's own error), and its text gives the code to write: "a line is
  longer than 1 MiB, the most `IoLimits.maxLineBytes` allows: raise it with
  `limits: io.IoLimits.Default with { maxLineBytes: … }`".
- A server, `app.listen(limits: http.ServerLimits.Default with { ... })`: a
  body of 10 MiB, a head of 64 KiB, 30 seconds for each to arrive. A
  client, `http.Client(limits: http.ClientLimits.Default with { ... })`: 2
  GiB of a response read whole. `request.limitBody(bytes)` and
  `response.limitBody(bytes)` change one.
- `readLine(limits: io.IoLimits...)` of a reader, a file and a stream: a
  line of 1 MiB. The line stays to be read: the same call with a larger
  bound gives it whole.
- `gzip.decompress` and `zstd.decompress`: 128 MiB decompressed.
  `archive.open` and `read`: 1 GiB inflated. `image.open` and `read`: 512
  MiB of pixels. A message of gRPC: 16 MiB, by `grpc.connect(limits:)` and
  by the `limits:` of what builds a service, as
  `greeter.greeter(impl, limits: grpc.GrpcLimits.Default with { ... })`.
- `maxNestingDepth`, 128 levels, in `json.JsonLimits`, `cbor.CborLimits`,
  `messagepack.MessagePackLimits`, `xml.XmlLimits`, `yaml.YamlLimits`,
  `protobuf.ProtobufLimits` and `graphql.GraphqlLimits`, and 64 in
  `toml.TomlLimits`. Each has a ceiling, what a task's stack holds, from
  2300 for JSON to 700 for XML; a value above it is refused with an error
  that gives the ceiling.
- No bound where the program reads as it asks: a response's `body()`,
  `lines()` and `events()`, `gzip.reader`, `zstd.reader`, `json.values`.
  Read what may be large that way, and raise a limit only for what must be
  held whole.

## Rules of a type

```tondo
import std.console
import std.json
import std.validate

pub type Signup = {
    @validate.Length(min: 3, max: 20)
    name: String
    @validate.Email
    email: String
    @validate.Min(18)
    age: Int
}

fn main() {
    match json.decode[Signup](r"""{"name": "al", "email": "x", "age": 12}""") {
        ok(signup) => console.println("welcome {signup.name}")
        err(error) => console.println("{error.violations}")
    }
}
```

- Reading checks the rules, from any format, a form, the command line or the
  arguments of an MCP tool: no value read from outside breaks them, and
  `request.json[T]()` answers `422` with each. `validate.check(value)`
  checks a value the program made, with all that it holds: a `priv` field
  too, a tuple's part under `t[0]` and a map's key under its entry,
  `byId[Id("long")]`. It does not see what a `Mutex` or a channel holds, nor
  what a `Ref` of what is not `Copy` refers to; and of a type that writes
  its own `reflect.Reflect` it asks what that gives in `reflectRules`, which
  a type with `Rules` must give, `E1908`.
- Whether a field is required is its type, `T` or `T?`, and a closed set of
  values is an enum; a rule on a field it does not fit is `E1908`.
- Rules the fields' annotations cannot say, between fields or on each
  element, go in `impl validate.Rules for Booking { fn violations(self):
  Array[validate.Violation] { ... } }`, with paths as `"end"`; reading and
  `validate.check` check them after the fields' rules, of a record, an enum
  or a newtype. An `impl` for `Range[Int]` gives them to that type alone,
  and to no other `Range[T]`.

## Secrets, passwords and signatures

```tondo
import std.console
import std.crypto

fn main(): !crypto.CryptoError {
    let stored = crypto.hashPassword("hunter2")             // Argon2id, to keep
    console.println("{crypto.verifyPassword("hunter2", stored)}")

    let key = crypto.SecretKey.generate()                    // AES-256-GCM
    let sealed = key.seal("card 4242".bytes(), context: "user 7".bytes())
    let opened = key.open(sealed, context: "user 7".bytes())?
    console.println("{String.fromBytes(opened) ?? ""}")

    let signer = crypto.PrivateKey.generate()                // Ed25519
    let signature = signer.sign("release 1.2".bytes())
    console.println("{signer.publicKey().verify("release 1.2".bytes(), signature)}")
}
```

- Nothing asks for a nonce, an IV or a mode: `seal` makes its nonce and
  `open` finds any change. A `SecretKey` and a `PrivateKey` are `@secret`:
  a log, a dump and the debugger show `<secret>`.
- `verifyPassword` also reads the bcrypt, PBKDF2 and Argon2 hashes other
  programs stored. `==` on bytes and digests takes the same time wherever
  they differ: comparing an HMAC with `==` is safe.
- `PrivateKey.fromPem` and `PublicKey.fromPem` read what OpenSSL writes;
  `crypto.certificates(pem)` reads certificates.

## Trees of files

```tondo
import std.console
import std.fs
import std.gzip
import std.path

fn main(): !fs.FsError {
    for entry in fs.walk("content")? {             // each directory before what it holds
        console.println("{entry.path}")
    }
    for page in fs.glob("content/**/*.{{md,markdown}}")? {
        let packed = gzip.compress(fs.readBytes(page)?)
        let name = path.relative("content", page) ?? page
        fs.writeBytes(path.join("public", "{name}.gz"), packed)?
    }
    let work = fs.createTemporaryDirectory()?      // the program removes it
    console.println(work)
    for changes in fs.watch(["content"])? {        // a batch once they settle
        console.println("{changes.length()} changed")
    }
}
```

A `fs.FileSystem` is a tree with the same operations on paths from its top:
`fs.disk("site")`, `fs.memory()`, `embed.files("theme")`, an archive's,
`tree.sub("content")`, or `fs.overlay(site, theme)`, which reads from the
first layer that has a path. A disk's tree, and each `sub` of it, keeps its
paths inside: a relative link that stays inside is followed, and an absolute
one, or one that leaves, is `PermissionDenied`. `app.files`, `set.addFiles`
and `archive.create` take one. `archive.create("site.zip",
fs.disk("public"))` and `archive.open(path)?.extract(into)` write and read
zip and tar. `extract` writes nothing through a link and drops the setuid,
setgid and sticky bits, and an archive whose paths or links would leave
`into`, or whose links lead nowhere, cannot use it. A tar's hard link is a
`File` entry whose `target` is the file it names: `extract` writes the
content once and links the names, and one to no file before it in the tar
stops it before anything is written. A tar's devices and FIFOs are not
read, and a zip entry marked as one of them gives a plain file. Of two
entries of one name, `readText`, `files` and `extract` take the last.

A `fs.File`, as `fs.open` gives, keeps what is written to it until it has 64
KiB, `flush()` or its close, and closes by itself once nothing holds it; as
`main` ends, also one that only a cycle of values still holds. `process.exit`
and a deadlock write what every open file still keeps, for as long as the disk
takes; what nobody takes for a second, as in a FIFO that nobody reads, is lost.
A panic nobody recovers or a signal may lose what a file still kept: `flush()`
what must be there.

`fs.walk(root, enter: entry => not entry.path.endsWith("/node_modules"))`
does not go into the directories `enter` refuses, and `skipUnreadable: true`,
of `walk` and `glob`, leaves out those that cannot be read.
`path.matches(pattern, path)` is the glob of `fs.glob`: `*`, `?`, `[a-z]`,
`{a,b}` and `**`. `fs.metadata` gives `modified`, `permissions`, `inode`,
`links`, `owner` and `group`; `fs.setPermissions(path, 0o755)`,
`fs.setModified`, `fs.createSymlink`, `fs.createLink` (a hard link),
`fs.readSymlink`, `fs.realPath` and `fs.space` do the rest.
`fs.createTemporaryFile(directory: dir, pattern: "report-*.json")` makes the
`*` random. A failure `fs.FsError` has no name for is `Host(errno)`, shown
as `os error 28: No space left on device`. `file.lock()`
waits for a file's lock and `file.tryLock()` does not; closing the file lets
it go. `gzip.writer(out)` and `gzip.reader(input)`
compress a stream of `std.io`, and `std.zstd` has the same functions. Their
`close()` closes them and lets go of the stream under them, which closes with
its last copy: a file the writer alone holds closes with it, and
`console.stdout()` stays open.

## Images

```tondo
import std.image

fn main(): !image.ImageError {
    let photo = image.open("photo.jpg")?              // turned as its EXIF says
    photo.fit(800, 600).save("photo-800.webp")?       // fits inside, never grows
    photo.fill(200, 200, anchor: image.Anchor.Top).save("avatar.jpg", quality: 80)?
    let size = image.info(photo.encode(image.Format.Png)?)?
    let wide = photo.resize(width: 1200)              // the height keeps the proportions
}
```

An image never changes: each operation gives a new one. `crop`, `rotate`
by multiples of 90, `flipHorizontal`, `grayscale`, `blur`, `overlay` for a
watermark, and `pixel` for a color; `image.blank(w, h, image.Color.hex("#ffffff")?)`
makes one. `image.exif(bytes)` gives a photo's `date`, `latitude`,
`longitude`, `camera`, `orientation` and every tag as text, or `none`.
`save` picks the format by the extension, and `quality`, 85
unless given, is that of JPEG and WebP; WebP at `quality: 100` has no
loss.

`adjust(brightness: 10.0, contrast: 20.0, saturation: -30.0, gamma: 1.2,
hue: 30.0)` changes the colors in the scales of Hugo's filters, and
`invert`, `sepia`, `sharpen`, `pixelate` and `opacity` do what they say.
`colors(3)` gives the colors that cover most of it, the most first.
`pixels()` gives the bytes, red, green, blue and alpha of each pixel, and
`image.fromPixels(width, height, bytes)` makes an image of them.

## Dates in time zones

`time.DateTime` is always UTC; a `time.ZonedDateTime` is what the clocks of
a zone show, with their offset:

```tondo
import std.console
import std.time

fn main(): !time.TimeError {
    let madrid = time.zone("Europe/Madrid")?
    let now = time.utcNow().inZone(madrid)
    console.println("{now}")                                        // 2026-10-29T13:05:00+01:00
    console.println(now.format("%-d de %B de %Y, %H:%M", locale: "es"))
    let meeting = madrid.at(year: 2026, month: 11, day: 2, hour: 9)?
    console.println("{meeting.utc()}")                              // 2026-11-02T08:00:00Z
    let read = time.parseZoned("02/11/2026 09:00", madrid, pattern: "%d/%m/%Y %H:%M")?
    console.println("{read == meeting} {time.parseDuration("1h30m")?}")       // true 1h30m0s
}
```

Patterns are `strftime`'s, `%Y-%m-%d %H:%M:%S`, and a literal one with a
directive that does not exist is a compile error. Names come from CLDR in
the language `locale` gives, never the system's. Zones come from the
system's tz database, and those it lacks from the copy in `tondo`;
`TONDO_ZONES=builtin` uses that copy always.

`addDays`, `addMonths` and `addYears` move along the calendar and keep the
clock's time, a month later than January 31 being the end of February;
`add(time.hours(3))` adds exact time and `later.since(earlier)` gives the
`Duration` between. `weekday()`, `dayOfYear()` and `isoWeek()` say where in
the calendar it is, and `"%G-W%V"` writes the week.

## Vectors

`std.simd` computes many numbers at once: a `simd.Vector128[Float32]` has
four lanes, and `+`, `-`, `*` and `/` work on each, with a number on either
side standing for every lane. `simd.Vector[T]` is the widest the processor
does well where the code runs, 4 `Float32` or 8 where it has AVX2, so a
loop steps by its `lanes()`:

```tondo
import std.console
import std.simd

fn main() {
    let values: Array[Float32] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]
    let lanes = simd.Vector[Float32].lanes()
    var total = simd.Vector[Float32].zero()
    var at = 0
    for at + lanes <= values.length() {
        total = total + simd.Vector[Float32].load(ref values, at: at) * 2.0
        at += lanes
    }
    let big = total.greater(simd.Vector[Float32].all(0.0))      // a mask: `<` gives one Bool
    console.println("{total.sum()} {big.count() == lanes}")     // 72.0 true
}
```

Lanes are `Int8` to `Int`, `UInt8` to `UInt`, `Byte`, `Float32` and
`Float`; integer lanes wrap. `simd.Vector128[Int32].of(1, 2, 3, 4)` writes
each lane of a vector of a fixed width; a `Vector[T]` has no `of`, as it can
have more lanes in a version for wider vectors: `all` and `load` make one.
For the same reason a `Vector[T]` lives only in locals, parameters and
results: a field, an array, an option or a closure keeps a `Vector128[T]`
or a `Vector256[T]`, or the lanes in an array (`E1120`). Comparisons are
methods, `less` and the others,
that give a mask; `store(mut into, at: i)` writes the lanes back, and
`sum`, `minLane` and `maxLane` combine them. `Vector256` and `Vector512`
work everywhere with the same results. On an x64 with AVX2 a `Vector256`
uses the processor's instructions of 256 bits, which
`simd.Vector256[T].accelerated()` tells: a release build compiles the
functions that use one, or a `Vector[T]`, for that level too, and the
processor picks.

## Time, logging and CSV

```tondo
import std.csv
import std.io
import std.log
import std.time

fn main(): !(csv.CsvError | time.TimeError) {
    let started = time.now()
    let logger = log.Logger(level: log.Level.Debug)
    let date = time.parseDateTime("2026-10-22T08:00:00+02:00")?
    logger.info("starting", ["date": "{date}"])
    for record in csv.records(io.reader("name,age\nada,36\n")) {
        let row = record?
        logger.debug("row", ["name": row["name"] ?? ""])
    }
    logger.info("done", ["took": "{started.elapsed()}"])
}
```

A logger put in `log.Context` is the one `log.info(...)` and the other
functions of `std.log` write with, everywhere below: `with log.Context {
logger: some(log.Logger(format: log.Format.Json)) }` at the start of
`main`.

## Watching a running program

A program started with `TONDO_DIAGNOSTICS=1` can be watched; without it,
it pays nothing for it. `tondo ps` lists those running; `tondo counters
app` (a name or a process ID) shows theirs every second: memory, the cycle collector,
tasks, workers, calls of C, sockets, files, HTTP requests, CPU. `--json`
writes a line per second for a script or a model. A program adds its own:

```tondo
import std.diagnostics

fn handle(order: String) {
    diagnostics.counter("orders").add()
    diagnostics.gauge("last order size").set(order.length())
}

fn main() {
    handle("two books")
}
```

A name gives the same counter from any task, so nothing is passed around.
A `Counter` only grows (its rate shows per second); a `Gauge` goes up and
down.

`tondo trace app --duration 10`, or `tondo trace -- app.to` from its start,
records what the tasks do: `app-<pid>.json`, a timeline for
https://ui.perfetto.dev with each run of a task and where it waited, and
`app-<pid>.folded`, a CPU profile, one stack a line with its samples, which
shows where the time goes.

A program profiles itself with `std.profile`, as a continuous profiler
does: `let cpu = profile.startCpu()`, then `cpu.stop().pprof()`, the bytes
of a pprof file, or `cpu.period()` each minute as sampling goes on;
`profile.memory().since(last)` sends what was allocated since the last
one; `startCpu(every: time.milliseconds(10))` and the `every` of the
others set how often they sample; `profile.startMemory()` and
`profile.memory()`;
`profile.tasks()`; `profile.startBlocking()` and `profile.blocking()`, where
tasks wait for others; `profile.startContention()` and
`profile.contention()`, where locks others waited for are let go.
`profile.withLabels(["endpoint": path], () => handle(request))` labels the
samples of its work, and of the tasks it starts, so a profile divides the
time by them; `let previous = profile.setLabels(...)` and
`defer previous.restore()` do it when start and end are different calls.
`diagnostics.metrics()` gives the counters `tondo counters` shows, to send
where the program wants, and `diagnostics.stack()` the frames of the task
that asks.

`tondo profile -- app.to` (or `tondo profile app --duration 10`) writes
`app-<pid>.cpu.pprof`, a profile with the function and line of every frame
for `go tool pprof`, speedscope or Datadog; `--memory` profiles what it
allocates and holds, `--tasks` where its tasks wait. `tondo profile show
<file>` gives the functions that take the most, `--lines` the program's
lines with their code, `--html flame.html` a flame graph, `--json` data:

```text
     flat  flat%       cum   cum%  line
     94ms  64.4%      94ms  64.4%  busy.to:14 in words  total += text.split(" ").length()
     45ms  30.8%      45ms  30.8%  busy.to:13 in words  let text = "word {i} and more words"
```

`tondo dump app` writes `app-<pid>.dump.json`: every task, where it waits or
runs, where it was spawned, the locks it holds and the fields of its
contexts a `with` set, the counters, and the
live memory by where it was allocated. `tondo dump read <file>` shows it
(`tasks`, `task <id>`, `heap`, `--json`). A program that panics, crashes or
deadlocks leaves its dump, with its values, and its error output says where:
in `~/.cache/tondo/dumps`, which keeps the latest 20 and only its user can
read, or in `TONDO_DUMP=<dir>`; `TONDO_DUMP=off` leaves none. It costs nothing
until the program falls. The dump
of a `--debug` build has every object: `objects` by type and what keeps the
most alive, and `object <address>` with what holds it, `task 1 -> Map[...] ->
String`. In any build, `heap` gives the live memory by site and by type, from
samples; `TONDO_HEAP_RATE=4096` takes more of them.

A dump keeps the bindings of every frame of every task, in any build, so a
service that fell in production has them too: there a binding the code no
longer needed may be gone, and on macOS a task that waits shows only what was
on its stack.
`tondo dump read
<file> locals [<task> [<frame>]]` shows them, and `print user.name` a part,
as the editor does when it opens a dump. `tondo dump diff <a> <b>` says what
changed between two dumps of a program. A dump keeps the first 4 KiB of a value and a
`hash` of the whole: one that changed after that start is among them, with `past` in the
JSON, and with `unknown` where nobody can tell, as of a value too deep to be written whole
or of a dump from before the hashes. With `TONDO_DUMP_WHEN=every=5m`, or
`memory=512m`, `memory=90%` of its cgroup's limit, which the kernel kills it at
without a dump, `stall=30s` with work and nothing moving, `request=5s` for a slow
request, `cpu=90`, `keep=10` and `size=1g`, with room for one more while it is written, a program dumps by itself,
and `tondo dump trend <dir>` says what keeps growing over those dumps: a leak
by the line that makes it, or tasks piling up in one place; its `memory held`
is the heap's, and `memory regions` what regions hold. With `TONDO_DUMP`, `kill -QUIT` asks for a dump and
the program goes on. `TONDO_DUMP_COMMAND` is a shell command that takes each
dump away, with its path in `TONDO_DUMP_FILE`, before a container disappears
with it. `tondo dump group <dir>` says how many failures a directory of dumps
is, by their signature, with the commit each was first seen at, `tondo dump report
<file>` makes one page of a dump, and `tondo dump redact <file> <output>` one to
share, with where each task was and nothing the program held.

A program that dies with no dump left, as one killed by the system or with
`TONDO_DUMP=off`, may leave a
core of the system, on Linux or macOS, where it needs `--executable`. `tondo dump read <core> stacks` reads it as a dump,
with the program where the core says, and `tondo dump core <core> --executable
<file> --output <path>` writes the dump, for a program that is somewhere else: the
signal, where every task and thread was and what it waited for, even in a build
with `--strip`, and the values the optimizer left, your own types too, with
`@secret` kept. `tondo dump core <pid>` takes one out of systemd, and in `core_pattern`,
`|/usr/bin/tondo dump core - --output /var/dumps/%e-%p.dump.json` leaves a dump of
each crash instead of a core.

`tondo dump serve <dir>` shows the failures of a directory as a page on this machine,
up to date as dumps come, each opening its report.

`tondo dump test <file>` turns a failure into a test: it calls the innermost function
of the task that failed whose arguments the dump has, with those values, in the
module's test file, and says whether it fails the same way. A build with `--debug`
keeps them all; a release build, what the optimizer left. `--frame <n>` picks the
function. It runs where the program's sources are, writes the test below that
directory, and fails if the dump names a file outside it.

`tondo dump read <file> why` says what went wrong as far as the dump can tell:
tasks that wait for each other, those that hold others up, the longest wait,
many tasks in one place, the oldest requests, where the memory is. `stacks`
groups the tasks by their stack, `requests` lists the HTTP and gRPC requests in
flight, `events` what the program did last, and `find <text>` looks for a user
or request in every value.
`tondo blocked <pid|name>` shows who waits for whom in a running program: the
tasks that wait for a lock, a channel, a task or a group to end, in a `select`,
a semaphore, a barrier or an `updateWhen`, for a place of a `tasks.limit`, for a
context's initial value or for its turn at a `json.Reader` or a writer of a
stream that another task uses, and those whose wake was lost. Of such a turn it
does not say who has it, which would cost a write at every token. With
`TONDO_WAKES=1` in its environment each comes with its last waits and wakes. For
a task that waits for time or input, take a dump: `tondo dump read <file> tasks`
has them all.
`tondo logpoint <pid|name> app.to:12 "order {order.id}"` says what a line holds
each time it goes by, without stopping the program or a new build, up to
`--max 100` times, and with `--if "order.total > 100"` only when that holds: on
Linux, with `TONDO_DIAGNOSTICS=1`. Each time pauses that
task while a copy of the process shows the values, so it is for a line that runs
now and then, and a loop that calls nothing has no place for it.

An executable keeps where its sources came from: the repository and commit of
the program and of each dependency, without credentials, and a hash of each
file. `tondo source <file> --from <dump>` looks for the file here and in the
cache. For a trusted build, add `--fetch-sources` to `tondo source` or `tondo dap`
to let Git use your credentials with the repositories the build names. The
editor setting is `tondo.fetchSources`. A cached or downloaded file must match
the build's hash. A dump frame shows only the name of a local file the build
does not list. A dump, a recording or an
executable may come from another machine, so `tondo` opens only the names of
files a build gives, relative and with no empty, `.` or `..` part, and reads them
below their directory without following a link out of it. A program that runs
here, launched or attached by the debugger, gives its names as they are.
`tondo build --no-source-links` keeps none of it. `[source] url` in `tondo.toml`
says how a host that is not GitHub, GitLab, Bitbucket, Gitea, Forgejo or Azure
DevOps links to a line.

A program with `TONDO_DUMP`, in the debugger or with `TONDO_LOCK_ORDER=1` notes
the order its tasks take locks in, and says when two are taken in both, a deadlock
that did not happen yet; `tondo test --lock-order` fails the test that does it.

Safe code has no data races, but an update can be lost: `let seen = cell.get()`,
then `cell.set(seen + 1)`, while another task writes in between. The compiler warns
of it (`W1016`), and `tondo test` warns of what it sees happen, in the test that did
it: read and write in one `update`, or with `compareExchange`.

`@secret` on a field, or before a `type`, makes the tools show `<secret>` for
its values: dumps, the debugger and its parts, and the `Display` the
compiler gives a record, an enum or a `@secret` newtype. The rest of the program sees the value:
an `impl Display` written for it, JSON and `==`. On a type it goes with the
value; on a field it holds there only, so a binding it was copied to shows it:
for a password or a token, prefer `@secret type Token = String`. A text that has to carry it
says so, `"Bearer {token.value}"`: `"Bearer {token}"` sends `<secret>`. A recording
still keeps the bytes the program read. `TONDO_DUMP_VALUES=off` in the program's
environment leaves every value out of its dumps.

## Debugging

`tondo debug app.to` builds it with `--debug` (unoptimized, with a probe at
each line; a build without it has none) and stops before `main`. Commands,
one a line, typed or piped, `--json` for a line of JSON each:

```text
break app.to:12 if count > 3    stop where line 12 starts, when count > 3
break app.to:12 hits 5          the 5th time (or >= 5, % 5)
break app.to:12 request /orders only in the tasks of that request
break app.to:12 log at {i}      write it there, and go on
continue | step | next | finish run, into calls, over them, out
locals | print user.name        the bindings, or a part of one: items[2], map["k"]
children user | stack | frame 1 a value's parts, the calls, a caller's bindings
context                         the task's contexts, and the `with` that set each field
set count 3 | catch none        change a binding; do not stop at panics
tasks | task 2 | blocked | cancel 2 | pause | delete 1 | quit
break on spawn | send | receive | lock | request | recover | wait 100
```

In a value, `...` is a cell that refers to itself, where it comes again: the nearest
`Ref` around it, or the nearest `sync` cell for one of those; `...2` is the second. And
`<more>` is where it goes on past what is shown, as where one `debug.View` gives a
value with another without end: `why` and `origins` name no line for
one with that, as what changed there is not known, but do for a part of it that has none.
A line's causes and the report of a failed run say so where they come to one.

`tondo requests <pid|name>` follows the HTTP and gRPC requests of a running
program, those in flight and the last 32 answered: which tasks each one went
through, what they started and waited for, where, and how long. A task works for
the request of the task that started it. `dump read <file> requests` shows the
same of a dump, and in an editor the view *Tondo Requests* of the debugger, where
each thread says the request it works for. `why` says what holds each one up.

A Release build that runs with `TONDO_DIAGNOSTICS=1`, on Linux, is debugged too:
`tondo debug <pid|name>`, `attach` in an editor, or `debug_start`. A breakpoint
stops only the task that reaches it, for 300 seconds at most, and the rest of the
program goes on; what the program printed before it is out by then, unless
nobody reads a full output; the stack, `locals`, `print` and `children` show it
as it was there, `next`, `step` and `finish` go on line by line, `continue`
lets it go, and `pause` gives a picture of the program, which goes on, so what
it printed may not be out yet. What needs probes says so.

In a live build, `tondo debug app.to --live`, a condition is compiled, and
may call the program's code: `break app.to:12 if isLate(order)`. One that
panics does not hold, and the debugger says so the first time. `reload`
compiles the condition for the new code and brings it in with it, so that no task passes
the line without it, and says which condition no longer compiles. `call
isLate(order)` calls it from a stop, and in a replay it runs in a copy of the
process that ends with the call, so that nothing it does changes the run.

`tondo run --record rec app.to` records a run, on Linux and macOS: its time, input,
files and random numbers, and the order of its tasks; `tondo debug --replay
rec` runs it again, the same each time, without touching the world, to debug
a failure that happened once. There `back`, `reverse` and `why total` go back
to the whole program as it was: a line back, the last breakpoint's stop, or
the line that gave `total` its value, in whichever function or task changed
it, as a method with `mut self` or another task through a `sync.Mutex`. The
network, processes, `fs.watch` and the profiler's samples are recorded
too; a child does not run again in the replay, so what it wrote straight to
the terminal does not show, but a child that is a debug build of Tondo
records its own run, which `follow` in the replay names to replay it. A panic or
a deadlock says where the run left its dump, and the replay leaves no other. A
run that a signal ended, or the end of the time its cleanups had, replays to that
place and ends with the same status, or stops there under the debugger, or in
a query says so and ends. One that `exec` made another program replays to that `exec`,
with status 0, and starts nothing. C
runs again in a replay, its threads too, and each of their calls to the
program waits for its place in the recording: C that depends only on what it
is given replays the same, but what it reads by itself from its threads, before `main`
or after it is read again and not recorded. There, any call but one that only reads,
prints or is of the process's own memory, pipes and threads ends the replay before it is
made, and the replay names it; what C stores there in a file it mapped stays in that map.
What the program's own thread does in C to files, to other processes or to the system
is given back like the rest, and nothing is done; a call of these that a recording does
not have, as `shm_open` or `mount`, ends the replay before it is made, and the replay
names it. What C reads of its standard input by `scanf` or `getchar` is read again: give
the replay the same input. A signal that C sends its own program runs C's handler in the
replay too. One from outside, as that of a child that ends, does not come: a replay in
which C sleeps until it says so after 30 seconds, and waits on. A file the program
maps, as SQLite does with a WAL, is kept as it was when it was mapped: the replay does
not see what another process, a `write`, an `mremap` or another map of the same file
changes in the map later, and at a map of a device, of shared memory or of over 256 MB,
or at a `madvise` that lets go of a private one's pages, it ends, saying so. `origins
total` gives the whole chain at once: the line that gave `total`, what that line read
and where each came from, back to what the program read. `tondo debug --compare good
bad` takes two recordings
of the same build, as a run that passed and one that failed: it gives the
first line where a task of one goes where the same task of the other does
not, what differs just before, and where that came from, following only the
values that differ, and of those only what that line reads, since that is
what decided: a clock that differs in every run is listed apart. `tondo test
--record rec --repeat 50` does it by itself for a test that passes and fails.
A recording holds the whole environment of the run, with any token in it, and
what the program read, so only its user can read the directory it makes, and
those files in one that was there: look at its `run.json` before sharing it. It keeps the program's sources, so the
directory replays the same on another machine of the same system, as one
CI uploads; with `--static`, on Linux, it does not depend on that machine's
C library either. Recording again into a directory replaces the recording there.

For a program that runs for days, `tondo run --record rec --last 5m app.to`
keeps only the end of the run: every half of that time the program leaves a
sleeping copy of itself, with `fork`, and what is older goes. When the run
fails, the oldest copy waits for an hour after it, or what `--hold 2h` says, and
`tondo debug --replay rec` starts from it, with all of the above over those minutes. The copies live on
that machine, so to take a recording elsewhere, as from CI, record it whole;
its calls are compressed. A run that goes well keeps
nothing, and one with threads of C is kept whole; from when it maps a file or shared memory, as
SQLite does with a WAL, all that follows is kept too, with no more copies. A run that fails also
leaves `report.txt` in the directory: where it ended and what its frames held;
not when what is kept took the processor for over twice `--last` and over 10
seconds, as making it replays all of that.

A debug build has DWARF, on Linux and macOS, so gdb and lldb stop at `app.to:12` and
name lines in their stacks; `tondo dump plugin lldb` (or `gdb`) writes a
`tondo` command for them that shows the stopped program's tasks and memory,
and with `tondo locals` and `tondo print user.name` the selected frame's
bindings, as `tondo debug` shows them.

`disassemble` shows the instructions around where a frame is, by line; in
the editor, *Open Disassembly View* does, and *View Binary Data* on a binding
shows its bytes, which a live program lets you change.

`locals` shows what the code where it stopped can use: its bindings, what a
closure captured, and those of the functions it is written in whose frames
are below it, marked with which: a closure's maker, a test's suites.
`context` shows every context of the program, and where each field was set.

A panic that no `recover` stops stops the debugger where the program's code
panicked, before it unwinds. When
one task stops, all stop at their next line, and go on together.
`tondo dap` is the same debugger for an editor (Debug Adapter Protocol).

## Live builds

`tondo run app.to --live` runs a live build, whose code changes while it
runs: after an edit, `tondo reload app` puts the new code in, keeping the
program's state, and says which functions changed. `tondo run app.to
--watch` does it whenever a file is saved. Calls that start afterwards run
the new code, closures made before included, and a call already running
moves to it at its next statement, with its values: a loop in `main` goes on
with the new body. A loop that never ends takes the change too: what the new
code needs and the call already passed runs as it moves, a new `let`, `var` or
`defer`, or one of another type, and so does a `let` written anew above the
loop, but not in a block that was over by then; a `var` keeps its value, and
reload says what ran again. Where a call
cannot move yet, as inside a `lock`, it stays on the old code until another
statement, and reload says which lines and why; so does one whose new `let`
may wait, as it starts a task or calls a function or a function value that may
wait, since nothing there would see that wait cut short; and so does one that
may have given away a binding the new code reads, as a `Sender` passed to a
function: the change takes effect at the next call. A task waiting for a
place of a limit stays on the old code until it has it. Under `--watch` a
panic does not end the program: the task waits, and when a fix is saved the
function that panicked starts
again from its caller's statement, with all the caller has. `tondo eval <pid|name>
"total(order())"` says what an expression gives in the running program, on the code
as it is now, with the bindings of a task a panic holds, and `tondo values <pid|name> app.to` what each line left the last time
it ran; an editor shows that beside the lines. Neither stops anything. A type may gain or lose
fields and variants: the values running calls hold convert as the calls
move, their parameters included, and what goes back to their callers, a
result or a value lent, converts back, field by field, a new field starting
with its default or empty (0, `""`, `[]`, `none`), or a context's with its
initial value, and a number of another
numeric type converting as `T(x)` does, and a field, a variant or a type
renamed keeping its values; reload says what it did to them. Closures follow
too, when another closure comes before them or what they capture changes
shape; one that captures now what it did not, by its name, has no value for
it and goes on with its old code. What a `Ref`, a channel or a `Mutex` holds converts once, in place,
while every task stops where a statement starts: a task waiting for a channel, a lock
or a line starts that statement again with the new code. Reload refuses, and
`--watch` starts the program again, when a statement may still use what they
hold with the old code after a wait it cannot end, as reading a file or a
spawn's wait for a place, or when a task holds the lock; write such a wait
in a `let` statement of its own. It refuses too when a call, a closure or a
function taken as a value that cannot move would read them later, and says
which and why. A value kept in a task or a `std.sync`
collection does not convert. A reload waits for the program to take the
change in, however long that takes; after one killed as it waited, the next is
refused, as what the program runs is not known: start it again. Old code is never freed, and a call that moves
leaves its old frame below it: each reload takes a little memory, and each
move one frame of stack, which only reloading in the middle of very deep
recursion notices. Under `tondo
debug --live app.to`, `reload` works where the program stopped: edit the
function, reload, continue; or `restart`, which runs the stopped function
again from its first line, with its new code. Stopped in the middle of a
statement, it says at which lines the function can restart; at a panic, it
asks for the `reload` of a fix first.
