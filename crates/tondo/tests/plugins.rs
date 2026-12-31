//! Typed plugins (standard library 14.48): one implementation of a
//! contract offered by a library and by a program, each method called both
//! ways with the same results, from several tasks at once; a plugin that
//! panics, one that ends in the middle of a call, one that ends with the
//! last copy of its value, and one built against another contract.

mod common;

use std::path::{Path, PathBuf};

fn tondo(dir: &Path, args: &[&str]) -> (String, String, i32) {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(dir).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.code().unwrap_or(-1))
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/api")).unwrap();
    dir
}

const CONTRACT: &str = r#"import std.plugin

pub type Note = { text: String, loud: Bool }

pub enum Refusal {
    Busy
    Rude(String)
}

/// What greets.
@plugin.Contract
pub trait Greeter {
    fn greet(self, name: String): String ! plugin.Error
    fn note(self, note: Note, times: Int): Array[String] ! (Refusal | plugin.Error)
    fn quit(self): !plugin.Error
}
"#;

const PROGRAM: &str = r#"import greet.api
import std.console
import std.env
import std.ffi
import std.fs
import std.plugin
import std.process
import std.time

type Polite = {}

impl api.Greeter for Polite {
    fn greet(self, name: String): String ! plugin.Error {
        if name == "?" { "{env.processId()}" } else { "good morning, {name}" }
    }

    fn note(self, note: api.Note, times: Int): Array[String] ! (api.Refusal | plugin.Error) {
        if times > 3 {
            fail api.Refusal.Rude("too many")
        }
        if times < 0 {
            panic("a negative count")
        }
        [if note.loud { note.text.toUpper() } else { note.text }].repeat(times)
    }

    fn quit(self): !plugin.Error {
        process.exit(0)
    }
}

@plugin.Export
fn greeter(): impl api.Greeter {
    Polite {}
}

/// Whether the system has the library at `path` loaded, as `dlopen` with
/// `RTLD_NOLOAD`, which is `noLoad`, says.
fn loaded(path: String, noLoad: String): Bool {
    let program = ffi.Library.program()
    match unsafe { program.function[extern fn(ffi.CString, ffi.CInt): Pointer[UInt8]]("dlopen") } {
        ok(open) => unsafe { open(path, if noLoad == "16" { 18i32 } else { 6i32 }).address() } != 0
        err(_) => true
    }
}

/// Every method, and many calls at once, of a plugin however loaded.
fn calls(plugged: api.GreeterPlugin) {
    console.println("{plugged.greet("Ada")}")
    console.println("{plugged.note(api.Note { text: "hi", loud: true }, 2)}")
    console.println("{plugged.note(api.Note { text: "hi", loud: false }, 5)}")
    console.println("{plugged.note(api.Note { text: "hi", loud: false }, -1)}")
    var group = Group[String ! plugin.Error]()
    for index in 0..16 {
        group.add(spawn plugged.greet("caller {index}"))
    }
    match group.waitOrCancel() {
        ok(answers) => console.println("{answers.length()} answers, the last {answers[15]}")
        err(error) => console.println("{error}")
    }
}

fn main() {
    let args = env.args()
    match args.get(0) ?? "" {
        "--serve" => {
            _ = api.serveGreeter(Polite {})
            // Only once the other side has closed.
            _ = fs.writeText(args[1], "ended")
        }
        "--library" => {
            match api.GreeterPlugin.load(args[1]) {
                ok(plugged) => calls(plugged)
                err(error) => console.println("{error}")
            }
            // The library went with the last copy of its plugin.
            if args.length() > 2 {
                console.println("loaded {loaded(args[1], args[2])}")
            }
        }
        "--program" => {
            let program = process.command(args[1], "--serve", args[2])
            match api.GreeterPlugin.start(program) {
                ok(started) => {
                    calls(started)
                    match started.quit() {
                        ok(_) => console.println("quit")
                        err(error) => console.println("{error}")
                    }
                }
                err(error) => console.println("{error}")
            }
            // The plugin ended when its last copy went.
            console.println("{fs.readText(args[2]) ?? "running"}")
        }
        "--cleanup" => {
            let (ready, readies) = channel[Unit](1)
            spawn detached asksAsItEnds(process.command(args[1], "--serve", args[2]), ready)
            _ = readies.receive()
        }
        "--cut" => match api.GreeterPlugin.start(process.command(args[1], "--serve", args[2])) {
            ok(started) => cut(started)
            err(error) => console.println("{error}")
        }
        _ => console.println("--serve, --library or --program")
    }
}

