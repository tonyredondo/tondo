//! A program's terminal (standard library 14.32): `cli.Terminal` takes it
//! and gives it back however the program ends and around Ctrl-Z and `fg`,
//! its keys and its sizes reach the program, and the questions of `std.cli`
//! ask in its mode. Each program runs on a pseudo-terminal of its own, as
//! on a person's.

mod common;

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PROGRAM: &str = r#"import std.cli
import std.console
import std.env
import std.ffi
import std.fs
import std.gzip
import std.io
import std.process
import std.time

fn main(): Unit ! (cli.TerminalError | fs.FsError | io.IoError) {
    match env.args().get(0) ?? "" {
        "keys" => pressing()?
        "handled" => handled()?
        "screen" => drawing()?
        "elsewhere" => elsewhere()?
        "lost" => lost()?
        "waits" | "fails" | "late" | "panics" | "exits" | "stops" => waits(env.args()[0])?
        "secret" => console.println("got {cli.secret("Password")}")
        "raw" => raw()?
        "again" => again()?
        "cancelled" => cancelled()?
        "interrupted" => interrupted()
        "opened" => opened()?
        "behind" => behind()
        "back" => back()?
        "computes" => computes()?
        "live" => living()
        "search" => {
            let drinks = ["tea", "coffee", "water", "cocoa"]
            console.println("found {drinks[cli.choose("Find", drinks, search: true)]}")
            let picked = cli.chooseMany("Pick", drinks, search: true)
            console.println("picked {picked}")
        }
        "leaving" => {
            let (ready, readies) = channel[Unit](1)
            spawn detached asksAsItEnds(ready)
            _ = readies.receive()
        }
        "last" => {
            let (ready, readies) = channel[Unit](1)
            spawn detached asksAtTheLast(1, ready)
            _ = readies.receive()
        }
        "sizes" => {
            // Only a change of size can wake it: no deadlock. It says when
            // it listens for one, which the test then makes.
            let sizes = cli.redraws()
            console.println("waiting")
            for size in sizes {
                console.println("drawn at {size}")
                break
            }
        }
        _ => console.println("output is a terminal: {cli.isTerminal()}")
    }
}

fn pressing(): !cli.TerminalError {
    console.println("size {cli.terminalSize()}")
    let terminal = cli.Terminal()?
    match cli.Terminal() {
        ok(_) => console.println("two")
        err(error) => console.println("second: {error}")
    }
    let keys = terminal.keys()
    let sizes = cli.redraws()
    // Taken, and listening for keys and sizes.
    console.println("taken")
    for {
        select {
            let key = keys.receive() => match key {
                some(cli.Key.Char('q')) | none => break
                some(pressed) => console.println("key {pressed}")
            }
            let resized = sizes.receive() => console.println("drawn at {resized}")
        }
    }
    terminal.release()
    console.println("name {cli.ask("Name")}")
    console.println("chose {cli.choose("Pick", ["tea", "coffee", "water"])}")
    console.println("picked {cli.chooseMany("Parts", ["docs", "tests", "examples"], chosen: [0])}")
}

fn drawing(): !cli.TerminalError {
    let terminal = cli.Terminal(screen: true)?
    console.println("on the screen")
    for key in terminal.keys() {
        if key == cli.Key.Char('p') {
            panic("pressed p")
        }
    }
}

fn asksAsItEnds(ready: Sender[Unit]) {
    defer {
        match within time.minutes(10) { cli.choose("Keep", ["all", "some", "none"]) } {
            ok(kept) => console.println("kept {kept}")
            err(_) => console.println("nobody answered")
        }
    }
    ready.send(())
    time.sleep(time.hours(1))
}

/// The third asks in the last round of the end.
fn asksAtTheLast(turn: Int, ready: Sender[Unit]) {
    defer console.println("cleaned {turn}")
    defer {
        if turn == 3 {
            console.println("asking")
            console.println("kept {cli.choose("Keep", ["all", "some", "none"])}")
        }
        let (begun, begins) = channel[Unit](1)
        spawn detached asksAtTheLast(turn + 1, begun)
        _ = within time.minutes(10) { begins.receive() }
    }
    ready.send(())
    time.sleep(time.hours(1))
}

// The program's output is a file, the terminal opened again. Many times, as a
// write to it may end before its task waits, and then no task switches out.
fn elsewhere(): Unit ! (cli.TerminalError | fs.FsError) {
    console.setOutput(fs.open("/dev/tty", fs.OpenMode.Write)?.writer())
    for n in 0..100 {
        console.println("before {n}")
        let terminal = cli.Terminal(screen: true)?
        console.println("inside {n}")
        terminal.release()
    }
}

/// What the task that reads the keys does once they have ended, in the gap:
/// the terminal's screen stays until the output has gone, and the output waits
/// for this task to read.
fn afterTheKeys(
    how: String,
    keys: Receiver[cli.Key],
    input: io.Reader,
    own: io.Writer,
): Unit ! io.IoError {
    for _ in keys {}
    match how {
        "fails" => {
            input.close()?
            return
        }
        // Time is what is under test: past the deadline of the release, which
        // began before the keys ended.
        "late" => time.sleep(time.milliseconds(100))
        "exits" => {
            _ = spawn detached afterALine(input)
            process.exit(3)
        }
        "stops" => {
            own.write("gap\n")?
            own.flush()?
            // Until the program was stopped and is back.
            _ = console.readLine()
        }
        _ => {
            match cli.Terminal(screen: true) {
                ok(_) => own.write("a second\n")?
                err(error) => own.write("{error}\n")?
            }
            own.flush()?
        }
    }
    _ = input.readBytes()?
}

