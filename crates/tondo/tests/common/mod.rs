//! What the tests share. `cargo test -p tondo --test waits` holds them to
//! waiting through `until` rather than sleeping.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub mod confinement;

/// The independent capabilities shared only by programs and tools inside a
/// test. Production invocations generate their own 256-bit values.
pub const DIAGNOSTICS_CONTROL: &str = "6716e36d49c240b5145057802ac9cb1082d9b62e521e83b3544921198aee61ef";
pub const DIAGNOSTICS_OBSERVE: &str = "ebbc6bde98101f3be314cd35f76352a941f27281840f5967a1536856cbe3458a";

/// An unlinked file every test command inherits. `pread` lets each child take
/// the capability without advancing the descriptor shared by the test suite.
fn diagnostics_fd() -> std::os::fd::RawFd {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    static AUTHENTICATION: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
    AUTHENTICATION
        .get_or_init(|| {
            let path = std::env::temp_dir().join(format!("tondo-test-diagnostics-{}", std::process::id()));
            let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
            writeln!(file, "control {DIAGNOSTICS_CONTROL}").unwrap();
            writeln!(file, "observe {DIAGNOSTICS_OBSERVE}").unwrap();
            std::fs::remove_file(path).unwrap();
            file
        })
        .as_raw_fd()
}

/// The cache every program the tests run keeps its files in: kept builds,
/// the runtime's archives, the compilers `--compiler` builds and a crash's
/// dump. One for every test binary of the checkout, under the target's
/// scratch, never the user's own, where the newest dumps alone are kept and
/// a test's would prune theirs.
pub fn cache() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("tondo-cache")
}

/// A command the tests run, `tondo`, a program they built or a tool of the
/// system, that keeps its files in `cache()`: every one goes through here
/// (`the_tests_start_programs_only_through_common`). One that sets its own
/// `XDG_CACHE_HOME` after this keeps doing so. None leaves a core: a program
/// that faults on purpose does not end until the system has read its memory,
/// which takes one that keeps cores half a minute under load. And a tool that lost its
/// connection to a program has all of `CAP` to tell whether it ended: `tondo`'s own
/// limit there is one of time, which a slow machine passes.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    static NO_CORES: std::sync::Once = std::sync::Once::new();
    // On this process, whose limits those it starts begin with. Linux still
    // starts the system's handler of cores under a limit of 0, and the
    // program waits for it; under one of 1 it starts none.
    NO_CORES.call_once(|| {
        let mut cores = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, &mut cores), 0);
            cores.rlim_cur = cores.rlim_max.min(u64::from(cfg!(target_os = "linux")));
            assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &cores), 0);
        }
    });
    let mut command = std::process::Command::new(program);
    let fd = diagnostics_fd();
    command
        .env("XDG_CACHE_HOME", cache())
        .env("TONDO_TEST_LOST", CAP.as_secs().to_string())
        .env("TONDO_DIAGNOSTICS_FD", fd.to_string());
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

/// Authenticates a test's direct connection to a program's diagnostics
/// socket, as `tondo` does before sending its first request.
pub fn authenticate_diagnostics(stream: &mut std::os::unix::net::UnixStream) {
    authenticate_diagnostics_as(stream, "control", DIAGNOSTICS_CONTROL);
}

/// Authenticates with the test's read-only telemetry authority.
pub fn observe_diagnostics(stream: &mut std::os::unix::net::UnixStream) {
    authenticate_diagnostics_as(stream, "observe", DIAGNOSTICS_OBSERVE);
}

fn authenticate_diagnostics_as(stream: &mut std::os::unix::net::UnixStream, kind: &str, capability: &str) {
    use std::io::{BufRead, Write};
    writeln!(stream, "authenticate {kind} {capability}").unwrap();
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut reply = String::new();
    reader.read_line(&mut reply).unwrap();
    assert_eq!(reply, "{\"authenticated\":true}\n");
}

/// Has a command start with the signals that end a program as they are by
/// default: a job in the background of a script ignores SIGINT, and what it
/// starts begins so.
pub fn ends_by_signals(command: &mut std::process::Command) {
    let default = || {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
        Ok(())
    };
    unsafe { std::os::unix::process::CommandExt::pre_exec(command, default) };
}

/// Whether a line of the runtime's says where a dump is, or how it leaves the
/// container that the program runs in.
pub fn says_of_a_dump(line: &str) -> bool {
    line.starts_with("tondo runtime: a dump of the program is in ") || leaves_a_container(line)
}

