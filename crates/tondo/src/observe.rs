//! The tools that look at running Tondo programs (toolchain 7.5): `tondo
//! ps` and `tondo counters`, through the socket each program serves in
//! `$TMPDIR/tondo-<uid>`, named after its process.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const CAPABILITY_FD_ENV: &str = "TONDO_DIAGNOSTICS_FD";
static CAPABILITIES: std::sync::OnceLock<Capabilities> = std::sync::OnceLock::new();

#[derive(Default, PartialEq, Eq)]
struct Capabilities {
    control: Option<String>,
    observe: Option<String>,
}

#[derive(Clone, Copy)]
enum Access {
    Observe,
    Control,
}

/// The independent capabilities this invocation gives every program it starts
/// and presents to every program it observes or controls. A separately started
/// program takes them from an inherited descriptor whose number alone is in
/// its environment.
fn capabilities() -> &'static Capabilities {
    CAPABILITIES.get_or_init(|| {
        std::env::var(CAPABILITY_FD_ENV)
            .ok()
            .as_deref()
            .and_then(capabilities_from)
            .unwrap_or_else(new_capabilities)
    })
}

fn capabilities_from(number: &str) -> Option<Capabilities> {
    use std::os::fd::RawFd;
    let fd = number.parse::<RawFd>().ok().filter(|fd| *fd > 2)?;
    let mut bytes = [0u8; 147];
    let first = unsafe { libc::pread(fd, bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let count = if first >= 0 {
        first as usize
    } else {
        let mut count = 0;
        while count < bytes.len() {
            let mut polled = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut polled, 1, 0) } <= 0 || polled.revents == 0 {
                break;
            }
            let read = unsafe { libc::read(fd, bytes[count..].as_mut_ptr().cast(), bytes.len() - count) };
            if read == 0 {
                break;
            }
            if read < 0 {
                unsafe { libc::close(fd) };
                return None;
            }
            count += read as usize;
        }
        count
    };
    unsafe { libc::close(fd) };
    if count == bytes.len() {
        return None;
    }
    parse_capabilities(std::str::from_utf8(&bytes[..count]).ok()?)
}

fn parse_capabilities(text: &str) -> Option<Capabilities> {
    let mut capabilities = Capabilities::default();
    for line in text.lines() {
        let (kind, value) = line.split_once(' ')?;
        if !valid_capability(value) {
            return None;
        }
        let capability = match kind {
            "control" => &mut capabilities.control,
            "observe" => &mut capabilities.observe,
            _ => return None,
        };
        if capability.replace(value.to_string()).is_some() {
            return None;
        }
    }
    if capabilities.control.is_some() && capabilities.control == capabilities.observe {
        return None;
    }
    (capabilities.control.is_some() || capabilities.observe.is_some()).then_some(capabilities)
}

fn valid_capability(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn new_capability() -> String {
    use ring::rand::SecureRandom;
    let mut random = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut random).expect("the system's entropy");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn new_capabilities() -> Capabilities {
    let control = new_capability();
    let mut observe = new_capability();
    while observe == control {
        observe = new_capability();
    }
    Capabilities { control: Some(control), observe: Some(observe) }
}

impl Capabilities {
    fn credential(&self, access: Access) -> Option<(Access, &str)> {
        match access {
            Access::Observe => self
                .observe
                .as_deref()
                .map(|capability| (Access::Observe, capability))
                .or_else(|| self.control.as_deref().map(|capability| (Access::Control, capability))),
            Access::Control => self.control.as_deref().map(|capability| (Access::Control, capability)),
        }
    }

    fn encoded(&self) -> String {
        let mut encoded = String::new();
        if let Some(control) = &self.control {
            encoded.push_str(&format!("control {control}\n"));
        }
        if let Some(observe) = &self.observe {
            encoded.push_str(&format!("observe {observe}\n"));
        }
        encoded
    }

    fn strongest(&self) -> Access {
        if self.control.is_some() { Access::Control } else { Access::Observe }
    }
}

fn authentication(access: Access) -> std::io::Result<String> {
    let (access, capability) = capabilities().credential(access).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the diagnostics capability is read-only")
    })?;
    let access = match access {
        Access::Observe => "observe",
        Access::Control => "control",
    };
    Ok(format!("authenticate {access} {capability}"))
}

/// Keeps open the descriptor a child inherits until its command has spawned.
pub struct Authentication {
    _stream: std::os::unix::net::UnixStream,
}

/// Gives a program `tondo` starts this invocation's diagnostics capability
/// without exposing it in the child's environment or arguments.
pub fn authenticates(command: &mut std::process::Command) -> std::io::Result<Authentication> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    writer.write_all(capabilities().encoded().as_bytes())?;
    drop(writer);
    let fd = reader.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Clear close-on-exec only in this child, so another thread cannot leak
    // the capability into a process it happens to spawn at the same time.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.env(CAPABILITY_FD_ENV, fd.to_string());
    Ok(Authentication { _stream: reader })
}

/// Spawns a command with an inherited diagnostics capability.
pub fn spawn(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    let _authentication = authenticates(command)?;
    command.spawn()
}

/// Takes a capability from a protected pipe, before a relay or remote `ps`
/// starts any thread. The capability stays out of the remote command line.
pub fn accept_capability() -> Result<(), String> {
    let mut authentication = String::new();
    std::io::stdin()
        .read_line(&mut authentication)
        .map_err(|e| format!("cannot read the diagnostics capability: {e}"))?;
    let capability = authentication
        .strip_prefix("authenticate ")
        .and_then(parse_capabilities)
        .ok_or("the tool was not given a valid diagnostics capability")?;
    if CAPABILITIES.get().is_some_and(|existing| existing == &capability) {
        return Ok(());
    }
    CAPABILITIES.set(capability).map_err(|_| "the tool's diagnostics capability was already set")
}

pub(crate) fn directory() -> PathBuf {
    std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }))
}

/// A connection to a running program.
pub(crate) struct Program {
    pub(crate) pid: u32,
    pub(crate) reader: BufReader<UnixStream>,
    pub(crate) writer: UnixStream,
    /// What reaches it, where it is not here.
    pub(crate) via: Option<Via>,
    /// Whether `pid` was that of a process here when it was connected to. One
    /// in another namespace of processes, whose sockets this one shares, has a
    /// number that is nobody's here, or another's.
    pub(crate) here: bool,
    /// Whether its process was seen to have ended.
    pub(crate) ended: bool,
    /// How long a patch has to go in, for a tool that nobody could end as it
    /// waits; as long as the program lives if it does not say.
    pub(crate) patience: Option<Duration>,
}

/// Where a process's socket is when it is in a file system this one does
/// not share: as a container that shares the processes of another, as an
/// ephemeral container of Kubernetes does, or this machine looking into a
/// container. `/proc` gives its root, its `TMPDIR`, its user, and its own
/// process ID, after which the socket is named.
fn socket_elsewhere(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| status.lines().find_map(|line| line.strip_prefix(name)).map(str::split_whitespace);
    let uid = field("Uid:")?.nth(1)?.parse::<u32>().ok()?;
    let own = field("NSpid:").and_then(|mut ids| ids.next_back()).unwrap_or("").to_string();
    let own = if own.is_empty() { pid.to_string() } else { own };
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    let tmp = environ
        .split(|&b| b == 0)
        .find_map(|entry| entry.strip_prefix(b"TMPDIR="))
        .map_or(PathBuf::from("/tmp"), |dir| PathBuf::from(std::ffi::OsStr::from_bytes(dir)));
    let tmp = PathBuf::from(format!("/proc/{pid}/root")).join(tmp.strip_prefix("/").unwrap_or(&tmp));
    // In a namespace of users of its own, as a container without root
    // has, its user is another there than here.
    let namespace = |pid: &str| std::fs::read_link(format!("/proc/{pid}/ns/user")).ok();
    let uid = match namespace(&pid.to_string()) == namespace("self") {
        true => uid,
        false => user_there(&std::fs::read_to_string(format!("/proc/{pid}/uid_map")).ok()?, uid)?,
    };
    let path = tmp.join(format!("tondo-{uid}")).join(&own);
    path.exists().then_some(path)
}

/// The number that the user `uid` of this namespace of users has in another, by the
/// `uid_map` of a process there: in each line, the first number of a range there,
/// the first of it here and how many it has.
fn user_there(map: &str, uid: u32) -> Option<u32> {
    map.lines().find_map(|line| {
        let mut numbers = line.split_whitespace().map(|number| number.parse::<u32>().ok());
        let (there, here, count) = (numbers.next()??, numbers.next()??, numbers.next()??);
        let at = uid.checked_sub(here).filter(|at| *at < count)?;
        there.checked_add(at)
    })
}

/// Whether a process is in another file system than this one's.
fn elsewhere(pid: u32) -> bool {
    let namespace = |pid: &str| std::fs::read_link(format!("/proc/{pid}/ns/mnt")).ok();
    namespace(&pid.to_string()).is_some_and(|theirs| Some(theirs) != namespace("self"))
}

/// The command of `--via`, and the program that it reached.
#[derive(Clone)]
pub(crate) struct Via {
    pub(crate) command: String,
    /// Its process ID there.
    pub(crate) pid: u32,
    /// Whether that is of a process `tondo relay` sees: in another namespace of
    /// processes the number is nobody's, and says nothing of the program's end.
    pub(crate) here: bool,
}

/// Ends the message of a program that is there and does not answer.
pub(crate) const BUSY: &str = ": it is busy or stuck";
/// What ends the message of an answer that never comes: the program closed the
/// connection, or was not there to take it. Through `--via` it is `LOST`.
pub(crate) const ENDED: &str = " ended";
/// Of a connection through the command of `--via`, which ends by itself too.
pub(crate) const LOST: &str = "the program's connection ended";
const LOST_RUNS_ON: &str = "the program's connection ended, and the program runs on";
const LOST_SILENT: &str = "the program's connection ended, and it has not answered since";
/// Of a connection that `tondo relay` did not make, as no process has that ID there.
const GONE: &str = "no program there has the process ID ";
/// Of a patch that was given up.
pub(crate) const MAY_GO_IN: &str = "the change may still go in";

/// How long a program has to answer a request, but for a patch.
const ANSWERS: Duration = Duration::from_secs(5);

/// How long the look at whether a program ended has, once a connection to it did:
/// `usual`, or the seconds of `TONDO_TEST_LOST`, which the tests set, as what they ask
/// of its answer must not change with the speed of their machine.
fn to_tell(usual: Duration) -> Duration {
    let given = std::env::var("TONDO_TEST_LOST").ok().and_then(|seconds| seconds.parse().ok());
    given.map_or(usual, Duration::from_secs)
}

impl Program {
    /// A connection to the program, which has `wait` to have room for it.
    fn connect(pid: u32, wait: Duration) -> std::io::Result<Program> {
        Self::connect_as(pid, wait, Access::Control)
    }

    /// A connection authenticated for `access`.
    fn connect_as(pid: u32, wait: Duration, access: Access) -> std::io::Result<Program> {
        let path = elsewhere(pid).then(|| socket_elsewhere(pid)).flatten();
        let mut stream = connected(&path.unwrap_or_else(|| directory().join(pid.to_string())), wait)?;
        stream.set_read_timeout(Some(ANSWERS))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        writeln!(stream, "{}", authentication(access)?)?;
        let mut reply = String::new();
        reader.read_line(&mut reply)?;
        let authenticated = serde_json::from_str::<Value>(&reply).is_ok_and(|reply| reply["authenticated"] == true);
        if !authenticated {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "diagnostics authentication failed; give TONDO_DIAGNOSTICS_FD the program's capability",
            ));
        }
        Ok(Program { pid, reader, writer: stream, via: None, here: alive(pid), ended: false, patience: None })
    }

    /// The program's answer to `request`, as long as it takes, unless `wait` or
    /// the program ends first.
    fn answer(&mut self, request: &str, wait: &mut Wait) -> Option<Value> {
        self.reader.get_ref().set_read_timeout(Some(LISTENS)).ok()?;
        writeln!(self.writer, "{request}").ok()?;
        let mut line = Vec::new();
        while !wait.over() {
            match self.reader.read_until(b'\n', &mut line) {
                Ok(read) => return serde_json::from_slice(&line).ok().filter(|_| read > 0),
                Err(e) if silent(&e) && self.gone() => return None,
                Err(e) if silent(&e) => wait.silence(),
                Err(_) => return None,
            }
        }
        None
    }

    /// Whether the program's process ended, asked after a read that had
    /// nothing. Its connections may not end with it: a process that it forked,
    /// and that runs no other program, holds them, and answers nothing. The
    /// first time that it is seen, one more read is due, as what the program
    /// wrote last may have come after the one before.
    fn gone(&mut self) -> bool {
        let before = self.ended;
        self.ended = before || self.here && !alive(self.pid);
        before
    }

    /// Why its connection ended.
    fn why_ended(&self) -> String {
        match &self.via {
            Some(via) => why_lost(via).map(String::from),
            None => None,
        }
        .unwrap_or_else(|| format!("the program {}{ENDED}", self.pid))
    }

    /// Whether the program runs, after a look at it as long as `LISTENS`, for
    /// one that was asked nothing.
    fn runs(&mut self) -> bool {
        let _ = self.reader.get_ref().set_read_timeout(Some(LISTENS));
        match self.reader.fill_buf() {
            Ok(read) => !read.is_empty(),
            Err(e) => silent(&e) && !self.gone() || e.kind() == std::io::ErrorKind::Interrupted,
        }
    }

    /// The program's answer to `request`, or why there is none. It has
    /// `ANSWERS` for it, but for a patch as long as it lives: what that
    /// converts has no bound, and it goes in whether or not anyone waits.
    pub(crate) fn ask(&mut self, request: &str) -> Result<Value, String> {
        let (pid, word) = (self.pid, request.split(' ').next().unwrap_or(request));
        if word == "patch" {
            let says =
                format!("tondo: still waiting for the program {pid} to take the change in: Ctrl-C ends the wait\n");
            let until = self.patience.map(|patience| std::time::Instant::now() + patience);
            let mut wait = Wait { until, says: Some(says), ..Wait::default() };
            let answer = self.answer(request, &mut wait);
            let _ = self.reader.get_ref().set_read_timeout(Some(ANSWERS));
            return answer.ok_or_else(|| match self.patience.filter(|_| wait.over()) {
                Some(patience) => {
                    format!("the program {pid} has not answered in {} s: {MAY_GO_IN}", patience.as_secs())
                }
                None => self.why_ended(),
            });
        }
        let mut line = String::new();
        match writeln!(self.writer, "{request}").and_then(|()| self.reader.read_line(&mut line)) {
            Err(e) if silent(&e) => return Err(format!("the program {pid} did not answer `{word}` in time{BUSY}")),
            Ok(0) | Err(_) => return Err(self.why_ended()),
            Ok(_) => {}
        }
        serde_json::from_str(&line).map_err(|e| format!("the program {} answered `{}`: {e}", self.pid, line.trim()))
    }
}

/// Why a connection through `command` to the program `pid` ended with no word of
/// the program's end, or none where the program is what ended: whether it answers
/// another, which `command` has `ANSWERS` to make, as an `ssh` whose network went away
/// may take minutes. One that ends with no word is made again meanwhile: a program
/// that ends closes its sockets one after another, and may still take a connection
/// once another is gone.
pub(crate) fn why_lost(via: &Via) -> Option<&'static str> {
    let until = std::time::Instant::now() + to_tell(ANSWERS);
    loop {
        match reached_again(via, until) {
            Reached::Answers => return Some(LOST_RUNS_ON),
            Reached::Gone => return None,
            Reached::Nothing => return Some(LOST_SILENT),
            Reached::Cut if std::time::Instant::now() >= until => return Some(LOST_SILENT),
            Reached::Cut => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// What another connection to a program finds.
enum Reached {
    Answers,
    Gone,
    /// It got in, and ended with no word.
    Cut,
    Nothing,
}

/// One more connection through `via`, until `until`. Its command is ended once that is
/// known, with what it started, and by the signal that ends this process: it would keep
/// this one's error output open.
fn reached_again(via: &Via, until: std::time::Instant) -> Reached {
    use std::os::unix::process::CommandExt;
    let (Via { command, here, .. }, name) = (via.clone(), via.pid.to_string());
    crate::debug::end_owned_on_signals();
    let child = crate::debug::starting(|| {
        let child = reaching(&command, &name).ok()?.process_group(0).spawn().ok()?;
        crate::debug::own(-(child.id() as i32));
        Some(child)
    });
    let Some(mut child) = child else { return Reached::Nothing };
    let (input, output) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
    let (says, said) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Nobody waits longer than this for it, which needs no word.
        let mut wait = Wait { says: Some(String::new()), ..Wait::default() };
        let again = through(input, output, || None, &command, &name, capabilities().strongest());
        let _ = says.send(match again.map(|mut program| program.answer("info", &mut wait)) {
            Ok(Some(_)) => Reached::Answers,
            Ok(None) => Reached::Cut,
            Err(why) if here && why.starts_with(GONE) => Reached::Gone,
            Err(_) => Reached::Nothing,
        });
    });
    let left = until.saturating_duration_since(std::time::Instant::now());
    let reached = said.recv_timeout(left).unwrap_or(Reached::Nothing);
    // It leads its group, whose number is its own until it is waited for.
    let group = -(child.id() as i32);
    unsafe { libc::kill(group, libc::SIGKILL) };
    crate::debug::disown(group);
    std::thread::spawn(move || child.wait());
    reached
}

/// A connection to the socket at `path`, or `WouldBlock` where its queue of
/// connections has no room within `wait`: a program that is stopped takes none out,
/// and each look at it leaves one there. macOS refuses one more at once.
fn connected(path: &Path, wait: Duration) -> std::io::Result<UnixStream> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let name = path.as_os_str().as_bytes();
    // With a zero after it.
    if name.len() >= address.sun_path.len() || name.contains(&0) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    let done = |result: i32| if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(result) };
    // SAFETY: the socket is this function's own, and the address lives through the call.
    unsafe {
        let stream = UnixStream::from_raw_fd(done(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0))?);
        done(libc::fcntl(stream.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC))?;
        raises_nothing(&stream)?;
        // Linux bounds the wait for room by the time that a write has.
        stream.set_write_timeout(Some(wait))?;
        let size = size_of_val(&address) as libc::socklen_t;
        while let Err(e) = done(libc::connect(stream.as_raw_fd(), (&raw const address).cast(), size)) {
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        stream.set_write_timeout(None)?;
        Ok(stream)
    }
}

/// From now on a write to `stream` once nobody reads it fails, and raises no
/// `SIGPIPE`, which would end a command without a word, though what it asked was
/// done: a program may end at any time. On Linux each write asks for that
/// (`MSG_NOSIGNAL`). On macOS the socket has it, set before it is connected or as
/// its pair is made, and Rust sets it only on a socket that it makes to connect.
fn raises_nothing(stream: &UnixStream) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let on: libc::c_int = 1;
        let size = size_of_val(&on) as libc::socklen_t;
        // SAFETY: the value lives through the call.
        let set = unsafe {
            libc::setsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&raw const on).cast(), size)
        };
        if set != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = stream;
    Ok(())
}

/// The two ends of a conversation, either of which may go before the other.
pub(crate) fn pair() -> std::io::Result<(UnixStream, UnixStream)> {
    let (one, other) = UnixStream::pair()?;
    raises_nothing(&one)?;
    raises_nothing(&other)?;
    Ok((one, other))
}

/// Make the debugger's next write fail even if another test's child has
/// a copy of the peer. On macOS shutting down the peer can still leave
/// this end writable. Shut down the socket the debugger uses.
#[cfg(test)]
pub(crate) fn close(writer: &UnixStream) {
    writer.shutdown(std::net::Shutdown::Both).unwrap();
}

/// Whether a process runs. One that ended and nobody collected still
/// answers a signal, as an orphan does in a container with no init, which
/// never collects it. One whose first thread ended has the state of such a
/// process on Linux while its other threads run.
pub(crate) fn alive(pid: u32) -> bool {
    // One that may not be signalled, as from a sandbox, is there.
    if unsafe { libc::kill(pid as i32, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = size_of_val(&info) as i32;
        // 1 looks among those that ended too.
        let read =
            unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDT_SHORTBSDINFO, 1, (&raw mut info).cast(), size) };
        read != size || info.pbsi_status != libc::SZOMB
    }
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // From its state on; its count of threads is the eighteenth.
        let fields = stat.rsplit_once(") ").map_or("", |(_, fields)| fields);
        let threads = fields.split(' ').nth(17).and_then(|threads| threads.parse::<u32>().ok());
        !fields.starts_with('Z') || threads.is_some_and(|threads| threads > 1)
    }
}

/// The programs running now, each with its `info`, and the process IDs of
/// those that listen and did not answer in time. A socket that nobody listens
/// at is removed; but not one whose process runs, as one that starts listens
/// just after it made it.
fn running() -> (Vec<Value>, Vec<u32>) {
    let (mut found, mut silent, seen) = elsewhere_running();
    let Ok(entries) = std::fs::read_dir(directory()) else { return (found, silent) };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // A socket of another container that shares this directory is
        // named by its process ID there: it is listed by the one here.
        if entry.metadata().is_ok_and(|file| seen.contains(&(file.dev(), file.ino()))) {
            continue;
        }
        match listed(pid) {
            Ok(Some(info)) => found.push(info),
            Ok(None) => silent.push(pid),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && !alive(pid) => {
                let _ = std::fs::remove_file(entry.path());
            }
            Err(_) => {}
        }
    }
    found.sort_by_key(|info| info["pid"].as_u64());
    silent.sort_unstable();
    (found, silent)
}

/// The `info` of a program that listens, or nothing where it does not answer
/// soon, as one that is stopped, which must not hold the list up.
fn listed(pid: u32) -> std::io::Result<Option<Value>> {
    const SOON: Duration = Duration::from_millis(500);
    let mut program = match Program::connect_as(pid, SOON, Access::Observe) {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
        connected => connected?,
    };
    program.reader.get_ref().set_read_timeout(Some(SOON))?;
    match program.ask("info") {
        Ok(info) => Ok(Some(info)),
        Err(_) if program.runs() => Ok(None),
        // It ended meanwhile.
        Err(_) => Err(std::io::ErrorKind::UnexpectedEof.into()),
    }
}

/// The programs of the processes this one sees that are in another file
/// system, as another container's, whose sockets `/proc` reaches; each
/// said by the process ID this one knows it by; those that did not answer in
/// time; and the sockets, by device and inode.
fn elsewhere_running() -> (Vec<Value>, Vec<u32>, Vec<(u64, u64)>) {
    let (mut found, mut silent, mut seen) = (Vec::new(), Vec::new(), Vec::new());
    let Ok(entries) = std::fs::read_dir("/proc") else { return (found, silent, seen) };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Some(socket) = elsewhere(pid).then(|| socket_elsewhere(pid)).flatten() else { continue };
        if let Ok(file) = std::fs::metadata(&socket) {
            seen.push((file.dev(), file.ino()));
        }
        match listed(pid) {
            Ok(Some(mut info)) => {
                info["pid"] = json!(pid);
                found.push(info);
            }
            Ok(None) => silent.push(pid),
            Err(_) => {}
        }
    }
    (found, silent, seen)
}

pub(crate) fn program_name(info: &Value) -> &str {
    let program = info["program"].as_str().unwrap_or_default();
    program.rsplit('/').next().unwrap_or(program)
}

/// `tondo ps [--json]`.
pub fn ps(json: bool) -> Result<(), String> {
    // Those of the machine `--via` reaches, as its `tondo ps` lists them.
    if let Some(command) = VIA.get() {
        let words: Vec<&str> = command.split_whitespace().collect();
        let (program, arguments) = words.split_first().ok_or("--via takes the command that reaches the programs")?;
        let mut child = std::process::Command::new(program)
            .args(arguments)
            .args(["tondo", "ps", "--capability-stdin"])
            .args(json.then_some("--json"))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run `{command}`: {e}"))?;
        let mut input = child.stdin.take().expect("piped");
        writeln!(input, "{}", authentication(Access::Observe).map_err(|e| e.to_string())?)
            .map_err(|e| format!("cannot authenticate through `{command}`: {e}"))?;
        drop(input);
        let status = child.wait().map_err(|e| format!("cannot wait for `{command}`: {e}"))?;
        return if status.success() { Ok(()) } else { Err(format!("`{command} tondo ps` failed")) };
    }
    let (programs, silent) = running();
    for pid in &silent {
        say(&format!("tondo: the program {pid} did not answer in time: {SILENT}\n"));
    }
    if json {
        crate::cli::print_json("ps", true, json!({ "programs": programs }));
        return Ok(());
    }
    if programs.is_empty() {
        if silent.is_empty() {
            println!("no Tondo program started with TONDO_DIAGNOSTICS=1 is running");
        }
        return Ok(());
    }
    println!("{:<9} {:>9}  {:>9}  PROGRAM", "PID", "UPTIME", "WORKERS");
    for info in &programs {
        let mut line = info["program"].as_str().unwrap_or_default().to_string();
        for argument in info["arguments"].as_array().into_iter().flatten() {
            line.push(' ');
            line.push_str(argument.as_str().unwrap_or_default());
        }
        let uptime = duration(info["uptime_ms"].as_f64().unwrap_or(0.0) / 1000.0);
        // How many workers run its code at once, of the processors it may
        // use: fewer with `TONDO_WORKERS`.
        let workers = match (info["workers"].as_u64(), info["processors"].as_u64()) {
            (Some(workers), Some(processors)) => format!("{workers} of {processors}"),
            _ => "-".to_string(),
        };
        println!("{:<9} {uptime:>9}  {workers:>9}  {line}", info["pid"]);
    }
    Ok(())
}

/// Why a program that listens may not answer, as far as it can be told.
const SILENT: &str = "it is stopped, busy or stuck, or it ended and a process it started holds its socket";

/// The program a command names: its process ID, or its file's name when
/// one running program has it.
fn target(name: &str) -> Result<u32, String> {
    if let Ok(pid) = name.parse::<u32>() {
        return Ok(pid);
    }
    let (programs, silent) = running();
    let matching: Vec<u64> =
        programs.iter().filter(|info| program_name(info) == name).filter_map(|info| info["pid"].as_u64()).collect();
    let silent: Vec<String> = silent.iter().map(u32::to_string).collect();
    let silent = silent.join(", ");
    match matching.as_slice() {
        [pid] => {
            if !silent.is_empty() {
                say(&format!(
                    "tondo: `{name}` is the program {pid}; one that did not answer in time may have that name too, of {silent}\n"
                ));
            }
            Ok(*pid as u32)
        }
        [] if !silent.is_empty() => Err(format!(
            "no running Tondo program that answers is named `{name}`; it may be one that did not answer in time ({SILENT}): give its process ID, of {silent}"
        )),
        [] => Err(format!(
            "no running Tondo program is named `{name}`; `tondo ps` lists those started with TONDO_DIAGNOSTICS=1"
        )),
        pids => {
            let pids: Vec<String> = pids.iter().map(u64::to_string).collect();
            Err(format!("{} programs are named `{name}`: give a process ID, one of {}", pids.len(), pids.join(", ")))
        }
    }
}

/// The command that reaches the programs the tools look at, on another
/// machine or in a container (`--via`), when it is not this one.
static VIA: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// From now on, the programs are where `command` reaches, through
/// `tondo relay` there.
pub fn reach_via(command: String) {
    let _ = VIA.set(command);
}

pub(crate) fn connect(name: &str) -> Result<Program, String> {
    connect_via(name, VIA.get().map(String::as_str))
}

fn connect_observe(name: &str) -> Result<Program, String> {
    connect_via_as(name, VIA.get().map(String::as_str), Access::Observe)
}

/// A connection to the program `name`, here or where `via` reaches.
pub(crate) fn connect_via(name: &str, via: Option<&str>) -> Result<Program, String> {
    connect_via_as(name, via, Access::Control)
}

fn connect_via_as(name: &str, via: Option<&str>, access: Access) -> Result<Program, String> {
    if let Some(command) = via {
        return via_as(command, name, access);
    }
    let pid = target(name)?;
    Program::connect_as(pid, ANSWERS, access).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock => format!("the program {pid} did not answer in time: {SILENT}"),
        std::io::ErrorKind::PermissionDenied => e.to_string(),
        _ => format!(
            "no Tondo program with process ID {pid} answers: a program serves the tools when it starts with TONDO_DIAGNOSTICS=1, and `tondo ps` lists those that do"
        ),
    })
}

/// A connection to a program on another machine, or in a container,
/// through a command that runs `tondo relay <name>` there, as `ssh host` or
/// `docker exec -i box`: what the relay reads and writes is the program's
/// connection, after a first line with its process ID.
pub(crate) fn via(command: &str, name: &str) -> Result<Program, String> {
    via_as(command, name, Access::Control)
}

fn via_as(command: &str, name: &str, access: Access) -> Result<Program, String> {
    let mut child = reaching(command, name)?.spawn().map_err(|e| format!("cannot run `{command}`: {e}"))?;
    let (input, output) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
    through(input, output, move || child.wait().ok()?.code(), command, name, access)
}

/// `command` with `tondo relay <name>`, to be started.
fn reaching(command: &str, name: &str) -> Result<std::process::Command, String> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let Some((program, arguments)) = words.split_first() else {
        return Err("--via takes the command that reaches the program's machine, as `ssh host`".into());
    };
    let mut relay = std::process::Command::new(program);
    relay.args(arguments).args(["tondo", "relay", name]);
    relay.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
    Ok(relay)
}