/// The program's end delivers its output too, and waits for who reads it.
fn afterALine(input: io.Reader): Unit ! io.IoError {
    _ = console.readLine()
    _ = input.readBytes()?
}

fn waits(how: String): Unit ! (cli.TerminalError | io.IoError) {
    let own = console.stdout()
    // The compressor keeps what is printed, and a flush of it waits until
    // its first bytes, which are all that the pipe takes, are read.
    let (writer, reader) = io.pipe(capacity: 1)
    let output = gzip.writer(writer)
    console.setOutput(output)
    let outcome = recover {
        let terminal = cli.Terminal(screen: true)?
        _ = spawn detached afterTheKeys(how, terminal.keys(), reader, own)
        console.print("kept")
        match how {
            "panics" => panic("with the terminal")
            "late" => {
                _ = within time.milliseconds(50) { terminal.release() }
            }
            _ => terminal.release()
        }
    }
    if how == "exits" {
        // The other task ends the program, which waits for the one that reads
        // the line: taken here, the line would never reach it.
        time.sleep(time.hours(1))
    }
    console.setOutput(own)
    _ = output.close()
    _ = writer.close()
    console.println("left, panicked {outcome.isErr()}")
}

/// Takes the terminal and gives it back, for an output that waits.
fn shows(output: io.Reader, ended: Sender[Unit], told: Receiver[Unit]): !cli.TerminalError {
    let terminal = cli.Terminal(screen: true)?
    _ = spawn detached readsOnceTold(terminal.keys(), output, ended, told)
    console.print("kept")
    terminal.release()
}

fn readsOnceTold(
    keys: Receiver[cli.Key],
    output: io.Reader,
    ended: Sender[Unit],
    told: Receiver[Unit],
): Unit ! io.IoError {
    for _ in keys {}
    ended.send(())
    _ = told.receive()
    _ = output.readBytes()?
}

/// Lasts until it is cancelled, once the keys have ended.
fn lasts(ended: Receiver[Unit], inTheGap: Sender[Unit], told: Sender[Unit]): !cli.TerminalError {
    defer told.send(())
    _ = ended.receive()
    inTheGap.send(())
    _ = ended.receive()
}

fn cancelled(): !io.IoError {
    let own = console.stdout()
    let (writer, reader) = io.pipe(capacity: 1)
    let output = gzip.writer(writer)
    console.setOutput(output)
    let (ended, hearEnded) = channel[Unit](capacity: 1)
    let (inTheGap, hearGap) = channel[Unit](capacity: 1)
    let (told, hearTold) = channel[Unit](capacity: 1)
    let tasks = [spawn shows(reader, ended, hearTold), spawn lasts(hearEnded, inTheGap, told)]
    _ = hearGap.receive()
    // Both are told before either is waited for, the one with the terminal
    // first, and the cleanup of the other has the output read.
    tasks.cancel()
    console.setOutput(own)
    _ = output.close()
    _ = writer.close()
    console.println("left")
}

extern fn siginterrupt(signal: ffi.CInt, interrupts: ffi.CInt): ffi.CInt

/// A change of size, `SIGWINCH`, ends the calls it interrupts.
fn interrupted() {
    spawn detached draws(cli.redraws())
    _ = unsafe { siginterrupt(28, 1) }
    console.println("reading")
    console.println("read {console.readLine()}")
}

/// The same with the terminal opened by the program.
fn opened(): !fs.FsError {
    spawn detached draws(cli.redraws())
    _ = unsafe { siginterrupt(28, 1) }
    var input = fs.open("/dev/tty", fs.OpenMode.Read)?
    console.println("reading")
    match input.readLine() {
        ok(line) => console.println("read {line}")
        err(error) => console.println("read nothing: {error}")
    }
}

extern fn signal(signal: ffi.CInt, handler: extern fn(ffi.CInt): ffi.CInt): Pointer[ffi.Void]?

extern fn abs(value: ffi.CInt): ffi.CInt

/// `SIGTTIN`, handled by a function of C that does nothing.
fn behind() {
    unsafe {
        _ = signal(21, abs)
        _ = siginterrupt(21, 1)
    }
    console.println("read {console.readLine()}")
}

/// The same, with the read made again by the system, as `signal` alone has it.
fn handled(): !cli.TerminalError {
    let hangups = process.signals(process.Signal.Hangup)
    _ = unsafe { signal(21, abs) }
    let terminal = cli.Terminal()?
    let key = spawn first(terminal.keys())
    console.println("taken")
    _ = hangups.receive()
    terminal.release()
    console.println("released, then {key.wait()}")
}

fn draws(sizes: Receiver[cli.Size]) {
    for _ in sizes {
        console.println("drawn")
    }
}