/// Whether it says how a dump leaves a container, as some jobs of CI run in one.
pub fn leaves_a_container(line: &str) -> bool {
    ["it leaves the container with ", "it is on a tmpfs, "]
        .iter()
        .any(|said| line.strip_prefix("tondo runtime: ").is_some_and(|line| line.starts_with(said)))
}

/// What `test`, of the file `file`, which reads the runtime's machine code,
/// adds as it fails: that this `tondo` links the runtime that is compiled fast,
/// which inlines otherwise, and how to run it with the one that ships.
pub fn with_the_runtime_that_ships(file: &str, test: &str) -> String {
    match env!("TONDO_RUNTIME_IS_FAST") {
        "true" => format!(
            "\nthis `tondo` links the runtime of `TONDO_RUNTIME_FAST=1`, and the test holds the one that ships: \
             `env -u TONDO_RUNTIME_FAST cargo test -p tondo --test {file} {test}`"
        ),
        _ => String::new(),
    }
}

/// Writes at `path` a script that a test then runs. A child writes it, so that
/// this process never has it open: one that another thread starts meanwhile
/// would hold that descriptor until it runs its own program, and the script
/// would not start, as its file is busy.
pub fn script(path: &Path, text: &str) {
    use std::io::Write;
    let mut writer = command("sh")
        .args(["-c", "cat > \"$0\" && chmod +x \"$0\""])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(writer.wait().unwrap().success(), "cannot write {}", path.display());
}

/// The functions of the programs of a suite that the check of who owns each
/// value (`owns.rs`) judged in part, or not at all: each is in
/// `snapshots/owns-cuts.txt`, which nothing is to be added to without its
/// reason, as a fault in one may pass unseen. A line says first how the tests
/// judge it, and then the Nightly, with four times the work (`TONDO_OWNS=full`).
pub struct Cuts {
    suite: &'static str,
    file: PathBuf,
}

/// How a function is judged, the best first.
const HOW: [&str; 3] = ["whole", "part", "none"];

impl Cuts {
    /// Those told in `scratch`, by the commands that `tell` was given.
    pub fn of(suite: &'static str, scratch: &Path) -> Cuts {
        Cuts { suite, file: scratch.join(CUTS) }
    }