/// The connection that what `reaching` gives makes, by its input and output; `ended`
/// waits for its end and gives its exit code.
fn through(
    mut input: std::process::ChildStdin,
    output: std::process::ChildStdout,
    ended: impl FnOnce() -> Option<i32> + Send + 'static,
    command: &str,
    name: &str,
    access: Access,
) -> Result<Program, String> {
    writeln!(input, "{}", authentication(access).map_err(|e| e.to_string())?)
        .map_err(|e| format!("cannot authenticate through `{command}`: {e}"))?;
    input.flush().map_err(|e| format!("cannot authenticate through `{command}`: {e}"))?;
    let mut output = BufReader::new(output);
    let mut first = String::new();
    let _ = output.read_line(&mut first);
    let answer = serde_json::from_str::<Value>(&first).unwrap_or_default();
    if let Some(gone) = answer["gone"].as_u64() {
        // A script around the relay may stay.
        std::thread::spawn(ended);
        return Err(format!("{GONE}{gone}"));
    }
    let Some(pid) = answer["relay"].as_u64() else {
        // What the command said instead, which may come on its output, as
        // `docker exec -i` gives its own errors.
        let mut said = first;
        let _ = output.read_to_string(&mut said);
        let status = ended();
        let said = said.trim();
        let said = if said.is_empty() { String::new() } else { format!(": {said}") };
        let hint = match status {
            // A shell's "command not found", as where nothing installed it.
            Some(127) => {
                "; no `tondo` is where it reaches: put one there, as a static tondo copied into a container with `docker cp tondo box:/tondo`, reached with `--via \"docker exec -i -e PATH=/ box\"`"
            }
            _ => "",
        };
        return Err(format!("`{command} tondo relay {name}` did not reach the program{said}{hint}"));
    };
    // One end of a pair of sockets is the connection; the other goes to
    // and from the relay.
    let (ours, theirs) = pair().map_err(|e| e.to_string())?;
    let mut to_relay = theirs.try_clone().map_err(|e| e.to_string())?;
    let mut from_relay = theirs;
    std::thread::spawn(move || {
        fails_unread(&input);
        passed(&mut to_relay, &mut input)
    });
    std::thread::spawn(move || {
        passed(&mut output, &mut from_relay);
        let _ = from_relay.shutdown(std::net::Shutdown::Both);
        ended()
    });
    let reader = BufReader::new(ours.try_clone().map_err(|e| e.to_string())?);
    let via = Some(Via { command: command.to_string(), pid: pid as u32, here: answer["here"] == true });
    Ok(Program { pid: pid as u32, reader, writer: ours, via, here: false, ended: false, patience: None })
}

/// From now on, a write of this thread's to `pipe` once nobody reads it fails,
/// and does not end this process by `SIGPIPE`: a relay may end at any time.
/// macOS sends that signal to the process, but lets a pipe send none.
fn fails_unread(pipe: &std::process::ChildStdin) {
    #[cfg(target_os = "macos")]
    unsafe {
        use std::os::fd::AsRawFd;
        libc::fcntl(pipe.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
    }
    #[cfg(not(target_os = "macos"))]
    unsafe {
        let _ = pipe;
        let mut only: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut only);
        libc::sigaddset(&mut only, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &only, std::ptr::null_mut());
    }
}

/// Gives `text` to a process that this one started, as all of its input: one
/// that ends before it has read it fails that, and does not end this process. On a
/// thread of its own, as whose output this one writes to may end it still.
pub(crate) fn feed(mut input: std::process::ChildStdin, text: &str) -> std::io::Result<()> {
    std::thread::scope(|scope| {
        let writes = scope.spawn(move || {
            fails_unread(&input);
            input.write_all(text.as_bytes())
        });
        writes.join().expect("a write")
    })
}

/// `tondo relay <pid|name>`: joins its standard input and output to a
/// running program's connection, for a debugger on another machine that
/// reaches this one with `--via`; its first line is the program's process
/// ID, with whether it is of a process seen from here, or says that no
/// process has it, which then tells a program that ended from a connection
/// that did.
pub fn relay(name: &str) -> Result<(), String> {
    accept_capability()?;
    // A side that closes fails the copy toward it, which ends the relay.
    crate::serving();
    let program = connect_via_as(name, None, capabilities().strongest()).inspect_err(|_| {
        let Ok(pid) = name.parse::<u32>() else { return };
        // A process that ends closes its connections a moment before it is gone.
        const EACH: Duration = Duration::from_millis(50);
        for _ in 0..to_tell(20 * EACH).as_millis() / EACH.as_millis() {
            if !alive(pid) {
                return println!("{}", json!({ "gone": pid }));
            }
            std::thread::sleep(EACH);
        }
    })?;
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{}", json!({ "relay": program.pid, "here": program.here })).map_err(|e| e.to_string())?;
    stdout.flush().map_err(|e| e.to_string())?;
    let Program { reader, mut writer, .. } = program;
    let mut reader = reader.into_inner();
    let _ = reader.set_read_timeout(None);
    std::thread::spawn(move || {
        passed(&mut std::io::stdin(), &mut writer);
        let _ = writer.shutdown(std::net::Shutdown::Write);
    });
    passed(&mut reader, &mut std::io::stdout());
    Ok(())
}

/// Passes what `from` says to `to` until it ends, each piece at once: a
/// debugger waits for every answer.
fn passed(from: &mut impl std::io::Read, to: &mut impl Write) {
    let mut buffer = [0u8; 8192];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                if to.write_all(&buffer[..read]).and_then(|_| to.flush()).is_err() {
                    return;
                }
            }
        }
    }
}

/// `tondo counters <pid|name> [--interval <seconds>] [--count <n>]
/// [--json]`: every interval, the counters and the rate of each total
/// since the last time.
pub fn counters(name: &str, interval: Duration, count: Option<u64>, json: bool) -> Result<(), String> {
    let mut program = connect_observe(name)?;
    let info = program.ask("info")?;
    let mut last = program.ask("counters")?;
    let terminal = std::io::stdout().is_terminal() && !json;
    let mut shown = 0;
    while count.is_none_or(|count| shown < count) {
        std::thread::sleep(interval);
        let now = match program.ask("counters") {
            Ok(now) => now,
            Err(ended) if shown > 0 && !ended.starts_with(LOST) => {
                eprintln!("tondo: {ended}");
                return Ok(());
            }
            Err(ended) => return Err(ended),
        };
        let rows = rows(&last, &now);
        if json {
            println!("{}", json!({ "pid": program.pid, "uptime_ms": now["uptime_ms"], "counters": rows }));
        } else {
            let mut out = String::new();
            if terminal {
                out.push_str("\x1b[H\x1b[2J");
            } else if shown > 0 {
                out.push('\n');
            }
            let uptime = duration(now["uptime_ms"].as_f64().unwrap_or(0.0) / 1000.0);
            out.push_str(&format!("{} (pid {}), up {uptime}\n", program_name(&info), program.pid));
            out.push_str(&table(&rows));
            print!("{out}");
        }
        let _ = std::io::stdout().flush();
        last = now;
        shown += 1;
    }
    Ok(())
}

/// Each counter with its value, and each total with its rate per second
/// since `last`.
fn rows(last: &Value, now: &Value) -> Vec<Value> {
    let seconds = (now["uptime_ms"].as_f64().unwrap_or(0.0) - last["uptime_ms"].as_f64().unwrap_or(0.0)) / 1000.0;
    let before = |name: &Value| {
        last["counters"].as_array().into_iter().flatten().find(|c| c["name"] == *name).and_then(|c| c["value"].as_i64())
    };
    let mut rows = Vec::new();
    for counter in now["counters"].as_array().into_iter().flatten() {
        let value = counter["value"].as_i64().unwrap_or(0);
        let mut row = json!({ "name": counter["name"], "unit": counter["unit"], "value": value });
        if counter["kind"] == "counter" {
            let rate = before(&counter["name"]).map_or(0.0, |b| (value - b) as f64 / seconds.max(0.001));
            row["rate"] = json!((rate * 10.0).round() / 10.0);
        }
        rows.push(row);
    }
    rows
}

/// The rows grouped by the first part of their names: a level as it is, a
/// total as its rate and, after it, the total.
fn table(rows: &[Value]) -> String {
    let mut out = String::new();
    let mut group = "";
    for row in rows {
        let name = row["name"].as_str().unwrap_or_default();
        let (first, label) = name.split_once('.').unwrap_or(("", name));
        if first != group {
            out.push_str(&format!("\n{first}\n"));
            group = first;
        }
        let unit = row["unit"].as_str().unwrap_or_default();
        let value = row["value"].as_i64().unwrap_or(0);
        let line = match row["rate"].as_f64() {
            Some(rate) => format!("{:>16}   total {}", rate_text(rate, unit), amount(value as f64, unit)),
            None => format!("{:>16}", amount(value as f64, unit)),
        };
        out.push_str(&format!("  {label:<24}{line}\n"));
    }
    out
}

fn amount(value: f64, unit: &str) -> String {
    match unit {
        "bytes" => bytes(value),
        "us" => duration(value / 1_000_000.0),
        _ => format!("{value}"),
    }
}

/// A rate: of bytes per second, of time as the share of each second it
/// took (more than 100% on several cores), or of events per second.
fn rate_text(rate: f64, unit: &str) -> String {
    match unit {
        "bytes" => format!("{}/s", bytes(rate)),
        "us" => format!("{:.1}%", rate / 10_000.0),
        _ => format!("{rate:.1}/s"),
    }
}

fn bytes(value: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = value;
    let mut unit = 0;
    while value.abs() >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{value:.0} B") } else { format!("{value:.1} {}", units[unit]) }
}

fn duration(seconds: f64) -> String {
    match seconds {
        s if s < 0.001 => format!("{:.0} us", s * 1_000_000.0),
        s if s < 1.0 => format!("{:.1} ms", s * 1000.0),
        s if s < 60.0 => format!("{s:.1} s"),
        s if s < 3600.0 => format!("{}m {:02}s", (s / 60.0) as u64, s as u64 % 60),
        s => format!("{}h {:02}m", (s / 3600.0) as u64, (s as u64 % 3600) / 60),
    }
}

// ---------------------------------------------------------------------------
// Traces
// ---------------------------------------------------------------------------

/// The program `tondo trace` traces: one that runs, by process ID or name,
/// or an executable it starts with its arguments, and whose that one is.
pub enum Traced {
    Running(String),
    Started(PathBuf, Vec<std::ffi::OsString>, Whose),
}

/// Whether an executable that `tondo` starts is one it built, or that of a
/// recording, which it knows for a Tondo program; or one the user named, which
/// may be any.
#[derive(Clone, Copy, PartialEq)]
pub enum Whose {
    Built,
    Named,
}

/// How many times Ctrl-C came.
static INTERRUPTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

extern "C" fn interrupted(_: i32) {
    INTERRUPTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// As `interrupted`, until the program answers that its trace began: one more
/// ends both at once, as before the trace.
extern "C" fn interrupted_as_it_begins(signal: i32) {
    interrupted(signal);
    unsafe { libc::signal(signal, crate::debug::ending as *const () as libc::sighandler_t) };
}

/// As `interrupted`, while what was recorded is written, which ends soon: it
/// goes on, and only a second one ends it.
extern "C" fn interrupted_as_it_writes(signal: i32) {
    interrupted(signal);
    unsafe { libc::signal(signal, libc::SIG_DFL) };
}

/// As `interrupted`, once the trace is over and its program is waited for:
/// it ends the program, whose end is all that is left to come.
extern "C" fn interrupted_at_the_end(signal: i32) {
    interrupted(signal);
    crate::debug::kill_owned();
}

/// How long one read of a program's answers waits, between two looks at
/// whether a Ctrl-C came.
const LISTENS: Duration = Duration::from_millis(200);

/// Whether a read ended with nothing in its time.
fn silent(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// The wait for a program that was asked to stop, which one that is stopped,
/// or stuck, never answers: after two seconds with nothing from it that is
/// said, and one more Ctrl-C ends the wait.
#[derive(Default)]
struct Wait {
    /// When it ends by itself, if that was said by then.
    until: Option<std::time::Instant>,
    /// How many reads in a row had nothing.
    silent: u32,
    /// How many times Ctrl-C had come when that was said.
    told: Option<u32>,
    /// What it says then, where it is not a trace that stops.
    says: Option<String>,
}

impl Wait {
    fn over(&self) -> bool {
        self.told.is_some_and(|told| {
            INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) > told
                || self.until.is_some_and(|until| std::time::Instant::now() >= until)
        })
    }

    fn silence(&mut self) {
        self.silent += 1;
        if self.silent == 10 {
            self.told = Some(INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst));
            let stops =
                "tondo: the program has not answered yet: Ctrl-C ends the wait for it, with what came until now\n";
            say(self.says.as_deref().unwrap_or(stops));
        }
    }
}

/// Writes to the error output, which nobody may read any more: that neither
/// ends this process, which would leave the program it started, nor matters.
pub(crate) fn say(text: &str) {
    unsafe {
        let before = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let _ = std::io::stderr().write_all(text.as_bytes());
        libc::signal(libc::SIGPIPE, before);
    }
}

/// Why a trace's connection, `program`, ended with no word of the program's
/// end, and a new connection to it where it runs on, which only its answer says:
/// one that a signal ends closes its sockets one after another, and may still
/// take a connection when the trace's is gone. No program closes one that asks
/// and listens, so an end with no answer is the program's; but not through
/// `--via`, whose command ends by itself too: that a program there let the
/// trace go is known only where it answered so, `told`.
fn let_go(program: &Program, told: bool, wait: &mut Wait) -> (&'static str, Option<Program>) {
    use std::io::ErrorKind::{ConnectionRefused, ConnectionReset, InvalidInput};
    let &Program { pid, here, .. } = program;
    let (connected, ended) = match &program.via {
        Some(Via { command, .. }) => (via(command, &pid.to_string()).ok(), false),
        None => match Program::connect(pid, ANSWERS) {
            // It may have ended since.
            Ok(program) => (Some(Program { here, ..program }), true),
            // macOS refuses to set the timeout of one that closed meanwhile, as
            // invalid. A socket that is not there may have been removed.
            Err(e) => {
                let closed = matches!(e.kind(), ConnectionRefused | ConnectionReset | InvalidInput);
                (None, closed || here && !alive(pid))
            }
        },
    };
    if let Some(mut other) = connected
        && other.answer("info", wait).is_some()
    {
        let why = if told || program.via.is_none() {
            "the program let the trace go, as nobody read it for a second"
        } else {
            LOST_RUNS_ON
        };
        return (why, Some(other));
    }
    if ended && !wait.over() {
        return ("the program ended before it said all of it", None);
    }
    (LOST_SILENT, None)
}

/// Has a program record what it does for this trace: its `info`, and its
/// answer. A program that this started runs from when it is asked, and may end
/// before its answer is read: from then on a Ctrl-C is the trace's.
fn begin(program: &mut Program, instructions: bool) -> Result<(Value, Value), String> {
    let info = program.ask("info")?;
    unsafe { libc::signal(libc::SIGINT, interrupted_as_it_begins as *const () as libc::sighandler_t) };
    let reply = program.ask(if instructions { "trace instructions" } else { "trace" })?;
    match reply["error"].as_str() {
        Some(error) => Err(format!("the program {} cannot be traced: {error}", program.pid)),
        None => Ok((info, reply)),
    }
}

/// What a trace gathered, but for its events, which go to the timeline as they
/// come.
#[derive(Default)]
pub(crate) struct Recording {
    timeline: Option<Timeline>,
    pub(crate) samples: Samples,
    pub(crate) frames: serde_json::Map<String, Value>,
    /// The sets of labels the samples name, by number.
    pub(crate) labels: serde_json::Map<String, Value>,
    pub(crate) dropped: u64,
    pub(crate) lost: u64,
}

/// The samples of a program's threads.
#[derive(Default)]
pub(crate) struct Samples {
    all: Vec<Sampled>,
    /// Their stacks, each once, by its text.
    stacks: std::collections::HashMap<String, std::rc::Rc<Value>>,
}

pub(crate) struct Sampled {
    pub(crate) thread: u64,
    pub(crate) stack: std::rc::Rc<Value>,
    /// The number of its set of labels.
    pub(crate) labels: u64,
    /// The processor time its thread had taken, if the program says it.
    pub(crate) cpu: Option<u64>,
}

impl Samples {
    /// Adds one as the program says it: its time, thread, stack, labels and clock.
    pub(crate) fn add(&mut self, sample: &mut Value) {
        let stack = sample[2].take();
        let stack = self.stacks.entry(stack.to_string()).or_insert_with(|| stack.into()).clone();
        let (thread, labels) = (sample[1].as_u64().unwrap_or(0), sample[3].as_u64().unwrap_or(0));
        self.all.push(Sampled { thread, stack, labels, cpu: sample[4].as_u64() });
    }
}

impl std::ops::Deref for Samples {
    type Target = [Sampled];

    fn deref(&self) -> &[Sampled] {
        &self.all
    }
}

/// What `record` got: the program's `info` and process, what the trace
/// recorded, how a program it started ended when not well and not by the
/// trace, and the answer to what it asked as it stopped, or the memory a
/// program that exited said it had.
pub(crate) struct Recorded {
    pub(crate) info: Value,
    pub(crate) pid: u32,
    pub(crate) recording: Recording,
    pub(crate) end: Option<String>,
    pub(crate) asked: Option<Value>,
    pub(crate) started: std::time::Instant,
    /// What the program's sampling did, as it said at its end: the rounds
    /// of its sampling thread, the signals its threads heard and those that
    /// found no task running.
    pub(crate) sampled: Option<Value>,
    /// Whether the program ended while it was recorded.
    pub(crate) exited: bool,
    /// Whether a Ctrl-C ended the wait for a program that did not answer.
    pub(crate) left: bool,
    /// Why what came from the program ended with no word of its end, and is not
    /// all that it did.
    pub(crate) cut: Option<&'static str>,
}

/// The file of a timeline, from its program's `info` and process.
pub(crate) type TimelineFile<'a> = &'a dyn Fn(&Value, u32) -> PathBuf;

/// Records what a program does until it ends, `duration` passes or
/// Ctrl-C, which ends a program it started too; one more ends the wait for a
/// program that does not answer, with what it recorded until then. Before it
/// stops a program that runs, it asks it `ask`, as `memory` or `dump`, on a
/// connection of its own. A program it starts counts its memory only when
/// `counting`; with `instructions`, its threads are sampled by the
/// instructions they run rather than by time. The events go to the file that
/// `timeline` names from the program's `info` and process, if they are wanted.
/// From its end on, a Ctrl-C lets what was recorded be written, and the next
/// ends this process.
pub(crate) fn record(
    traced: Traced,
    duration: Option<Duration>,
    ask: Option<&str>,
    counting: bool,
    instructions: bool,
    timeline: Option<TimelineFile>,
) -> Result<Recorded, String> {
    let (mut program, running) = match traced {
        Traced::Running(name) => (connect(&name)?, None),
        Traced::Started(executable, arguments, whose) => {
            use crate::debug::{Running, end_owned_on_signals, own, reached, starting};
            use std::os::unix::process::CommandExt;
            end_owned_on_signals();
            // Its own process group, so that Ctrl-C ends the trace first.
            let child = starting(|| {
                let mut command = std::process::Command::new(&executable);
                command
                    .args(&arguments)
                    .env(
                        "TONDO_TRACE",
                        if counting {
                            "1"
                        } else if instructions {
                            "instructions"
                        } else {
                            "cpu"
                        },
                    )
                    .process_group(0);
                let child = spawn(&mut command);
                child.inspect(|child| own(-(child.id() as i32)))
            })
            .map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
            let (program, running) = reached(&executable, Running::Started(child), whose)?;
            (program, Some(running))
        }
    };
    let begun = begin(&mut program, instructions).and_then(|(info, reply)| {
        let file = timeline.map(|name| Timeline::new(name(&info, program.pid), &info, program.pid, &reply["clock"]));
        Ok((info, file.transpose()?))
    });
    let (info, timeline) = match begun {
        Ok(begun) => begun,
        // With no trace of it, a program this started would run on by itself.
        Err(message) => {
            if let Some(running) = running {
                running.end();
            }
            return Err(message);
        }
    };
    let mut child = running.and_then(crate::debug::Running::child);
    unsafe { libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t) };
    let mut recording = Recording { timeline, ..Recording::default() };
    let _ = program.reader.get_ref().set_read_timeout(Some(LISTENS));
    let started_at = std::time::Instant::now();
    // Whether it is to stop: its time passed, or a Ctrl-C came.
    let over = || {
        INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) > 0
            || duration.is_some_and(|duration| started_at.elapsed() >= duration)
    };
    let mut stopping = false;
    let mut asked = None;
    let mut sampled = None;
    let mut exited = false;
    let mut cut = true;
    let mut told = false;
    let mut line = String::new();
    // One for both that it is asked, `ask` and the stop.
    let mut wait = Wait::default();
    while !wait.over() {
        if !stopping && over() {
            stopping = true;
            if let Some(request) = ask {
                let other = connect(&program.pid.to_string()).ok();
                asked = other.and_then(|other| Program { here: program.here, ..other }.answer(request, &mut wait));
            }
            let _ = writeln!(program.writer, "stop");
        }
        match program.reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                wait.silent = 0;
                let Ok(chunk) = serde_json::from_str::<Value>(&line) else { break };
                line.clear();
                // It let the trace go before, and no end of it comes.
                if chunk.get("error").is_some() {
                    told = true;
                    break;
                }
                if chunk.get("end").is_some() {
                    sampled = chunk.get("sampled").cloned();
                    exited = chunk["end"] == "exit";
                    cut = false;
                    // A program that exits says what memory it had.
                    if !chunk["memory"].is_null() && asked.is_none() {
                        if let Some(Value::Object(frames)) = chunk.get("frames") {
                            recording.frames.extend(frames.clone());
                        }
                        asked = Some(json!({ "memory": chunk["memory"], "frames": {} }));
                    }
                    break;
                }
                recording.add(chunk);
            }
            Err(e) if silent(&e) => {
                if program.gone() {
                    break;
                }
                if stopping {
                    wait.silence();
                }
            }
            Err(_) => break,
        }
    }
    let (cut, mut other) = if cut && !wait.over() {
        // What it is asked later is waited for as long as it takes, and so is this.
        let until = duration.filter(|_| ask.is_none()).and_then(|duration| started_at.checked_add(duration));
        let (why, other) = let_go(&program, told, &mut Wait { until, ..Wait::default() });
        (Some(why), other)
    } else {
        (None, None)
    };
    // It answers what it is asked without its trace too: when the trace was to
    // end, unless it ends first.
    if let (Some(other), Some(request), false) = (&mut other, ask, stopping) {
        while !stopping && other.runs() {
            stopping = over();
        }
        if stopping {
            asked = other.answer(request, &mut wait);
        }
    }
    let left = wait.over();
    let mut end = None;
    if let Some(child) = child.as_mut() {
        // A program may take long to end once its trace did, as in what its
        // C runs at the exit: a Ctrl-C ends it then too, and one that came
        // before its handler is seen here.
        unsafe { libc::signal(libc::SIGINT, interrupted_at_the_end as *const () as libc::sighandler_t) };
        stopping |= INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) > 0;
        // One that let the trace go runs on, but no longer than it was to.
        while let Some(duration) = duration.filter(|_| cut.is_some() && !stopping)
            && matches!(child.try_wait(), Ok(None))
        {
            std::thread::sleep(Duration::from_millis(20));
            stopping = started_at.elapsed() >= duration;
        }
        // A trace stopped early ends the program it started at once, even
        // one that computes without waiting, which `SIGINT` would cancel
        // only at its next wait; otherwise how the program ended is told,
        // unless it ended well. What it started, in its group, ends with it.
        if stopping {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.kill();
        }
        let status = child.wait();
        crate::debug::disown(-(child.id() as i32));
        stopping |= INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) > 0;
        if let Ok(status) = status
            && !status.success()
            && !stopping
        {
            end = Some(ended(status, "the program"));
        }
    }
    unsafe { libc::signal(libc::SIGINT, interrupted_as_it_writes as *const () as libc::sighandler_t) };
    let pid = program.pid;
    Ok(Recorded { info, pid, recording, end, asked, started: started_at, sampled, exited, left, cut })
}

/// `tondo trace`: records until the program ends, `duration` passes or
/// Ctrl-C, then writes the timeline and the profile.
pub fn trace(traced: Traced, duration: Option<Duration>, output: Option<PathBuf>, as_json: bool) -> Result<(), String> {
    // `<output>.json` and `<output>.folded`, as the name of either file
    // given names both: `worker.trace.json` is `worker.trace`'s.
    let base = |info: &Value, pid: u32| {
        let Some(path) = &output else { return PathBuf::from(format!("{}-{}", program_name(info), pid)) };
        let name = path.to_string_lossy();
        PathBuf::from(name.strip_suffix(".json").or(name.strip_suffix(".folded")).unwrap_or(&name).to_string())
    };
    let named = |info: &Value, pid: u32, ending: &str| {
        let mut name = base(info, pid).into_os_string();
        name.push(ending);
        PathBuf::from(name)
    };
    let file = |info: &Value, pid: u32| named(info, pid, ".json");
    let Recorded { info, pid, mut recording, end, cut, .. } = record(traced, duration, None, true, false, Some(&file))?;
    if let Some(why) = cut {
        say(&format!("tondo: this trace is cut short: {why}, and what it did after that is missing\n"));
    }
    let (timeline, profile) = (file(&info, pid), named(&info, pid, ".folded"));
    let (events, past) = recording.timeline.take().map_or(Ok((0, None)), Timeline::finish)?;
    recording.dropped += past.map_or(0, |(lost, _)| lost);
    let names = Names::new(&recording.frames, info["program"].as_str().unwrap_or_default());
    std::fs::write(&profile, recording.profile(&names))
        .map_err(|e| format!("cannot write {}: {e}", profile.display()))?;
    let mut summary = format!(
        "{events} events and {} samples: {} (open it in https://ui.perfetto.dev) and {} (a CPU profile for flamegraph.pl, inferno or speedscope)",
        recording.samples.len(),
        timeline.display(),
        profile.display()
    );
    if recording.dropped + recording.lost > 0 {
        summary.push_str(&format!(
            "; {} events and {} samples were lost, too many to keep",
            recording.dropped, recording.lost
        ));
    }
    if let Some((_, until)) = past {
        summary.push_str(&format!(
            "; the timeline ends after {}, as it holds no more events, and the profile goes on",
            self::duration(until / 1_000_000.0)
        ));
    }
    if as_json {
        let fields = json!({
            "timeline": timeline,
            "profile": profile,
            "events": events,
            "samples": recording.samples.len(),
            "lost": { "events": recording.dropped, "samples": recording.lost },
            "ended": end,
        });
        crate::cli::print_json("trace", true, fields);
        return Ok(());
    }
    if let Some(end) = end {
        summary.push_str(&format!("; {end}"));
    }
    eprintln!("tondo: {summary}");
    Ok(())
}

/// How a process ended, as a report says it: `who` ended by a signal, or
/// exited with a status.
pub(crate) fn ended(status: std::process::ExitStatus, who: &str) -> String {
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        let name = match signal {
            4 => "SIGILL",
            6 => "SIGABRT",
            7 if cfg!(target_os = "linux") => "SIGBUS",
            10 if cfg!(target_os = "macos") => "SIGBUS",
            8 => "SIGFPE",
            9 => "SIGKILL",
            11 => "SIGSEGV",
            15 => "SIGTERM",
            _ => return format!("{who} ended by signal {signal}"),
        };
        return format!("{who} ended by signal {signal} ({name})");
    }
    format!("{who} exited with status {}", status.code().unwrap_or(-1))
}

/// Set when the editor leaves: nobody waits for what it had `tondo` start.
pub(crate) static LEFT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Why no program of this machine can listen where the tools look for it, which
/// `error` said as one tried: such a program goes on without its socket.
fn no_socket(error: &std::io::Error) -> Option<String> {
    let directory = directory();
    let shown = directory.display();
    if error.kind() == std::io::ErrorKind::InvalidInput {
        return Some(format!("a socket in {shown} has too long a path; give TMPDIR a shorter one"));
    }
    let _ = crate::user_cache::make(&directory);
    (!crate::user_cache::alone(&directory)).then(|| {
        format!("{shown} cannot be made, or is not this user's alone; give TMPDIR a directory where it can be made")
    })
}