/// The output that was replaced is the program's own again.
fn back(): Unit ! (cli.TerminalError | io.IoError) {
    let own = console.stdout()
    console.setOutput(io.Buffer().writer())
    console.setOutput(own)
    // Which goes first, the screen or the word, shows only now and then.
    for _ in 0..50 {
        let terminal = cli.Terminal(screen: true)?
        let last = spawn saysBye(terminal.keys())
        terminal.release()
        last.wait()
    }
}

fn saysBye(keys: Receiver[cli.Key]) {
    for _ in keys {}
    console.println("bye")
}

fn lost(): Unit ! (cli.TerminalError | fs.FsError) {
    console.setOutput(fs.open("/dev/full", fs.OpenMode.Write)?.writer())
    console.println("nowhere")
    let terminal = cli.Terminal(screen: true)?
    terminal.release()
    console.eprintln("written {console.flush().isOk()}")
}

fn computes(): !cli.TerminalError {
    let terminal = cli.Terminal(screen: true)?
    console.println("computing")
    var turns = 0
    for turns >= 0 {
        turns = (turns + 1) % 1_000_003
    }
    terminal.release()
}

fn living() {
    let bar = cli.progress("Building", total: 2)
    console.println("above the bar")
    bar.advance()
    let name = cli.ask("Name")
    console.println("name {name}")
    bar.advance()
    bar.finish()
    let work = cli.progress("Waiting")
    let live = cli.Live()
    live.show("live one")
    console.eprintln("an error")
    live.show("live two")
    work.say("Still waiting")
    time.sleep(time.milliseconds(400))
    work.finish(failed: true)
}

/// The first key of a channel, which is let go of then.
fn first(keys: Receiver[cli.Key]): cli.Key? {
    keys.receive()
}

fn again(): !cli.TerminalError {
    let terminal = cli.Terminal()?
    console.println("taken")
    for _ in 0..3 {
        console.println("key {first(terminal.keys())}")
    }
    let (one, other) = (terminal.keys(), terminal.keys())
    terminal.release()
    console.println("closed {one.receive()} {other.receive()}")
}

fn raw(): !cli.TerminalError {
    let terminal = cli.Terminal(signals: false)?
    console.println("taken")
    for key in terminal.keys() {
        console.println("key {key}")
        if key == cli.Key.Ctrl('z') {
            break
        }
    }
}
"#;

/// The program, built once.
fn program() -> PathBuf {
    static BUILT: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = &*built {
        return path.clone();
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("terminal");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("terminal.to"), PROGRAM).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "terminal.to", "--output", "terminal"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    *built = Some(dir.join("terminal"));
    dir.join("terminal")
}

/// A program on a pseudo-terminal, which it has as its controlling one, and
/// what it wrote there.
struct Terminal {
    master: OwnedFd,
    child: Child,
    written: Arc<Mutex<Vec<u8>>>,
    /// Where the next `expect` looks from.
    seen: usize,
}

impl Terminal {
    /// Runs the program with `argument`, alone or, with `shell`, as a job
    /// of a shell that controls jobs and brings it back with `fg` after
    /// Ctrl-Z stops it.
    fn start(argument: &str, shell: bool) -> Terminal {
        Terminal::start_at(argument, shell, 100, 30)
    }