    /// Has a command that builds tell its own in `scratch`.
    pub fn tell<'a>(command: &'a mut std::process::Command, scratch: &Path) -> &'a mut std::process::Command {
        command.env("TONDO_OWNS_CUTS", scratch.join(CUTS))
    }

    /// What is wrong with the list: one that is judged worse than it says and,
    /// when the `whole` suite was built in Release, one that is judged better.
    /// Only where it looks after its three passes (`TONDO_OWNS`), and on Linux
    /// on x86-64, as another system's library is other code.
    pub fn wrong(&self, whole: bool) -> Vec<String> {
        use std::collections::BTreeMap;
        let here = cfg!(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"));
        let asked = std::env::var("TONDO_OWNS").unwrap_or_default();
        if !here || !["", "on", "anew", "full"].contains(&asked.as_str()) {
            return Vec::new();
        }
        let column = usize::from(asked == "full");
        let list = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/owns-cuts.txt");
        let mut found: BTreeMap<String, usize> = BTreeMap::new();
        let told = std::fs::read_to_string(&self.file).unwrap_or_default();
        for line in told.lines() {
            let [file, function, why, _] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
            let how = if why.starts_with("by ") { 1 } else { 2 };
            // A method derived is the same code for each type, so it has one
            // line, and a program with another such type adds none.
            let (file, function) = match file.starts_with("<derived>/") {
                true => {
                    let (name, of) = function.split_at(function.find('[').unwrap_or(function.len()));
                    ("<derived>", format!("{}{of}", name.rsplit('.').next().unwrap()))
                }
                false => (file, function.to_string()),
            };
            let worst = found.entry(format!("{}\t{file}\t{function}", self.suite)).or_default();
            *worst = how.max(*worst);
        }
        let text = std::fs::read_to_string(&list).unwrap_or_default();
        let mut listed: BTreeMap<&str, [usize; 2]> = BTreeMap::new();
        for line in text.lines() {
            let [full, tests, at] = line.rsplitn(3, '\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
            let how = |name| HOW.iter().position(|&how| how == name).unwrap_or_else(|| panic!("{line}"));
            listed.insert(at, [how(tests), how(full)]);
        }
        let own = listed.keys().copied().filter(|at| at.split('\t').next() == Some(self.suite));
        let own: std::collections::BTreeSet<&str> = own.chain(found.keys().map(String::as_str)).collect();
        let now = |at: &str| found.get(at).copied().unwrap_or_default();
        if whole && updates_cuts() {
            for at in own {
                listed.entry(at).or_default()[column] = now(at);
            }
            let lines = listed.iter().filter(|(_, how)| **how != [0, 0]);
            let lines = lines.map(|(at, [tests, full])| format!("{at}\t{}\t{}\n", HOW[*tests], HOW[*full]));
            std::fs::write(&list, lines.collect::<String>()).unwrap();
            return Vec::new();
        }
        let wrong = own.into_iter().filter_map(|at| {
            let (now, said) = (now(at), listed.get(at).map_or(0, |how| how[column]));
            let (is, was, list) = (HOW[now], HOW[said], list.display());
            if now > said {
                return Some(format!(
                    "{at}\t{is}: `owns.rs` judged this function in part, or not at all, as it has very many ways, and \
                     a fault in it may pass unseen: take a part of it out as a function, or say so in {list}, and why"
                ));
            }
            let better = whole && now < said;
            better.then(|| format!("{at}\t{is}: `owns.rs` judges more of it now than {was}: write {list} again"))
        });
        wrong.collect()
    }
}

const CUTS: &str = "owns-cuts.txt";

/// Whether the suites write the list of `Cuts` again.
pub fn updates_cuts() -> bool {
    std::env::var("TONDO_UPDATE_CUTS").as_deref() == Ok("1")
}

/// How long `until` asks, or a test waits for a program to end, before it
/// gives up: it only bounds a hang, as a run that passes never comes near
/// it, under an emulator either, where a check of a small program, one of
/// six at once, takes over two minutes.
pub const CAP: Duration = Duration::from_secs(600);

/// Asks `check` again and again until it gives a value, for what only
/// asking can see, as a port that starts to listen or a file a process
/// writes; `what` names it when it never comes.
pub fn until<T>(what: &str, check: impl FnMut() -> Option<T>) -> T {
    until_showing(what, check, String::new)
}

/// As `until`, and with what `shown` gives then, as a screen, when it
/// never comes.
pub fn until_showing<T>(what: &str, mut check: impl FnMut() -> Option<T>, shown: impl Fn() -> String) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(started.elapsed() < CAP, "{what} never came in {} s: {}", CAP.as_secs(), shown());
        // The pace of asking, not a wait for something to happen.
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The output of `child` once it ends, which a thread of its own waits for;
/// the cap only bounds a hang, which it ends.
pub fn ended(child: std::process::Child, what: &str) -> std::process::Output {
    ended_in(CAP, child, what)
}

/// `ended`, for a hang that `cap` tells soon, as of a program that ends itself in
/// seconds.
pub fn ended_in(cap: Duration, child: std::process::Child, what: &str) -> std::process::Output {
    let pid = child.id();
    let (done, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(child.wait_with_output()));
    match output.recv_timeout(cap) {
        Ok(output) => output.unwrap(),
        Err(_) => {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            panic!("{what} never ended in {} s", cap.as_secs())
        }
    }
}

/// What `program` says with `args` once it ends, whose process ID `before` has before
/// it starts, as another user may guess it; `set` gives it its directory and variables.
pub fn known_before(
    program: &str,
    args: &[&str],
    set: impl FnOnce(&mut std::process::Command),
    before: impl FnOnce(u32),
) -> std::process::Output {
    let mut command = command("sh");
    // The shell's process is the program's then.
    command.args(["-c", "read -r _; exec \"$0\" \"$@\"", program]).args(args);
    command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
    set(command.stderr(std::process::Stdio::piped()));
    let mut child = command.spawn().unwrap();
    before(child.id());
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"\n").unwrap();
    ended(child, program)
}