/// Connects to a program this trace started, once it listens. One that `tondo`
/// built has long to do so, as a busy machine may take over ten seconds to
/// start it. Whoever started it ends it when this fails (`debug::reached`).
pub(crate) fn started(executable: &std::path::Path, pid: u32, whose: Whose) -> Result<Program, String> {
    let cap = Duration::from_secs(if whose == Whose::Built { 60 } else { 10 });
    let deadline = std::time::Instant::now() + cap;
    loop {
        let error = match Program::connect(pid, ANSWERS) {
            Ok(program) => return Ok(program),
            Err(error) => error,
        };
        if !alive(pid) {
            return Err(format!("{} ended before it could be traced", executable.display()));
        }
        if LEFT.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(format!("the editor left before {} started", executable.display()));
        }
        if let Some(why) = no_socket(&error) {
            return Err(format!("the tools cannot reach {}: {why}", executable.display()));
        }
        if std::time::Instant::now() > deadline {
            let why = match whose {
                Whose::Built => format!(
                    "did not answer in {} s: it has not started, or its TMPDIR is not the one of this tondo",
                    cap.as_secs()
                ),
                Whose::Named => "does not answer: it is not a Tondo program".to_string(),
            };
            return Err(format!("{} {why}", executable.display()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Recording {
    fn add(&mut self, chunk: Value) {
        let Value::Object(mut chunk) = chunk else { return };
        if let Some(Value::Object(frames)) = chunk.remove("frames") {
            self.frames.extend(frames);
        }
        if let Some(timeline) = &mut self.timeline {
            timeline.add(&chunk, &self.frames);
        }
        if let Some(Value::Array(mut samples)) = chunk.remove("samples") {
            samples.iter_mut().for_each(|sample| self.samples.add(sample));
        }
        if let Some(Value::Object(labels)) = chunk.remove("labels") {
            self.labels.extend(labels);
        }
        self.dropped += chunk.get("dropped").and_then(Value::as_u64).unwrap_or(0);
        self.lost += chunk.get("lost").and_then(Value::as_u64).unwrap_or(0);
    }

    /// The samples as folded stacks: the frames from the outermost, joined
    /// by `;`, and how many samples had them.
    fn profile(&self, names: &Names) -> String {
        let mut counts: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
        for sample in self.samples.iter() {
            let frames: Vec<String> = sample
                .stack
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .flat_map(|a| names.functions(a.as_str().unwrap_or_default()).into_iter().rev())
                .collect();
            *counts.entry(frames.join(";")).or_default() += 1;
        }
        counts.iter().map(|(stack, count)| format!("{stack} {count}\n")).collect()
    }
}

/// The timeline of a trace in Trace Event Format, written as the events come:
/// each thread a track, with a slice for each run of a task and for each long
/// call of C, and the collector's pauses on a track of their own.
struct Timeline {
    file: PathBuf,
    out: std::io::BufWriter<std::fs::File>,
    /// Why some of it could not be written.
    failed: Option<std::io::Error>,
    pid: u32,
    /// The program's clock as the trace started.
    clock: u64,
    /// What each task alive runs, from its spawn, or for one spawned before
    /// the trace, the outermost function where it waits.
    labels: std::collections::HashMap<u64, std::rc::Rc<str>>,
    /// The task that each thread runs, and since when.
    running: std::collections::BTreeMap<u64, (u64, f64)>,
    /// The runs of each task with no name yet, which wait for it; the task of each
    /// run that waited, in their order; and how many may.
    nameless: std::collections::HashMap<u64, Vec<Run>>,
    waited: std::collections::VecDeque<u64>,
    holds: usize,
    threads: std::collections::BTreeSet<u64>,
    /// The last time heard of.
    end: f64,
    /// How many events it has, and how many more it takes.
    events: u64,
    room: u64,
    /// How many came once it took no more.
    past: u64,
}

/// A task that ran on a thread, for a time from `start`, and what it did then.
struct Run {
    task: u64,
    thread: u64,
    start: f64,
    took: f64,
    then: String,
    ended: bool,
}

/// How many runs wait for the name of their task. The program takes the events of
/// one thread after another's, so the start of a task may come some pieces after
/// its end; and one spawned before the trace has a name once it waits.
const HOLDS: usize = 1 << 16;

/// The events a timeline takes, the first of a trace: some 80 MB of tasks that
/// only start and end.
const EVENTS: u64 = 1 << 20;

impl Timeline {
    fn new(file: PathBuf, info: &Value, pid: u32, clock: &Value) -> Result<Timeline, String> {
        let out = std::fs::File::create(&file).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        let mut timeline = Timeline {
            file,
            out: std::io::BufWriter::new(out),
            failed: None,
            pid,
            clock: clock.as_u64().unwrap_or(0),
            labels: std::collections::HashMap::from([(1, "main".into())]),
            running: Default::default(),
            nameless: Default::default(),
            waited: Default::default(),
            holds: HOLDS,
            threads: Default::default(),
            end: 0.0,
            events: 0,
            room: EVENTS,
            past: 0,
        };
        timeline.write("{\"displayTimeUnit\":\"ms\",\"traceEvents\":[");
        let process = json!({ "ph": "M", "name": "process_name", "pid": pid, "args": { "name": program_name(info) } });
        timeline.write(&process.to_string());
        let collector = json!({ "ph": "M", "name": "thread_name", "tid": 0, "args": { "name": "collector" } });
        timeline.put(collector);
        Ok(timeline)
    }

    fn write(&mut self, text: &str) {
        if self.failed.is_none() {
            self.failed = self.out.write_all(text.as_bytes()).err();
        }
    }

    /// Writes an event after the one before.
    fn put(&mut self, mut event: Value) {
        event["pid"] = json!(self.pid);
        self.write(&format!(",\n{event}"));
    }

    /// Microseconds since the trace started, as Trace Event Format times.
    fn micros(&self, nanos: &Value) -> f64 {
        round(nanos.as_u64().unwrap_or(0).saturating_sub(self.clock) as f64 / 1000.0)
    }

    fn label(&self, task: u64) -> String {
        self.labels.get(&task).map_or_else(|| format!("task {task}"), |label| label.to_string())
    }

    /// Adds a piece of the trace, whose addresses `frames` has.
    fn add(&mut self, piece: &serde_json::Map<String, Value>, frames: &serde_json::Map<String, Value>) {
        for sample in piece.get("samples").and_then(Value::as_array).into_iter().flatten() {
            self.threads.insert(sample[1].as_u64().unwrap_or(0));
            if self.past == 0 {
                self.end = self.end.max(self.micros(&sample[0]));
            }
        }
        let events = piece.get("events").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let (events, past) = events.split_at(events.len().min((self.room - self.events) as usize));
        self.name(events, frames);
        events.iter().for_each(|event| self.event(event, frames));
        self.events += events.len() as u64;
        self.past += past.len() as u64;
        // Of a thread that recorded more than there was room for, the stop of what
        // it runs may be among what was lost. A program that does not say which
        // were cut has it of all. What is lost after the timeline's last
        // event is of no run in it.
        if self.past == 0 && piece.get("dropped").and_then(Value::as_u64).is_some_and(|dropped| dropped > 0) {
            match piece.get("cut").and_then(Value::as_array) {
                Some(cut) => cut.iter().filter_map(Value::as_u64).for_each(|thread| {
                    self.running.remove(&thread);
                }),
                None => self.running.clear(),
            }
        }
    }

    /// Learns what the tasks of these events run.
    fn name(&mut self, events: &[Value], frames: &serde_json::Map<String, Value>) {
        for event in events {
            let task = event[3].as_u64().unwrap_or(0);
            let stack = match event[0].as_str() {
                Some("spawn") => &event[5],
                Some("stop") if event[4] == "waits" && !self.labels.contains_key(&task) => &event[5],
                _ => continue,
            };
            if let Some(function) = begins(frames, stack) {
                self.labels.insert(task, function.into());
                self.named(task);
            }
        }
    }

    fn event(&mut self, event: &Value, frames: &serde_json::Map<String, Value>) {
        let (ts, tid) = (self.micros(&event[1]), event[2].as_u64().unwrap_or(0));
        self.end = self.end.max(ts);
        self.threads.insert(tid);
        let task = event[3].as_u64().unwrap_or(0);
        match event[0].as_str().unwrap_or_default() {
            "run" => {
                self.running.insert(tid, (task, ts));
            }
            "stop" => {
                let ran = self.running.remove(&tid).filter(|(ran, _)| *ran == task);
                let then = match event[4].as_str().unwrap_or_default() {
                    "done" => "finished".to_string(),
                    "yields" => "let others run".to_string(),
                    _ => format!("waits at {}", place(frames, &event[5])),
                };
                let ended = event[4] == "done";
                if let Some((_, start)) = ran {
                    let run = Run { task, thread: tid, start, took: round(ts - start), then, ended };
                    if self.labels.contains_key(&task) {
                        self.ran(run);
                    } else {
                        self.nameless.entry(task).or_default().push(run);
                        self.waited.push_back(task);
                    }
                    if self.waited.len() > self.holds
                        && let Some(first) = self.waited.pop_front()
                    {
                        self.named(first);
                    }
                } else if ended {
                    self.labels.remove(&task);
                }
            }
            "spawn" => {
                let function = begins(frames, &event[5]).map_or_else(|| self.label(task), String::from);
                self.put(json!({ "ph": "i", "s": "t", "name": format!("spawns {function}"), "tid": tid,
                    "ts": ts, "args": { "task": task, "at": place(frames, &event[6]) } }));
            }
            "pause" => {
                let took = event[3].as_f64().unwrap_or(0.0) / 1000.0;
                self.put(json!({ "ph": "X", "name": "collector pause", "tid": 0, "ts": ts - took, "dur": took }));
            }
            "call" => {
                let took = event[4].as_f64().unwrap_or(0.0) / 1000.0;
                self.put(json!({ "ph": "X", "name": "call of C", "tid": tid, "ts": ts - took, "dur": took,
                    "args": { "task": task, "at": place(frames, &event[5]) } }));
            }
            "panic" => {
                self.put(json!({ "ph": "i", "s": "g", "name": "panic", "tid": tid, "ts": ts,
                    "args": { "task": task, "message": event[4] } }));
            }
            _ => {}
        }
    }

    /// Draws the runs of a task that waited for its name.
    fn named(&mut self, task: u64) {
        self.nameless.remove(&task).into_iter().flatten().for_each(|run| self.ran(run));
    }

    /// Draws a run, with the name of its task if it came; none is needed after its
    /// end.
    fn ran(&mut self, run: Run) {
        let Run { task, thread, start, took, then, ended } = run;
        self.put(json!({ "ph": "X", "name": self.label(task), "tid": thread, "ts": start, "dur": took,
            "args": { "task": task, "then": then } }));
        if ended {
            self.labels.remove(&task);
        }
    }

    /// Ends the file: how many events it has, and when more came than it takes,
    /// how many, and the time in microseconds of its last.
    fn finish(mut self) -> Result<(u64, Option<(u64, f64)>), String> {
        while let Some(task) = self.waited.pop_front() {
            self.named(task);
        }
        // A task that runs when the trace ends, or whose stop its thread
        // had not recorded as the program ended, runs to the end.
        for (thread, (task, start)) in std::mem::take(&mut self.running) {
            let (took, then) = (round(self.end - start), "ran as the trace ended".to_string());
            self.ran(Run { task, thread, start, took, then, ended: false });
        }
        for tid in std::mem::take(&mut self.threads) {
            let name = if tid == 1 { "main thread".to_string() } else { format!("thread {tid}") };
            self.put(json!({ "ph": "M", "name": "thread_name", "tid": tid, "args": { "name": name } }));
        }
        self.write("]}\n");
        match self.failed.or(self.out.flush().err()) {
            Some(error) => Err(format!("cannot write {}: {error}", self.file.display())),
            None => Ok((self.events, (self.past > 0).then_some((self.past, self.end)))),
        }
    }
}

/// What a task runs, from the stack where it starts or waits: its outermost
/// function, and at each address the one its code was inlined in.
fn begins<'a>(frames: &'a serde_json::Map<String, Value>, stack: &Value) -> Option<&'a str> {
    let function = stack.as_array().into_iter().flatten().rev().filter_map(Value::as_str).find_map(|address| {
        let frame = frames.get(address)?;
        let calls = frame["inlined"].as_array().and_then(|calls| calls.last());
        calls.and_then(|call| call["function"].as_str()).or_else(|| frame["function"].as_str())
    })?;
    Some(function.strip_prefix("spawn ").unwrap_or(function))
}

/// Where the innermost frame of the program in a stack is: its function,
/// file and line.
fn place(frames: &serde_json::Map<String, Value>, stack: &Value) -> String {
    let addresses = stack.as_array().into_iter().flatten().filter_map(Value::as_str);
    for address in addresses {
        let Some(frame) = frames.get(address) else { continue };
        if let (Some(function), Some(file)) = (frame["function"].as_str(), frame["file"].as_str()) {
            return format!("{file}:{} in {function}", frame["line"]);
        }
    }
    "an unknown place".into()
}

/// The names of the addresses of a trace: the program's functions as the
/// runtime describes them, and others from the symbols of the file that
/// holds them.
pub(crate) struct Names<'a> {
    frames: &'a serde_json::Map<String, Value>,
    program: String,
    symbols: std::cell::RefCell<std::collections::HashMap<String, Vec<Function>>>,
}

impl<'a> Names<'a> {
    pub(crate) fn new(frames: &'a serde_json::Map<String, Value>, program: &str) -> Names<'a> {
        Names { frames, program: program.to_string(), symbols: Default::default() }
    }

    /// A frame's function.
    pub(crate) fn function(&self, address: &str) -> String {
        let frame = &self.frames[address];
        if let Some(function) = frame["function"].as_str() {
            return function.to_string();
        }
        let image = frame["image"].as_str().filter(|i| !i.is_empty()).unwrap_or(&self.program).to_string();
        let offset = frame["offset"].as_u64().unwrap_or(0);
        match self.symbol(&image, offset) {
            Some(symbol) => symbol,
            None => format!("{}+{offset:#x}", image.rsplit('/').next().unwrap_or(&image)),
        }
    }

    /// A frame's function, and those its code was inlined into, from the
    /// innermost out.
    pub(crate) fn functions(&self, address: &str) -> Vec<String> {
        let inlined = self.frames[address]["inlined"].as_array().into_iter().flatten();
        let outer = inlined.filter_map(|frame| frame["function"].as_str().map(String::from));
        std::iter::once(self.function(address)).chain(outer).collect()
    }

    /// The function of a file whose code holds `offset`, from where the
    /// file is loaded.
    fn symbol(&self, image: &str, offset: u64) -> Option<String> {
        let mut cache = self.symbols.borrow_mut();
        let symbols = cache.entry(image.to_string()).or_insert_with(|| functions(image));
        let at = symbols.partition_point(|(address, ..)| *address <= offset).checked_sub(1)?;
        let (address, size, name) = &symbols[at];
        (*size == 0 || offset < address + size).then(|| name.clone())
    }
}

/// A function a file defines: its offset from where the file is loaded,
/// its size and its name.
type Function = (u64, u64, String);

fn functions(path: &str) -> Vec<Function> {
    use object::{Object, ObjectSegment, ObjectSymbol};
    let Ok(data) = std::fs::read(path) else { return Vec::new() };
    let Ok(file) = object::File::parse(data.as_slice()) else { return Vec::new() };
    // Offsets count from where the file's header is loaded: the segment
    // that maps it, at 0x1_0000_0000 in an executable for macOS.
    let base = file
        .segments()
        .find(|s| s.file_range().0 == 0 && s.file_range().1 > 0)
        .map_or(file.relative_address_base(), |s| s.address());
    // Mach-O writes every symbol with an underscore before its name.
    let macho = file.format() == object::BinaryFormat::MachO;
    let name = |raw: &str| demangled(if macho { raw.strip_prefix('_').unwrap_or(raw) } else { raw });
    let mut out: Vec<Function> = file
        .symbols()
        .chain(file.dynamic_symbols())
        .filter(|s| s.kind() == object::SymbolKind::Text && s.address() >= base)
        .filter_map(|s| Some((s.address() - base, s.size(), name(s.name().ok()?))))
        .collect();
    out.sort();
    out.dedup_by_key(|(address, ..)| *address);
    out
}

/// Microseconds to the nanosecond.
fn round(micros: f64) -> f64 {
    (micros * 1000.0).round() / 1000.0
}

/// A symbol as Rust or C would write it: without the hash Rust adds.
fn demangled(symbol: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(symbol))
}

// ---------------------------------------------------------------------------
// Dumps
// ---------------------------------------------------------------------------

/// `tondo dump <pid|name>`: asks a running program for a dump and writes
/// it, with every frame named, so that it reads anywhere.
pub fn dump(name: &str, output: Option<PathBuf>, as_json: bool) -> Result<(), String> {
    let mut program = connect(name)?;
    let _ = program.reader.get_ref().set_read_timeout(Some(Duration::from_secs(60)));
    let mut dump = program.ask("dump")?;
    if dump.get("dump").is_none() {
        return Err(format!("the program {} gave no dump: {dump}", program.pid));
    }
    name_frames(&mut dump);
    let path =
        output.unwrap_or_else(|| PathBuf::from(format!("{}-{}.dump.json", program_name(&dump["info"]), program.pid)));
    let text = serde_json::to_string_pretty(&dump).unwrap_or_default();
    std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    if as_json {
        crate::cli::print_json("dump", true, json!({ "file": path, "summary": summary(&dump) }));
        return Ok(());
    }
    print!("{}", summary(&dump));
    eprintln!("tondo: the dump is in {}; `tondo dump read {}` shows it", path.display(), path.display());
    Ok(())
}

/// `tondo dump plugin <lldb|gdb>`: writes the debugger's `tondo` command,
/// which has the program write a dump and shows it with `dump read`, or
/// answer `locals` and `print` in a frame, and says how the debugger loads
/// it.
pub fn plugin(debugger: &str, json: bool) -> Result<(), String> {
    let (script, load) = match debugger {
        "lldb" => (include_str!("plugins/tondo_lldb.py"), "command script import"),
        "gdb" => (include_str!("plugins/tondo_gdb.py"), "source"),
        other => return Err(format!("dump plugin is for lldb or gdb, not `{other}`")),
    };
    let tondo = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::driver::cache_dir().join("plugins");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot write to {}: {e}", dir.display()))?;
    let path = dir.join(format!("tondo_{debugger}.py"));
    let script = script.replace("@TONDO@", &tondo.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
    std::fs::write(&path, script).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let command = format!("{load} {}", path.display());
    match json {
        true => crate::cli::print_json("dump-plugin", true, json!({ "file": path, "load": command })),
        false => println!("{command}"),
    }
    Ok(())
}

/// What `tondo dump read` shows of a dump.
pub enum View {
    Summary,
    Tasks,
    Task(u64),
    Heap,
    /// Every object of a debug build, by type, or one and what holds it.
    Objects,
    Object(String),
    /// The bindings of a frame: of a task, the first with some by default.
    Locals(Option<u64>, usize),
    /// A binding or a part of one, as `user.name` or `items[2]`.
    Print(String, Option<u64>, usize),
    /// What the dump says went wrong: who waits for whom, and where the
    /// memory is.
    Why,
    /// The tasks by the stack they share.
    Stacks,
    /// The requests in flight, the oldest first.
    Requests,
    /// What the program did last.
    Events,
    /// Where its files came from, and whether those at hand are the same.
    Sources,
    /// Where a text is: in values, stacks, contexts and the memory's sites.
    Find(String),
}

/// The frame of a dump's task that a view names.
fn dump_frame<'a>(dump: &Value, tasks: &'a [Value], task: Option<u64>, frame: usize) -> Result<&'a Value, String> {
    // A build without probes keeps a value only where it still is as the
    // task stops, as what a failed check had not let go of.
    let none = match dump["info"]["probes"] == false {
        true => {
            "this dump has no bindings of that task: a build without `--debug` keeps a value only where it \
                 still is when the task stops, and at a check that fails, as of bounds, those its code still \
                 held; a build with `--debug` keeps them all"
        }
        false => "this dump has no bindings of that task: a task must have reached a line of the program",
    };
    let has_frames = |t: &&Value| t["frames"].as_array().is_some_and(|frames| !frames.is_empty());
    let chosen = match task {
        Some(id) => tasks.iter().find(|t| t["id"] == id).ok_or(format!("the dump has no task {id}"))?,
        None => tasks.iter().find(has_frames).ok_or(none)?,
    };
    let frames = chosen["frames"].as_array().filter(|frames| !frames.is_empty()).ok_or(none)?;
    let shown =
        |frames: &[Value]| frames.iter().map(|f| f["at"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
    frames.get(frame).ok_or(format!("that task has bindings in these frames: {}", shown(frames).join(", ")))
}

/// What a path names in a frame of a dump: a binding, then its parts, each
/// by the name `.field`, `[2]` or `["key"]`.
pub fn dumped_value<'a>(frame: &'a Value, path: &str) -> Option<&'a Value> {
    let end = path.find(['.', '[']).unwrap_or(path.len());
    let (name, mut rest) = path.split_at(end);
    let bindings = frame["bindings"].as_array()?;
    let mut value = bindings.iter().find(|binding| binding["name"] == name)?;
    while !rest.is_empty() {
        let parts = value["parts"].as_array()?;
        let part = parts.iter().find(|part| part["name"].as_str().is_some_and(|name| rest.starts_with(name)))?;
        rest = &rest[part["name"].as_str()?.len()..];
        value = part;
    }
    Some(value)
}

/// What a dump's frames in `file` held in a binding named `name`: each
/// different value, with its task and line, for an editor to show.
pub fn dumped_bindings(dump: &Value, file: &str, name: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for task in tasks(dump) {
        for frame in task["frames"].as_array().into_iter().flatten() {
            let at = frame["at"].as_str().unwrap_or_default();
            if !at.starts_with(&format!("{file}:")) {
                continue;
            }
            let bindings = frame["bindings"].as_array().into_iter().flatten();
            for binding in bindings.filter(|binding| binding["name"] == name) {
                let value = binding["value"].as_str().unwrap_or_default();
                let line = format!("`{value}` (task {}, {at})", task["id"]);
                if !found.contains(&line) {
                    found.push(line);
                }
            }
        }
    }
    found
}

/// The JSON of a dump's file, compressed or not.
fn raw(path: &std::path::Path, bytes: &[u8]) -> Result<Value, String> {
    let mut text = Vec::new();
    let bytes = match bytes.starts_with(&[0x1f, 0x8b]) {
        true => {
            let mut decoder = flate2::read::GzDecoder::new(bytes);
            std::io::Read::read_to_end(&mut decoder, &mut text)
                .map_err(|e| format!("{} is not a dump: {e}", path.display()))?;
            &text[..]
        }
        false => bytes,
    };
    serde_json::from_slice(bytes).map_err(|e| format!("{} is not a dump: {e}", path.display()))
}

/// The last dump a log holds, as `TONDO_DUMP=stderr` writes one into the
/// error output: compressed, in base64, between marks; none in a file of
/// another kind.
fn from_log(bytes: &[u8]) -> Option<Result<Vec<u8>, String>> {
    const BEGIN: &[u8] = b"-----BEGIN TONDO DUMP-----";
    const END: &[u8] = b"-----END TONDO DUMP-----";
    let find = |from: usize, mark: &[u8]| bytes[from..].windows(mark.len()).position(|w| w == mark).map(|at| at + from);
    let mut start = None;
    let mut at = 0;
    while let Some(found) = find(at, BEGIN) {
        start = Some(found + BEGIN.len());
        at = found + BEGIN.len();
    }
    let start = start?;
    let Some(end) = find(start, END) else {
        return Some(Err("the log's last dump is cut short: its end is missing".to_string()));
    };
    // Each line of the log, as a container's runtime may prefix one with
    // its time, gives what follows its last space.
    let mut encoded = Vec::new();
    for line in bytes[start..end].split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let word = line.rsplit(|&b| b == b' ').next().unwrap_or(line);
        encoded.extend_from_slice(word);
    }
    Some(base64_decoded(&encoded).ok_or_else(|| "the log's last dump is damaged".to_string()))
}

/// Base64 of RFC 4648 with its padding, or none when it is not.
fn base64_decoded(text: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let text = text.strip_suffix(b"==").or_else(|| text.strip_suffix(b"=")).unwrap_or(text);
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut held) = (0u32, 0u32);
    for &c in text {
        bits = (bits << 6) | u32::from(value(c)?);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    Some(out)
}

/// A dump from its file, compressed or not, or from a log, with every frame
/// named.
pub fn load(path: &std::path::Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    // A core holds the program's memory, where the marks of a log may be.
    let core = bytes.starts_with(b"\x7fELF") || bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    let bytes = match (!core).then(|| from_log(&bytes)).flatten() {
        Some(found) => found.map_err(|e| format!("{}: {e}", path.display()))?,
        None => bytes,
    };
    let mut dump = match core {
        true => crate::cores::read(path, None)?,
        false => raw(path, &bytes)?,
    };
    if dump.get("dump").is_none() {
        return Err(format!("{} is not a dump of a Tondo program", path.display()));
    }
    name_frames(&mut dump);
    Ok(dump)
}

/// The dumps in a directory, the oldest first; those that do not read are
/// left out.
fn dumps_in(dir: &std::path::Path) -> Result<Vec<(PathBuf, Value)>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let is_dump = |path: &PathBuf| {
        let name = path.to_string_lossy();
        name.ends_with(".dump.json") || name.ends_with(".dump.json.gz")
    };
    let files = entries.flatten().map(|entry| entry.path()).filter(is_dump);
    let mut dumps: Vec<(PathBuf, Value)> = files.filter_map(|path| Some((path.clone(), load(&path).ok()?))).collect();
    dumps.sort_by(|a, b| a.1["time_ms"].as_f64().unwrap_or(0.0).total_cmp(&b.1["time_ms"].as_f64().unwrap_or(0.0)));
    Ok(dumps)
}

/// What says two dumps are the same failure: why the program stopped, by
/// its code and not its message, which holds values; and the functions it
/// was in, without their lines, which move from a build to the next.
fn signature(dump: &Value) -> String {
    let tasks = tasks(dump);
    let running = tasks.iter().find(|t| t["state"] == "runs" && !tondo_frames(t).is_empty());
    let task = running.or(tasks.first());
    let functions = task.map_or(Vec::new(), tondo_frames);
    let functions: Vec<&str> = functions.iter().filter_map(|f| f.split_once(" in ").map(|(_, f)| f)).take(5).collect();
    let message = dump["message"].as_str().unwrap_or_default();
    let code = message.split(':').next().filter(|code| code.starts_with("panic[")).unwrap_or_default();
    let parts = [dump["reason"].as_str().unwrap_or_default(), code, &functions.join("\n")];
    crate::driver::fingerprint(&parts.map(str::as_bytes))[..12].to_string()
}

/// The commit of the program a dump is of, if it says.
fn commit_of(dump: &Value) -> Value {
    roots_of(dump).roots.first().filter(|root| root.prefix.is_empty()).map_or(Value::Null, |root| json!(root.commit))
}

/// What `dump test` found to call: where the test goes, and what it says.
struct Reproduction {
    file: PathBuf,
    name: String,
    text: String,
    function: String,
}

/// A test that calls the function of `frame` of the task that failed with
/// what the dump says it had; the innermost it can, when no frame is asked.
/// With `bench`, a benchmark of that call instead (testing 10.4).
fn reproduction(dump: &Value, frame: Option<u64>, bench: bool) -> Result<Reproduction, String> {
    let tasks = tasks(dump);
    let running = tasks.iter().find(|t| t["state"] == "runs" && !tondo_frames(t).is_empty());
    let task = running.or(tasks.first()).ok_or("the dump has no tasks")?;
    let values = dump["values"].as_array().map_or(&[][..], Vec::as_slice);
    let of_task: Vec<&Value> = values.iter().filter(|v| v["task"] == task["id"]).collect();
    let mut frames: Vec<u64> = of_task.iter().filter_map(|v| v["frame"].as_u64()).collect();
    frames.dedup();
    // A file outside the directory here stops it, where one that is only
    // missing, as the standard library's, is passed over.
    let named = of_task.iter().filter_map(|v| file_and_function(v["at"].as_str().unwrap_or_default()));
    if let Some((file, _)) = named.into_iter().find(|&(file, _)| outside(file)) {
        return Err(format!(
            "{file} is outside the directory here, by its name or through a link, and `dump test` reads and writes only below it: run it where the program's sources are, from a dump of a build made there"
        ));
    }
    let mut why = String::new();
    for &at in frames.iter().filter(|&&at| frame.is_none_or(|frame| frame == at)) {
        let bound: Vec<&&Value> = of_task.iter().filter(|v| v["frame"] == at).collect();
        let Some((file, function)) = file_and_function(bound[0]["at"].as_str().unwrap_or_default()) else { continue };
        if function == "main" || function.starts_with("spawn ") {
            continue;
        }
        let Some(text) = here(file) else {
            why = format!("{file} is not here: run this where the program's sources are");
            continue;
        };
        let Some(start) = text.find(&format!("fn {function}(")).or_else(|| text.find(&format!("fn {function}[")))
        else {
            why = format!("`{function}` is not in {file}: it changed since this build");
            continue;
        };
        let after = start + "fn ".len() + function.len();
        let Some(list) = crate::refactor::list_at(&text, after) else { continue };
        let names: Vec<&str> = list.items.iter().map(|&(a, b)| crate::refactor::parameter_name(&text[a..b])).collect();
        let value = |name: &str| bound.iter().find(|v| v["name"] == name).and_then(|v| v["value"].as_str());
        if let Some(missing) = names.iter().find(|name| value(name).is_none_or(|value| value.contains('?'))) {
            why = format!("the dump has no value of `{missing}` in `{function}`: a build with --debug keeps them all");
            continue;
        }
        let rest = text[list.close + 1..].lines().next().unwrap_or_default();
        let question = if rest.contains('!') { "?" } else { "" };
        let gives = rest.trim_start().starts_with(':') && !rest.trim_start().starts_with(": !");
        let mut body = String::new();
        let mut arguments = Vec::new();
        for name in &names {
            let shown = value(name).unwrap_or_default();
            let bound = if *name == "self" { "receiver" } else { name };
            body.push_str(&format!("    let {bound} = {shown}\n"));
            if *name != "self" {
                arguments.push(name.to_string());
            }
        }
        let called = match (names.first(), function.split_once('.')) {
            (Some(&"self"), Some((_, method))) => format!("receiver.{method}({})", arguments.join(", ")),
            _ => format!("{function}({})", arguments.join(", ")),
        };
        body.push_str(&match (bench, gives) {
            // What the call gives is its answer, which the dump does not know.
            (true, true) => format!(
                "    // What `{function}` gives is not checked: hold it with `assert(testing.bench(...) == ...)`\n    _ = testing.bench(\"{function}\", () => {called})\n"
            ),
            (true, false) => format!("    testing.bench(\"{function}\", () => {called})\n"),
            (false, true) => format!("    _ = {called}{question}\n"),
            (false, false) => format!("    {called}{question}\n"),
        });
        let path = std::path::Path::new(file);
        let stem = path.file_stem().map_or(String::new(), |stem| stem.to_string_lossy().into_owned());
        let tests = path.with_file_name(format!("{stem}_test.to"));
        let existing = here(&tests.to_string_lossy()).unwrap_or_default();
        let base: String = function.split('.').map(crate::parser::capitalized_word).collect();
        let named = if bench { "bench" } else { "failedIn" };
        let mut name = format!("{named}{base}");
        let mut number = 1;
        while existing.contains(&format!("test {name} ")) {
            number += 1;
            name = format!("{named}{base}{number}");
        }
        let message = dump["message"].as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string();
        let said = match (dump["recording"] == true, message.is_empty()) {
            (true, _) => format!("// From a recording: {message}"),
            (false, true) => "// From a dump of the program as it ran".to_string(),
            (false, false) => format!("// From a dump: {message}"),
        };
        let test = format!("{said}\ntest {name} {{\n{body}}}\n");
        return Ok(Reproduction { file: tests, name, text: test, function: function.to_string() });
    }
    Err(match why.is_empty() {
        true => "the dump has no function with values to call".to_string(),
        false => why,
    })
}

/// The file and the function of a place a dump names, `file:line in
/// function`.
fn file_and_function(place: &str) -> Option<(&str, &str)> {
    let (file, function) = place.split_once(" in ")?;
    Some((file.rsplit_once(':').map_or(file, |(file, _)| file), function))
}

/// Whether `file`, as a dump names it, is outside the directory the command
/// runs in: a name a build would not give, or one that a link takes out of
/// it (`confined::left`).
fn outside(file: &str) -> bool {
    let below = crate::confined::Root::open(".");
    !crate::roots::clean(file)
        || below.and_then(|below| below.open_regular(file)).is_err_and(|error| crate::confined::left(&error))
}

/// The text of `file`, as a dump names it, read below the directory the
/// command runs in: a name a build would not give, or one that a link takes
/// out of it, is not here, as the dump may come from anywhere.
fn here(file: &str) -> Option<String> {
    let below = crate::roots::clean(file).then(|| crate::confined::Root::open(".")).and_then(Result::ok)?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut below.open_regular(file).ok()?, &mut text).ok()?;
    Some(text)
}