/// A call cut in the middle of its request, which is more than a pipe takes
/// of a plugin that is stopped, and then one that it answers.
fn cut(plugged: api.GreeterPlugin) {
    let pid = plugged.greet("?") ?? ""
    signaled("STOP", pid)
    // Time is what is under test: nothing but its end ends this call.
    let stopped = within time.milliseconds(200) {
        plugged.greet("x".repeat(4 * 1024 * 1024))
    }
    signaled("CONT", pid)
    console.println("cut {stopped.isErr()}")
    console.println("{within time.minutes(10) { plugged.greet("Ada") }}")
}

fn signaled(signal: String, pid: String) {
    _ = process.shell("kill -{signal} {pid}").run()
}

/// Asks a plugin once `main` returned: one it had, and one it starts then.
fn asksAsItEnds(program: Command, ready: Sender[Unit]) {
    let had = api.GreeterPlugin.start(program)
    defer {
        _ = within time.minutes(10) {
            console.println("had {asked(had)}")
            console.println("started {asked(api.GreeterPlugin.start(program))}")
        }
        spawn detached asksInTheLast(2, program)
    }
    ready.send(())
    time.sleep(time.hours(1))
}

/// Asks one that it starts in the third round of the end.
fn asksInTheLast(round: Int, program: Command) {
    defer {
        if round < 3 {
            spawn detached asksInTheLast(round + 1, program)
        } else {
            _ = within time.minutes(10) {
                console.println("last {asked(api.GreeterPlugin.start(program))}")
            }
        }
    }
    time.sleep(time.hours(1))
}

fn asked(plugged: api.GreeterPlugin ! plugin.Error): String {
    match plugged {
        ok(polite) => "{polite.greet("Ada")}"
        err(error) => "nothing: {error}"
    }
}
"#;

/// What `calls` prints of a plugin however loaded.
const CALLS: &str = "ok(good morning, Ada)\nok([HI, HI])\nerr(Rude(too many))\nerr(the plugin panicked: a negative count)\n\
                     16 answers, the last good morning, caller 15\n";

/// Builds the project in `dir` as a program and as a library.
fn built(dir: &Path, api: &str) -> (PathBuf, PathBuf) {
    built_with(dir, api, PROGRAM)
}

fn built_with(dir: &Path, api: &str, program: &str) -> (PathBuf, PathBuf) {
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"greet\"\n").unwrap();
    std::fs::write(dir.join("src/api/api.to"), api).unwrap();
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let (_, err, status) = tondo(dir, &["build", "--output", "app"]);
    assert_eq!(status, 0, "{err}");
    let (_, err, status) = tondo(dir, &["build", "--library", "--output", "lib"]);
    assert_eq!(status, 0, "{err}");
    let library = if cfg!(target_os = "macos") { "libgreet.dylib" } else { "libgreet.so" };
    (dir.join("app"), dir.join("lib").join(library))
}