    /// As `start`, on a terminal of that size.
    fn start_at(argument: &str, shell: bool, columns: u16, rows: u16) -> Terminal {
        let program = program();
        let (master, slave) = common::pseudo_terminal();
        let size = libc::winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        let mut command = if shell {
            // Interactive, as `set -m` alone does not bring a job back on
            // macOS; with no file of the environment's to read.
            let mut command = common::command("/bin/sh");
            command.args(["-i", "-c", &format!("'{}' {argument}; sleep 1; fg", program.display())]).env_remove("ENV");
            command
        } else {
            let mut command = common::command(&program);
            command.arg(argument);
            command
        };
        for set in [Command::stdin, Command::stdout, Command::stderr] {
            set(&mut command, Stdio::from(slave.try_clone().unwrap()));
        }
        // A session of its own, with the terminal as its controlling one.
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(slave);
        let written = Arc::new(Mutex::new(Vec::new()));
        let (mut reading, into) = (std::fs::File::from(master.try_clone().unwrap()), written.clone());
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            // It ends when the program, and those it started, close the terminal.
            while let Ok(count @ 1..) = reading.read(&mut buffer) {
                into.lock().unwrap().extend_from_slice(&buffer[..count]);
            }
        });
        Terminal { master, child, written, seen: 0 }
    }

    fn send(&self, keys: &str) {
        std::fs::File::from(self.master.try_clone().unwrap())
            .write_all(keys.as_bytes())
            .unwrap_or_else(|error| panic!("{keys:?} was not taken, {error}, after {:?}", self.text()));
    }

    /// What it wrote, with the terminal's line ends as the program wrote them.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.written.lock().unwrap()).replace("\r\n", "\n")
    }

    /// The first whole line that it wrote with that start.
    fn line(&self, start: &str) -> Option<String> {
        let text = self.text();
        let whole = text.split_inclusive('\n').filter(|line| line.ends_with('\n'));
        whole.map(str::trim_end).find(|line| line.starts_with(start)).map(str::to_string)
    }

    /// Waits for the program to write `text` after what the last call saw.
    fn expect(&mut self, text: &str) {
        let seen = self.seen;
        let at = common::until_showing(
            &format!("{text:?}"),
            || self.text().get(seen..).and_then(|rest| rest.find(text)),
            || format!("after {:?}", self.text().get(seen..).unwrap_or_default()),
        );
        self.seen += at + text.len();
    }

    /// Whether the terminal is in lines and shows what is typed.
    fn mode(&self) -> (bool, bool) {
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(self.master.as_raw_fd(), &mut settings) }, 0);
        (settings.c_lflag & libc::ICANON != 0, settings.c_lflag & libc::ECHO != 0)
    }

    /// Waits for the terminal's mode to be `lines` and `echo`.
    fn expect_mode(&self, lines: bool, echo: bool) {
        common::until_showing(
            &format!("the mode {:?}", (lines, echo)),
            || (self.mode() == (lines, echo)).then_some(()),
            || format!("the mode stayed {:?}: {}", self.mode(), self.text()),
        );
    }

    fn resize(&self, columns: u16, rows: u16) {
        let size = libc::winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    }

    /// Its exit status, once it ends.
    fn status(&mut self) -> i32 {
        use std::os::unix::process::ExitStatusExt;
        let written = &self.written;
        let shown = || String::from_utf8_lossy(&written.lock().unwrap()).into_owned();
        let status = common::until_showing("its end", || self.child.try_wait().unwrap(), shown);
        status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_taken_terminal_gives_keys_sizes_and_questions() {
    let mut terminal = Terminal::start("keys", false);
    terminal.expect("size some(Size { columns: 100, rows: 30 })\n");
    terminal.expect("second: another cli.Terminal holds the terminal\ntaken\n");
    terminal.expect_mode(false, false);
    // Keys as they are pressed, a lone Escape told from a sequence.
    for (keys, shown) in [
        ("a", "Char(a)"),
        ("\x1b[A", "Up"),
        ("\x1b[1;5D", "Left"),
        ("\x1bOP", "F(1)"),
        ("\x1b[15~", "F(5)"),
        ("\x1b[3~", "Delete"),
        ("\x1bx", "Alt(x)"),
        ("ñ", "Char(ñ)"),
        ("\x01", "Ctrl(a)"),
        ("\t", "Tab"),
        ("\r", "Enter"),
        ("\x7f", "Backspace"),
        ("\x1b", "Escape"),
    ] {
        terminal.send(keys);
        terminal.expect(&format!("key {shown}\n"));
    }
    terminal.resize(80, 24);
    terminal.expect("drawn at some(Size { columns: 80, rows: 24 })\n");
    // Given back, a question asks in lines and shows what is typed.
    terminal.send("q");
    terminal.expect("Name: ");
    terminal.expect_mode(true, true);
    terminal.send("Ada\r");
    terminal.expect("Ada\nname Ada\n");
    // A choice with the arrows, and Enter.
    terminal.expect("❯ tea");
    terminal.expect_mode(false, false);
    terminal.send("\x1b[B");
    terminal.expect("❯ coffee");
    terminal.send("\x1b[B\x1b[B\x1b[A\r");
    terminal.expect("Pick: water\nchose 2\n");
    // Several, Space marking each, with the first marked from the start.
    terminal.expect("❯ ◉ docs");
    terminal.send("\x1b[B");
    terminal.expect("❯ ○ tests");
    terminal.send(" ");
    terminal.expect("❯ ◉ tests");
    terminal.send("\x1b[B \x1b[A\r");
    terminal.expect("Parts: docs, tests, examples\npicked [0, 1, 2]\n");
    assert_eq!(terminal.status(), 0);
    assert_eq!(terminal.mode(), (true, true));
}

#[test]
fn ctrl_z_gives_the_terminal_back_until_fg() {
    let mut terminal = Terminal::start("keys", true);
    terminal.expect("taken\n");
    terminal.expect_mode(false, false);
    terminal.send("a");
    terminal.expect("key Char(a)\n");
    // Stopped, the shell has the terminal as it was; `fg` brings the
    // program back, which takes it again and draws.
    terminal.send("\x1a");
    terminal.expect_mode(true, true);
    terminal.expect("drawn at some(Size { columns: 100, rows: 30 })\n");
    terminal.expect_mode(false, false);
    terminal.send("b");
    terminal.expect("key Char(b)\n");
    terminal.send("q");
    terminal.expect("Name: ");
    terminal.send("Ada\r");
    terminal.expect("❯ tea");
    terminal.send("\r");
    terminal.expect("chose 0\n");
    terminal.expect("❯ ◉ docs");
    terminal.send("\r");
    terminal.expect("picked [0]\n");
    assert_eq!(terminal.status(), 0);
}

/// The program that a shell of `terminal` runs in the background, which says `job` and
/// its number, and which nothing else would end if the test fails.
#[cfg(target_os = "linux")]
struct Job(i32);

#[cfg(target_os = "linux")]
impl Job {
    fn of(terminal: &Terminal) -> Job {
        let text = terminal.text();
        Job(text.split_once("job ").and_then(|(_, rest)| rest.split_once('.')).unwrap().0.parse().unwrap())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Job {
    fn drop(&mut self) {
        // One that ended has a number that may be another's.
        if std::thread::panicking() {
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }
}

/// How many bytes are typed that a job of `terminal`'s shell did not read.
#[cfg(target_os = "linux")]
fn unread(terminal: &Terminal) -> i32 {
    use std::os::unix::fs::OpenOptionsExt;
    let input = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(format!("/proc/{}/fd/0", terminal.child.id()))
        .unwrap();
    let mut count = 0;
    assert_eq!(unsafe { libc::ioctl(input.as_raw_fd(), libc::FIONREAD, &mut count) }, 0);
    count
}

/// A Ctrl-Z discards what was typed and not read, as the terminal does, also
/// between the look at how many keys there are and their read, which then found none
/// and waited with the lock that the stop needs.
#[test]
#[cfg(target_os = "linux")]
fn ctrl_z_that_discards_the_keys_seen_stops_the_program() {
    let program = program();
    let notes = program.with_file_name("discards");
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let mut terminal = Terminal::start(
        &format!(
            "none; TONDO_CHECK_SCHEDULER=1 TONDO_RT_STALLS_HOLD='typed 1' TONDO_RT_STALLS_NOTE='{}' '{}' keys",
            notes.display(),
            program.display()
        ),
        true,
    );
    terminal.expect("taken\n");
    terminal.send("a");
    let seen = notes.join("typed");
    common::until("the look at the keys", || seen.exists().then_some(()));
    terminal.send("\x1a");
    common::until("the end of the key", || (unread(&terminal) == 0).then_some(()));
    std::fs::remove_file(&seen).unwrap();
    terminal.expect_mode(true, true);
    terminal.expect("drawn at");
    terminal.expect_mode(false, false);
    terminal.send("b");
    terminal.expect("key Char(b)\n");
}

/// In the background, with the signal ignored that would stop it, a program is refused
/// the keys: they stay for when it has the terminal, and it asks for them now and then.
#[test]
#[cfg(target_os = "linux")]
fn keys_refused_in_the_background_are_asked_for_now_and_then() {
    let program = program();
    let front = program.with_file_name("front");
    let _ = std::fs::remove_file(&front);
    let mut terminal = Terminal::start(
        &format!(
            "none; sh -c \"trap '' TTIN TTOU; exec '{}' keys\" & echo \"job $!.\"; \
             until [ -e '{}' ]; do sleep 0.1; done",
            program.display(),
            front.display()
        ),
        true,
    );
    terminal.expect("taken\n");
    terminal.expect_mode(false, false);
    let job = Job::of(&terminal);
    // What it has taken of the processor, in hundredths of a second.
    let taken = || {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", job.0)).unwrap();
        let after = stat.rsplit_once(')').unwrap().1.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        after[11..13].iter().map(|part| part.parse::<u64>().unwrap()).sum::<u64>()
    };
    terminal.send("a");
    common::until("the key", || (unread(&terminal) == 1).then_some(()));
    let (from, since) = (taken(), std::time::Instant::now());
    // Time is what is under test: how often it asks, which without a pace is all the time. What
    // the program does as it starts may be a fifth of it on a busy machine.
    std::thread::sleep(std::time::Duration::from_secs(1));
    let (took, hundredths) = (taken() - from, since.elapsed().as_millis() as u64 / 10);
    assert!(took * 3 <= hundredths, "{took} of {hundredths} hundredths of a second of processor");
    assert_eq!(unread(&terminal), 1);
    std::fs::write(&front, "").unwrap();
    terminal.expect("key Char(a)\n");
}

/// Where C handles that signal, the system makes the read again by itself for as long as
/// the program is in the background: who gives the terminal back does not wait for it.
#[test]
#[cfg(target_os = "linux")]
fn a_key_in_the_background_with_its_signal_handled_leaves_the_terminal_free() {
    let program = program();
    let (front, notes) = (program.with_file_name("handled-front"), program.with_file_name("handled"));
    let _ = std::fs::remove_file(&front);
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let mut terminal = Terminal::start(
        &format!(
            "none; sh -c \"trap '' TTOU; TONDO_CHECK_SCHEDULER=1 TONDO_RT_STALLS_HOLD='typed 1' TONDO_RT_STALLS_NOTE='{}' exec '{}' handled\" \
             & echo \"job $!.\"; until [ -e '{}' ]; do sleep 0.1; done",
            notes.display(),
            program.display(),
            front.display()
        ),
        true,
    );
    terminal.expect("taken\n");
    let job = Job::of(&terminal);
    terminal.send("a");
    let seen = notes.join("typed");
    common::until("the look at the keys", || seen.exists().then_some(()));
    std::fs::remove_file(&seen).unwrap();
    assert_eq!(unsafe { libc::kill(job.0, libc::SIGHUP) }, 0);
    terminal.expect("released, then none\n");
    assert_eq!(unread(&terminal), 1);
    std::fs::write(&front, "").unwrap();
}

#[test]
fn a_panic_shows_on_the_main_screen() {
    let mut terminal = Terminal::start("screen", false);
    terminal.expect("on the screen\n");
    terminal.send("p");
    terminal.expect("\x1b[?1049l");
    terminal.expect("panic[P0008]: explicit-panic: pressed p");
    assert_ne!(terminal.status(), 0);
    assert_eq!(terminal.mode(), (true, true));
}

/// What a program says of who was left as the time of its cleanups ran out is said
/// once the screen that one of them held is given back, which would take it along.
#[test]
fn who_was_left_shows_on_the_main_screen() {
    let mut terminal = Terminal::start("computes", false);
    terminal.expect("\x1b[?1049hcomputing\n");
    unsafe { libc::kill(terminal.child.id() as i32, libc::SIGTERM) };
    terminal.expect(
        "\x1b[?1049ltondo: the cleanups ran out of time with 1 task not ended: the main task had not come to its own",
    );
    assert_eq!(terminal.status(), 128 + libc::SIGTERM);
    assert_eq!(terminal.mode(), (true, true));
}

/// A write to a file waits for the host, and its task switches out: what the
/// program wrote there goes to the screen it wrote it on, before the lock of
/// the terminal's modes is taken. With the heap's checks the runtime faults
/// where a task switches out with it held, out of Tondo code.
#[test]
fn what_an_output_of_its_own_holds_goes_to_its_screen() {
    let mut terminal = Terminal::start("elsewhere", false);
    // First how it ends, which says of a fault at once.
    assert_eq!(terminal.status(), 0, "{}", terminal.text());
    for n in 0..100 {
        terminal.expect(&format!("before {n}\n\x1b[?1049hinside {n}\n\x1b[?1049l"));
    }
}

/// An output that waits for the task that reads the keys does not hold the
/// terminal: the keys end, and the screen goes once the output has gone. No
/// other `cli.Terminal` has it until then.
#[test]
fn an_output_that_waits_for_the_end_of_the_keys_gets_it() {
    for (how, panicked) in [("waits", false), ("panics", true)] {
        let mut terminal = Terminal::start(how, false);
        terminal.expect("\x1b[?1049hanother cli.Terminal holds the terminal\n\x1b[?1049l");
        terminal.expect(&format!("left, panicked {panicked}\n"));
        assert_eq!(terminal.status(), 0, "{how}");
    }
}

/// The screen goes too when that output fails, when a deadline passes or the
/// task is cancelled as it waits, neither of which cuts the flush of a
/// compressor, and when the program ends there.
#[test]
fn a_screen_whose_output_does_not_go_is_left() {
    for how in ["fails", "late"] {
        let mut terminal = Terminal::start(how, false);
        terminal.expect("\x1b[?1049h\x1b[?1049lleft, panicked false\n");
        assert_eq!(terminal.status(), 0, "{how}");
    }
    let mut terminal = Terminal::start("cancelled", false);
    terminal.expect("\x1b[?1049h\x1b[?1049lleft\n");
    assert_eq!(terminal.status(), 0);
    let mut terminal = Terminal::start("exits", false);
    terminal.expect("\x1b[?1049h\x1b[?1049l");
    terminal.expect_mode(true, true);
    terminal.send("\r");
    assert_eq!(terminal.status(), 3);
}

/// What a task prints as its keys end is on the main screen, where the output
/// is the program's own, one that it put back too.
#[test]
fn the_last_words_of_who_reads_the_keys_stay() {
    let mut terminal = Terminal::start("back", false);
    terminal.expect(&"\x1b[?1049h\x1b[?1049lbye\n".repeat(50));
    assert_eq!(terminal.status(), 0);
}

/// Ctrl-Z while the screen waits for that output leaves the screen, and `fg`
/// shows it again until the output has gone.
#[test]
fn ctrl_z_leaves_a_screen_that_waits_for_its_output() {
    let mut terminal = Terminal::start("stops", true);
    terminal.expect("\x1b[?1049hgap\n");
    terminal.send("\x1a");
    terminal.expect("\x1b[?1049l");
    terminal.expect("\x1b[?1049h");
    terminal.send("\r");
    terminal.expect("\x1b[?1049lleft, panicked false\n");
    assert_eq!(terminal.status(), 0);
}

/// A read of the terminal that a signal interrupts is made again: it is no end of the
/// input. macOS interrupts one so at each Ctrl-Z; here a handler that asks for it does,
/// once the read waits. That of the console's input, and that of the terminal opened by
/// the program.
#[test]
#[cfg(target_os = "linux")]
fn a_read_that_a_signal_interrupts_goes_on() {
    for (argument, input) in [("interrupted", "/dev/pts/"), ("opened", "/dev/tty")] {
        let mut terminal = Terminal::start(argument, false);
        terminal.expect("reading\n");
        let program = terminal.child.id();
        // `read`, by its number on x86-64 or on arm64: under an emulator it is the
        // host's.
        let waits = |thread: &std::fs::DirEntry| {
            let call = std::fs::read_to_string(thread.path().join("syscall")).unwrap_or_default();
            let descriptor = call.strip_prefix("0 0x").or_else(|| call.strip_prefix("63 0x"))?;
            let descriptor = u32::from_str_radix(descriptor.split(' ').next()?, 16).ok()?;
            let open = std::fs::read_link(format!("/proc/{program}/fd/{descriptor}")).ok()?;
            open.to_str()?.starts_with(input).then(|| thread.file_name().to_str()?.parse::<i32>().ok())?
        };
        let reader = common::until("the read of the terminal", || {
            std::fs::read_dir(format!("/proc/{program}/task")).unwrap().flatten().find_map(|thread| waits(&thread))
        });
        assert_eq!(unsafe { libc::syscall(libc::SYS_tgkill, program, reader, libc::SIGWINCH) }, 0);
        // The handler ran, so the read was interrupted.
        let first = common::until("what the signal does", || terminal.line("read ").or_else(|| terminal.line("drawn")));
        assert_eq!(first, "drawn", "{argument}: the read ended with no line typed");
        terminal.send("a line\r");
        assert_eq!(common::until("what it read", || terminal.line("read ")), "read some(a line)", "{argument}");
        assert_eq!(terminal.status(), 0);
    }
}

/// A Ctrl-Z while the program reads a terminal that it opened leaves the read waiting
/// for the line typed after `fg`: macOS ends the call as the shell takes the terminal.
#[test]
fn ctrl_z_leaves_the_read_of_a_terminal_opened_by_the_program() {
    let mut terminal = Terminal::start("opened", true);
    terminal.expect("reading\n");
    terminal.send("\x1a");
    // Back, by `fg`.
    terminal.expect("drawn\n");
    terminal.send("a line\r");
    assert_eq!(common::until("what it read", || terminal.line("read ")), "read some(a line)");
}

/// In the background of a shell, a program whose C code handles the signal that
/// would stop it has no input to wait for: each read would be interrupted again.
/// Recorded there, it is replayed so where it has the terminal.
#[test]
fn a_read_in_the_background_with_its_signal_handled_ends() {
    // Only a debug build records its runs.
    let debug = program().with_file_name("terminal-debug");
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "terminal.to", "--output", "terminal-debug"])
        .current_dir(debug.parent().unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let debug = debug.display();
    let calls = Path::new(env!("CARGO_TARGET_TMPDIR")).join("terminal-behind.calls");
    let calls = calls.display();
    let mut terminal = Terminal::start(
        &format!(
            "behind & wait; echo ran; TONDO_RT_SCHEDULE=1 TONDO_RT_RECORD='{calls}' '{debug}' behind & wait; \
             echo ran; TONDO_RT_SCHEDULE=1 TONDO_RT_REPLAY='{calls}' '{debug}' behind; echo ran"
        ),
        true,
    );
    for how in ["run", "recorded", "replayed"] {
        let from = terminal.seen;
        terminal.expect("ran\n");
        let text = terminal.text();
        assert!(text[from..terminal.seen].contains("read none\n"), "{how}: {text}");
    }
}

/// The flush before the screen changes leaves the failure of the output for the
/// program's own to say.
#[test]
#[cfg(target_os = "linux")]
fn a_terminal_leaves_the_failure_of_the_output_to_the_program() {
    let mut terminal = Terminal::start("lost", false);
    terminal.expect("written false\n");
}

#[test]
fn a_secret_cancelled_leaves_the_echo_on() {
    let mut terminal = Terminal::start("secret", false);
    terminal.expect("Password: ");
    terminal.expect_mode(true, false);
    terminal.send("\x03");
    assert_eq!(terminal.status(), 130);
    assert_eq!(terminal.mode(), (true, true));
    let mut terminal = Terminal::start("secret", false);
    terminal.expect("Password: ");
    terminal.send("hunter2\r");
    terminal.expect("\ngot hunter2\n");
    assert_eq!(terminal.status(), 0);
}

#[test]
fn without_signals_ctrl_c_and_ctrl_z_are_keys() {
    let mut terminal = Terminal::start("raw", false);
    terminal.expect("taken\n");
    terminal.send("\x03");
    terminal.expect("key Ctrl(c)\n");
    terminal.send("\x1a");
    terminal.expect("key Ctrl(z)\n");
    assert_eq!(terminal.status(), 0);
}

/// Each key goes to who listens then, none to a channel let go of, and every
/// channel closes as the terminal is given back.
#[test]
fn a_key_that_no_channel_hears_goes_to_the_next() {
    let mut terminal = Terminal::start("again", false);
    terminal.expect("taken\n");
    for key in ["a", "b", "c"] {
        terminal.send(key);
        terminal.expect(&format!("key some(Char({key}))\n"));
    }
    terminal.expect("closed none none\n");
    assert_eq!(terminal.status(), 0);
}

#[test]
fn waiting_for_a_new_size_is_no_deadlock() {
    let mut terminal = Terminal::start("sizes", false);
    terminal.expect("waiting\n");
    terminal.resize(90, 20);
    terminal.expect("drawn at Size { columns: 90, rows: 20 }\n");
    assert_eq!(terminal.status(), 0);
}

#[test]
fn is_terminal_asks_of_the_output() {
    // The input a terminal and the output a pipe: what it writes goes to a
    // file or another program, with no codes.
    let (_master, slave) = common::pseudo_terminal();
    let output =
        common::command(program()).arg("is").stdin(Stdio::from(slave)).stdout(Stdio::piped()).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "output is a terminal: false\n");
    // The output a terminal, whatever the input is. Its other end stays
    // open here until it is read, as macOS drops what the terminal holds
    // once the last one closes.
    let (master, slave) = common::pseudo_terminal();
    let mut child = common::command(program())
        .arg("is")
        .stdin(Stdio::null())
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .spawn()
        .unwrap();
    assert!(child.wait().unwrap().success());
    let mut written = vec![0; 256];
    let count = std::fs::File::from(master).read(&mut written).unwrap();
    drop(slave);
    assert_eq!(String::from_utf8_lossy(&written[..count]), "output is a terminal: true\r\n");
}

#[test]
fn a_terminal_without_a_size_gives_none_until_it_has_one() {
    // 0 by 0, as `script` from a pipe or a serial console reports.
    let mut terminal = Terminal::start_at("keys", false, 0, 0);
    terminal.expect("size none\n");
    terminal.expect("taken\n");
    // Time is what is under test: a draw with no size would come meanwhile.
    std::thread::sleep(Duration::from_millis(300));
    assert!(!terminal.text().contains("drawn at"), "{}", terminal.text());
    terminal.resize(90, 20);
    terminal.expect("drawn at some(Size { columns: 90, rows: 20 })\n");
    terminal.resize(0, 0);
    terminal.send("q");
    terminal.expect("Name: ");
    terminal.send("Ada\r");
    // A choice draws once, at the size it supposes, and waits.
    terminal.expect("❯ tea");
    // Time is what is under test: a second draw would come meanwhile.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(terminal.text().matches("❯ tea").count(), 1, "{}", terminal.text());
    terminal.send("\r");
    terminal.expect("chose 0\n");
    terminal.expect("❯ ◉ docs");
    terminal.send("\r");
    terminal.expect("picked [0]\n");
    assert_eq!(terminal.status(), 0);
}

#[test]
fn a_live_region_stays_below_what_the_program_prints() {
    let mut terminal = Terminal::start("live", false);
    terminal.expect("Building ");
    terminal.expect(" 0/2");
    // A line printed goes above the bar, which is drawn again below it.
    terminal.expect("above the bar\n");
    terminal.expect(" 1/2");
    // A question asks below, and the region comes back after the answer.
    terminal.expect("Name: ");
    terminal.send("Ada\r");
    terminal.expect("name Ada\n");
    // A bar that finishes stays written, full, above what comes after.
    terminal.expect(" 2/2\n");
    terminal.expect("live one");
    terminal.expect("an error\n");
    // A spinner turns by itself while the program waits.
    terminal.expect("⠙ Still waiting");
    terminal.expect("✗ Still waiting\n");
    // The program ends with the region's last text written.
    terminal.expect("live two\n");
    assert_eq!(terminal.status(), 0);
}

#[test]
fn a_choice_with_search_shows_what_matches_what_is_typed() {
    let mut terminal = Terminal::start("search", false);
    terminal.expect("❯ tea");
    // Typed letters narrow the list to the options that have them in order.
    terminal.send("co");
    terminal.expect("/ co");
    terminal.expect("❯ coffee");
    terminal.send("a");
    terminal.expect("❯ cocoa");
    terminal.send("\x7f\x7f\x7f\x1b[B\r");
    terminal.expect("Find: coffee\nfound coffee\n");
    // Several: Tab marks, as Space is typed.
    terminal.expect("❯ ○ tea");
    terminal.send("\tw\t\r");
    terminal.expect("Pick: tea, water\npicked [0, 2]\n");
    assert_eq!(terminal.status(), 0);
}

/// A cleanup that asks, once `main` returned, has the answer that is typed: the
/// task that reads the keys, which starts then, works while the cleanup does.
#[test]
fn a_choice_as_the_program_ends_waits_for_the_keys() {
    let mut terminal = Terminal::start("leaving", false);
    terminal.expect("❯ all");
    terminal.send("\x1b[B");
    terminal.expect("❯ some");
    terminal.send("\r");
    terminal.expect("Keep: some\nkept 1\n");
    assert_eq!(terminal.status(), 0);
}

/// The task that reads the keys does not start in the last round of the end,
/// and a signal cancels it: no answer came, so none is given, and what would
/// have used it does not run.
#[test]
fn a_choice_whose_keys_nobody_reads_has_no_answer() {
    let mut terminal = Terminal::start("last", false);
    terminal.expect("asking\n");
    terminal.expect("cleaned 3\n");
    assert_eq!(terminal.status(), 0);
    assert_eq!(terminal.mode(), (true, true));
    assert!(!terminal.text().contains("kept"), "{}", terminal.text());

    let mut terminal = Terminal::start("leaving", false);
    terminal.expect("❯ all");
    terminal.expect_mode(false, false);
    assert_eq!(unsafe { libc::kill(terminal.child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(terminal.status(), 143);
    assert_eq!(terminal.mode(), (true, true));
    assert!(!terminal.text().contains("kept"), "{}", terminal.text());
}