/// `tondo dump test <file> [--frame <n>] [--bench]`: writes the test of a
/// failure in a dump, next to the function, and says whether it fails as
/// the dump did; or a benchmark of the call, which it runs once.
pub fn dump_test(
    path: &std::path::Path,
    frame: Option<u64>,
    bench: bool,
    call: Option<(&str, Option<u64>)>,
    project: Option<&std::path::Path>,
    json: bool,
) -> Result<(), String> {
    // A recording gives the call of a function, by what it ran, as a dump
    // of the moment it starts would.
    let (dump, frame) = match call {
        Some((function, at)) => (called(path, function, at)?, Some(0)),
        None if path.is_dir() => {
            return Err(format!(
                "{} is a recording: --function <name> says whose call to take, the one that ran the most lines or, with --at <probe>, the one that ran there",
                path.display()
            ));
        }
        None => (load(path)?, frame),
    };
    // Its files are named from the project.
    if let Some(dir) = project {
        std::env::set_current_dir(dir).map_err(|e| format!("cannot enter {}: {e}", dir.display()))?;
    }
    let found = reproduction(&dump, frame, bench)?;
    if !project_of(&found.file).join("tondo.toml").exists() {
        let message = "a test lives in a project, and this file has none: `tondo init` makes one of its directory";
        return Err(format!("{message}\nthe test would be:\n{}", found.text));
    }
    // The test goes below the directory the command runs in, where `here`
    // read the function's file.
    let written_at = found.file.to_string_lossy().into_owned();
    let below = crate::confined::Root::open(".").map_err(|e| format!("cannot open the directory here: {e}"))?;
    let before = here(&written_at);
    // A benchmark calls `testing.bench`, which the file imports.
    let kept = match bench {
        true => importing_testing(before.as_deref().unwrap_or_default()),
        false => before.clone().unwrap_or_default(),
    };
    let gap = match kept.as_str() {
        "" => "",
        text if text.ends_with("\n\n") => "",
        text if text.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    let written = format!("{kept}{gap}{}", found.text);
    below.write_atomically(&written_at, written.as_bytes()).map_err(|e| format!("cannot write {written_at}: {e}"))?;
    // A value may not write back as code: what cannot compile does not stay.
    let tondo = std::env::current_exe().map_err(|e| e.to_string())?;
    let ran = std::process::Command::new(&tondo)
        .args(["test", "--filter", &found.name, "--json"])
        .current_dir(project_of(&found.file))
        .output()
        .map_err(|e| e.to_string())?;
    let report: Value = serde_json::from_slice(&ran.stdout).unwrap_or(Value::Null);
    if report["compiled"] == false || report["summary"]["executed"].as_u64().unwrap_or(0) == 0 {
        match before {
            Some(text) => below.write_atomically(&written_at, text.as_bytes()),
            None => below.remove(&written_at, false),
        }
        .map_err(|e| e.to_string())?;
        let said = String::from_utf8_lossy(&ran.stderr);
        let said = said.lines().find(|line| line.starts_with("error")).unwrap_or("it does not compile");
        return Err(format!(
            "the test does not compile, in it or in the project: {said}\nthe test was:\n{}",
            found.text
        ));
    }
    let reproduces = !ran.status.success();
    let shown = found.file.display();
    if bench {
        let (name, function) = (&found.name, &found.function);
        let source = if dump["recording"] == true { "the recording's" } else { "the dump's" };
        match json {
            true => crate::cli::print_json(
                "dump-test",
                true,
                json!({ "file": found.file, "test": name, "bench": true, "fails": reproduces }),
            ),
            false if reproduces => println!(
                "{shown}: `{name}` measures `{function}` with {source} values, which fail as the program did: the benchmark measures the failure"
            ),
            false => println!(
                "{shown}: `{name}` measures `{function}` with {source} values: `tondo test --bench --filter {name}`"
            ),
        }
        return Ok(());
    }
    match json {
        true => crate::cli::print_json(
            "dump-test",
            true,
            json!({ "file": found.file, "test": found.name, "reproduces": reproduces }),
        ),
        false if reproduces => println!("{shown}: `{}` fails as the dump did", found.name),
        false => println!("{shown}: `{}` passes: the failure takes more than these values", found.name),
    }
    Ok(())
}

/// The call of `function` that ran the most lines in the recording at
/// `dir`, or the one that ran at probe `at`, as a dump of where it starts:
/// its task, and the bindings of its frames.
fn called(dir: &std::path::Path, function: &str, at: Option<u64>) -> Result<Value, String> {
    let (tick, lines, task) = crate::debug::call_of(dir, function, at)?;
    let snapshot = crate::debug::snapshot_at(dir, tick)?;
    let mut values = Vec::new();
    for (index, frame) in snapshot["snapshot"]["frames"].as_array().into_iter().flatten().enumerate() {
        for local in frame["locals"].as_array().into_iter().flatten() {
            values.push(json!({
                "task": task, "frame": index, "at": frame["at"], "name": local["name"], "value": local["value"],
            }));
        }
    }
    let message = format!("the call of {function} at probe {tick}, which ran {lines} lines");
    Ok(json!({ "recording": true, "message": message, "tasks": [{ "id": task, "state": "runs" }], "values": values }))
}

/// `text`, a test file, with `import std.testing` after the module's
/// documentation that opens it, when it has none.
fn importing_testing(text: &str) -> String {
    if text.lines().any(|line| line.trim() == "import std.testing") {
        return text.to_string();
    }
    let opening: usize = text.split_inclusive('\n').take_while(|line| line.starts_with("//!")).map(str::len).sum();
    let (head, rest) = text.split_at(opening);
    let gap = match rest.trim_start().starts_with("import ") {
        true => "",
        false => "\n",
    };
    format!("{head}import std.testing\n{gap}{rest}")
}

/// The project a file is in, or where the file is.
fn project_of(file: &std::path::Path) -> PathBuf {
    let directory = file.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let directory = directory.canonicalize().unwrap_or_else(|_| directory.to_path_buf());
    directory.ancestors().find(|dir| dir.join("tondo.toml").exists()).unwrap_or(&directory).to_path_buf()
}

/// `tondo dump redact <file> <output>`: the dump without what the program
/// held, to attach where anyone reads it: where it was and how it went
/// stay; values, contexts, requests, texts and the words of a panic go.
pub fn redact(path: &std::path::Path, output: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut dump = raw(path, &bytes)?;
    if dump.get("dump").is_none() {
        return Err(format!("{} is not a dump of a Tondo program", path.display()));
    }
    // Of what it says, only the code of a panic is not the program's.
    let code = dump["message"].as_str().unwrap_or_default().split(':').next().filter(|code| code.starts_with("panic["));
    dump["message"] = json!(code.unwrap_or_default());
    // What is not as it should be, in a damaged dump, says nothing either.
    match dump["info"].as_object_mut() {
        Some(info) => drop(info.insert("arguments".to_string(), json!([]))),
        None => dump["info"] = json!({}),
    }
    dump["values"] = json!([]);
    dump["values_off"] = json!(true);
    dump["contexts_missing"] = json!("`tondo dump redact` took them out");
    // What is kept is named, not what goes: a field added to dumps later
    // stays out until someone says it can be shared.
    const KEPT: [&str; 21] = [
        "dump",
        "reason",
        "message",
        "info",
        "time_ms",
        "stopped",
        "counters",
        "counters_missing",
        "tasks",
        "heap",
        "sources",
        "lock_order",
        "values",
        "values_off",
        "frames",
        "objects",
        "objects_missing",
        "values_left_out",
        "values_cut",
        "locks_missing",
        "contexts_missing",
    ];
    const OF_TASK: [&str; 10] =
        ["id", "main", "state", "cancelled", "stack", "spawned", "locks", "wait", "woken", "wakes"];
    if let Some(object) = dump.as_object_mut() {
        object.retain(|key, _| KEPT.contains(&key.as_str()));
    }
    for task in dump["tasks"].as_array_mut().into_iter().flatten() {
        let Some(fields) = task.as_object_mut() else {
            *task = json!({});
            continue;
        };
        fields.retain(|key, _| OF_TASK.contains(&key.as_str()));
        if task["wait"].is_object() {
            task["wait"]["for"] = json!("a value");
        }
    }
    for object in dump["objects"]["list"].as_array_mut().into_iter().flatten() {
        if let Some(fields) = object.as_object_mut() {
            fields.remove("text");
        }
    }
    let text = serde_json::to_string(&dump).unwrap_or_default();
    std::fs::write(output, text).map_err(|e| format!("cannot write {}: {e}", output.display()))
}

/// `tondo dump group <dir>`: the dumps of a directory by the failure they
/// are, the most frequent first.
pub fn group(dir: &std::path::Path, since: Option<&str>, json: bool) -> Result<(), String> {
    let mut groups = groups_in(dir)?;
    // What came with a change: failures first seen after that commit, as
    // the repository here says.
    if let Some(since) = since {
        groups.retain(|group| group["first_commit"].as_str().is_some_and(|first| after(first, since)));
    }
    if json {
        crate::cli::print_json("dump-group", true, json!({ "groups": groups }));
        return Ok(());
    }
    if groups.is_empty() {
        println!("{} has no dumps", dir.display());
    }
    for group in &groups {
        let text = |key: &str| group[key].as_str().unwrap_or_default();
        println!("{} x {} {}", group["count"], text("signature"), text("reason"));
        if !text("message").is_empty() {
            println!("  {}", text("message"));
        }
        println!("  at {}", group["at"].as_str().unwrap_or("nowhere known"));
        if let Some(first) = group["first_commit"].as_str() {
            let short = |commit: &str| commit[..commit.len().min(10)].to_string();
            match group["last_commit"].as_str().filter(|last| *last != first) {
                Some(last) => println!("  first seen at {}, and still at {}", short(first), short(last)),
                None => println!("  seen at {}", short(first)),
            }
        }
        println!("  the last: {}", text("file"));
    }
    Ok(())
}

/// The failures in a directory of dumps, the most frequent first.
fn groups_in(dir: &std::path::Path) -> Result<Vec<Value>, String> {
    let mut groups: Vec<Value> = Vec::new();
    for (path, dump) in dumps_in(dir)? {
        let id = signature(&dump);
        let time = &dump["time_ms"];
        match groups.iter_mut().find(|g| g["signature"] == id) {
            Some(group) => {
                group["count"] = json!(group["count"].as_u64().unwrap_or(0) + 1);
                group["last_ms"] = time.clone();
                group["times"].as_array_mut().expect("a list").push(time.clone());
                group["file"] = json!(path);
                group["last_commit"] = commit_of(&dump);
                let known = group["lock_orders"].as_array_mut().expect("a list");
                for order in dump["lock_order"].as_array().into_iter().flatten() {
                    if !known.contains(order) {
                        known.push(order.clone());
                    }
                }
            }
            None => {
                let tasks = tasks(&dump);
                let at = tasks.iter().find(|t| t["state"] == "runs" && t["at"].is_string()).or(tasks.first());
                groups.push(json!({
                    "signature": id, "count": 1, "reason": dump["reason"], "file": path,
                    "message": dump["message"].as_str().unwrap_or_default().lines().next(),
                    "at": at.map(|t| &t["at"]), "first_ms": time, "last_ms": time,
                    "first_commit": commit_of(&dump), "last_commit": commit_of(&dump),
                    "stack": at.map_or(Vec::new(), tondo_frames),
                    "times": [time],
                    "lock_orders": dump["lock_order"].as_array().cloned().unwrap_or_default(),
                }));
            }
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group["count"].as_u64()));
    Ok(groups)
}

/// Whether `commit` came after `since`, in the repository here.
fn after(commit: &str, since: &str) -> bool {
    let ancestor = |first: &str, second: &str| {
        let run = std::process::Command::new("git").args(["merge-base", "--is-ancestor", first, second]).output();
        run.is_ok_and(|run| run.status.success())
    };
    ancestor(since, commit) && !ancestor(commit, since)
}

/// `tondo dump issue <dir> <signature>`: a failure of a directory of dumps
/// as an issue to file, in Markdown.
pub fn issue(dir: &std::path::Path, wanted: &str) -> Result<(), String> {
    let groups = groups_in(dir)?;
    let matching = |group: &&Value| group["signature"].as_str().is_some_and(|id| id.starts_with(wanted));
    let group = groups.iter().find(matching).ok_or_else(|| {
        format!("{} has no failure {wanted}: `tondo dump group {}` lists them", dir.display(), dir.display())
    })?;
    let text = |key: &str| group[key].as_str().unwrap_or_default();
    println!("# {}\n", text("message"));
    println!("Seen {} times, at {}.", group["count"], group["at"].as_str().unwrap_or("nowhere known"));
    match (group["first_commit"].as_str(), group["last_commit"].as_str()) {
        (Some(first), Some(last)) if first != last => println!("First seen at {first}, and still at {last}."),
        (Some(first), _) => println!("Seen at {first}."),
        _ => {}
    }
    println!("\n```");
    for frame in group["stack"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        println!("{frame}");
    }
    println!("```\n\nSignature `{}`. The last dump is {}.", text("signature"), text("file"));
    Ok(())
}

/// How many times each failure fell, over the time of all of them, as a
/// row of bars.
fn bars(times: &[f64], from: f64, to: f64) -> String {
    const BARS: usize = 24;
    let mut counts = [0u32; BARS];
    let width = ((to - from) / BARS as f64).max(1.0);
    for time in times {
        counts[(((time - from) / width) as usize).min(BARS - 1)] += 1;
    }
    let most = counts.iter().copied().max().unwrap_or(1).max(1);
    let rects: String = counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count > 0)
        .map(|(at, count)| {
            let height = (*count as f64 / most as f64 * 20.0).max(2.0);
            format!("<rect x=\"{}\" y=\"{:.1}\" width=\"4\" height=\"{height:.1}\"/>", at * 5, 20.0 - height)
        })
        .collect();
    format!("<svg width=\"120\" height=\"20\" fill=\"#c33\" role=\"img\">{rects}</svg>")
}

/// A page of the failures of a directory of dumps, the most frequent first,
/// each with how it went over time; those first seen after `since` when
/// there is one, and with links when it is `live`.
fn failures_page(dir: &std::path::Path, live: bool, since: Option<&str>) -> Result<String, String> {
    use crate::profile::escape;
    let mut groups = groups_in(dir)?;
    let times = |group: &Value| -> Vec<f64> {
        group["times"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect()
    };
    let all: Vec<f64> = groups.iter().flat_map(times).collect();
    let from = all.iter().copied().fold(f64::MAX, f64::min);
    let to = all.iter().copied().fold(0.0, f64::max);
    // The commits there are to choose from, before any is chosen.
    let mut commits: Vec<String> =
        groups.iter().filter_map(|group| group["first_commit"].as_str().map(str::to_string)).collect();
    commits.sort();
    commits.dedup();
    if let Some(since) = since {
        groups.retain(|group| group["first_commit"].as_str().is_some_and(|first| after(first, since)));
    }
    let refresh = if live { "<meta http-equiv=\"refresh\" content=\"5\">" } else { "" };
    let mut rows = String::new();
    for group in &groups {
        let text = |key: &str| escape(group[key].as_str().unwrap_or_default());
        let signature = text("signature");
        let short = |key: &str| text(key).chars().take(10).collect::<String>();
        let name = match live {
            true => format!("<a href=\"/failure/{signature}\">{}</a>", text("message")),
            false => text("message"),
        };
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{name}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            group["count"],
            bars(&times(group), from, to),
            text("at"),
            short("first_commit"),
            short("last_commit"),
        ));
    }
    let filters: String = match live && !commits.is_empty() {
        true => {
            let links: Vec<String> = commits
                .iter()
                .map(|commit| {
                    let short: String = escape(commit).chars().take(10).collect();
                    format!("<a href=\"/?since={}\">{short}</a>", escape(commit))
                })
                .collect();
            format!("<p>New after: <a href=\"/\">any</a> {}</p>", links.join(" "))
        }
        false => String::new(),
    };
    let shown = escape(&dir.display().to_string());
    let waits: String = request_time(dir)
        .iter()
        .take(20)
        .map(|place| {
            let text = |key: &str| escape(place[key].as_str().unwrap_or_default());
            let total = duration(place["ms"].as_f64().unwrap_or(0.0) / 1000.0);
            format!(
                "<tr><td>{total}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                place["times"],
                text("on"),
                text("at")
            )
        })
        .collect();
    // The slowest requests, as pictures.
    let dumps = dumps_in(dir).unwrap_or_default();
    let mut slowest: Vec<Value> = dumps.iter().flat_map(|(_, dump)| placed_requests(dump, "served")).collect();
    slowest.sort_by_key(|request| std::cmp::Reverse(request["ms"].as_u64()));
    let pictures: String = slowest
        .iter()
        .take(5)
        .map(|request| {
            let (method, path) =
                (request["method"].as_str().unwrap_or_default(), request["path"].as_str().unwrap_or_default());
            format!("<h3>{} {}</h3>{}", escape(method), escape(path), timeline_picture(request))
        })
        .collect();
    let pictures = match pictures.is_empty() {
        true => String::new(),
        false => format!("<h2>The slowest requests</h2>{pictures}"),
    };
    let waits = match waits.is_empty() {
        true => String::new(),
        false => format!(
            "<h2>Where requests wait</h2><table><tr><th>Total</th><th>Times</th><th>For</th><th>Where</th></tr>\n{waits}</table>"
        ),
    };
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">{refresh}<title>Failures of {shown}</title>\
         <style>body{{font:14px system-ui;margin:2em}}table{{border-collapse:collapse}}\
         td,th{{border-bottom:1px solid #ccc;padding:.4em .8em;text-align:left}}</style></head><body>\
         <h1>Failures of {shown}</h1><p>{} failures in {} dumps.</p>{filters}<table><tr><th>Times</th><th>Over time</th>\
         <th>Failure</th><th>Where</th><th>First seen</th><th>Last seen</th></tr>\n{rows}</table>{waits}{pictures}</body></html>\n",
        groups.len(),
        groups.iter().filter_map(|group| group["count"].as_u64()).sum::<u64>(),
    ))
}

/// Where the requests of a directory's dumps spent their time: what their
/// tasks waited for, by the line that waited, the longest first.
fn request_time(dir: &std::path::Path) -> Vec<Value> {
    let mut places: std::collections::HashMap<(String, String), (u64, u64)> = Default::default();
    for (_, dump) in dumps_in(dir).unwrap_or_default() {
        let requests = placed_requests(&dump, "requests").into_iter().chain(placed_requests(&dump, "served"));
        let steps: Vec<Value> = requests.flat_map(|r| r["steps"].as_array().cloned().unwrap_or_default()).collect();
        for step in steps.iter().filter(|step| step["what"] == "waited") {
            let at = step["at"].as_str().unwrap_or("an unknown place").to_string();
            let on = step["on"].as_str().unwrap_or_default().to_string();
            let place = places.entry((at, on)).or_default();
            *place = (place.0 + step["took_ms"].as_u64().unwrap_or(0), place.1 + 1);
        }
    }
    let mut list: Vec<Value> = places
        .into_iter()
        .map(|((at, on), (ms, times))| json!({ "at": at, "on": on, "ms": ms, "times": times }))
        .collect();
    list.sort_by_key(|place| (std::cmp::Reverse(place["ms"].as_u64()), place["at"].to_string()));
    list
}

/// `tondo dump serve <dir>`: the failures of a directory as a page on this
/// machine, up to date as dumps come; or written once, with `--output`.
pub fn serve(dir: &std::path::Path, port: u16, output: Option<&std::path::Path>) -> Result<(), String> {
    use std::io::Read;
    if let Some(output) = output {
        let page = failures_page(dir, false, None)?;
        return std::fs::write(output, page).map_err(|e| format!("cannot write {}: {e}", output.display()));
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot listen: {e}"))?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    println!("http://{address}/");
    let _ = std::io::stdout().flush();
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        // All of the head: what is left unread would reset the connection.
        let (mut request, mut part) = (Vec::new(), [0; 2048]);
        while !request.windows(4).any(|end| end == b"\r\n\r\n") && request.len() < 1 << 16 {
            match stream.read(&mut part) {
                Ok(0) | Err(_) => break,
                Ok(read) => request.extend_from_slice(&part[..read]),
            }
        }
        let request = String::from_utf8_lossy(&request);
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        // A failure is named by its signature: no path of the machine comes
        // from the request.
        let page = match path.strip_prefix("/failure/") {
            Some(wanted) => groups_in(dir).ok().and_then(|groups| {
                let group = groups.into_iter().find(|group| group["signature"] == wanted)?;
                let file = PathBuf::from(group["file"].as_str()?);
                Some(report_html(&load(&file).ok()?))
            }),
            None if path == "/" => failures_page(dir, true, None).ok(),
            // Only a commit: what `git` is given is not free text.
            None => match path.strip_prefix("/?since=").filter(|c| c.chars().all(|c| c.is_ascii_hexdigit())) {
                Some(since) => failures_page(dir, true, Some(since)).ok(),
                None => None,
            },
        };
        let (status, body) = match page {
            Some(body) => ("200 OK", body),
            None => ("404 Not Found", "nothing here".to_string()),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body.as_bytes()));
    }
    Ok(())
}

/// `tondo dump report <file>`: all a dump says, as one page to read or to
/// attach to an issue. A place is a link an editor follows.
pub fn report(path: &std::path::Path, output: Option<&std::path::Path>) -> Result<(), String> {
    let html = report_html(&load(path)?);
    match output {
        Some(output) => std::fs::write(output, html).map_err(|e| format!("cannot write {}: {e}", output.display())),
        None => {
            print!("{html}");
            Ok(())
        }
    }
}

fn report_html(dump: &Value) -> String {
    use crate::profile::escape;
    let text = |value: &Value| escape(value.as_str().unwrap_or_default());
    // A place of the program as a link, `file:line in function` or `file:line`.
    let place = |at: &str| -> String {
        let spot = at.split(" in ").next().unwrap_or(at);
        match spot.rsplit_once(':').filter(|(_, line)| line.parse::<u64>().is_ok()) {
            Some((file, line)) => {
                format!("<a href=\"#\" data-file=\"{}\" data-line=\"{line}\">{}</a>", escape(file), escape(at))
            }
            None => escape(at),
        }
    };
    let tasks = tasks(dump);
    let mut out = String::from(REPORT_HEAD);
    let info = &dump["info"];
    out.push_str(&format!("<h1>{}</h1>\n", escape(program_name(info))));
    out.push_str(&format!("<pre>{}</pre>\n", escape(summary(dump).trim_end())));
    // What other parts of the page say, it does not say twice.
    let mut found = why(dump);
    found["reason"] = json!("");
    found["events"] = json!([]);
    found["requests"] = json!([]);
    found["memory"] = json!([]);
    out.push_str(&format!("<h2>What stands out</h2>\n<pre>{}</pre>\n", escape(&why_text(&found))));
    let groups = stacks(&tasks);
    out.push_str(&format!("<h2>Tasks ({})</h2>\n", tasks.len()));
    for group in &groups {
        let ids: Vec<String> = group["tasks"].as_array().into_iter().flatten().map(Value::to_string).collect();
        let waited = group["waited_ms"].as_f64().filter(|ms| *ms > 0.0);
        let waited = waited.map_or(String::new(), |ms| format!(", the longest for {}", duration(ms / 1000.0)));
        let shown = ids.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
        let frames: Vec<String> =
            group["stack"].as_array().into_iter().flatten().filter_map(Value::as_str).map(&place).collect();
        let state = group["state"].as_str().unwrap_or_default();
        let who = match ids.len() {
            1 => format!("1 task {}", escape(state)),
            count => format!("{count} tasks {}", escape(&plural(state))),
        };
        out.push_str(&format!(
            "<details open><summary>{who} <span class=\"dim\">({shown}){waited}</span></summary><ol>{}</ol></details>\n",
            frames.iter().map(|f| format!("<li>{f}</li>")).collect::<String>()
        ));
    }
    let requests = requests(dump);
    if !requests.is_empty() {
        out.push_str("<h2>Requests in flight</h2>\n<table><tr><th>Request</th><th>For</th><th>Task</th></tr>\n");
        for request in &requests {
            out.push_str(&format!(
                "<tr><td>{} {}</td><td>{}</td><td>{}</td></tr>\n",
                text(&request["method"]),
                text(&request["path"]),
                duration(request["ms"].as_f64().unwrap_or(0.0) / 1000.0),
                request["task"]
            ));
        }
        out.push_str("</table>\n");
    }
    let heap = heap(dump);
    let sites = heap["sites"].as_array().map_or(&[][..], Vec::as_slice);
    out.push_str("<h2>Live memory, sampled</h2>\n");
    if sites.is_empty() {
        out.push_str("<p class=\"dim\">No allocation was sampled.</p>\n");
    } else {
        out.push_str("<table><tr><th>Held</th><th>Kind</th><th>Made at</th></tr>\n");
    }
    for site in sites.iter().take(30) {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            bytes(site["bytes"].as_f64().unwrap_or(0.0)),
            text(&site["kind"]),
            place(site["site"].as_str().unwrap_or_default())
        ));
    }
    if !sites.is_empty() {
        out.push_str("</table>\n");
    }
    let events = events(dump);
    if !events.is_empty() {
        out.push_str(&format!("<h2>What came last</h2>\n<pre>{}</pre>\n", escape(&events_text(&events))));
    }
    let where_from = sources(dump);
    if where_from["repositories"].as_array().is_some_and(|list| !list.is_empty()) {
        out.push_str(&format!("<h2>Sources</h2>\n<pre>{}</pre>\n", escape(&sources_text(&where_from))));
    }
    out.push_str("</body></html>\n");
    out
}