/// A new pseudo-terminal of 100 columns and 30 rows: its two ends, which no program that
/// another test starts has a copy of, as it is closed once nobody has the first.
pub fn pseudo_terminal() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use std::os::fd::{AsRawFd, FromRawFd};
    static NAMING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    unsafe {
        let how = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
        let master = libc::open(c"/dev/ptmx".as_ptr(), how);
        assert!(master >= 0 && libc::grantpt(master) == 0 && libc::unlockpt(master) == 0);
        let master = std::os::fd::OwnedFd::from_raw_fd(master);
        let name = {
            let _naming = NAMING.lock().unwrap();
            std::ffi::CStr::from_ptr(libc::ptsname(master.as_raw_fd())).to_owned()
        };
        let slave = libc::open(name.as_ptr(), how);
        assert!(slave >= 0);
        let size = libc::winsize { ws_row: 30, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
        libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size);
        (master, std::os::fd::OwnedFd::from_raw_fd(slave))
    }
}

/// A program a test started that runs until the test ends it. Dropped, as
/// when an assertion fails before the end, it ends the program too, which
/// would otherwise outlive the test.
pub struct Started(Option<std::process::Child>);

impl Started {
    pub fn new(child: std::process::Child) -> Started {
        Started(Some(child))
    }

    /// The program, for the test to end itself.
    pub fn take(mut self) -> std::process::Child {
        self.0.take().expect("a started program")
    }

    /// How a program that stopped answering ended, and what it wrote to its
    /// standard error, which the test gave a pipe: for the message of a test
    /// that fails. One that still runs is ended here, by SIGKILL; one that
    /// ends already keeps its own status.
    pub fn words(&mut self) -> String {
        let _ = self.kill();
        let status = self.wait().unwrap();
        let mut said = Vec::new();
        if let Some(mut stderr) = self.stderr.take() {
            std::io::Read::read_to_end(&mut stderr, &mut said).unwrap();
        }
        format!("it ended, {status}, and said {:?}", String::from_utf8_lossy(&said))
    }
}

impl std::ops::Deref for Started {
    type Target = std::process::Child;

    fn deref(&self) -> &std::process::Child {
        self.0.as_ref().expect("a started program")
    }
}

impl std::ops::DerefMut for Started {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        self.0.as_mut().expect("a started program")
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What a program that a test starts writes to its standard error, shown
/// only if the test fails. It goes to a file with no name, as a pipe that the
/// test does not read could fill and stop the program. Made before the
/// program, it is dropped after it, with all that the program said.
pub struct Errors(&'static str, std::fs::File);

impl Errors {
    pub fn of(program: &'static str) -> Errors {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("errors-{}-{made}", std::process::id()));
        let file = std::fs::File::options().read(true).append(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        Errors(program, file)
    }

    pub fn file(&self) -> std::process::Stdio {
        self.1.try_clone().unwrap().into()
    }

    fn said(&self) -> String {
        let (mut file, mut said) = (&self.1, Vec::new());
        std::io::Seek::rewind(&mut file).unwrap();
        std::io::Read::read_to_end(&mut file, &mut said).unwrap();
        String::from_utf8_lossy(&said).into_owned()
    }
}

impl Drop for Errors {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("`{}` said on its standard error: {:?}", self.0, self.said());
        }
    }
}

/// A program a test started in a process group of its own, with what it
/// starts, as `tondo run --watch` and the program it runs as its child.
/// Dropped, as when an assertion fails or an answer never comes, it ends
/// the whole group and waits for it: a `tondo` killed alone cannot end its
/// program, which would outlive the test with what the test held. Its
/// `wait` is the one to call, which tells the drop that the ID is free.
pub struct Group {
    pub child: std::process::Child,
    reaped: bool,
    /// Whether it ends what it started, which is in a group of its own, when a
    /// signal asks it to end.
    asked: bool,
}

impl Group {
    /// Starts `command` in a process group of its own.
    pub fn start(command: &mut std::process::Command) -> Group {
        use std::os::unix::process::CommandExt;
        Group { child: command.process_group(0).spawn().unwrap(), reaped: false, asked: false }
    }