fn run(program: &Path, args: &[&str]) -> String {
    let output = common::command(program).args(args).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_contract_crosses_to_a_library_and_to_a_program_alike() {
    let dir = scratch("plugins-both");
    let (app, library) = built(&dir, CONTRACT);
    let calls = CALLS;
    let no_load = if cfg!(target_os = "macos") { "16" } else { "4" };
    // macOS keeps an image with thread-local variables loaded, and musl
    // never unloads one.
    let loaded = cfg!(any(target_os = "macos", target_env = "musl"));
    assert_eq!(run(&app, &["--library", library.to_str().unwrap(), no_load]), format!("{calls}loaded {loaded}\n"));
    let marker = dir.join("ended");
    let started = run(&app, &["--program", app.to_str().unwrap(), marker.to_str().unwrap()]);
    assert_eq!(started, format!("{calls}the plugin is gone\nrunning\n"), "the plugin that quits mid-call");
    // A plugin that goes with the last copy of its value has ended by then.
    let mut quiet = PROGRAM.replace(
        "match started.quit() {\n                        ok(_) => console.println(\"quit\")\n                        err(error) => console.println(\"{error}\")\n                    }",
        "_ = 0",
    );
    quiet = quiet.replace("        _ => console.println(\"--serve, --library or --program\")", "        _ => {}");
    std::fs::write(dir.join("src/main.to"), quiet).unwrap();
    let (_, err, status) = tondo(&dir, &["build", "--output", "app"]);
    assert_eq!(status, 0, "{err}");
    let ended = run(&app, &["--program", app.to_str().unwrap(), marker.to_str().unwrap()]);
    assert!(ended.ends_with("ended\n"), "{ended}");
}

/// The export runs inside a C entry. Its panic must reach load as an
/// error and leave the caller able to load the library again.
#[test]
fn a_panic_before_the_plugin_offers_its_contract_fails_the_load() {
    let dir = scratch("plugins-export-panic");
    let program = PROGRAM
        .replace(
            "    Polite {}\n}",
            "    unavailable()\n}\n\nfn unavailable(): Polite {\n    panic(\"no greeting yet\")\n}",
        )
        .replace(
            r#"        "--library" => {"#,
            r#"        "--load-twice" => {
            for _ in 0..2 {
                match api.GreeterPlugin.load(args[1]) {
                    err(plugin.Error.NotLoaded(why)) => console.println(why)
                    _ => panic("expected NotLoaded")
                }
            }
            console.println("loaded {loaded(args[1], args[2])}")
        }
        "--library" => {"#,
        );
    let (app, library) = built_with(&dir, CONTRACT, &program);
    let no_load = if cfg!(target_os = "macos") { "16" } else { "4" };
    let loaded = cfg!(any(target_os = "macos", target_env = "musl"));
    let said = run(&app, &["--load-twice", library.to_str().unwrap(), no_load]);
    assert_eq!(said, format!("no greeting yet\nno greeting yet\nloaded {loaded}\n"));
}

/// The rest of a request whose call was cancelled in the middle of its write
/// still goes, so that the next one starts where the plugin reads one.
#[test]
fn a_call_cut_in_its_request_leaves_the_next_one_whole() {
    let dir = scratch("plugins-cut");
    let (app, _) = built(&dir, CONTRACT);
    let marker = dir.join("ended");
    let said = run(&app, &["--cut", app.to_str().unwrap(), marker.to_str().unwrap()]);
    assert_eq!(said, "cut true\nok(good morning, Ada)\n");
}

/// Once `main` returned, a cleanup still has the plugin it had, as what reads
/// its answers is cancelled after the task that started it, and one that it
/// starts there. One started in the last round of the end (language 11.11) has
/// nobody to read them, and its calls say so rather than wait.
#[test]
fn a_cleanup_asks_the_plugin_it_had_as_the_program_ends() {
    let dir = scratch("plugins-cleanup");
    let (app, _) = built(&dir, CONTRACT);
    let ended = dir.join("ended");
    let asked = run(&app, &["--cleanup", app.to_str().unwrap(), ended.to_str().unwrap()]);
    let answered = "ok(good morning, Ada)";
    assert_eq!(asked, format!("had {answered}\nstarted {answered}\nlast err(the plugin is gone)\n"));
}

#[test]
fn a_library_offers_its_plugin_whatever_its_module_declares() {
    // The entries the toolchain writes go in the module of `@plugin.Export`,
    // which declares every name they bound before.
    let dir = scratch("plugins-names");
    let names =
        ["bytes", "length", "input", "inputLength", "output", "outputLength", "implementation", "method", "given"];
    let declared: String = names.iter().map(|name| format!("\nfn {name}(): Int {{\n    1\n}}\n")).collect();
    let used = format!("\npub fn declared(): Int {{\n    {}\n}}\n", names.map(|name| format!("{name}()")).join(" + "));
    let (app, library) = built_with(&dir, CONTRACT, &format!("{PROGRAM}{declared}{used}"));
    assert_eq!(run(&app, &["--library", library.to_str().unwrap()]), CALLS);
}

#[test]
fn a_plugin_of_another_contract_is_refused() {
    let dir = scratch("plugins-other");
    let (app, _) = built(&dir, CONTRACT);
    // The plugin built against a note with one field more.
    let other = scratch("plugins-other-plugin");
    let (plugin, library) = built(&other, &CONTRACT.replace("loud: Bool }", "loud: Bool, color: String = \"red\" }"));
    let refused = "the plugin is of another contract: this program expects `greet.api.Greeter`, and the plugin offers \
                   `greet.api.Greeter` of other methods or types: their fingerprints differ\n";
    assert_eq!(run(&app, &["--library", library.to_str().unwrap()]), refused);
    // The same methods, fields or cases in another order, which `tondo api
    // --diff` says that break who has a plugin, though all of it compiles.
    let quit = "    fn quit(self): !plugin.Error\n";
    let greet = "    fn greet(self, name: String): String ! plugin.Error\n";
    for ordered in [
        CONTRACT.replace(quit, "").replace(greet, &format!("{quit}{greet}")),
        CONTRACT.replace("text: String, loud: Bool", "loud: Bool, text: String"),
        CONTRACT.replace("    Busy\n    Rude(String)\n", "    Rude(String)\n    Busy\n"),
    ] {
        assert_ne!(ordered, CONTRACT);
        let (_, library) = built(&scratch("plugins-other-order"), &ordered);
        assert_eq!(run(&app, &["--library", library.to_str().unwrap()]), refused, "{ordered}");
    }
    let marker = dir.join("ended");
    assert_eq!(
        run(&app, &["--program", plugin.to_str().unwrap(), marker.to_str().unwrap()]),
        format!("{refused}ended\n")
    );
}