/// The start of a report: it follows the editor's colors in a webview, and
/// the system's light or dark elsewhere.
const REPORT_HEAD: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Tondo dump</title><style>\
:root{--fg:#1f2328;--bg:#fff;--muted:#59636e;--line:#d0d7de;--link:#0969da}\
@media (prefers-color-scheme:dark){:root{--fg:#e6edf3;--bg:#0d1117;--muted:#9198a1;--line:#3d444d;--link:#4493f8}}\
body{font:13px/1.5 var(--vscode-font-family,system-ui,sans-serif);margin:1.5rem;max-width:72rem;\
color:var(--vscode-foreground,var(--fg));background:var(--vscode-editor-background,var(--bg))}\
h1{font-size:1.25rem;margin:0 0 .5rem}h2{font-size:1rem;margin:1.5rem 0 .5rem}\
pre,ol{font:12px/1.5 var(--vscode-editor-font-family,ui-monospace,monospace)}\
pre{margin:0;white-space:pre-wrap;overflow-wrap:anywhere}ol{margin:.25rem 0 0;padding-left:2rem}\
table{border-collapse:collapse;width:100%}th{text-align:left;font-weight:600}\
td,th{padding:.2rem .6rem .2rem 0;border-bottom:1px solid var(--vscode-panel-border,var(--line));\
vertical-align:top;overflow-wrap:anywhere}\
details{margin:.5rem 0}summary{cursor:pointer}a{color:var(--vscode-textLink-foreground,var(--link))}\
.dim{color:var(--vscode-descriptionForeground,var(--muted))}</style></head><body>\n";

/// `tondo dump trend <dir>`: what grew over the dumps of a program that
/// are in a directory, as the schedule of `TONDO_DUMP_WHEN` leaves them.
pub fn trend(dir: &std::path::Path, json: bool) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let is_dump = |path: &PathBuf| {
        path.to_string_lossy().ends_with(".dump.json") || path.to_string_lossy().ends_with(".dump.json.gz")
    };
    let files = entries.flatten().map(|entry| entry.path()).filter(is_dump);
    let mut dumps: Vec<Value> = files.filter_map(|path| load(&path).ok()).collect();
    dumps.sort_by(|a, b| a["time_ms"].as_f64().unwrap_or(0.0).total_cmp(&b["time_ms"].as_f64().unwrap_or(0.0)));
    // The dumps of the program that dumped last.
    let last = dumps.last().map(|dump| dump["info"]["pid"].clone()).unwrap_or_default();
    dumps.retain(|dump| dump["info"]["pid"] == last);
    if dumps.len() < 3 {
        return Err(format!("a trend takes 3 dumps of a program, and {} has {}", dir.display(), dumps.len()));
    }
    let found = trends(&dumps);
    if json {
        crate::cli::print_json("dump-trend", true, found);
    } else {
        println!("{}", trend_text(&found).trim_end());
    }
    Ok(())
}

/// A path without what changes from one request of a kind to another: its
/// query and its numbers, as `/users/7?full=1` is `/users/*`.
fn request_kind(path: &str) -> String {
    let path = path.split('?').next().unwrap_or_default();
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    path.split('/').map(|part| if number(part) { "*" } else { part }).collect::<Vec<_>>().join("/")
}

/// A series without the fall at its end: a program that ends lets go of what
/// it holds, which says nothing of how it got there.
fn settled(series: &[f64]) -> &[f64] {
    let mut end = series.len();
    while end > 1 && series[end - 1] < series[end - 2] {
        end -= 1;
    }
    &series[..end]
}

/// How far a series went up.
fn grew(series: &[f64]) -> f64 {
    let series = settled(series);
    series[series.len() - 1] - series[0]
}

/// Whether a series goes up most of the time: samples of the memory go up and
/// down a little as they come.
fn rising(series: &[f64]) -> bool {
    let series = settled(series);
    let steps = series.windows(2).filter(|pair| pair[1] >= pair[0]).count();
    grew(series) > 0.0 && steps * 5 >= (series.len() - 1) * 4
}

/// The samples that what grew is worth below which `trends` says that they
/// are few: with four, chance leaves a place out less than 2 times in 100.
const FEW_SAMPLES: f64 = 4.0;

fn trends(dumps: &[Value]) -> Value {
    let (first, last) = (&dumps[0], &dumps[dumps.len() - 1]);
    let seconds = (last["time_ms"].as_f64().unwrap_or(0.0) - first["time_ms"].as_f64().unwrap_or(0.0)) / 1000.0;
    let per_minute = |grew: f64| if seconds > 0.0 { grew / seconds * 60.0 } else { 0.0 };
    // Growth is judged over the dumps that have `main` in them, which a
    // library's do not: one before it starts has nothing yet, and a program
    // whose `main` ended lets go of what it held, with any number of dumps
    // before its process ends.
    let has_main = |dump: &Value| dump["tasks"].as_array().is_some_and(|t| t.iter().any(|t| t["main"] == true));
    let ran = match (dumps.iter().position(has_main), dumps.iter().rposition(has_main)) {
        (Some(first), Some(last)) => first..last + 1,
        _ => 0..dumps.len(),
    };
    let (rose, grown) = (|series: &[f64]| rising(&series[ran.clone()]), |series: &[f64]| grew(&series[ran.clone()]));
    // Every place of the memory, by what it held in each dump.
    // What regions hold counts as the heap does, where it is made.
    let mut sites: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
    for (index, dump) in dumps.iter().enumerate() {
        for site in memory_sites(&heap(dump)) {
            let place = format!("{} from {}", site["kind"].as_str().unwrap_or_default(), site_text(&site));
            sites.entry(place).or_insert_with(|| vec![0.0; dumps.len()])[index] +=
                site["bytes"].as_f64().unwrap_or(0.0);
        }
    }
    let mut growing: Vec<(String, Vec<f64>)> = sites.into_iter().filter(|(_, series)| rose(series)).collect();
    growing.sort_by(|a, b| grown(&b.1).total_cmp(&grown(&a.1)));
    let memory: Vec<Value> = growing
        .iter()
        .map(|(place, series)| {
            let grew = grown(series);
            json!({ "place": place, "bytes": grew, "per_minute": per_minute(grew), "series": series })
        })
        .collect();
    // The counters that say how the program goes.
    let counter = |dump: &Value, name: &str| {
        dump["counters"].as_array().into_iter().flatten().find(|c| c["name"] == name).and_then(|c| c["value"].as_f64())
    };
    let level = |name: &str| {
        let series: Vec<f64> = dumps.iter().map(|dump| counter(dump, name).unwrap_or(0.0)).collect();
        let grew = grown(&series);
        json!({ "first": series[0], "last": series[series.len() - 1], "per_minute": per_minute(grew), "rising": rose(&series) })
    };
    // `memory.held` is the heap's alone: what regions hold is a level of its
    // own, when they held something in a dump.
    let in_regions = dumps.iter().any(|dump| counter(dump, "memory.regions").is_some_and(|held| held > 0.0));
    let regions = in_regions.then(|| level("memory.regions"));
    // The places come from samples, and what grew by less than four of them
    // may show at none by chance.
    let rate = last["heap"]["rate"].as_f64().unwrap_or(524_288.0);
    let of_memory = |name: &str| {
        let series: Vec<f64> = dumps.iter().map(|dump| counter(dump, name).unwrap_or(0.0)).collect();
        if rose(&series) { grown(&series) } else { 0.0 }
    };
    let grew = of_memory("memory.held") + of_memory("memory.regions");
    let few_samples = (grew > 0.0 && grew < FEW_SAMPLES * rate).then(|| {
        let closer = (rate / 32.0).max(1.0) as u64;
        json!({ "bytes": grew, "rate": rate, "variable": format!("TONDO_HEAP_RATE={closer}") })
    });
    let tasks: Vec<f64> = dumps.iter().map(|dump| dump["tasks"].as_array().map_or(0.0, |t| t.len() as f64)).collect();
    // The tasks by where they are: a leak of them is a place that fills up.
    let mut places: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
    for (index, dump) in dumps.iter().enumerate() {
        for group in stacks(&self::tasks(dump)) {
            let frames: Vec<&str> = group["stack"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let place = frames
                .first()
                .map_or(String::new(), |at| format!("{} {at}", group["state"].as_str().unwrap_or_default()));
            places.entry(place).or_insert_with(|| vec![0.0; dumps.len()])[index] +=
                group["count"].as_f64().unwrap_or(0.0);
        }
    }
    // What each kind of request took on average, in the dumps that saw it.
    let mut routes: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
    for dump in dumps {
        let mut sums: std::collections::BTreeMap<String, (f64, f64)> = Default::default();
        for request in dump["served"].as_array().into_iter().flatten() {
            let (method, path) =
                (request["method"].as_str().unwrap_or_default(), request["path"].as_str().unwrap_or_default());
            let sum = sums.entry(format!("{method} {}", request_kind(path))).or_default();
            *sum = (sum.0 + request["ms"].as_f64().unwrap_or(0.0), sum.1 + 1.0);
        }
        for (route, (sum, count)) in sums {
            routes.entry(route).or_default().push(sum / count);
        }
    }
    let mut slowing: Vec<Value> = routes
        .into_iter()
        .filter(|(_, series)| series.len() > 1 && rising(series))
        .map(|(route, series)| {
            json!({ "request": route, "first_ms": series[0], "last_ms": series[series.len() - 1], "series": series })
        })
        .collect();
    let slower = |route: &Value| route["last_ms"].as_f64().unwrap_or(0.0) - route["first_ms"].as_f64().unwrap_or(0.0);
    slowing.sort_by(|a, b| slower(b).total_cmp(&slower(a)));
    let mut piling: Vec<(String, Vec<f64>)> =
        places.into_iter().filter(|(place, series)| !place.is_empty() && rose(series)).collect();
    piling.sort_by(|a, b| grown(&b.1).total_cmp(&grown(&a.1)));
    let piling: Vec<Value> = piling
        .iter()
        .map(|(place, series)| json!({ "place": place, "first": series[0] as u64, "last": series[series.len() - 1] as u64 }))
        .collect();
    let task_count = |count: f64| count as u64;
    json!({
        "program": program_name(&last["info"]), "pid": last["info"]["pid"], "dumps": dumps.len(), "seconds": seconds,
        "held": level("memory.held"), "regions": regions, "resident": level("os.resident"),
        "memory": memory, "few_samples": few_samples, "slowing": slowing,
        "tasks": {
            "first": task_count(tasks[0]), "last": task_count(tasks[tasks.len() - 1]), "rising": rose(&tasks),
            "piling": piling,
        },
    })
}

fn trend_text(found: &Value) -> String {
    let (dumps, seconds) = (&found["dumps"], found["seconds"].as_f64().unwrap_or(0.0));
    let mut out = format!(
        "{} (pid {}), {dumps} dumps over {}\n",
        found["program"].as_str().unwrap_or_default(),
        found["pid"],
        duration(seconds)
    );
    for (key, title) in [("held", "memory held"), ("regions", "memory regions"), ("resident", "resident memory")] {
        let level = &found[key];
        let number = |name: &str| level[name].as_f64().unwrap_or(0.0);
        if level.is_null() {
            continue;
        }
        let goes = if level["rising"] == true {
            format!(", up {} a minute", bytes(number("per_minute")))
        } else {
            String::new()
        };
        out.push_str(&format!("{title}: {} to {}{goes}\n", bytes(number("first")), bytes(number("last"))));
    }
    let tasks = &found["tasks"];
    let goes = if tasks["rising"] == true { ", and rising" } else { "" };
    out.push_str(&format!("tasks: {} to {}{goes}\n", tasks["first"], tasks["last"]));
    for route in found["slowing"].as_array().into_iter().flatten().take(10) {
        let ms = |key: &str| duration(route[key].as_f64().unwrap_or(0.0) / 1000.0);
        let name = route["request"].as_str().unwrap_or_default();
        out.push_str(&format!("{name} grows slower: {} -> {}\n", ms("first_ms"), ms("last_ms")));
    }
    for place in tasks["piling"].as_array().into_iter().flatten().take(10) {
        let at = place["place"].as_str().unwrap_or_default();
        out.push_str(&format!("  {} to {} {at}\n", place["first"], place["last"]));
    }
    let places = found["memory"].as_array().map_or(&[][..], Vec::as_slice);
    if !places.is_empty() {
        out.push_str("what keeps growing:\n");
    }
    for place in places.iter().take(10) {
        out.push_str(&format!(
            "  +{} ({} a minute) {}\n",
            bytes(place["bytes"].as_f64().unwrap_or(0.0)),
            bytes(place["per_minute"].as_f64().unwrap_or(0.0)),
            place["place"].as_str().unwrap_or_default()
        ));
    }
    let few = &found["few_samples"];
    if !few.is_null() {
        out.push_str(&format!(
            "the places come from one sample in {}, and the memory grew by {}: run it longer, or with {}\n",
            bytes(few["rate"].as_f64().unwrap_or(0.0)),
            bytes(few["bytes"].as_f64().unwrap_or(0.0)),
            few["variable"].as_str().unwrap_or_default()
        ));
    }
    out
}

/// `tondo dump read <file> [tasks | task <id> | heap] [--json]`.
pub fn read(path: &std::path::Path, view: View, json: bool) -> Result<(), String> {
    let dump = load(path)?;
    let tasks = tasks(&dump);
    // With `--json`, the view under its name.
    let shown = |name: &str, value: Value| {
        crate::cli::print_json("dump-read", true, json!({ name: value }));
        Ok(())
    };
    let out = match view {
        View::Summary if json => return shown("summary", Value::String(summary(&dump))),
        View::Summary => summary(&dump),
        View::Tasks if json => return shown("tasks", Value::Array(tasks)),
        View::Tasks => {
            let unread = unread(&dump);
            let lines = tasks.iter().map(|task| task_text(&dump, task, false));
            let lines = lines.chain(unread.iter().map(unread_text)).chain(tasks_missing(&dump));
            lines.collect::<Vec<_>>().join("\n")
        }
        View::Task(id) => {
            let task = tasks.iter().find(|t| t["id"] == id).ok_or_else(|| {
                format!("the dump has no task {id}; `tondo dump read {} tasks` lists them", path.display())
            })?;
            if json {
                return shown("task", task.clone());
            }
            let missing = tasks_missing(&dump).map_or(String::new(), |missing| format!("{missing}\n"));
            task_text(&dump, task, true) + &missing
        }
        View::Why if json => return shown("why", why(&dump)),
        View::Why => why_text(&why(&dump)),
        View::Stacks if json => return shown("stacks", Value::Array(stacks(&tasks))),
        View::Stacks => stacks_text(&stacks(&tasks)),
        View::Requests if json => {
            crate::cli::print_json("dump-read", true, timelines(dump));
            return Ok(());
        }
        View::Requests => timelines_text(&timelines(dump)),
        View::Sources if json => return shown("sources", sources(&dump)),
        View::Sources => sources_text(&sources(&dump)),
        View::Events if json => return shown("events", Value::Array(events(&dump))),
        View::Events => events_text(&events(&dump)),
        View::Find(text) => {
            let found = find(&dump, &tasks, &text);
            if json {
                return shown("found", Value::Array(found));
            }
            match found.is_empty() {
                true => format!("`{text}` is nowhere in this dump"),
                false => found.iter().filter_map(|f| f["text"].as_str()).collect::<Vec<_>>().join("\n"),
            }
        }
        View::Locals(..) | View::Print(..) if dump["values_off"] == true => {
            return Err("this dump has no values: the program ran with TONDO_DUMP_VALUES=off".into());
        }
        View::Locals(..) | View::Print(..) if kept_values(&dump) == 0 && values_missing(&dump).is_some() => {
            return Err(format!("this dump has no values: {}", values_missing(&dump).unwrap_or_default()));
        }
        View::Locals(task, frame) => {
            let frame = dump_frame(&dump, &tasks, task, frame).map_err(|e| with_values_missing(&dump, e))?;
            if json {
                return shown("locals", frame.clone());
            }
            let binding = |b: &Value| {
                let text = |key: &str| b[key].as_str().unwrap_or_default().to_string();
                format!("{}: {} = {}", text("name"), text("type"), text("value"))
            };
            let bindings = frame["bindings"].as_array().map_or(&[][..], Vec::as_slice);
            let lines: Vec<String> = bindings.iter().map(binding).collect();
            format!("{}\n{}", frame["at"].as_str().unwrap_or_default(), lines.join("\n"))
        }
        View::Print(path_of, task, frame) => {
            let frame = dump_frame(&dump, &tasks, task, frame).map_err(|e| with_values_missing(&dump, e))?;
            let value = dumped_value(frame, &path_of).ok_or_else(|| {
                let missing = format!("no binding or part `{path_of}` in {}", frame["at"].as_str().unwrap_or_default());
                with_values_missing(&dump, missing)
            })?;
            if json {
                return shown("value", value.clone());
            }
            value["value"].as_str().unwrap_or_default().to_string()
        }
        View::Heap if json => return shown("heap", heap(&dump)),
        View::Heap => heap_text(&heap(&dump)),
        View::Objects | View::Object(_) if dump.get("objects").is_none() => {
            return Err(match dump["objects_missing"].as_str() {
                Some(why) => format!("this dump has no objects: {why}"),
                None => "this dump has no objects: a dump of a build with --debug has every object".into(),
            });
        }
        View::Objects if json => return shown("objects", objects_by_type(&dump)),
        View::Objects => objects_text(&objects_by_type(&dump)),
        View::Object(address) => {
            let object = object(&dump, &address).ok_or_else(|| {
                format!(
                    "the dump has no object at {address}; `tondo dump read {} objects` lists them by type",
                    path.display()
                )
            })?;
            if json {
                return shown("object", object);
            }
            object_text(&object)
        }
    };
    println!("{}", out.trim_end());
    Ok(())
}

/// `tondo dump diff <first> <second>`: what changed from one dump of a
/// program to a later one: its memory by where it was made, its counters,
/// its tasks, and the bindings of the frames both have.
pub fn diff(first: &std::path::Path, second: &std::path::Path, json: bool) -> Result<(), String> {
    let (a, b) = (load(first)?, load(second)?);
    let found = dumps_differ(&a, &b);
    if json {
        crate::cli::print_json("dump-diff", true, found);
    } else {
        println!("{}", diff_text(&found).trim_end());
    }
    Ok(())
}

/// Whether a dump keeps only the start of a binding's value: 4 KiB of its text.
fn cut(binding: &Value) -> bool {
    binding["value"].as_str().is_some_and(|text| text.len() >= 4096 && text.ends_with("..."))
}

fn dumps_differ(a: &Value, b: &Value) -> Value {
    // The counters that moved.
    let before = |name: &Value| a["counters"].as_array()?.iter().find(|c| c["name"] == *name)?["value"].as_f64();
    let counters: Vec<Value> = b["counters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|counter| {
            let (old, new) = (before(&counter["name"])?, counter["value"].as_f64()?);
            (old != new)
                .then(|| json!({ "name": counter["name"], "before": old, "after": new, "unit": counter["unit"] }))
        })
        .collect();
    // The memory by the place that made it, what grew the most first.
    let places = |dump: &Value| -> std::collections::HashMap<String, f64> {
        let key = |site: &Value| format!("{} at {}", site["kind"].as_str().unwrap_or_default(), site_text(site));
        memory_sites(&heap(dump)).iter().map(|site| (key(site), site["bytes"].as_f64().unwrap_or(0.0))).collect()
    };
    let (was, now) = (places(a), places(b));
    let mut memory: Vec<(String, f64)> = was
        .keys()
        .chain(now.keys())
        .map(|place| (place.clone(), now.get(place).copied().unwrap_or(0.0) - was.get(place).copied().unwrap_or(0.0)))
        .filter(|(_, grew)| *grew != 0.0)
        .collect();
    memory.sort_by(|x, y| y.1.abs().total_cmp(&x.1.abs()).then(x.0.cmp(&y.0)));
    memory.dedup_by(|x, y| x.0 == y.0);
    let memory: Vec<Value> = memory.iter().map(|(place, grew)| json!({ "place": place, "bytes": grew })).collect();
    // How long each kind of request took, in each dump.
    let took = |dump: &Value| -> std::collections::BTreeMap<String, (f64, f64)> {
        let mut sums = std::collections::BTreeMap::new();
        for request in dump["served"].as_array().into_iter().flatten() {
            let (method, path) =
                (request["method"].as_str().unwrap_or_default(), request["path"].as_str().unwrap_or_default());
            let sum = sums.entry(format!("{method} {path}")).or_insert((0.0, 0.0));
            *sum = (sum.0 + request["ms"].as_f64().unwrap_or(0.0), sum.1 + 1.0);
        }
        sums
    };
    let (was_took, now_took) = (took(a), took(b));
    let served: Vec<Value> = now_took
        .iter()
        .filter_map(|(name, (sum, count))| {
            let (before, after) = was_took.get(name).map(|(s, c)| (s / c, sum / count))?;
            (before != after).then(|| json!({ "request": name, "before_ms": before, "after_ms": after }))
        })
        .collect();
    let flying = |dump: &Value| dump["requests"].as_array().map_or(0, Vec::len);
    // The tasks: those that came, those that went, those that moved.
    let (old, new) = (tasks(a), tasks(b));
    let find = |list: &[Value], id: &Value| list.iter().find(|t| t["id"] == *id).cloned();
    let brief = |t: &Value| json!({ "id": t["id"], "runs": t["runs"], "state": t["state"], "at": t["at"] });
    let started: Vec<Value> = new.iter().filter(|t| find(&old, &t["id"]).is_none()).map(brief).collect();
    let ended: Vec<Value> = old.iter().filter(|t| find(&new, &t["id"]).is_none()).map(brief).collect();
    let mut moved = Vec::new();
    let mut bindings = Vec::new();
    for task in &new {
        let Some(earlier) = find(&old, &task["id"]) else { continue };
        if task["at"] != earlier["at"] || task["state"] != earlier["state"] {
            moved.push(json!({
                "id": task["id"], "from": earlier["at"], "to": task["at"], "was": earlier["state"], "is": task["state"],
            }));
        }
        for frame in task["frames"].as_array().into_iter().flatten() {
            let then = earlier["frames"].as_array().into_iter().flatten().find(|f| f["at"] == frame["at"]);
            let Some(then) = then else { continue };
            for binding in frame["bindings"].as_array().into_iter().flatten() {
                let same = then["bindings"].as_array().into_iter().flatten().find(|b| b["name"] == binding["name"]);
                let Some(same) = same else { continue };
                // What only the hashes of the whole tell, and what a dump without them does not.
                let past = match same["value"] != binding["value"] {
                    true => None,
                    false if same["hash"].is_string() && binding["hash"].is_string() => {
                        match same["hash"] != binding["hash"] {
                            true => Some("past"),
                            false => continue,
                        }
                    }
                    // Null is the hash of one that is not written whole.
                    false
                        if cut(binding)
                            || [same, binding].iter().any(|b| b.get("hash").is_some_and(Value::is_null)) =>
                    {
                        Some("unknown")
                    }
                    false => continue,
                };
                let mut changed = json!({
                    "task": task["id"], "at": frame["at"], "name": binding["name"], "before": same["value"],
                    "after": binding["value"],
                });
                if let Some(past) = past {
                    changed[past] = true.into();
                }
                bindings.push(changed);
            }
        }
    }
    let seconds = (b["time_ms"].as_f64().unwrap_or(0.0) - a["time_ms"].as_f64().unwrap_or(0.0)) / 1000.0;
    json!({
        "seconds": seconds, "memory": memory, "counters": counters, "started": started, "ended": ended,
        "moved": moved, "bindings": bindings, "served": served,
        "in_flight": { "before": flying(a), "after": flying(b) },
    })
}

fn diff_text(found: &Value) -> String {
    let list = |key: &str| found[key].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = format!("{} later:\n", duration(found["seconds"].as_f64().unwrap_or(0.0)));
    let signed = |n: f64| format!("{}{}", if n < 0.0 { "-" } else { "+" }, bytes(n.abs()));
    if !list("memory").is_empty() {
        out.push_str("memory, by where it was made:\n");
    }
    for place in list("memory").iter().take(20) {
        out.push_str(&format!(
            "  {} {}\n",
            signed(place["bytes"].as_f64().unwrap_or(0.0)),
            place["place"].as_str().unwrap_or_default()
        ));
    }
    for (key, title) in [("started", "tasks that started:"), ("ended", "tasks that ended:")] {
        if !list(key).is_empty() {
            out.push_str(&format!("{title}\n"));
        }
        for task in list(key) {
            let (runs, at) =
                (task["runs"].as_str().unwrap_or_default(), task["at"].as_str().unwrap_or("nowhere known"));
            out.push_str(&format!("  task {} ({runs}) at {at}\n", task["id"]));
        }
    }
    if !list("moved").is_empty() {
        out.push_str("tasks that moved:\n");
    }
    for task in list("moved") {
        let at = |key: &str| task[key].as_str().unwrap_or("nowhere known").to_string();
        out.push_str(&format!("  task {}: {} {} -> {} {}\n", task["id"], at("was"), at("from"), at("is"), at("to")));
    }
    let (before, after) = (&found["in_flight"]["before"], &found["in_flight"]["after"]);
    if before != after {
        out.push_str(&format!("requests in flight: {before} -> {after}\n"));
    }
    if !list("served").is_empty() {
        out.push_str("requests, by how long they took on average:\n");
    }
    for request in list("served") {
        let ms = |key: &str| duration(request[key].as_f64().unwrap_or(0.0) / 1000.0);
        let name = request["request"].as_str().unwrap_or_default();
        out.push_str(&format!("  {name}: {} -> {}\n", ms("before_ms"), ms("after_ms")));
    }
    let (unknown, changed): (Vec<&Value>, Vec<&Value>) =
        list("bindings").iter().partition(|binding| binding["unknown"] == true);
    if !changed.is_empty() {
        out.push_str("bindings that changed:\n");
    }
    for binding in changed {
        let text = |key: &str| binding[key].as_str().unwrap_or_default().to_string();
        let change = match binding["past"] == true {
            true => crate::debug::past_text(binding),
            false => format!("{} -> {}", text("before"), text("after")),
        };
        out.push_str(&format!("  {} in {}: {change}\n", text("name"), text("at")));
    }
    if !unknown.is_empty() {
        out.push_str("bindings that may have changed past what the dumps keep of them, which is the same:\n");
    }
    for binding in unknown {
        let text = |key: &str| binding[key].as_str().unwrap_or_default().to_string();
        out.push_str(&format!("  {} in {}\n", text("name"), text("at")));
    }
    if !list("counters").is_empty() {
        out.push_str("counters:\n");
    }
    for counter in list("counters") {
        let number = |key: &str| counter[key].as_f64().unwrap_or(0.0);
        out.push_str(&format!(
            "  {}: {} -> {}\n",
            counter["name"].as_str().unwrap_or_default(),
            number("before"),
            number("after")
        ));
    }
    out
}

/// A dump as a debugger shows it after the fact (toolchain 7.6): its
/// summary, each task with its stack in words, and the memory by site.
pub fn opened(path: &std::path::Path) -> Result<(String, Vec<Value>, Value, crate::roots::Roots, Value), String> {
    let dump = load(path)?;
    let summary = format!("{}\n{}\n", why_text(&why(&dump)), summary(&dump).trim_end());
    Ok((summary, tasks(&dump), heap(&dump), roots_of(&dump), timelines(dump)))
}

/// The tasks of a dump that came over a connection.
pub(crate) fn seen_tasks(mut dump: Value) -> Seen {
    name_frames(&mut dump);
    let missing = values_missing(&dump).map(|why| values_line(why, kept_values(&dump)));
    let contexts = dump["contexts_missing"].as_str().map(str::to_string);
    Seen { tasks: tasks(&dump), missing, contexts }
}

/// The tasks a dump shows, and that it has no values of their bindings, or
/// that they stop short, with why.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) tasks: Vec<Value>,
    pub(crate) missing: Option<String>,
    /// Why it has no task's contexts.
    pub(crate) contexts: Option<String>,
}

impl Seen {
    /// Something not found among the bindings, with why when some are missing.
    pub(crate) fn without(&self, error: String) -> String {
        match &self.missing {
            Some(missing) => format!("{error}; {missing}"),
            None => error,
        }
    }
}

/// What a dump holds of the frame at `index` of a task's stack: of its frames
/// with the same place, the one in the same order.
pub(crate) fn frame_of_task(task: &Value, index: usize) -> Option<&Value> {
    let stack = task["stack"].as_array()?;
    let place = stack.get(index)?;
    let before = stack[..index].iter().filter(|line| *line == place).count();
    task["frames"].as_array()?.iter().filter(|frame| frame["at"] == *place).nth(before)
}

/// Names each frame the program did not, from the symbols of its files.
fn name_frames(dump: &mut Value) {
    let program = dump["info"]["program"].as_str().unwrap_or_default().to_string();
    let Some(frames) = dump.get_mut("frames").and_then(Value::as_object_mut) else { return };
    let original = frames.clone();
    let names = Names::new(&original, &program);
    for (address, frame) in frames.iter_mut() {
        if let Some(fields) = frame.as_object_mut().filter(|f| !f.contains_key("function") && !f.contains_key("name")) {
            fields.insert("name".to_string(), json!(names.function(address)));
        }
    }
}

/// A frame as a dump shows it: the program's as `file:line in function`,
/// others by name.
fn frame_text(dump: &Value, address: &Value) -> Option<String> {
    let frame = &dump["frames"][address.as_str()?];
    match (frame["function"].as_str(), frame["file"].as_str()) {
        (Some(function), Some(file)) => Some(format!("{file}:{} in {function}", frame["line"])),
        (Some(function), None) => Some(function.to_string()),
        _ => frame["name"].as_str().map(str::to_string),
    }
}

/// A frame as a dump shows it, and those of the calls its code was inlined
/// at, from the innermost out.
fn frame_texts(dump: &Value, address: &Value) -> Vec<String> {
    let inlined = address.as_str().map(|a| &dump["frames"][a]["inlined"]);
    let outer = inlined.and_then(Value::as_array).into_iter().flatten().filter_map(|frame| {
        Some(format!("{}:{} in {}", frame["file"].as_str()?, frame["line"], frame["function"].as_str()?))
    });
    frame_text(dump, address).into_iter().chain(outer).collect()
}

/// Whether a frame is the program's own, with a place in its source.
fn placed(dump: &Value, address: &Value) -> bool {
    address.as_str().is_some_and(|a| dump["frames"][a]["file"].is_string())
}

/// Whether a frame is compiled Tondo code, the program's or the standard
/// library's.
fn compiled(dump: &Value, address: &Value) -> bool {
    address.as_str().is_some_and(|a| dump["frames"][a]["function"].is_string())
}

/// The tasks with what each runs, where it is and its stack in words.
fn tasks(dump: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for task in dump["tasks"].as_array().into_iter().flatten() {
        let stack: Vec<&Value> = task["stack"].as_array().into_iter().flatten().collect();
        let runs = if task["main"] == true {
            "main".to_string()
        } else {
            let outermost = stack.iter().rev().find_map(|a| dump["frames"][a.as_str()?]["function"].as_str());
            outermost.map_or("a task".to_string(), |f| f.strip_prefix("spawn ").unwrap_or(f).to_string())
        };
        let at = stack.iter().find(|a| compiled(dump, a)).and_then(|a| frame_text(dump, a));
        let words = |list: &Value| -> Vec<String> {
            list.as_array().into_iter().flatten().flat_map(|a| frame_texts(dump, a)).collect()
        };
        // The bindings of each frame, as the dump showed them.
        let mut frames: Vec<Value> = Vec::new();
        for value in dump["values"].as_array().into_iter().flatten().filter(|v| v["task"] == task["id"]) {
            if frames.last().is_none_or(|last| last["frame"] != value["frame"]) {
                frames.push(json!({ "frame": value["frame"], "at": value["at"], "bindings": [] }));
            }
            if let Some(bindings) = frames.last_mut().and_then(|last| last["bindings"].as_array_mut()) {
                let mut binding = json!({
                    "name": value["name"], "type": value["type"], "value": value["value"], "parts": value["parts"],
                });
                if let Some(hash) = value.get("hash") {
                    binding["hash"] = hash.clone();
                }
                bindings.push(binding);
            }
        }
        // Its last waits and wakes, under `TONDO_WAKES=1`: where it parked
        // each time, in the program's code.
        let wakes: Vec<Value> = task["wakes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|wake| {
                let stack = wake["stack"].as_array().map_or(&[][..], Vec::as_slice);
                let at = stack.iter().find(|a| compiled(dump, a)).and_then(|a| frame_text(dump, a));
                let mut wake = wake.clone();
                if let Some(at) = at {
                    wake["at"] = json!(at);
                }
                if let Some(fields) = wake.as_object_mut() {
                    fields.remove("stack");
                }
                wake
            })
            .collect();
        out.push(json!({
            "id": task["id"], "runs": runs, "state": task["state"], "at": at, "cancelled": task["cancelled"],
            "stack": words(&task["stack"]), "spawned": words(&task["spawned"]), "locks": task["locks"],
            "contexts": task["contexts"],
            "frames": frames, "wait": task["wait"], "woken": task["woken"], "wakes": wakes, "request": task["request"],
            "ready": task["ready"],
        }));
    }
    out
}

/// What a dump did not read of any of its tasks, and why.
fn tasks_missing(dump: &Value) -> Option<String> {
    let (what, why) = match (dump["locks_missing"].as_str(), dump["contexts_missing"].as_str()) {
        (Some(why), _) => ("locks and contexts", why),
        (None, Some(why)) => ("contexts", why),
        (None, None) => return None,
    };
    Some(format!("the tasks' {what} are not known: {why}"))
}

fn task_text(dump: &Value, task: &Value, whole: bool) -> String {
    let state = task["state"].as_str().unwrap_or_default();
    let mut out = format!("task {} ({}) {state}", task["id"], task["runs"].as_str().unwrap_or_default());
    if let Some(at) = task["at"].as_str() {
        out.push_str(&format!(" at {at}"));
    }
    if task["cancelled"] == true {
        out.push_str(", cancelled");
    }
    out.push('\n');
    if let Some(wait) = task["wait"]["for"].as_str() {
        let waited = duration(task["wait"]["ms"].as_f64().unwrap_or(0.0) / 1000.0);
        out.push_str(&format!("  waited {waited} for {wait}\n"));
    }
    if task["ready"].is_object() {
        out.push_str(&format!("  {}\n", ready_where(&task["ready"])));
    }
    out.push_str(&wakes_text(task));
    // A short view shows the program's frames; the whole one, every frame.
    let lines: Vec<&str> = task["stack"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let shown: Vec<&&str> = lines.iter().filter(|l| whole || l.contains(" in ")).collect();
    for line in shown {
        out.push_str(&format!("    {line}\n"));
    }
    if state == "runs" && lines.is_empty() {
        out.push_str("  where it was is not known: its thread did not say, as one that a busy machine does not run, or was not asked\n");
    }
    if let Some(spawned) = task["spawned"].as_array().and_then(|s| s.iter().find_map(Value::as_str)) {
        out.push_str(&format!("  spawned at {spawned}\n"));
    }
    // Of this task alone: what was read of none, `tasks_missing` says.
    let unread = |key: &str, missing: &str| task[key].is_null() && dump[missing].is_null();
    if unread("locks", "locks_missing") {
        out.push_str("  its locks and contexts were not read, as it may have run meanwhile\n");
    } else if unread("contexts", "contexts_missing") {
        out.push_str("  its contexts were not read, as it may have run meanwhile\n");
    }
    for lock in task["locks"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        out.push_str(&format!("  holds a lock it took at {lock}\n"));
    }
    // The fields of its contexts that do not have their initial values.
    for context in task["contexts"].as_array().into_iter().flatten() {
        let fields: Vec<String> = context["fields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name} = {}", value.as_str().unwrap_or_default()))
            .collect();
        out.push_str(&format!("  {}: {}\n", context["name"].as_str().unwrap_or_default(), fields.join(", ")));
    }
    out
}