    /// The same of a `tondo debug`, whose program is in a group of its own.
    /// Dropped, it is asked to end by SIGTERM, on which it ends the program
    /// before itself: killed, it would leave one that runs, which nothing ends.
    pub fn debugger(command: &mut std::process::Command) -> Group {
        let mut group = Group::start(command);
        group.asked = true;
        group
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait();
        self.reaped = true;
        status
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Until the child is reaped, its ID is the group's and no other's.
        if self.asked {
            // The test may have reaped it by itself.
            self.reaped |= !matches!(self.child.try_wait(), Ok(None));
            if !self.reaped {
                unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            }
            let asked = Instant::now();
            while !self.reaped && asked.elapsed() < CAP {
                self.reaped = !matches!(self.child.try_wait(), Ok(None));
                // The pace of asking, not a wait for something to happen.
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if !self.reaped {
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

/// Makes `command`, and what it starts, run as on a system that refuses
/// `perf_event_open`, as the filter of system calls of a container does on
/// a runner: the side of a test where nothing counts the processor's
/// instructions, run on a machine that counts them too. Linux only, where a
/// program can count itself; elsewhere nothing counts, and the command is
/// left as it is.
///
/// It is a switch for a test, not a sandbox: the filter compares the call's
/// number for the architecture the test is built for, refuses that one call
/// and lets every other through. Where the filter cannot be set, as under an
/// emulator that refuses or ignores `PR_SET_SECCOMP`, the command runs as it
/// is, and the test's assertions decide: on a machine that counts, those of
/// the side that does not then fail, loudly; where nothing counts, they hold
/// anyway. So a filter that did not take is not an error here.
pub fn uncounted(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            // Refused as a system that does not allow it refuses it.
            let _ = refuse_call(libc::SYS_perf_event_open, libc::EPERM);
            Ok(())
        });
    }
    command
}

/// Sets, in the process that calls it, as a `pre_exec` does, a filter of
/// system calls under which the call numbered `call` answers `errno` and
/// every other goes through; what the process then runs or starts keeps it.
/// The call is made once, with no arguments, to see that the filter took.
/// Linux only. The filter compares the call's number for the architecture
/// the test is built for. Where it cannot be set, as under an emulator that
/// refuses `PR_SET_SECCOMP`, this gives that error, and `ENOSYS` where it
/// did not take, as under one that ignores it.
#[cfg(target_os = "linux")]
pub fn refuse_call(call: libc::c_long, errno: libc::c_int) -> std::io::Result<()> {
    // Load the call's number; if it is `call`, answer `errno`; else let it be.
    let filter = [
        libc::sock_filter { code: 0x20, jt: 0, jf: 0, k: 0 },
        libc::sock_filter { code: 0x15, jt: 0, jf: 1, k: call as u32 },
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: 0x0005_0000 | errno as u32 },
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: 0x7fff_0000 },
    ];
    let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr().cast_mut() };
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program as *const libc::sock_fprog) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if libc::syscall(call, 0, 0, 0, 0, 0, 0) != -1 || std::io::Error::last_os_error().raw_os_error() != Some(errno)
        {
            return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
        }
    }
    Ok(())
}

/// The calls of a recording (toolchain 7.6), as the runtime writes them:
/// after its magic, blocks of their length, their stored length and their
/// bytes, deflated where the two differ. Gives the magic and the calls one
/// after the other, each a head of 25 bytes, its function's number
/// (`recorded_id`), the probe, the result, `errno` and how many outputs
/// follow, then each output's length and its bytes (`each_call`).
pub fn recorded_calls(file: &Path) -> (Vec<u8>, Vec<u8>) {
    use std::io::Read;
    let file = std::fs::read(file).unwrap();
    let (magic, mut blocks) = file.split_at(8);
    let mut calls = Vec::new();
    while let Some((head, rest)) = blocks.split_first_chunk::<8>() {
        let length = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let stored = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        let (block, rest) = rest.split_at(stored);
        match stored == length {
            true => calls.extend_from_slice(block),
            false => {
                flate2::read::DeflateDecoder::new(block).read_to_end(&mut calls).unwrap();
            }
        }
        blocks = rest;
    }
    (magic.to_vec(), calls)
}

/// Where each call of `recorded_calls` starts, with its function's number.
pub fn each_call(calls: &[u8]) -> Vec<(usize, u32)> {
    let (mut at, mut each) = (0, Vec::new());
    while at + 25 <= calls.len() {
        each.push((at, u32::from_le_bytes(calls[at..at + 4].try_into().unwrap())));
        let outputs = calls[at + 24];
        at += 25;
        for _ in 0..outputs {
            at += 4 + u32::from_le_bytes(calls[at..at + 4].try_into().unwrap()) as usize;
        }
    }
    each
}

/// The number a function's calls have in a recording: the FNV-1a hash of
/// its name. A system call made through `syscall` has that of `syscall`
/// with the call's own number xored into it.
pub fn recorded_id(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}