/// The table of where a dump's program came from.
pub(crate) fn roots_of(dump: &Value) -> crate::roots::Roots {
    crate::roots::Roots::parse(dump["sources"].as_str().unwrap_or_default())
}

/// Each file of a dump's program, where it is for a tool here, and where it
/// came from.
fn sources(dump: &Value) -> Value {
    use crate::roots::Found;
    let roots = roots_of(dump);
    let here = std::env::current_dir().unwrap_or_default();
    let file = |file: &String| {
        let state = match roots.find(&here, file, false) {
            Found::Same(_) => "same",
            Found::Changed(_) => "changed",
            Found::Elsewhere => "elsewhere",
            Found::Lost => "lost",
        };
        json!({ "file": file, "state": state, "link": roots.link(file, 1) })
    };
    let repositories: Vec<Value> = roots
        .roots
        .iter()
        .map(|root| json!({ "prefix": root.prefix, "repository": root.repository, "commit": root.commit }))
        .collect();
    json!({ "repositories": repositories, "files": roots.files.keys().map(file).collect::<Vec<_>>() })
}

fn sources_text(found: &Value) -> String {
    let mut out = String::new();
    let list = |key: &str| found[key].as_array().map_or(&[][..], Vec::as_slice);
    if list("repositories").is_empty() {
        return "this dump does not say where its files came from".to_string();
    }
    for root in list("repositories") {
        let (repository, commit) =
            (root["repository"].as_str().unwrap_or_default(), root["commit"].as_str().unwrap_or_default());
        match root["prefix"].as_str().unwrap_or_default() {
            "" => out.push_str(&format!("the program: {repository} at {commit}\n")),
            prefix => out.push_str(&format!("{}: {repository} at {commit}\n", prefix.trim_end_matches('/'))),
        }
    }
    for file in list("files") {
        let (name, link) = (file["file"].as_str().unwrap_or_default(), file["link"].as_str().unwrap_or_default());
        match file["state"].as_str().unwrap_or_default() {
            "same" => out.push_str(&format!("  {name}\n")),
            "changed" => out.push_str(&format!("  {name}: it changed since the build\n")),
            "elsewhere" => {
                out.push_str(&format!("  {name}: not as it was here; `tondo source {name} --from <dump>`, {link}\n"))
            }
            _ => out.push_str(&format!("  {name}: lost\n")),
        }
    }
    out.trim_end().to_string()
}

/// `tondo source <file> --from <dump|recording|executable>`: the file of a
/// build, as it was: here if it is the same, or from the commit it was
/// built from, which comes from its repository the first time.
pub fn source(file: &str, from: &std::path::Path, line: u64, json: bool) -> Result<(), String> {
    use crate::roots::{Found, Roots};
    let program = from.join("program");
    let roots = match (program.is_file(), load(from)) {
        (true, _) => Roots::of_executable(&program)?,
        (_, Ok(dump)) => roots_of(&dump),
        _ => Roots::of_executable(from)?,
    };
    let here = std::env::current_dir().unwrap_or_default();
    let found = roots.find(&here, file, false);
    let link = roots.link(file, line);
    let (path, state) = match found {
        Found::Same(path) => (path, "same"),
        Found::Changed(path) => (path, "changed"),
        Found::Elsewhere => {
            let fetched = roots.fetch(file).map_err(|e| match &link {
                Some(link) => format!("{e}; it is at {link}"),
                None => e,
            })?;
            (fetched, "fetched")
        }
        Found::Lost => return Err(format!("{} does not say where {file} came from", from.display())),
    };
    if json {
        let commit = roots.place(file).map(|(root, _)| root.commit.clone());
        crate::cli::print_json("source", true, json!({ "path": path, "state": state, "link": link, "commit": commit }));
        return Ok(());
    }
    println!("{}", path.display());
    if state == "changed" {
        eprintln!("tondo: {file} changed since the build, so its lines may not be those of the build");
    }
    Ok(())
}

/// What the program did last, the oldest first, with places in words.
fn events(dump: &Value) -> Vec<Value> {
    let mut list = dump["events"].as_array().cloned().unwrap_or_default();
    for event in &mut list {
        if let Some(at) = event["at"].as_array().and_then(|at| at.first()).and_then(|at| frame_text(dump, at)) {
            event["at"] = json!(at);
        }
    }
    list
}

fn events_text(list: &[Value]) -> String {
    if list.is_empty() {
        return "this dump has no events: a program keeps them with TONDO_DUMP in its environment".to_string();
    }
    let line = |event: &Value| {
        let ago = duration(event["ago_ms"].as_f64().unwrap_or(0.0) / 1000.0);
        let took = duration(event["took_ms"].as_f64().unwrap_or(0.0) / 1000.0);
        let (task, text) = (&event["task"], event["text"].as_str().unwrap_or_default());
        let what = match event["what"].as_str().unwrap_or_default() {
            "spawned" => {
                format!("task {task} spawned task {} at {}", event["other"], event["at"].as_str().unwrap_or("?"))
            }
            "ended" => format!("task {task} ended"),
            "panicked" => format!("task {task} panicked: {text}"),
            "request" => format!("came {text}"),
            "answered" => format!("answered {text} in {took}"),
            "waited" => format!("task {task} waited {took}"),
            "paused" => format!("the collector stopped the program for {took}"),
            other => other.to_string(),
        };
        format!("{ago:>9} ago  {what}")
    };
    list.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// The requests in flight, the oldest first, with where each step was.
fn requests(dump: &Value) -> Vec<Value> {
    let mut list = placed_requests(dump, "requests");
    list.sort_by_key(|request| std::cmp::Reverse(request["ms"].as_u64()));
    list
}

/// The requests of a list of the dump, each step with the program's code
/// that took it, as `file:line in function`.
fn placed_requests(dump: &Value, list: &str) -> Vec<Value> {
    let mut list = dump[list].as_array().cloned().unwrap_or_default();
    for step in list.iter_mut().flat_map(|request| request["steps"].as_array_mut().into_iter().flatten()) {
        let at = step["at"].as_array().into_iter().flatten().find(|address| compiled(dump, address));
        step["at"] = at.and_then(|address| frame_text(dump, address)).map_or(Value::Null, Value::from);
    }
    list
}

/// The requests of a dump, or of a program as it answers `requests`: those in
/// flight and those answered last, the newest first.
pub(crate) fn timelines(mut dump: Value) -> Value {
    name_frames(&mut dump);
    let mut served = placed_requests(&dump, "served");
    served.reverse();
    json!({ "requests": requests(&dump), "served": served })
}

/// What a request is held up by in the end: following what its task waits
/// for through the tasks that can end that wait.
fn request_waits(request: &Value, tasks: &[Value]) -> Option<String> {
    let find = |id: &Value| tasks.iter().find(|task| task["id"] == *id);
    let mut task = find(&request["task"])?;
    let mut seen = vec![task["id"].clone()];
    while let Some(next) = task["wait"]["on"].get(0).and_then(find).filter(|next| !seen.contains(&next["id"])) {
        seen.push(next["id"].clone());
        task = next;
    }
    let at = task["at"].as_str().unwrap_or("an unknown place");
    let waiting = task["wait"]["for"].as_str().map_or(String::new(), |what| format!(", which waits for {what}"));
    Some(format!("task {} at {at}{waiting}", task["id"]))
}

/// A request's timeline as a picture: a row for each task, from its first
/// step to its last, and a block for each wait, with what it waited for.
pub(crate) fn timeline_picture(request: &Value) -> String {
    use crate::profile::escape;
    let steps = request["steps"].as_array().map_or(&[][..], Vec::as_slice);
    let total = request["ms"].as_f64().unwrap_or(0.0).max(1.0);
    let mut tasks: Vec<u64> = steps.iter().filter_map(|step| step["task"].as_u64()).collect();
    tasks.sort();
    tasks.dedup();
    let (left, width, row) = (70.0, 620.0, 26.0);
    let x = |ms: f64| left + ms / total * width;
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" font-family=\"system-ui\" font-size=\"12\">",
        left + width + 10.0,
        row * tasks.len() as f64 + 24.0
    );
    for (index, task) in tasks.iter().enumerate() {
        let y = row * index as f64 + 4.0;
        let own: Vec<&Value> = steps.iter().filter(|step| step["task"].as_u64() == Some(*task)).collect();
        let ms = |step: &Value| step["ms"].as_f64().unwrap_or(0.0);
        let took = |step: &Value| step["took_ms"].as_f64().unwrap_or(0.0);
        let from = own.iter().map(|step| ms(step) - took(step)).fold(total, f64::min).max(0.0);
        let to = own.iter().map(|step| ms(step)).fold(0.0, f64::max);
        out.push_str(&format!("<text x=\"0\" y=\"{}\" fill=\"currentColor\">task {task}</text>", y + 13.0));
        out.push_str(&format!(
            "<rect x=\"{:.1}\" y=\"{y}\" width=\"{:.1}\" height=\"18\" fill=\"#4c8bf5\"/>",
            x(from),
            ((to - from) / total * width).max(2.0)
        ));
        for wait in own.iter().filter(|step| step["what"] == "waited") {
            let at = wait["at"].as_str().unwrap_or_default();
            let what = wait["on"].as_str().unwrap_or_default();
            out.push_str(&format!(
                "<rect x=\"{:.1}\" y=\"{y}\" width=\"{:.1}\" height=\"18\" fill=\"#e8a33d\"><title>{} ms for {}, at {}</title></rect>",
                x(ms(wait) - took(wait)),
                (took(wait) / total * width).max(2.0),
                took(wait),
                escape(what),
                escape(at)
            ));
        }
    }
    let y = row * tasks.len() as f64 + 16.0;
    out.push_str(&format!("<text x=\"{left}\" y=\"{y}\" fill=\"currentColor\">0</text>"));
    out.push_str(&format!(
        "<text x=\"{}\" y=\"{y}\" text-anchor=\"end\" fill=\"currentColor\">{total} ms</text></svg>",
        left + width
    ));
    out
}

/// A request's timeline, a line each.
fn timeline_text(request: &Value) -> String {
    let mut out = String::new();
    for step in request["steps"].as_array().into_iter().flatten() {
        let task = &step["task"];
        let did = match step["what"].as_str().unwrap_or_default() {
            "took" => format!("task {task} takes it"),
            "spawned" => format!("task {task} starts task {}", step["other"]),
            "waited" => {
                let took = duration(step["took_ms"].as_f64().unwrap_or(0.0) / 1000.0);
                format!("task {task} waited {took} for {}", step["on"].as_str().unwrap_or_default())
            }
            "ended" => format!("task {task} ended"),
            "panicked" => format!("task {task} panicked: {}", step["text"].as_str().unwrap_or_default()),
            other => other.to_string(),
        };
        let at = step["at"].as_str().map_or(String::new(), |at| format!(", at {at}"));
        out.push_str(&format!("  {:>6} ms  {did}{at}\n", step["ms"]));
    }
    out
}

/// What `timelines` gives, as text.
fn timelines_text(found: &Value) -> String {
    let list = |name: &str| found[name].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = String::new();
    for request in list("requests") {
        out.push_str(&requests_text(std::slice::from_ref(request)));
        out.push('\n');
        out.push_str(&timeline_text(request));
    }
    if list("requests").is_empty() {
        out.push_str("no request in flight\n");
    }
    for request in list("served") {
        let (method, path) =
            (request["method"].as_str().unwrap_or_default(), request["path"].as_str().unwrap_or_default());
        let took = duration(request["ms"].as_f64().unwrap_or(0.0) / 1000.0);
        out.push_str(&format!("{method} {path} took {took}\n{}", timeline_text(request)));
    }
    out.trim_end().to_string()
}

/// `tondo values <pid|name> <file>`: what each line of a file left in its
/// frame in a running live build, looking for `seconds`, nothing stopped.
pub fn values_in(name: &str, file: &str, seconds: u64, as_json: bool) -> Result<(), String> {
    let mut program = connect(name)?;
    let asked = format!("values {file}");
    let first = program.ask(&asked)?;
    if let Some(error) = first["error"].as_str() {
        return Err(error.to_string());
    }
    std::thread::sleep(Duration::from_secs(seconds));
    let found = program.ask(&asked)?;
    if as_json {
        crate::cli::print_json("values", true, json!({ "values": found["values"], "held": found["held"] }));
        return Ok(());
    }
    for held in found["held"].as_array().into_iter().flatten() {
        let (at, message) = (held["at"].as_str().unwrap_or_default(), held["message"].as_str().unwrap_or_default());
        println!("task {} waits at {at}: {message}", held["task"]);
    }
    let mut lines: Vec<(u64, &Value)> = found["values"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(line, bindings)| Some((line.parse().ok()?, bindings)))
        .collect();
    lines.sort_by_key(|(line, _)| *line);
    for (line, bindings) in lines {
        let shown = |b: &Value| {
            format!("{} = {}", b["name"].as_str().unwrap_or_default(), b["value"].as_str().unwrap_or_default())
        };
        let shown: Vec<String> = bindings.as_array().into_iter().flatten().map(shown).collect();
        println!("{line}: {}", shown.join(", "));
    }
    Ok(())
}

/// `tondo requests <pid|name>`: the requests of a running program, in flight
/// and answered last, each with what its tasks did.
pub fn requests_in(name: &str, as_json: bool) -> Result<(), String> {
    let found = timelines(connect(name)?.ask("requests")?);
    match as_json {
        true => crate::cli::print_json("requests", true, found),
        false => println!("{}", timelines_text(&found)),
    }
    Ok(())
}

fn requests_text(list: &[Value]) -> String {
    let line = |request: &Value| {
        let (method, path) =
            (request["method"].as_str().unwrap_or_default(), request["path"].as_str().unwrap_or_default());
        let waited = duration(request["ms"].as_f64().unwrap_or(0.0) / 1000.0);
        let task = request["task"].as_u64().filter(|task| *task != 0);
        let answer = task.map_or(", no task has it yet".to_string(), |task| format!(", in task {task}"));
        let waits = request["waits"].as_str().map_or(String::new(), |waits| format!(": it waits on {waits}"));
        format!("{method} {path} for {waited}{answer}{waits}")
    };
    match list.is_empty() {
        true => "no request in flight".to_string(),
        false => list.iter().map(line).collect::<Vec<_>>().join("\n"),
    }
}

/// A task's state, said of several.
fn plural(state: &str) -> String {
    match state {
        "waits" => "wait".to_string(),
        "runs" => "run".to_string(),
        other => format!("are {other}"),
    }
}

/// The frames of a task's stack that are code of Tondo.
fn tondo_frames(task: &Value) -> Vec<&str> {
    task["stack"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|l| l.contains(" in ")).collect()
}

/// The tasks by the stack they share, the most crowded first.
fn stacks(tasks: &[Value]) -> Vec<Value> {
    let mut groups: Vec<(String, Vec<&str>, Vec<&Value>)> = Vec::new();
    for task in tasks {
        let (state, stack) = (task["state"].as_str().unwrap_or_default().to_string(), tondo_frames(task));
        match groups.iter_mut().find(|(s, frames, _)| *s == state && *frames == stack) {
            Some((.., members)) => members.push(task),
            None => groups.push((state, stack, vec![task])),
        }
    }
    groups.sort_by_key(|(.., members)| std::cmp::Reverse(members.len()));
    let group = |(state, stack, members): (String, Vec<&str>, Vec<&Value>)| {
        let longest = members.iter().filter_map(|t| t["wait"]["ms"].as_f64()).fold(0.0, f64::max);
        let ids: Vec<&Value> = members.iter().map(|t| &t["id"]).collect();
        json!({ "count": members.len(), "state": state, "tasks": ids, "stack": stack, "waited_ms": longest })
    };
    groups.into_iter().map(group).collect()
}

fn stacks_text(groups: &[Value]) -> String {
    let mut out = String::new();
    for group in groups {
        let ids: Vec<String> = group["tasks"].as_array().into_iter().flatten().map(Value::to_string).collect();
        let shown = ids.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
        let more = if ids.len() > 10 { ", ..." } else { "" };
        let state = group["state"].as_str().unwrap_or_default();
        let waited = group["waited_ms"].as_f64().filter(|ms| *ms > 0.0);
        let waited = waited.map_or(String::new(), |ms| format!(", the longest for {}", duration(ms / 1000.0)));
        let (tasks, state) = match ids.len() {
            1 => ("task", state.to_string()),
            _ => ("tasks", plural(state)),
        };
        out.push_str(&format!("{} {tasks} {state} ({shown}{more}){waited}\n", ids.len()));
        for frame in group["stack"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            out.push_str(&format!("    {frame}\n"));
        }
    }
    out.trim_end().to_string()
}

/// Tasks that others wait for, each with those.
type HeldUp = Vec<(u64, Vec<u64>)>;

/// Who waits for whom among the tasks, each by the tasks that can end its
/// wait: the cycles, and for each task that holds others up, which.
fn waits(tasks: &[Value]) -> (Vec<Vec<u64>>, HeldUp) {
    let on = |task: &Value| -> Vec<u64> {
        task["wait"]["on"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect()
    };
    let edges: std::collections::BTreeMap<u64, Vec<u64>> =
        tasks.iter().filter_map(|t| Some((t["id"].as_u64()?, on(t)))).filter(|(_, on)| !on.is_empty()).collect();
    let mut cycles: Vec<Vec<u64>> = Vec::new();
    // Each path from a task, which ends in a cycle when it comes back.
    fn walk(at: u64, path: &mut Vec<u64>, edges: &std::collections::BTreeMap<u64, Vec<u64>>, out: &mut Vec<Vec<u64>>) {
        if let Some(start) = path.iter().position(|&t| t == at) {
            let mut cycle = path[start..].to_vec();
            let lowest = cycle.iter().enumerate().min_by_key(|(_, t)| **t).map_or(0, |(i, _)| i);
            cycle.rotate_left(lowest);
            if !out.contains(&cycle) {
                out.push(cycle);
            }
            return;
        }
        path.push(at);
        for &next in edges.get(&at).map_or(&[][..], Vec::as_slice) {
            walk(next, path, edges, out);
        }
        path.pop();
    }
    for &task in edges.keys() {
        walk(task, &mut Vec::new(), &edges, &mut cycles);
    }
    // Those the rest wait for, directly or not, by how many.
    let mut behind: std::collections::BTreeMap<u64, Vec<u64>> = Default::default();
    for &task in edges.keys() {
        let (mut seen, mut next) = (std::collections::BTreeSet::new(), edges[&task].clone());
        while let Some(on) = next.pop() {
            if seen.insert(on) {
                next.extend(edges.get(&on).into_iter().flatten());
            }
        }
        for on in seen.into_iter().filter(|on| !edges.contains_key(on)) {
            behind.entry(on).or_default().push(task);
        }
    }
    let mut holding: HeldUp = behind.into_iter().collect();
    holding.sort_by_key(|(_, held)| std::cmp::Reverse(held.len()));
    (cycles, holding)
}

/// Who holds whom up among some tasks: the cycles, the tasks the rest wait
/// for, and the longest wait.
fn wait_graph(tasks: &[Value]) -> Value {
    let (cycles, holding) = waits(tasks);
    let task = |id: u64| tasks.iter().find(|t| t["id"] == id);
    let brief = |id: u64| {
        let task = task(id);
        json!({ "task": id, "at": task.map(|t| &t["at"]), "for": task.map(|t| &t["wait"]["for"]) })
    };
    let cycles: Vec<Value> = cycles.iter().map(|c| Value::Array(c.iter().map(|&t| brief(t)).collect())).collect();
    let holding: Vec<Value> = holding
        .iter()
        .take(5)
        .map(|(id, held)| {
            let at = task(*id).map(|t| &t["at"]);
            let state = task(*id).map(|t| &t["state"]);
            json!({ "task": id, "at": at, "state": state, "holds_up": held })
        })
        .collect();
    let longest = tasks
        .iter()
        .filter(|t| t["wait"].is_object())
        .max_by(|a, b| a["wait"]["ms"].as_f64().unwrap_or(0.0).total_cmp(&b["wait"]["ms"].as_f64().unwrap_or(0.0)));
    let longest =
        longest.map(|t| json!({ "task": t["id"], "at": t["at"], "for": t["wait"]["for"], "ms": t["wait"]["ms"] }));
    json!({ "cycles": cycles, "holding": holding, "longest": longest })
}

/// What a dump says went wrong, as far as it can tell: the tasks that wait
/// for each other, those that hold others up, the longest wait, many tasks
/// in one place, and where the memory is.
fn why(dump: &Value) -> Value {
    let tasks = tasks(dump);
    let mut found = wait_graph(&tasks);
    let heap = heap(dump);
    found["reason"] = dump["reason"].clone();
    found["message"] = dump["message"].clone();
    found["lost"] = lost(&tasks, &dump["scheduler"]).into();
    found["unread"] = unread(dump).into();
    found["signature"] = json!(signature(dump));
    found["lock_order"] = dump["lock_order"].clone();
    let events = events(dump);
    found["events"] = events[events.len().saturating_sub(10)..].to_vec().into();
    let mut oldest: Vec<Value> = requests(dump).into_iter().take(5).collect();
    for request in &mut oldest {
        if let Some(waits) = request_waits(request, &tasks) {
            request["waits"] = waits.into();
        }
    }
    found["requests"] = oldest.into();
    found["in_flight"] = json!(dump["requests"].as_array().map_or(0, Vec::len));
    found["crowded"] = stacks(&tasks).into_iter().filter(|g| g["count"].as_u64() > Some(1)).take(5).collect();
    let mut sites = memory_sites(&heap);
    sites.sort_by(|a, b| b["bytes"].as_f64().unwrap_or(0.0).total_cmp(&a["bytes"].as_f64().unwrap_or(0.0)));
    sites.truncate(3);
    found["memory"] = sites.into();
    let held = |part: &Value| part["bytes"].as_f64().unwrap_or(0.0);
    found["bytes"] = json!(held(&heap) + held(&heap["regions"]));
    if let Some(why) = values_missing(dump) {
        found["values_missing"] = json!(why);
        found["values_kept"] = json!(kept_values(dump));
    }
    found
}

/// Why a dump has no values of the bindings, or fewer than its frames hold.
fn values_missing(dump: &Value) -> Option<&str> {
    dump["values_cut"].as_str().or(dump["values_left_out"].as_str())
}

/// How many values of the bindings a dump kept.
fn kept_values(dump: &Value) -> usize {
    dump["values"].as_array().map_or(0, Vec::len)
}

/// What a dump says of the values it is missing, in a line: that it has
/// none, or that those it has stop short, and why.
fn values_line(why: &str, kept: usize) -> String {
    match kept {
        0 => format!("no values: {why}"),
        _ => format!("values cut short: {why}"),
    }
}

/// A binding not found in a dump, with why when its values stop short.
fn with_values_missing(dump: &Value, error: String) -> String {
    match values_missing(dump) {
        Some(why) => format!("{error}; {}", values_line(why, kept_values(dump))),
        None => error,
    }
}

/// The tasks that ended with an error that their handle holds and nobody
/// read, with where each was spawned: of a program that waits, often why.
fn unread(dump: &Value) -> Vec<Value> {
    let list = dump["unread"].as_array().into_iter().flatten();
    list.map(|unread| {
        let spawned = unread["spawned"].as_array().into_iter().flatten();
        let at = spawned.clone().find(|a| compiled(dump, a)).and_then(|a| frame_text(dump, a));
        json!({ "task": unread["task"], "spawned": at, "result": unread["result"] })
    })
    .collect()
}

fn unread_text(unread: &Value) -> String {
    let at = unread["spawned"].as_str().map_or(String::new(), |at| format!(", spawned at {at},"));
    let result = unread["result"].as_str().map_or(String::new(), |result| format!(": {result}"));
    format!("task {}{at} ended with an error nobody read{result}", unread["task"])
}

/// `blocked` in a debugger: who waits for whom now, from what `tasks`
/// answers, or from a running program's dump.
pub(crate) fn blocked(answer: &Value) -> Value {
    let task = |t: &Value| {
        let wait = t.get("for").map_or(Value::Null, |wanted| json!({ "for": wanted, "on": t["on"], "ms": t["ms"] }));
        let state = if t["why"].as_str().is_some_and(|why| why.starts_with("wait")) { "waits" } else { "stopped" };
        json!({ "id": t["task"], "at": t["at"], "state": state, "wait": wait })
    };
    let tasks: Vec<Value> = answer["tasks"].as_array().into_iter().flatten().map(task).collect();
    let mut graph = wait_graph(&tasks);
    graph["waits"] = tasks.iter().filter(|t| t["wait"].is_object()).cloned().collect();
    // Where the ready tasks are while it stands, and the workers.
    let listed = answer["tasks"].as_array().into_iter().flatten().filter(|t| t["ready"].is_object());
    graph["ready"] = listed.map(|t| json!({ "id": t["task"], "ready": t["ready"] })).collect();
    graph["scheduler"] = answer["scheduler"].clone();
    graph
}

/// What a dump says of a task's wake: that something woke it and it has
/// not run since, and its last waits and wakes, under `TONDO_WAKES=1`.
fn wakes_text(task: &Value) -> String {
    let mut out = String::new();
    if task["woken"] == true && task["state"] == "waits" {
        out.push_str(
            "  its wait was claimed to wake it, but it is still parked: a wake lost, unless it is on its way\n",
        );
    }
    let wakes = task["wakes"].as_array().map_or(&[][..], Vec::as_slice);
    if !wakes.is_empty() {
        out.push_str("  its last waits and wakes:\n");
    }
    for wake in wakes {
        let ago = duration(wake["ms"].as_f64().unwrap_or(0.0) / 1000.0);
        let line = match wake["did"].as_str().unwrap_or_default() {
            "parked" => {
                let at = wake["at"].as_str().map_or(String::new(), |at| format!(" at {at}"));
                format!("it waited for {}{at}", wake["for"].as_str().unwrap_or("time or input"))
            }
            "handed" => format!("task {} handed it a value", wake["from"]),
            _ => match wake["by"].as_str() {
                Some(by) => format!("it ran again, after {by}"),
                None => "it ran".to_string(),
            },
        };
        out.push_str(&format!("    {ago} ago {line}\n"));
    }
    out
}

/// Looks in a row a task must stay ready where it is while a worker sleeps
/// or waits for the network's events for `why` to call it a wake the
/// scheduler lost, as the runtime takes them for a dump on demand
/// (`tasks/views.rs`).
const LOST_LOOKS: u64 = 100;

/// Where a ready task waits, in words: beside a worker, in a worker's queue
/// or in the queue every worker takes from.
pub(crate) fn ready_place(ready: &Value) -> String {
    match ready["in"].as_str().unwrap_or_default() {
        "next" => format!("beside worker {}", ready["worker"]),
        "own" => format!("in worker {}'s queue", ready["worker"]),
        _ => "in the queue every worker takes from".into(),
    }
}

/// Where a ready task waits, with the time its slot keeps.
fn ready_where(ready: &Value) -> String {
    let seconds = |ms: &Value| ms.as_f64().map(|ms| duration(ms / 1000.0));
    let place = ready_place(ready);
    match (seconds(&ready["waited_ms"]), seconds(&ready["untaken_ms"])) {
        (Some(time), _) => format!("{place}, for {time}"),
        (_, Some(time)) => format!("{place}, which no other worker has taken from for {time}"),
        _ => place,
    }
}

/// A ready task's line, standing alone.
fn ready_text(id: &Value, ready: &Value) -> String {
    format!("task {id} is ready {}", ready_where(ready))
}

/// What `blocked` says of the scheduler: the ready tasks still for a second
/// or more, a line each, the others counted by place, then the workers and
/// the monitor.
fn scheduler_text(ready: &[Value], scheduler: &Value) -> String {
    let still = |task: &&Value| {
        let ready = &task["ready"];
        [&ready["waited_ms"], &ready["untaken_ms"]].iter().any(|ms| ms.as_u64().is_some_and(|ms| ms >= 1000))
    };
    let mut out: Vec<String> = ready.iter().filter(still).map(|t| ready_text(&t["id"], &t["ready"])).collect();
    let rest: Vec<&Value> = ready.iter().filter(|t| !still(t)).collect();
    if !rest.is_empty() {
        let places = [
            ("next", "beside a worker", "beside workers"),
            ("own", "in a worker's queue", "in workers' queues"),
            ("shared", "in the shared queue", "in the shared queue"),
        ];
        let counted: Vec<String> = places
            .iter()
            .map(|&(place, one, many)| (rest.iter().filter(|t| t["ready"]["in"] == place).count(), one, many))
            .filter(|&(count, ..)| count > 0)
            .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
            .collect();
        let more = if out.is_empty() { "" } else { " more" };
        out.push(format!("{}{more} ready: {}", rest.len(), counted.join(", ")));
    }
    if scheduler.is_object() {
        let workers = scheduler["workers"].as_array().map_or(0, Vec::len);
        let told = if scheduler["told"] == true { "one told to look" } else { "none told to look" };
        out.push(format!(
            "workers: {workers} started, {} asleep{}, {told}; monitor {}",
            scheduler["asleep"].as_u64().unwrap_or(0),
            if scheduler["polling"] == true { ", one in the network's wait" } else { "" },
            scheduler["monitor"].as_str().unwrap_or("watching")
        ));
    }
    out.join("\n")
}

/// The tasks that stayed ready where they were through `LOST_LOOKS` looks
/// while a worker slept or waited for the network's events: wakes the
/// scheduler lost, with which of the two the dump's scheduler shows, as
/// the checker's headline says.
fn lost(tasks: &[Value], scheduler: &Value) -> Vec<Value> {
    let resting = match (scheduler["asleep"].as_u64().unwrap_or(0), scheduler["polling"] == true) {
        (1.., _) => "a worker slept",
        (0, true) => "a worker waited for the network's events",
        (0, false) => "a worker slept or waited for the network's events",
    };
    let unmoved = |t: &&Value| t["ready"]["unmoved_looks"].as_u64().is_some_and(|looks| looks >= LOST_LOOKS);
    tasks
        .iter()
        .filter(unmoved)
        .map(|t| json!({ "task": t["id"], "at": t["at"], "ready": t["ready"], "while": resting }))
        .collect()
}

fn lost_text(lost: &Value) -> String {
    let ready = &lost["ready"];
    let seconds = |ms: &Value| ms.as_f64().map(|ms| duration(ms / 1000.0));
    let time = match (seconds(&ready["waited_ms"]), seconds(&ready["untaken_ms"])) {
        (Some(time), _) => format!(", ready there for {time}"),
        (_, Some(time)) => format!(", in a queue no other worker has taken from for {time}"),
        _ => String::new(),
    };
    format!(
        "task {} stayed ready {} through {} looks while {}{time}: a wake the scheduler lost, not the program's",
        lost["task"],
        ready_place(ready),
        ready["unmoved_looks"],
        lost["while"].as_str().unwrap_or("a worker slept or waited for the network's events")
    )
}

/// `blocked` as text: each wait, then what they add up to.
pub(crate) fn blocked_text(graph: &Value) -> String {
    let list = graph["waits"].as_array().map_or(&[][..], Vec::as_slice);
    let scheduled = scheduler_text(graph["ready"].as_array().map_or(&[][..], Vec::as_slice), &graph["scheduler"]);
    if list.is_empty() {
        return format!("no task waits for another\n{scheduled}").trim_end().to_string();
    }
    let lines = list.iter().map(|t| {
        let at = t["at"].as_str().unwrap_or("nowhere known");
        let line = match t["wait"]["for"].as_str() {
            Some(wanted) => {
                let waited = duration(t["wait"]["ms"].as_f64().unwrap_or(0.0) / 1000.0);
                format!("task {} at {at} has waited {waited} for {wanted}", t["id"])
            }
            None => format!("task {} at {at} waits for time or input", t["id"]),
        };
        format!("{line}\n{}", wakes_text(t)).trim_end().to_string()
    });
    let parts = [lines.collect::<Vec<_>>().join("\n"), why_text(graph), scheduled];
    parts.iter().map(|part| part.trim_end()).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n")
}

/// What `tondo logpoint` is asked for.
pub struct Logpoint {
    pub name: String,
    pub place: String,
    pub text: Option<String>,
    /// What must hold for a time to count: `order.total > 100`.
    pub condition: Option<String>,
    /// Where each time leaves a dump of the whole program, as it was there.
    pub dump: Option<PathBuf>,
    /// For how long each time holds its task, in seconds.
    pub stop: Option<u64>,
    /// A text of the request a task must work for to count.
    pub request: Option<String>,
    pub max: u64,
    pub seconds: Option<u64>,
}

/// `tondo logpoint <pid|name> <file:line> [<text>]`: what a line of a
/// running program holds each time it goes by, up to `max` times or for
/// `seconds`, without stopping it. `{user.id}` in the text reads a part.
pub fn logpoint(asked: &Logpoint, json: bool) -> Result<(), String> {
    let Logpoint { name, place, text, condition, dump, stop, request, max, seconds } = asked;
    let (text, max) = (text.as_deref(), *max);
    let mut program = connect(name)?;
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    let dump = dump.as_ref().map_or(String::new(), |path| here.join(path).display().to_string());
    let held = stop.map_or(String::new(), |seconds| seconds.to_string());
    let (condition, serving) = (condition.as_deref().unwrap_or_default(), request.as_deref().unwrap_or_default());
    let answer = program.ask(&format!("logpoint {max} {place}\t{condition}\t{dump}\t{held}\t{serving}"))?;
    if let Some(error) = answer["error"].as_str() {
        return Err(error.to_string());
    }
    // Said with `--json` too, on the error output: a script that waits for
    // it knows the logpoint is in place before it makes the line run.
    let places = match answer["places"].as_u64() {
        Some(1) => "1 place".to_string(),
        places => format!("{} places", places.unwrap_or_default()),
    };
    let times = if max == 1 { "1 time".to_string() } else { format!("{max} times") };
    eprintln!("tondo: a logpoint on {place}, in {places}: it ends after {times}");
    let waiting = seconds.map(Duration::from_secs);
    let _ = program.reader.get_ref().set_read_timeout(waiting);
    let deadline = waiting.map(|waiting| std::time::Instant::now() + waiting);
    let (mut hits, mut told) = (Vec::new(), false);
    loop {
        let mut line = String::new();
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            break;
        }
        match program.reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(hit) = serde_json::from_str::<Value>(&line) else { continue };
        if hit.get("done").is_some() {
            break;
        }
        if hit.get("hit").is_none() {
            continue;
        }
        match json {
            true => hits.push(
                json!({ "task": hit["task"], "text": logged(&hit, text), "values": hit["values"], "dump": hit["dump"] }),
            ),
            false => {
                // A value taken at a later site of the block says so.
                let later = hit["values"].as_array().is_some_and(|values| values.iter().any(|v| v.get("from").is_some()));
                let line = place.rsplit(':').next().unwrap_or_default();
                match later {
                    true => println!("{} (as line {line} leaves it)", logged(&hit, text)),
                    false => println!("{}", logged(&hit, text)),
                }
                // Once, why a part reads `?`: what the reader of it needs.
                let unknown = text.map_or(Vec::new(), |text| unknown_parts(&hit, text));
                if !unknown.is_empty() && !told {
                    told = true;
                    let (verb, value) = if unknown.len() == 1 { ("is", "its value") } else { ("are", "their values") };
                    eprintln!(
                        "tondo: {} {verb} not known here, as the optimized code makes {value} later; a build \
                         with --debug knows every value",
                        unknown.join(", ")
                    );
                }
                if let Some(dump) = hit["dump"].as_str() {
                    eprintln!("tondo: a dump of the program as it was there is in {dump}");
                }
                for frame in hit["stack"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    println!("  {frame}");
                }
                if let Some(seconds) = hit["stopped"].as_u64() {
                    println!("task {} stands here for {seconds} seconds, the others go on: Enter lets it go", hit["task"]);
                    let _ = std::io::stdout().flush();
                    let mut enter = String::new();
                    let _ = std::io::stdin().read_line(&mut enter);
                    let _ = writeln!(program.writer, "go {}", hit["hit"]);
                }
            }
        }
    }
    if json {
        crate::cli::print_json("logpoint", true, json!({ "hits": hits }));
    }
    Ok(())
}

/// The parts of a logpoint's text that a hit has no value for, as `round`
/// of `"round {round}"`, each once.
fn unknown_parts(hit: &Value, text: &str) -> Vec<String> {
    let frame = json!({ "bindings": hit["values"].as_array().cloned().unwrap_or_default() });
    let mut unknown = Vec::new();
    let mut rest = text;
    while let Some((_, after)) = rest.split_once('{') {
        let Some((path, tail)) = after.split_once('}') else { break };
        let shown = format!("`{path}`");
        if dumped_value(&frame, path).is_none() && !unknown.contains(&shown) {
            unknown.push(shown);
        }
        rest = tail;
    }
    unknown
}

/// A hit of a logpoint as a line: the text with its parts in place, or
/// every binding.
pub(crate) fn logged(hit: &Value, text: Option<&str>) -> String {
    let values = hit["values"].as_array().map_or(&[][..], Vec::as_slice);
    let frame = json!({ "bindings": values });
    let at = values.first().and_then(|value| value["at"].as_str()).unwrap_or_default();
    let shown = |value: &Value| value["value"].as_str().unwrap_or_default().to_string();
    let Some(text) = text else {
        if values.is_empty() {
            return format!(
                "task {}: no binding is known here, as the optimized code makes the values later",
                hit["task"]
            );
        }
        let all: Vec<String> =
            values.iter().map(|v| format!("{} = {}", v["name"].as_str().unwrap_or_default(), shown(v))).collect();
        return format!("task {} {at}: {}", hit["task"], all.join(", "));
    };
    let (mut out, mut rest) = (String::new(), text);
    while let Some((before, after)) = rest.split_once('{') {
        let Some((path, tail)) = after.split_once('}') else { break };
        out.push_str(before);
        out.push_str(&dumped_value(&frame, path).map_or("?".to_string(), shown));
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Whether a program serves the tools yet, which only a connection says: its
/// socket is there a moment before it listens, and that of one that was killed
/// stays, for whoever has its number next. One that listens and has no room for a
/// connection, as it is stopped, serves them.
pub(crate) fn serves(pid: u32) -> bool {
    match Program::connect(pid, LISTENS) {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    }
}

/// How long to wait for the answers of the programs that took too long: `each`,
/// and for all of them `spare` more, which many that hang use up once.
struct Patience {
    each: Duration,
    spare: std::sync::Mutex<Duration>,
}

static PATIENCE: Patience =
    Patience { each: Duration::from_secs(3), spare: std::sync::Mutex::new(Duration::from_secs(17)) };

impl Patience {
    fn ask<T>(&self, asked: impl FnOnce(Duration) -> T) -> T {
        let spare = || self.spare.lock().unwrap_or_else(|e| e.into_inner());
        let limit = self.each + *spare();
        let began = std::time::Instant::now();
        let answer = asked(limit);
        let past = began.elapsed().saturating_sub(self.each);
        let mut spare = spare();
        *spare = spare.saturating_sub(past);
        answer
    }
}

/// Where the threads of a process are by the system's account, which needs no
/// answer of its own, and whether the machine waits for its disk: a line each.
/// And whether it is stopped, so that nothing in it answers.
#[cfg(target_os = "linux")]
fn threads_of(pid: u32) -> (String, bool) {
    let read = |path: String| std::fs::read_to_string(path).unwrap_or_default();
    let (mut places, mut ticks, mut stopped) = (std::collections::BTreeMap::<String, u32>::new(), 0, true);
    for thread in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        let at = thread.path().display().to_string();
        let stat = read(format!("{at}/stat"));
        // After its name, which may hold anything: its state is the first.
        let fields: Vec<&str> = stat.rsplit_once(") ").map_or(Vec::new(), |(_, rest)| rest.split(' ').collect());
        let Some(&state) = fields.first() else { continue };
        ticks += [11, 12].iter().filter_map(|&at| fields.get(at)?.parse::<u64>().ok()).sum::<u64>();
        stopped &= matches!(state, "T" | "t");
        let place = Some(read(format!("{at}/wchan"))).filter(|name| !matches!(name.as_str(), "" | "0"));
        let place = place.map_or(String::new(), |name| format!(" in {name}"));
        let does = match state {
            "R" => "running".to_string(),
            "S" => format!("waiting{place}"),
            "D" => format!("held by the system{place}"),
            "T" | "t" => "stopped".to_string(),
            _ => "ended".to_string(),
        };
        *places.entry(does).or_default() += 1;
    }
    if places.is_empty() {
        return (String::new(), false);
    }
    let second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let places: Vec<String> = places.iter().map(|(does, count)| format!("{count} {does}")).collect();
    let mut out = format!("\nits threads: {}; {:.2} s of processor", places.join(", "), ticks as f64 / second);
    let pressure = read("/proc/pressure/io".to_string());
    let waited = pressure.split_once("some avg10=").and_then(|(_, rest)| rest.split(' ').next()?.parse::<f64>().ok());
    if let Some(waited) = waited.filter(|&waited| waited >= 10.0) {
        out.push_str(&format!("\nthe machine: something waited for its disk {waited:.0}% of the last 10 s"));
    }
    (out, stopped)
}

#[cfg(not(target_os = "linux"))]
fn threads_of(_: u32) -> (String, bool) {
    (String::new(), false)
}

/// Where the tasks of a running program are, as lines to add to what says it
/// took too long, and where its threads are, which it says though the program
/// does not answer. One with work, on a machine with more, takes seconds to,
/// so the first ones may (`Patience`).
pub(crate) fn where_tasks_are(pid: u32) -> String {
    let (threads, stopped) = threads_of(pid);
    if stopped {
        return threads;
    }
    let answered = PATIENCE.ask(|limit| {
        connect(&pid.to_string()).and_then(|mut program| {
            let _ = program.reader.get_ref().set_read_timeout(Some(limit));
            program.ask("dump")
        })
    });
    let Some(mut dump) = answered.ok().filter(|dump| dump.get("dump").is_some()) else { return threads };
    name_frames(&mut dump);
    let mut out = threads;
    for group in stacks(&tasks(&dump)) {
        out.push_str(&format!("\n{} task(s) {}:", group["count"], group["state"].as_str().unwrap_or_default()));
        for frame in group["stack"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            out.push_str(&format!("\n    {frame}"));
        }
    }
    out
}

/// `tondo blocked <pid|name>`: who waits for whom in a running program.
pub fn blocked_in(name: &str, as_json: bool) -> Result<(), String> {
    let mut program = connect(name)?;
    let _ = program.reader.get_ref().set_read_timeout(Some(Duration::from_secs(60)));
    let mut dump = program.ask("dump")?;
    if dump.get("dump").is_none() {
        return Err(format!("the program {} gave no dump: {dump}", program.pid));
    }
    name_frames(&mut dump);
    let tasks = tasks(&dump);
    let mut graph = wait_graph(&tasks);
    // The tasks that wait for another, and those a wake did not reach.
    let lost = |t: &Value| t["woken"] == true && t["state"] == "waits";
    graph["waits"] = tasks.iter().filter(|t| t["wait"].is_object() || lost(t)).cloned().collect();
    // Where the ready tasks are, and the workers and the monitor.
    graph["ready"] = tasks
        .iter()
        .filter(|t| t["ready"].is_object())
        .map(|t| json!({ "id": t["id"], "ready": t["ready"] }))
        .collect();
    graph["scheduler"] = dump["scheduler"].clone();
    match as_json {
        true => crate::cli::print_json("blocked", true, graph),
        false => println!("{}", blocked_text(&graph)),
    }
    Ok(())
}

fn why_text(found: &Value) -> String {
    let mut out = String::new();
    // A program that went on has nothing to say of why it was dumped.
    if !matches!(
        found["reason"].as_str().unwrap_or_default(),
        "request" | "schedule" | "signal" | "cleanups" | "logpoint" | ""
    ) {
        out.push_str(&format!("it stopped at a {}\n", found["reason"].as_str().unwrap_or_default()));
        for line in found["message"].as_str().unwrap_or_default().lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    if let Some(why) = found["values_missing"].as_str() {
        let kept = found["values_kept"].as_u64().unwrap_or(0) as usize;
        out.push_str(&format!("{}\n", values_line(why, kept)));
    }
    let list = |key: &str| found[key].as_array().map_or(&[][..], Vec::as_slice);
    // The scheduler's, which no change to the program mends.
    for lost in list("lost") {
        out.push_str(&format!("{}\n", lost_text(lost)));
    }
    // What another task waits for may be what one of these would have given.
    for unread in list("unread") {
        out.push_str(&format!("{}\n", unread_text(unread)));
    }
    let text = |value: &Value| value.as_str().unwrap_or("nowhere known").to_string();
    for order in list("lock_order") {
        out.push_str(&format!("{}\n", text(order)));
    }
    for cycle in list("cycles") {
        out.push_str("these tasks wait for each other, and none can go on:\n");
        for member in cycle.as_array().into_iter().flatten() {
            let wants = text(&member["for"]);
            out.push_str(&format!("  task {} at {} waits for {wants}\n", member["task"], text(&member["at"])));
        }
    }
    for task in list("holding") {
        let held: Vec<String> = task["holds_up"].as_array().into_iter().flatten().map(Value::to_string).collect();
        let what = if held.len() == 1 { "task" } else { "tasks" };
        let state = text(&task["state"]);
        let ids = held.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
        let more = if held.len() > 10 { ", ..." } else { "" };
        let (id, count, at) = (&task["task"], held.len(), text(&task["at"]));
        out.push_str(&format!("task {id} holds up {count} {what} ({ids}{more}): it {state} at {at}\n"));
    }
    if found["longest"].is_object() {
        let longest = &found["longest"];
        let waited = duration(longest["ms"].as_f64().unwrap_or(0.0) / 1000.0);
        let (id, at, wants) = (&longest["task"], text(&longest["at"]), text(&longest["for"]));
        out.push_str(&format!("the longest wait: task {id}, {waited} at {at}, for {wants}\n"));
    }
    for group in list("crowded") {
        let at = group["stack"][0].as_str().unwrap_or("nowhere known");
        out.push_str(&format!("{} tasks {} at {at}\n", group["count"], plural(&text(&group["state"]))));
    }
    if !list("requests").is_empty() {
        out.push_str(&format!("{} requests in flight, the oldest:\n", found["in_flight"]));
        for line in requests_text(list("requests")).lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    let total = found["bytes"].as_f64().unwrap_or(0.0);
    for site in list("memory") {
        let held = site["bytes"].as_f64().unwrap_or(0.0);
        let share = if total > 0.0 { held / total * 100.0 } else { 0.0 };
        let (at, kind) = (site_text(site), text(&site["kind"]));
        out.push_str(&format!("{} of the live memory ({share:.0} %) is {kind} from {at}\n", bytes(held)));
    }
    if !list("events").is_empty() {
        out.push_str("what came last:\n");
        for line in events_text(list("events")).lines() {
            out.push_str(&format!("{line}\n"));
        }
    }
    match out.is_empty() {
        true => "nothing stands out in this dump".to_string(),
        false => out.trim_end().to_string(),
    }
}

/// Where `text` is in a dump, without minding case: each place once, as
/// deep as it is, so `user.name` and not `user` as well.
fn find(dump: &Value, tasks: &[Value], text: &str) -> Vec<Value> {
    let wanted = text.to_lowercase();
    let has = |value: &str| value.to_lowercase().contains(&wanted);
    let mut out = Vec::new();
    let mut found = |place: Value, line: String| {
        let mut entry = place;
        entry["text"] = json!(line);
        out.push(entry);
    };
    if has(dump["message"].as_str().unwrap_or_default()) {
        found(json!({ "in": "message" }), format!("in the message: {}", dump["message"].as_str().unwrap_or_default()));
    }
    // The deepest parts of a value that hold the text.
    fn parts(value: &Value, path: &str, has: &dyn Fn(&str) -> bool, out: &mut Vec<(String, String)>) {
        let before = out.len();
        for part in value["parts"].as_array().into_iter().flatten() {
            let name = part["name"].as_str().unwrap_or_default();
            parts(part, &format!("{path}{name}"), has, out);
        }
        let text = value["value"].as_str().unwrap_or_default();
        if out.len() == before && has(text) {
            out.push((path.to_string(), text.to_string()));
        }
    }
    for task in tasks {
        let id = &task["id"];
        for frame in task["frames"].as_array().into_iter().flatten() {
            let at = frame["at"].as_str().unwrap_or_default();
            for binding in frame["bindings"].as_array().into_iter().flatten() {
                let mut places = Vec::new();
                parts(binding, binding["name"].as_str().unwrap_or_default(), &has, &mut places);
                for (path, value) in places {
                    let place = json!({ "in": "value", "task": id, "frame": frame["frame"], "at": at, "path": path, "value": value });
                    found(place, format!("task {id}, {at}: {path} = {value}"));
                }
            }
        }
        for context in task["contexts"].as_array().into_iter().flatten() {
            for (name, value) in context["fields"].as_object().into_iter().flatten() {
                let value = value.as_str().unwrap_or_default();
                if has(value) {
                    let context = context["name"].as_str().unwrap_or_default();
                    found(
                        json!({ "in": "context", "task": id, "path": format!("{context}.{name}"), "value": value }),
                        format!("task {id}, context {context}: {name} = {value}"),
                    );
                }
            }
        }
        for frame in task["stack"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|f| has(f)) {
            found(json!({ "in": "stack", "task": id, "at": frame }), format!("task {id} is in {frame}"));
        }
    }
    for request in dump["requests"].as_array().into_iter().flatten() {
        let path = request["path"].as_str().unwrap_or_default();
        if has(path) {
            found(
                json!({ "in": "request", "task": request["task"], "path": path }),
                format!("request: {}", requests_text(std::slice::from_ref(request))),
            );
        }
    }
    for object in dump["objects"]["list"].as_array().into_iter().flatten() {
        let value = object["text"].as_str().unwrap_or_default();
        if has(value) {
            let address = object["address"].as_str().unwrap_or_default();
            found(json!({ "in": "object", "address": address, "value": value }), format!("object {address}: {value}"));
        }
    }
    for site in memory_sites(&heap(dump)) {
        let at = site["site"].as_str().unwrap_or_default();
        if has(at) {
            found(
                json!({ "in": "memory", "at": at, "in_regions": site["in_regions"] }),
                format!("memory: {} from {}", bytes(site["bytes"].as_f64().unwrap_or(0.0)), site_text(&site)),
            );
        }
    }
    out
}

/// Every site of the live memory `heap` gives, the heap's and then the
/// regions', each with `in_regions`: one that has both is there twice.
fn memory_sites(heap: &Value) -> Vec<Value> {
    let mut sites = Vec::new();
    for (list, in_regions) in [(&heap["sites"], false), (&heap["regions"]["sites"], true)] {
        for site in list.as_array().into_iter().flatten() {
            let mut site = site.clone();
            site["in_regions"] = json!(in_regions);
            sites.push(site);
        }
    }
    sites
}

/// Where a site of `memory_sites` is, and that it is in regions.
fn site_text(site: &Value) -> String {
    let in_regions = if site["in_regions"] == true { ", in regions" } else { "" };
    format!("{}{in_regions}", site["site"].as_str().unwrap_or_default())
}

/// The live memory the samples stand for, by where it was allocated and
/// by kind: a sample of `size` bytes stands for `size / (1 - e^(-size /
/// rate))` of them, as in Go; and what regions hold, sampled apart.
fn heap(dump: &Value) -> Value {
    let rate = dump["heap"]["rate"].as_f64().unwrap_or(524_288.0);
    let mut heap = sampled(dump, &dump["heap"]["samples"], rate);
    heap["rate"] = json!(rate);
    heap["dropped"] = dump["heap"]["dropped"].clone();
    let mut regions = sampled(dump, &dump["heap"]["region_samples"], rate);
    regions["dropped"] = dump["heap"]["region_dropped"].clone();
    heap["regions"] = regions;
    heap
}

/// What `samples` stand for, by site and by kind.
fn sampled(dump: &Value, samples: &Value, rate: f64) -> Value {
    let mut sites: std::collections::HashMap<(String, String), (f64, f64, u64)> = std::collections::HashMap::new();
    for sample in samples.as_array().into_iter().flatten() {
        let size = sample["size"].as_f64().unwrap_or(0.0).max(1.0);
        let weight = size / (1.0 - (-size / rate).exp());
        let stack: Vec<&Value> = sample["stack"].as_array().into_iter().flatten().collect();
        // The kind from the runtime's function that Tondo code called; the
        // site where the program's own code was, past the standard
        // library's.
        let first = stack.iter().position(|a| placed(dump, a));
        // The type the program's statement assigned, as the compiler wrote
        // it, or else what the runtime's function makes.
        let typed = first.and_then(|i| dump["frames"][stack[i].as_str()?]["type"].as_str()).map(str::to_string);
        let made = || first.and_then(|i| i.checked_sub(1)).and_then(|i| frame_text(dump, stack[i])).map(|f| kind(&f));
        let kind = typed.or_else(made).unwrap_or_else(|| "other".into());
        // Code of the standard library inlined into the program's is in a
        // frame of the program's own.
        let own = stack.iter().filter(|a| placed(dump, a)).flat_map(|a| frame_texts(dump, a));
        let site = own
            .into_iter()
            .find(|text| !text.starts_with("<std>/"))
            .or_else(|| first.and_then(|i| frame_text(dump, stack[i])))
            .unwrap_or_else(|| "outside the program's code".into());
        let entry = sites.entry((site, kind)).or_default();
        entry.0 += weight;
        entry.1 += weight / size;
        entry.2 += 1;
    }
    let mut rows: Vec<Value> = sites
        .into_iter()
        .map(|((site, kind), (bytes, objects, samples))| {
            json!({ "site": site, "kind": kind, "bytes": bytes.round(), "objects": objects.round(), "samples": samples })
        })
        .collect();
    rows.sort_by(|a, b| b["bytes"].as_f64().partial_cmp(&a["bytes"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    let total = rows.iter().filter_map(|r| r["bytes"].as_f64()).fold(0.0, |sum, bytes| sum + bytes);
    // The same by kind, whatever made it.
    let mut kinds: std::collections::BTreeMap<String, (f64, f64)> = Default::default();
    for row in &rows {
        let entry = kinds.entry(row["kind"].as_str().unwrap_or_default().to_string()).or_default();
        entry.0 += row["bytes"].as_f64().unwrap_or(0.0);
        entry.1 += row["objects"].as_f64().unwrap_or(0.0);
    }
    let mut kinds: Vec<(String, (f64, f64))> = kinds.into_iter().collect();
    kinds.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    let kinds: Vec<Value> = kinds
        .into_iter()
        .map(|(kind, (bytes, objects))| json!({ "kind": kind, "bytes": bytes, "objects": objects }))
        .collect();
    json!({ "bytes": total, "sites": rows, "kinds": kinds })
}

/// What a runtime function allocates, by its name.
fn kind(function: &str) -> String {
    let name = function.strip_prefix("tondo_rt_").unwrap_or(function);
    let kinds =
        [("str", "String"), ("text", "String"), ("array", "Array"), ("deque", "Deque"), ("map", "Map"), ("set", "Set")];
    let found = kinds.iter().find(|(prefix, _)| name.starts_with(prefix)).map(|(_, kind)| kind.to_string());
    found.unwrap_or_else(|| match function.starts_with("tondo_rt_") {
        true => name.to_string(),
        false => "other".to_string(),
    })
}

fn heap_text(heap: &Value) -> String {
    let rows: Vec<&Value> = heap["sites"].as_array().into_iter().flatten().collect();
    let width = rows.iter().filter_map(|r| r["site"].as_str()).map(str::len).max().unwrap_or(4).max(4);
    let mut out = format!(
        "live memory: about {}, from samples of one allocation every {} on average\n",
        bytes(heap["bytes"].as_f64().unwrap_or(0.0)),
        bytes(heap["rate"].as_f64().unwrap_or(0.0))
    );
    out.push_str(&format!("{:>12} {:>10}  {:<width$}  TYPE\n", "BYTES", "OBJECTS", "SITE"));
    for row in rows {
        out.push_str(&format!(
            "{:>12} {:>10}  {:<width$}  {}\n",
            bytes(row["bytes"].as_f64().unwrap_or(0.0)),
            row["objects"].as_f64().unwrap_or(0.0) as u64,
            row["site"].as_str().unwrap_or_default(),
            row["kind"].as_str().unwrap_or_default()
        ));
    }
    let kinds = heap["kinds"].as_array().map_or(&[][..], Vec::as_slice);
    if !kinds.is_empty() {
        out.push_str(&format!("\n{:>12} {:>10}  BY TYPE\n", "BYTES", "OBJECTS"));
    }
    for kind in kinds {
        out.push_str(&format!(
            "{:>12} {:>10}  {}\n",
            bytes(kind["bytes"].as_f64().unwrap_or(0.0)),
            kind["objects"].as_f64().unwrap_or(0.0) as u64,
            kind["kind"].as_str().unwrap_or_default()
        ));
    }
    if heap["dropped"].as_u64().unwrap_or(0) > 0 {
        out.push_str(&format!("({} samples were not kept, too many alive at once)\n", heap["dropped"]));
    }
    // What regions hold, sampled apart, when they hold something.
    let regions = &heap["regions"];
    let rows: Vec<&Value> = regions["sites"].as_array().into_iter().flatten().collect();
    if !rows.is_empty() {
        out.push_str(&format!("\nin regions: about {}\n", bytes(regions["bytes"].as_f64().unwrap_or(0.0))));
        out.push_str(&format!("{:>12} {:>10}  {:<width$}  TYPE\n", "BYTES", "OBJECTS", "SITE"));
        for row in rows {
            out.push_str(&format!(
                "{:>12} {:>10}  {:<width$}  {}\n",
                bytes(row["bytes"].as_f64().unwrap_or(0.0)),
                row["objects"].as_f64().unwrap_or(0.0) as u64,
                row["site"].as_str().unwrap_or_default(),
                row["kind"].as_str().unwrap_or_default()
            ));
        }
    }
    out
}

/// A dump at a glance: why it was taken, memory, tasks by state and where
/// most wait, and where the live memory was allocated.
fn summary(dump: &Value) -> String {
    let info = &dump["info"];
    let uptime = duration(info["uptime_ms"].as_f64().unwrap_or(0.0) / 1000.0);
    let reason = match dump["reason"].as_str().unwrap_or_default() {
        "request" => "on request".to_string(),
        "schedule" => "on schedule".to_string(),
        "signal" => "on a signal".to_string(),
        "cleanups" => "as the time of its cleanups ran out".to_string(),
        reason => format!("at a {reason}"),
    };
    let mut out = format!("{} (pid {}), dumped {reason}, after {uptime}\n", program_name(info), info["pid"]);
    if let Some(built) = roots_of(dump).summary() {
        out.push_str(&format!("{built}\n"));
    }
    out.push_str(&format!("signature: {}\n", signature(dump)));
    let found = sources(dump);
    let others = found["files"].as_array().into_iter().flatten().filter(|file| file["state"] != "same").count();
    if others > 0 {
        out.push_str(&format!("{others} of its files are not here as it was built: `dump read <file> sources`\n"));
    }
    for line in dump["message"].as_str().unwrap_or_default().lines() {
        out.push_str(&format!("  {line}\n"));
    }
    let counter = |name: &str| {
        dump["counters"].as_array().into_iter().flatten().find(|c| c["name"] == name).and_then(|c| c["value"].as_f64())
    };
    // What regions hold, which `held` does not count, when they hold something.
    let regions = counter("memory.regions").filter(|&held| held > 0.0);
    // A dump of a system core has no counters, nor one whose fault held a
    // lock they are read with.
    if let Some(held) = counter("memory.held") {
        out.push_str(&format!(
            "memory: {} held, {}{} objects, {} resident\n",
            bytes(held),
            regions.map_or(String::new(), |held| format!("{} in regions, ", bytes(held))),
            counter("memory.objects").unwrap_or(0.0),
            bytes(counter("os.resident").unwrap_or(0.0))
        ));
    }
    if let Some(why) = dump["objects_missing"].as_str() {
        out.push_str(&format!("no objects: {why}\n"));
    }
    if let Some(why) = dump["counters_missing"].as_str() {
        out.push_str(&format!("not all the counters: {why}\n"));
    }
    if let Some(why) = dump["unread_missing"].as_str() {
        out.push_str(&format!("the errors nobody read are not known: {why}\n"));
    }
    if let Some(missing) = tasks_missing(dump) {
        out.push_str(&format!("{missing}\n"));
    }
    if let Some(why) = values_missing(dump) {
        out.push_str(&format!("{}\n", values_line(why, kept_values(dump))));
    }
    let tasks = tasks(dump);
    let mut states: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut places: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for task in &tasks {
        *states.entry(task["state"].as_str().unwrap_or_default().to_string()).or_default() += 1;
        if let Some(at) = task["at"].as_str() {
            *places.entry(format!("{} {at}", task["state"].as_str().unwrap_or_default())).or_default() += 1;
        }
    }
    // A dump that could not read them has no view of the scheduler either.
    // One that did may have none, as at a fault once `main` has ended.
    let states: Vec<String> = states.iter().map(|(state, n)| format!("{n} {state}")).collect();
    match tasks.is_empty() {
        true if dump["scheduler"].is_null() => out.push_str("tasks: not read\n"),
        true => out.push_str("tasks: none\n"),
        false => out.push_str(&format!("tasks: {} ({})\n", tasks.len(), states.join(", "))),
    }
    let mut places: Vec<(String, usize)> = places.into_iter().collect();
    places.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (place, count) in places.iter().take(5) {
        out.push_str(&format!("  {count} {place}\n"));
    }
    let heap = heap(dump);
    let regions = &heap["regions"];
    let parts = [("live memory, sampled", &heap), ("in regions, sampled", regions)];
    for (index, (title, part)) in parts.into_iter().enumerate() {
        let total = part["bytes"].as_f64().unwrap_or(0.0);
        // What regions hold, when they hold something; and the rest unless
        // there is no sample and no counter that says how much it is.
        if total == 0.0 && (index > 0 || counter("memory.held").is_none()) {
            continue;
        }
        out.push_str(&format!("{title}: about {}\n", bytes(total)));
        for row in part["sites"].as_array().into_iter().flatten().take(5) {
            out.push_str(&format!(
                "  {:>10}  {}  {}\n",
                bytes(row["bytes"].as_f64().unwrap_or(0.0)),
                row["site"].as_str().unwrap_or_default(),
                row["kind"].as_str().unwrap_or_default()
            ));
        }
    }
    out
}

/// The type an object's call wrote, or the call's place.
fn object_type(dump: &Value, object: &Value) -> String {
    let site = object["site"][0].as_str().unwrap_or_default();
    let frame = &dump["frames"][site];
    match frame["type"].as_str() {
        Some(ty) => ty.to_string(),
        None => frame_text(dump, &object["site"][0]).map_or("unknown".into(), |at| format!("made at {at}")),
    }
}

/// Every object by type: how many and how many bytes, most first.
fn objects_by_type(dump: &Value) -> Value {
    let mut types: std::collections::HashMap<String, (u64, u64)> = std::collections::HashMap::new();
    for object in dump["objects"]["list"].as_array().into_iter().flatten() {
        let entry = types.entry(object_type(dump, object)).or_default();
        entry.0 += 1;
        entry.1 += object["size"].as_u64().unwrap_or(0);
    }
    let mut rows: Vec<Value> =
        types.into_iter().map(|(ty, (count, bytes))| json!({ "type": ty, "objects": count, "bytes": bytes })).collect();
    rows.sort_by(|a, b| b["bytes"].as_u64().cmp(&a["bytes"].as_u64()));
    json!({ "types": rows, "largest": largest_objects(dump) })
}

/// What each object keeps alive, itself included: all that nothing else
/// reaches from a task's stack, by the dominators of the graph of objects
/// (Cooper, Harvey and Kennedy). Gives the objects that keep the most.
fn largest_objects(dump: &Value) -> Vec<Value> {
    let objects = &dump["objects"];
    let list = objects["list"].as_array().map_or(&[][..], Vec::as_slice);
    let pair = |e: &Value| Some((e[0].as_u64()? as usize, e[1].as_u64()? as usize));
    let count = list.len();
    // The stacks are one more node, from which the roots hang.
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); count + 1];
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); count + 1];
    let mut link = |from: usize, to: usize| {
        if from <= count && to < count {
            after[from].push(to);
            before[to].push(from);
        }
    };
    objects["edges"].as_array().into_iter().flatten().filter_map(pair).for_each(|(from, to)| link(from, to));
    objects["roots"].as_array().into_iter().flatten().filter_map(pair).for_each(|(_, to)| link(count, to));
    // Each node after all it reaches, without recursion: chains are long.
    let (mut order, mut seen, mut stack) = (Vec::new(), vec![false; count + 1], vec![(count, 0)]);
    seen[count] = true;
    while let Some((node, next)) = stack.pop() {
        match after[node].get(next) {
            Some(&to) => {
                stack.push((node, next + 1));
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, 0));
                }
            }
            None => order.push(node),
        }
    }
    let mut position = vec![usize::MAX; count + 1];
    for (at, &node) in order.iter().enumerate() {
        position[node] = at;
    }
    let mut dominator = vec![usize::MAX; count + 1];
    dominator[count] = count;
    let meet = |dominator: &[usize], mut a: usize, mut b: usize| {
        while a != b {
            while position[a] < position[b] {
                a = dominator[a];
            }
            while position[b] < position[a] {
                b = dominator[b];
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &node in order.iter().rev().skip(1) {
            let known = before[node].iter().copied().filter(|&from| dominator[from] != usize::MAX);
            let found = known.reduce(|a, b| meet(&dominator, a, b));
            if let Some(found) = found.filter(|&found| dominator[node] != found) {
                dominator[node] = found;
                changed = true;
            }
        }
    }
    let mut kept: Vec<u64> = list.iter().map(|object| object["size"].as_u64().unwrap_or(0)).chain([0]).collect();
    for &node in &order {
        if node != count {
            kept[dominator[node]] += kept[node];
        }
    }
    let mut largest: Vec<usize> = order.iter().copied().filter(|&node| node != count).collect();
    largest.sort_by_key(|&node| std::cmp::Reverse(kept[node]));
    let shown = |&node: &usize| {
        let object = &list[node];
        json!({
            "address": object["address"], "type": object_type(dump, object), "size": object["size"],
            "retained": kept[node],
        })
    };
    largest.iter().take(10).map(shown).collect()
}

fn objects_text(by_type: &Value) -> String {
    let mut out = format!("{:>12} {:>10}  TYPE\n", "BYTES", "OBJECTS");
    for row in by_type["types"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{:>12} {:>10}  {}\n",
            bytes(row["bytes"].as_f64().unwrap_or(0.0)),
            row["objects"].as_u64().unwrap_or(0),
            row["type"].as_str().unwrap_or_default()
        ));
    }
    let largest = by_type["largest"].as_array().map_or(&[][..], Vec::as_slice);
    if !largest.is_empty() {
        out.push_str(&format!("\n{:>12} {:>12}  WHAT KEEPS THE MOST ALIVE\n", "RETAINED", "ITS OWN"));
    }
    for object in largest {
        out.push_str(&format!(
            "{:>12} {:>12}  {} {}\n",
            bytes(object["retained"].as_f64().unwrap_or(0.0)),
            bytes(object["size"].as_f64().unwrap_or(0.0)),
            object["type"].as_str().unwrap_or_default(),
            object["address"].as_str().unwrap_or_default()
        ));
    }
    out.push_str("`object <address>` shows one and what holds it; `--json` lists them\n");
    out
}

/// One object: its type, size, where it was made and, for a string, its
/// text; the objects that point to it; and the shortest chain from a
/// task's stack that holds it.
fn object(dump: &Value, address: &str) -> Option<Value> {
    let objects = &dump["objects"];
    let list = objects["list"].as_array()?;
    let wanted = u64::from_str_radix(address.trim_start_matches("0x"), 16).ok()?;
    let target = list.iter().position(|o| {
        u64::from_str_radix(o["address"].as_str().unwrap_or_default().trim_start_matches("0x"), 16).ok() == Some(wanted)
    })?;
    let pair = |e: &Value| Some((e[0].as_u64()? as usize, e[1].as_u64()? as usize));
    let edges: Vec<(usize, usize)> = objects["edges"].as_array().into_iter().flatten().filter_map(pair).collect();
    let roots: Vec<(usize, usize)> = objects["roots"].as_array().into_iter().flatten().filter_map(pair).collect();
    let describe = |index: usize| {
        let object = &list[index];
        format!("{} {}", object_type(dump, object), object["address"].as_str().unwrap_or_default())
    };
    let holders: Vec<String> = edges.iter().filter(|&&(_, to)| to == target).map(|&(from, _)| describe(from)).collect();
    // Breadth first from what the tasks' stacks point to.
    let mut parent: std::collections::HashMap<usize, Option<usize>> = std::collections::HashMap::new();
    let mut task_of: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut queue = std::collections::VecDeque::new();
    for &(task, object) in &roots {
        if parent.insert(object, None).is_none() {
            task_of.insert(object, task);
            queue.push_back(object);
        }
    }
    let mut next: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for &(from, to) in &edges {
        next.entry(from).or_default().push(to);
    }
    while let Some(at) = queue.pop_front() {
        if at == target {
            break;
        }
        for &to in next.get(&at).into_iter().flatten() {
            if let std::collections::hash_map::Entry::Vacant(entry) = parent.entry(to) {
                entry.insert(Some(at));
                queue.push_back(to);
            }
        }
    }
    let chain = parent.contains_key(&target).then(|| {
        let mut chain = vec![describe(target)];
        let mut at = target;
        while let Some(Some(up)) = parent.get(&at) {
            chain.push(describe(*up));
            at = *up;
        }
        chain.push(format!("task {}", task_of.get(&at).copied().unwrap_or(0)));
        chain.reverse();
        chain
    });
    let object = &list[target];
    Some(json!({
        "address": object["address"], "type": object_type(dump, object), "size": object["size"],
        "made": frame_text(dump, &object["site"][0]), "text": object["text"], "held_by": holders, "chain": chain,
    }))
}

fn object_text(object: &Value) -> String {
    let mut out = format!(
        "{} at {}, {} bytes, made at {}\n",
        object["type"].as_str().unwrap_or_default(),
        object["address"].as_str().unwrap_or_default(),
        object["size"],
        object["made"].as_str().unwrap_or("an unknown place")
    );
    if let Some(text) = object["text"].as_str() {
        out.push_str(&format!("  text: {text:?}\n"));
    }
    for holder in object["held_by"].as_array().into_iter().flatten() {
        out.push_str(&format!("  held by {}\n", holder.as_str().unwrap_or_default()));
    }
    match object["chain"].as_array() {
        Some(chain) => {
            let chain: Vec<&str> = chain.iter().filter_map(Value::as_str).collect();
            out.push_str(&format!("  kept alive by {}\n", chain.join(" -> ")));
        }
        None => out.push_str("  no task's stack reaches it: the runtime holds it, or it is garbage of a cycle\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    /// A timeline takes the first events of a trace, says how many it did not and
    /// when it ends, and draws no run whose stop may have been lost.
    #[test]
    fn a_timeline_takes_the_first_events_and_no_run_across_a_gap() {
        use super::*;
        let file = std::env::temp_dir().join(format!("tondo-timeline-{}.json", std::process::id()));
        // The runs drawn, by task, start and length, and what the timeline took.
        let drawn = |room: u64, pieces: &[Value]| {
            let info = json!({ "program": "app" });
            let mut timeline = Timeline::new(file.clone(), &info, 7, &json!(1_000_000)).unwrap();
            timeline.room = room;
            let mut recording = Recording { timeline: Some(timeline), ..Recording::default() };
            pieces.iter().for_each(|piece| recording.add(piece.clone()));
            let took = recording.timeline.take().unwrap().finish().unwrap();
            let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let runs = written["traceEvents"].as_array().unwrap().iter().filter(|event| event["ph"] == "X");
            let runs = runs.map(|run| json!([run["args"]["task"], run["ts"], run["dur"]]));
            (Value::Array(runs.collect()), took)
        };
        // Microseconds since the start of the trace, of nanoseconds of the clock.
        let run = |at: u64, thread: u64, task: u64| json!(["run", 1_000_000 + at * 1000, thread, task]);
        let stop = |at: u64, thread: u64, task: u64| json!(["stop", 1_000_000 + at * 1000, thread, task, "yields"]);
        let whole = json!({ "events": [run(1, 1, 5), stop(3, 1, 5), run(4, 1, 6), stop(9, 1, 6)] });
        assert_eq!(drawn(4, std::slice::from_ref(&whole)), (json!([[5, 1.0, 2.0], [6, 4.0, 5.0]]), (4, None)));
        // The fourth finds no room: the run it ends is drawn to the last that did.
        assert_eq!(drawn(3, &[whole.clone(), whole]), (json!([[5, 1.0, 2.0], [6, 4.0, 0.0]]), (3, Some((5, 4.0)))));
        // Thread 1 lost events after the first piece, and thread 2 none.
        let before = |cut: Value| json!({ "events": [run(1, 1, 5), run(2, 2, 6)], "dropped": 3, "cut": cut });
        let after = json!({ "events": [stop(8, 1, 5), stop(9, 2, 6)] });
        assert_eq!(drawn(9, &[before(json!([1])), after.clone()]), (json!([[6, 2.0, 7.0]]), (4, None)));
        // Lost once the timeline took no more: the run was going on when it ended.
        let past = json!({ "events": [stop(8, 1, 5)], "dropped": 3, "cut": [1] });
        let long = json!({ "events": [run(1, 1, 5), run(2, 2, 6)] });
        assert_eq!(drawn(2, &[long, past]), (json!([[5, 1.0, 1.0], [6, 2.0, 0.0]]), (2, Some((1, 2.0)))));
        // A program that does not say which.
        assert_eq!(drawn(9, &[before(Value::Null), after]), (json!([]), (4, None)));
        std::fs::remove_file(&file).unwrap();
    }

    /// A task whose start comes after its end, as the threads' events are taken one
    /// after another's, has its name still, unless too many came between.
    #[test]
    fn a_timeline_names_a_task_whose_start_comes_late() {
        use super::*;
        let file = std::env::temp_dir().join(format!("tondo-late-{}.json", std::process::id()));
        let names = |holds: usize| {
            let mut timeline = Timeline::new(file.clone(), &json!({ "program": "app" }), 7, &json!(0)).unwrap();
            timeline.holds = holds;
            let mut recording = Recording { timeline: Some(timeline), ..Recording::default() };
            let ran = |task: u64, then: &str| [json!(["run", 1, 2, task]), json!(["stop", 5, 2, task, then])];
            let starts = |task: u64| vec![json!(["spawn", 0, 1, task, 1, ["a"], []])];
            let first = [ran(5, "done"), ran(6, "yields")].concat();
            recording.add(json!({ "events": first }));
            let later = [starts(5), starts(6), ran(6, "done").to_vec()].concat();
            recording.add(json!({ "events": later, "frames": { "a": { "function": "spawn leaf" } } }));
            let timeline = recording.timeline.take().unwrap();
            let kept = timeline.labels.len();
            timeline.finish().unwrap();
            let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let events = written["traceEvents"].as_array().unwrap();
            assert_eq!(events.iter().filter(|event| event["name"] == "spawns leaf").count(), 2);
            let runs = events.iter().filter(|event| event["ph"] == "X");
            let mut names: Vec<_> = runs.map(|run| run["name"].as_str().unwrap().to_string()).collect();
            names.sort();
            (names, kept)
        };
        // The names of the tasks alive are kept, as `main`'s, and those that came
        // too late for a run.
        assert_eq!(names(2), (["leaf", "leaf", "leaf"].map(String::from).to_vec(), 1));
        assert_eq!(names(1), (["leaf", "leaf", "task 5"].map(String::from).to_vec(), 2));
        std::fs::remove_file(&file).unwrap();
    }

    /// A program serves the tools once it listens, not when its socket is there,
    /// nor when one that was killed left it.
    #[test]
    fn a_program_serves_the_tools_once_it_listens() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let pid = std::process::id();
        let directory = super::directory();
        let mut made = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700).recursive(true).create(&directory).unwrap();
        let path = directory.join(pid.to_string());
        let _ = std::fs::remove_file(&path);
        assert!(!super::serves(pid));
        // SAFETY: the socket is this test's own, and the address lives through the call.
        let socket = unsafe {
            // Closed in the programs that the tests beside this one start, which
            // would keep it listening.
            #[cfg(target_os = "linux")]
            let socket = OwnedFd::from_raw_fd(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0));
            #[cfg(not(target_os = "linux"))]
            let socket = OwnedFd::from_raw_fd(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0));
            #[cfg(not(target_os = "linux"))]
            assert_eq!(libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC), 0);
            let mut address: libc::sockaddr_un = std::mem::zeroed();
            address.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (to, from) in address.sun_path.iter_mut().zip(path.to_str().unwrap().bytes()) {
                *to = from as libc::c_char;
            }
            let size = size_of_val(&address) as libc::socklen_t;
            assert_eq!(libc::bind(socket.as_raw_fd(), (&raw const address).cast(), size), 0);
            socket
        };
        assert!(path.exists() && !super::serves(pid));
        assert_eq!(unsafe { libc::listen(socket.as_raw_fd(), 8) }, 0);
        assert!(super::serves(pid));
        drop(socket);
        // A child has its copy until it runs its program: the cap is of a hang.
        let cap = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while super::serves(pid) {
            assert!(std::time::Instant::now() < cap, "it is still served");
            std::thread::yield_now();
        }
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
    }

    /// A user of a container without root is another there, by the ranges of its
    /// namespace.
    #[test]
    fn a_user_has_another_number_in_another_namespace() {
        assert_eq!(super::user_there("         0       1000          1\n", 1000), Some(0));
        let ranges = "0 1000 1\n1 100000 65536\n";
        assert_eq!([1000, 100000, 100998].map(|uid| super::user_there(ranges, uid)), [Some(0), Some(1), Some(999)]);
        assert_eq!([0, 1001, 99999, 165536].map(|uid| super::user_there(ranges, uid)), [None; 4]);
        assert_eq!(super::user_there("0 0 4294967295", 1000), Some(1000));
        assert_eq!(super::user_there("0 1000", 1000), None);
    }

    /// The import goes after the whole of the documentation that opens a file,
    /// whichever way its lines end.
    #[test]
    fn an_import_goes_after_the_documentation() {
        for end in ["\n", "\r\n"] {
            let documentation = format!("//! Tests{end}//! of{end}//! ñandúé{end}");
            let rest = format!("{end}test one {{{end}}}{end}");
            let written = super::importing_testing(&format!("{documentation}{rest}"));
            assert_eq!(written, format!("{documentation}import std.testing\n\n{rest}"));
        }
    }

    /// Programs that answer take nothing from the time to spare; the first
    /// that hang use it up, and those after them wait as long as each may.
    #[test]
    fn those_that_hang_use_up_the_time_to_spare_once() {
        use std::time::Duration;
        let of = Duration::from_millis;
        let patience = super::Patience { each: of(20), spare: std::sync::Mutex::new(of(100)) };
        assert_eq!(patience.ask(|limit| limit), of(120));
        let hangs = |limit| {
            // Time is what is under test: one that hangs takes all it is given.
            std::thread::sleep(limit);
            limit
        };
        assert_eq!([0; 3].map(|_| patience.ask(hangs)), [of(120), of(20), of(20)]);
    }

    /// A program that ended does not run, though nobody collected it: what
    /// waits for it to listen says so at once.
    #[test]
    fn a_program_nobody_collected_does_not_run() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        assert!(super::alive(child.id()));
        child.kill().unwrap();
        // It ended, and is still to be collected.
        let mut ended: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let waited = unsafe { libc::waitid(libc::P_PID, child.id(), &mut ended, libc::WEXITED | libc::WNOWAIT) };
        assert_eq!(waited, 0, "{}", std::io::Error::last_os_error());
        assert!(!super::alive(child.id()), "one that ended is taken to run");
        child.wait().unwrap();
    }

    /// A process that this one may not signal runs, as the first of the system
    /// does for whoever is not root.
    #[test]
    fn a_program_that_may_not_be_signalled_runs() {
        assert!(super::alive(1));
    }

    /// What a program wrote between a read that had nothing and the look that
    /// finds it ended is read before its end is believed. A number that was
    /// nobody's as it was connected to says nothing of it.
    #[test]
    fn the_end_of_a_program_waits_for_what_it_wrote_last() {
        use std::io::{BufRead, BufReader, Write};
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(super::LISTENS)).unwrap();
        let reader = BufReader::new(ours.try_clone().unwrap());
        let mut program = super::Program {
            pid: child.id(),
            reader,
            writer: ours,
            via: None,
            here: true,
            ended: false,
            patience: None,
        };
        let read = |program: &mut super::Program| {
            let mut line = String::new();
            program.reader.read_line(&mut line).map(|_| line)
        };
        assert!(super::silent(&read(&mut program).unwrap_err()));
        writeln!(theirs, "the last").unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!program.gone());
        assert_eq!(read(&mut program).unwrap(), "the last\n");
        assert!(super::silent(&read(&mut program).unwrap_err()));
        assert!(program.gone());
        program = super::Program { here: false, ended: false, ..program };
        assert!(!program.gone() && !program.gone());
    }

    /// What is written to a program that has ended fails, and ends no tool, which
    /// has yet to say what it did: `tondo` leaves `SIGPIPE` to its default. In a
    /// process of its own, which that signal ends where one is raised.
    #[test]
    fn a_write_to_a_program_that_ended_fails() {
        use std::io::Write;
        const ALONE: &str = "TONDO_TEST_WRITES";
        if std::env::var_os(ALONE).is_none() {
            let name = "observe::tests::a_write_to_a_program_that_ended_fails";
            let mut alone = std::process::Command::new(std::env::current_exe().unwrap());
            let ran = alone.args(["--exact", name, "--nocapture"]).env(ALONE, "1").output().unwrap();
            let said = String::from_utf8_lossy(&ran.stdout);
            assert!(ran.status.success() && said.contains("1 passed"), "{}: {said}", ran.status);
            return;
        }
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let fails = |what: &str, written: std::io::Result<()>| {
            println!("{what}: {written:?}");
            assert_eq!(written.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe, "{what}");
        };
        let path = std::env::temp_dir().join(format!("tondo-writes-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut program = super::connected(&path, super::ANSWERS).unwrap();
        drop(listener.accept().unwrap());
        std::fs::remove_file(&path).unwrap();
        println!("a request");
        fails("a request", program.write_all(b"release\n"));
        for first in [true, false] {
            let (one, other) = super::pair().unwrap();
            let (mut left, gone) = if first { (one, other) } else { (other, one) };
            drop(gone);
            println!("a pair, the first left: {first}");
            fails("a pair", left.write_all(b"info\n"));
            println!("with descriptors");
            fails("with descriptors", crate::debug::given(&left, "resume 0\n", &[1, 2]));
        }
    }

    /// A tool that nobody could end as it waits, as the MCP server's, gives a
    /// patch up in the end, and says so: one of a program that stands still
    /// left the server with no answer for anything else.
    #[test]
    fn a_patch_that_is_never_answered_is_given_up() {
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let reader = std::io::BufReader::new(ours.try_clone().unwrap());
        let patience = Some(std::time::Duration::from_secs(1));
        let mut program = super::Program {
            pid: std::process::id(),
            reader,
            writer: ours,
            via: None,
            here: true,
            ended: false,
            patience,
        };
        let said = program.ask("patch nothing").unwrap_err();
        assert!(said.ends_with("has not answered in 1 s: the change may still go in"), "{said}");
    }

    /// A dump whose values were cut short or left out says why, in `why`
    /// and in its summary, and as `locals` and `print` find none: that it
    /// has none, or that those it has stop short. No real dump of the tests
    /// has either.
    #[test]
    fn a_dump_says_why_its_values_are_missing() {
        for field in ["values_cut", "values_left_out"] {
            for (values, line) in [(vec![], "no values: why"), (vec!["a value"], "values cut short: why")] {
                let dump = serde_json::json!({
                    "reason": "panic", "message": "panic[P0001]: a", "tasks": [], "values": values, field: "why"
                });
                let found = super::why(&dump);
                assert_eq!(found["values_missing"], "why");
                assert!(super::why_text(&found).lines().any(|said| said == line));
                assert!(super::summary(&dump).lines().any(|said| said == line));
            }
        }
        assert!(super::why(&serde_json::json!({ "tasks": [] })).get("values_missing").is_none());
        let none = serde_json::json!({ "dump": 1, "tasks": [], "values": [], "values_cut": "why" });
        assert_eq!(super::with_values_missing(&none, "not found".into()), "not found; no values: why");
        let file = std::env::temp_dir().join(format!("tondo-values-missing-{}.json", std::process::id()));
        std::fs::write(&file, none.to_string()).unwrap();
        let read = |view| super::read(&file, view, false);
        assert_eq!(read(super::View::Locals(None, 0)), Err("this dump has no values: why".into()));
        assert_eq!(read(super::View::Print("a".into(), None, 0)), Err("this dump has no values: why".into()));
        // With some values, what is not among them says why after its own.
        let some = serde_json::json!({
            "dump": 1, "tasks": [{ "id": 1, "stack": [] }], "values_left_out": "why",
            "values": [{ "task": 1, "frame": 0, "at": "main.to:3", "name": "a", "type": "Int", "value": "1" }],
        });
        std::fs::write(&file, some.to_string()).unwrap();
        assert_eq!(read(super::View::Locals(None, 0)), Ok(()));
        assert_eq!(
            read(super::View::Locals(None, 1)),
            Err("that task has bindings in these frames: main.to:3; values cut short: why".into())
        );
        assert_eq!(read(super::View::Locals(Some(2), 0)), Err("the dump has no task 2; values cut short: why".into()));
        assert_eq!(read(super::View::Print("a".into(), None, 0)), Ok(()));
        assert_eq!(
            read(super::View::Print("b".into(), None, 0)),
            Err("no binding or part `b` in main.to:3; values cut short: why".into())
        );
        let _ = std::fs::remove_file(&file);
    }

    /// The memory line is of the counters: a dump with none does not say that
    /// the program held nothing, nor one that did not read the tasks that it
    /// had none.
    #[test]
    fn a_dump_without_counters_says_nothing_of_the_memory() {
        let mut dump = serde_json::json!({ "reason": "fault", "tasks": [], "counters": [] });
        let said = super::summary(&dump);
        assert!(!said.contains("memory") && said.ends_with("\ntasks: not read\n"), "{said}");
        dump["scheduler"] = serde_json::json!({ "workers": [] });
        assert!(super::summary(&dump).ends_with("\ntasks: none\n"));
        dump["counters"] = serde_json::json!([{ "name": "memory.held", "value": 0 }]);
        assert!(super::summary(&dump).contains("\nmemory: 0 B held, 0 objects, 0 B resident\n"));
        // What a fault's dump went without, as it waits for no lock for long.
        dump["counters_missing"] = "why".into();
        dump["unread_missing"] = "why too".into();
        let said = super::summary(&dump);
        assert!(
            said.contains("\nnot all the counters: why\nthe errors nobody read are not known: why too\n"),
            "{said}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_nobody_collected_has_ended() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        // Its end, with the process left for `wait` to collect.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let waited = unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, libc::WEXITED | libc::WNOWAIT) };
        assert_eq!(waited, 0, "{}", std::io::Error::last_os_error());
        assert!(!super::alive(child.id()));
        child.wait().unwrap();
    }

    /// A task left ready through the looks is lost while a worker slept,
    /// or waited for the network's events when none slept, as the dump's
    /// scheduler shows; and the workers' line says the one in that wait.
    #[test]
    fn tells_which_worker_rested_beside_a_lost_task() {
        let tasks = [
            serde_json::json!({ "id": 7, "at": "main.to:3", "ready": { "in": "next", "worker": 0, "unmoved_looks": 100 } }),
        ];
        let polling = serde_json::json!({ "asleep": 0, "polling": true, "told": false, "monitor": "watching" });
        let lost = super::lost(&tasks, &polling);
        assert!(
            super::lost_text(&lost[0]).contains("through 100 looks while a worker waited for the network's events")
        );
        let asleep = serde_json::json!({ "asleep": 1, "polling": false, "told": false, "monitor": "watching" });
        assert!(super::lost_text(&super::lost(&tasks, &asleep)[0]).contains("while a worker slept:"));
        let line =
            super::scheduler_text(&[], &serde_json::json!({ "workers": [{}, {}], "asleep": 0, "polling": true }));
        assert!(line.contains("0 asleep, one in the network's wait, none told to look"), "{line}");
    }

    /// A task parked in a wait that something claimed has lost its wake;
    /// one that is ready to run has not.
    #[test]
    fn tells_a_lost_wake() {
        let task = serde_json::json!({ "state": "waits", "woken": true, "wakes": [] });
        assert!(super::wakes_text(&task).contains("a wake lost"));
        let ready = serde_json::json!({ "state": "ready", "woken": true, "wakes": [] });
        assert_eq!(super::wakes_text(&ready), "");
    }

    #[test]
    fn a_fall_at_the_end_is_a_program_letting_go() {
        assert!(super::rising(&[1.0, 2.0, 3.0, 4.0, 0.5]));
        assert_eq!(super::grew(&[1.0, 2.0, 3.0, 4.0, 2.0, 0.5]), 3.0);
        assert!(!super::rising(&[4.0, 3.0, 2.0, 1.0]));
        assert!(!super::rising(&[5.0, 5.0, 5.0, 5.0]));
    }

    /// A function of an executable for macOS is found by its offset from
    /// where the executable's header is loaded, as the runtime gives it.
    #[test]
    fn names_functions_of_macho_executables() {
        let path = std::env::temp_dir().join(format!("tondo-symbols-{}", std::process::id()));
        std::fs::write(&path, crate::link::macho::example(false)).unwrap();
        let functions = super::functions(&path.display().to_string());
        let _ = std::fs::remove_file(&path);
        let at = |name: &str| functions.iter().find(|(_, _, n)| n == name).map(|(offset, ..)| *offset);
        let main = at("main").expect("main");
        assert!(main < 0x1_0000, "{main:#x}");
        assert_eq!(at("helper"), Some(main + 4));
    }
}
