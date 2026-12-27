//! What a replay must not do by itself (docs/decisions.md, "A replay acts on nothing, and
//! ends at what it does not have"). A recording has the calls that the program makes from
//! its start to its end. C runs again before that and after it, on threads of its own and in
//! children that it made past the recorder, and the calls it makes there are made. The few
//! that are known to touch nothing outside the process go on, and any other ends the
//! replay before it: what this lacks ends a replay by its name, and changes nothing.

use super::*;

/// Where C makes a call that its recording does not have.
enum Apart {
    /// In a constructor, or on a thread of one, before the recording is read.
    Starting,
    Thread,
    /// In a process that C made with no call that a recording has.
    Child,
    /// In a handler of `exit` or a destructor, or on a thread, once the program ended.
    Ending,
    /// The same, of a replay that ended before its run did, and said why.
    Ended(c_int),
}

fn apart() -> Option<Apart> {
    if inside_now() {
        return None;
    }
    if MODE.load(Ordering::Relaxed) != REPLAY {
        return is_to_replay().then_some(Apart::Starting);
    }
    let is_a_child = || inside(|| unsafe { libc::getpid() }) != PROCESS.load(Ordering::Relaxed);
    let me = crate::tasks::this_thread();
    if ENDER.load(Ordering::SeqCst) == me {
        return Some(Apart::Ended(ENDS_WITH.load(Ordering::Relaxed)));
    }
    if FINISHES.load(Ordering::SeqCst) == me || program() {
        if program() && is_a_child() {
            return Some(Apart::Child);
        }
        return (!program() || past_the_run()).then_some(Apart::Ending);
    }
    if crate::tasks::of_the_runtime() {
        return None;
    }
    Some(if is_a_child() { Apart::Child } else { Apart::Thread })
}

/// Whether this process is to replay a run, before it does (`MODE`). The runtime says so
/// once it reads what is asked of it, and then takes that out of the environment.
fn is_to_replay() -> bool {
    let known = || match TO_REPLAY.load(Ordering::SeqCst) {
        0 => None,
        known => Some(known == 1),
    };
    let asked = || unsafe { !libc::getenv(c"TONDO_RT_REPLAY".as_ptr()).is_null() };
    known().unwrap_or_else(|| asked() || known() == Some(true))
}

/// A call that is made now, of which no recording is asked: the replay ends here if it is
/// C's and acts on the world. An `open` of a file to write is one to read from here on.
pub(super) fn makes(name: &str, arguments: &mut [i64]) {
    let Some(apart) = apart() else { return };
    let error = unsafe { *errno() };
    if !inside(|| is_harmless(name, arguments)) {
        ends(apart, name);
    }
    if let Some((dir, path, flags)) = opened(name, arguments)
        && inside(|| opens_to_write(dir, path, arguments[flags] as c_int))
    {
        arguments[flags] = (arguments[flags] as c_int & !TO_WRITE | libc::O_APPEND) as i64;
    }
    unsafe { *errno() = error };
}

fn ends(apart: Apart, name: &str) -> ! {
    ends_as(apart, &format!("calls `{}`", written(name)))
}

/// The replay ends here, as the program `does` what no recording has.
pub(super) fn cannot(does: &str) {
    if let Some(apart) = apart() {
        ends_as(apart, does)
    }
}

/// Straight to the descriptor: another thread may hold the standard error's lock.
fn ends_as(apart: Apart, does: &str) -> ! {
    let when = match apart {
        Apart::Ended(status) => leaves_now(status),
        Apart::Starting => "before the program starts",
        Apart::Thread => "a thread of C's",
        Apart::Child => "a process that C made",
        Apart::Ending => "after the program ended",
    };
    let why = format!("tondo: the replay ends here: the program {does}, which a recording does not have from {when}\n");
    if matches!(apart, Apart::Child) {
        // It may have the memory of the program, and leaves it as it is.
        inside(|| unsafe { libc::write(own(2), why.as_ptr().cast(), why.len()) });
        inside(|| unsafe { libc::_exit(70) });
    }
    set_inside(true);
    unsafe { libc::write(own(2), why.as_ptr().cast(), why.len()) };
    if matches!(apart, Apart::Starting) {
        unsafe { libc::fflush(std::ptr::null_mut()) };
        unsafe { libc::_exit(70) }
    }
    leaves_now(70)
}

/// Ends the process with none of the handlers of C's that are left, whose calls would be
/// made. What C printed shows, unless another thread keeps it.
fn leaves_now(status: c_int) -> ! {
    set_inside(true);
    crate::tasks::while_it_goes(
        || 0,
        || {
            crate::run_at_exit();
            unsafe { libc::fflush(std::ptr::null_mut()) };
        },
    );
    crate::terminal::give_back();
    unsafe { libc::_exit(status) }
}

/// The recorded calls that touch nothing outside this process, whatever they are given.
const HARMLESS: &[&str] = &[
    "CCRandomGenerateBytes",
    "access",
    "arc4random",
    "arc4random_uniform",
    "chdir",
    "clock",
    "clock_getres",
    "clock_gettime",
    "clock_nanosleep",
    "close",
    "close_range",
    "closedir",
    "confstr",
    "copyfile_state_get",
    "dirfd",
    "eaccess",
    "epoll_create1",
    "epoll_ctl",
    "euidaccess",
    "eventfd",
    "faccessat",
    "fchdir",
    "fdatasync",
    "fgetxattr",
    "flistxattr",
    "fstat",
    "fstat64",
    "fstatat",
    "fstatat64",
    "fstatfs",
    "fstatfs64",
    "fstatvfs",
    "fsync",
    "getegid",
    "getentropy",
    "geteuid",
    "getgid",
    "getgroups",
    "getlogin_r",
    "getnameinfo",
    "gethostname",
    "gethostuuid",
    "getloadavg",
    "getpeername",
    "getpgid",
    "getpgrp",
    "getppid",
    "getrandom",
    "getresgid",
    "getresuid",
    "getrusage",
    "getsid",
    "getsockname",
    "getsockopt",
    "gettimeofday",
    "getuid",
    "getxattr",
    "get_nprocs",
    "if_nametoindex",
    "inotify_add_watch",
    "inotify_init1",
    "inotify_rm_watch",
    "isatty",
    "kqueue",
    "lgetxattr",
    "listxattr",
    "llistxattr",
    "lseek",
    "lseek64",
    "lstat",
    "lstat64",
    "memfd_create",
    "nanosleep",
    "pathconf",
    "pause",
    "pidfd_open",
    "pipe",
    "pipe2",
    "poll",
    "ppoll",
    "pread",
    "pread64",
    "preadv",
    "preadv2",
    "proc_pidinfo",
    "pselect",
    "read",
    "readlink",
    "readlinkat",
    "readv",
    "recv",
    "recvfrom",
    "recvmsg",
    "sched_getaffinity",
    "select",
    "send",
    "setsockopt",
    "shutdown",
    "sigtimedwait",
    "sigwait",
    "sigwaitinfo",
    "sleep",
    "socket",
    "socketpair",
    "stat",
    "stat64",
    "statfs",
    "statvfs",
    "statx",
    "sync_file_range",
    "syncfs",
    "sysconf",
    "sysinfo",
    "tcgetattr",
    "tcgetpgrp",
    "time",
    "times",
    "timespec_get",
    "ttyname_r",
    "uname",
    "wait",
    "wait3",
    "wait4",
    "waitid",
    "waitpid",
];

/// Those that touch what their first argument is open on, and nothing where others do not
/// see it.
const ON_A_DESCRIPTOR: &[&str] = &[
    "fallocate",
    "fchflags",
    "fchmod",
    "fchown",
    "fcntl",
    "fcntl64",
    "flock",
    "fremovexattr",
    "fsetattrlist",
    "fsetxattr",
    "ftruncate",
    "ftruncate64",
    "futimens",
    "futimes",
    "lockf",
    "posix_fallocate",
    "pwrite",
    "pwrite64",
    "pwritev",
    "pwritev2",
    "sendfile",
    "sendfile64",
    "write",
    "writev",
];

/// Whether a call is known to touch nothing outside this process.
fn is_harmless(name: &str, arguments: &[i64]) -> bool {
    let argument = |at: usize| arguments.get(at).copied().unwrap_or(0);
    let descriptor = |at: usize| argument(at) as c_int;
    began_on();
    if let Some((dir, path, flags)) = opened(name, arguments) {
        let (flags, readable) = (descriptor(flags), || unsafe { libc::faccessat(dir, path, libc::R_OK, 0) } == 0);
        return opens_harmlessly(dir, path, flags)
            && (!opens_to_write(dir, path, flags) || readable() && !takes_a_standard_one(0));
    }
    match name {
        "creat" => {
            let flags = libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC;
            opens_harmlessly(libc::AT_FDCWD, argument(0) as *const c_char, flags)
        }
        // What a stream of C's writes to a descriptor makes no call that is seen here.
        "dup" => !(takes_a_standard_one(0) && writes_to_others(descriptor(0))),
        "dup2" | "dup3" => {
            let (from, to) = (descriptor(0), descriptor(1));
            from == to || !(to <= 2 || found_open(to).is_some()) || !writes_to_others(from)
        }
        "fcntl" | "fcntl64" if matches!(descriptor(1), libc::F_DUPFD | libc::F_DUPFD_CLOEXEC) => {
            !(takes_a_standard_one(descriptor(2)) && writes_to_others(descriptor(0)))
        }
        "copy_file_range" | "splice" => !others_see(argument(2) as c_int),
        "fcopyfile" => !others_see(argument(1) as c_int),
        "sendto" => argument(4) == 0,
        "sendmsg" => {
            let message = argument(1) as *const libc::msghdr;
            message.is_null() || unsafe { (*message).msg_name.is_null() }
        }
        // A signal of 0 only asks whether the process is there.
        "kill" | "sigqueue" => argument(1) == 0 || argument(0) != 0 && is_its_own(argument(0) as libc::pid_t),
        "killpg" => argument(1) == 0,
        // With no new value they only read.
        "sysctl" => argument(4) == 0,
        "sysctlbyname" => argument(3) == 0,
        "fcntl" | "fcntl64" if ASKS.contains(&(argument(1) as c_int)) => true,
        "ioctl" => ASKS_OF_A_DEVICE.contains(&(argument(1) as u32)) || is_a_master(descriptor(0)),
        _ => HARMLESS.contains(&name) || ON_A_DESCRIPTOR.contains(&name) && !others_see(argument(0) as c_int),
    }
}

/// What `fcntl` does to the descriptor alone.
const ASKS: &[c_int] = &[
    libc::F_GETFD,
    libc::F_GETFL,
    libc::F_GETLK,
    libc::F_SETFD,
    libc::F_SETFL,
    #[cfg(target_os = "linux")]
    libc::F_GETPIPE_SZ,
    #[cfg(target_os = "linux")]
    libc::F_GET_SEALS,
    #[cfg(target_os = "macos")]
    libc::F_GETPATH,
    #[cfg(target_os = "macos")]
    libc::F_NOCACHE,
    #[cfg(target_os = "macos")]
    libc::F_RDAHEAD,
];

/// What `ioctl` does to the descriptor alone, or only asks, as of a network's interface.
const ASKS_OF_A_DEVICE: &[u32] = &[
    libc::FIOCLEX as u32,
    libc::FIONBIO as u32,
    libc::FIONCLEX as u32,
    libc::FIONREAD as u32,
    libc::TIOCGPGRP as u32,
    libc::TIOCGWINSZ as u32,
    libc::TIOCOUTQ as u32,
    #[cfg(target_os = "linux")]
    (libc::FIOASYNC as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFADDR as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFBRDADDR as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFCONF as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFFLAGS as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFHWADDR as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFINDEX as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFMTU as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFNAME as u32),
    #[cfg(target_os = "linux")]
    (libc::SIOCGIFNETMASK as u32),
    #[cfg(target_os = "linux")]
    (libc::TCGETS as u32),
    #[cfg(target_os = "macos")]
    (libc::TIOCGETA as u32),
];

/// Whether a call that no recording has (`left_out`) acts on the world, or is one that a
/// replay cannot make as its run did. The others go on, and are of the run and of the
/// replay each: what the program does to itself, and what it writes where nothing keeps it.
/// One of the program's own number in the run has this process's from here on.
pub(super) fn left_acts(name: &str, arguments: &mut [usize]) -> bool {
    let path = |at: usize| arguments[at] as *const c_char;
    let whose = match name {
        "tgkill" | "tkill" | "prlimit" | "prlimit64" | "sched_setaffinity" | "sched_setattr" | "sched_setparam"
        | "sched_setscheduler" => 0,
        "setpriority" if arguments[0] as c_int == libc::PRIO_PROCESS as c_int => 1,
        // By C's own streams what writes acts, and what reads does not.
        "fopen" | "fopen64" | "freopen" | "freopen64" | "setmntent" => {
            return writes(path(1)) && !is_a_device(path(0));
        }
        "fdopen" => return arguments[0] as c_int > 2 && writes(path(1)),
        // What goes to the standard output or error is shown in a replay too.
        "dprintf" | "vdprintf" | "__dprintf_chk" | "__vdprintf_chk" => {
            return !matches!(arguments[0] as c_int, 1 | 2);
        }
        "backtrace_symbols_fd" => return !matches!(arguments[2] as c_int, 1 | 2),
        _ => return true,
    };
    let Some(own) = its_own(arguments[whose] as libc::pid_t) else { return true };
    arguments[whose] = own as usize;
    if name == "tgkill" {
        let Some(own) = its_own(arguments[1] as libc::pid_t) else { return true };
        arguments[1] = own as usize;
    }
    false
}

/// `left_acts` where no recording is asked: what only reads goes on there too.
pub(super) fn left_makes(name: &str, arguments: &mut [usize]) {
    /// What a replay cannot give, and changes nothing.
    const READS: &[&str] = &[
        "aio_fsync",
        "aio_fsync64",
        "aio_read",
        "aio_read64",
        "getpt",
        "mq_getattr",
        "name_to_handle_at",
        "openpty",
        "posix_openpt",
        "process_vm_readv",
        "recvmmsg",
        "tmpfile",
        "tmpfile64",
    ];
    let writes_to = match name {
        "fdopen" if !writes(arguments[1] as *const c_char) => return,
        "fdopen" | "dprintf" | "vdprintf" | "__dprintf_chk" | "__vdprintf_chk" => Some(arguments[0]),
        "backtrace_symbols_fd" => Some(arguments[2]),
        _ => None,
    };
    let opens = matches!(name, "fopen" | "fopen64" | "freopen" | "freopen64");
    if READS.contains(&name) || writes_to.is_some_and(|fd| !inside(|| others_see(fd as c_int))) {
        return;
    }
    let Some(apart) = apart() else { return };
    let error = unsafe { *errno() };
    inside(began_on);
    let steals =
        |path: usize| opens && path != 0 && !opens_harmlessly(libc::AT_FDCWD, path as *const c_char, libc::O_RDONLY);
    if writes_to.is_some() || inside(|| left_acts(name, arguments) || steals(arguments[0])) {
        ends(apart, name);
    }
    unsafe { *errno() = error };
}

/// Whether a stream of this mode writes. After the comma comes the name of an encoding.
pub(super) fn writes(mode: *const c_char) -> bool {
    let mode = if mode.is_null() { &[] } else { unsafe { std::ffi::CStr::from_ptr(mode) }.to_bytes() };
    mode.iter().take_while(|b| **b != b',').any(|b| b"wa+".contains(b))
}

/// What an open file is open for, in its flags.
const TO_WRITE: c_int = libc::O_WRONLY | libc::O_RDWR;

/// Where a call to open has its directory, its path and, among its arguments, its flags.
fn opened(name: &str, arguments: &[i64]) -> Option<(c_int, *const c_char, usize)> {
    match name {
        "open" | "open64" => Some((libc::AT_FDCWD, arguments[0] as *const c_char, 1)),
        "openat" | "openat64" => Some((arguments[0] as c_int, arguments[1] as *const c_char, 2)),
        _ => None,
    }
}

/// Whether this opens to write a file that others see. A replay opens it to read
/// (`makes`), as nothing sees what a stream of C's writes, to whichever descriptor.
/// `O_APPEND`, which reading makes nothing of, tells it from one that C opened to read.
fn opens_to_write(dir: c_int, path: *const c_char, flags: c_int) -> bool {
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    flags & TO_WRITE != 0
        && !path.is_null()
        // What fails in the run fails in the replay.
        && unsafe { libc::faccessat(dir, path, libc::W_OK, 0) } == 0
        && unsafe { libc::fstatat(dir, path, &mut found, 0) } == 0
        && found.st_mode & libc::S_IFMT == libc::S_IFREG
        && found.st_nlink != 0
        && !is_one_of_the_devices(&found)
}

/// Whether a descriptor is of a file that others see, which C opened to write.
fn writes_to_others(fd: c_int) -> bool {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    flags != -1 && flags & (TO_WRITE | libc::O_APPEND) != 0 && others_see(fd)
}

/// Whether the next descriptor, of those from `least` on, is the standard input's, output's
/// or error's, which C closed.
fn takes_a_standard_one(least: c_int) -> bool {
    (least.max(0)..=2).any(|fd| found_open(fd).is_none())
}

/// Whether `open` touches nothing: it neither makes the file nor empties it, and it is a
/// file or a directory, or one of `DEVICES`. One that is open to write is touched where it
/// is written (`others_see`), and not in memory (`unshared`).
fn opens_harmlessly(dir: c_int, path: *const c_char, flags: c_int) -> bool {
    #[cfg(target_os = "linux")]
    if flags & libc::O_TMPFILE == libc::O_TMPFILE {
        return true;
    }
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    if path.is_null() || unsafe { libc::fstatat(dir, path, &mut found, 0) } != 0 {
        return flags & libc::O_CREAT == 0;
    }
    let kind = found.st_mode & libc::S_IFMT;
    kind == libc::S_IFDIR || kind == libc::S_IFREG && flags & libc::O_TRUNC == 0 || is_one_of_the_devices(&found)
}

/// Those that keep nothing of what is written to them, or are this process's own.
const DEVICES: [&std::ffi::CStr; 7] =
    [c"/dev/full", c"/dev/null", c"/dev/ptmx", c"/dev/random", c"/dev/tty", c"/dev/urandom", c"/dev/zero"];

fn found_at(path: *const c_char) -> Option<libc::stat> {
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    (!path.is_null() && unsafe { libc::stat(path, &mut found) } == 0).then_some(found)
}

fn found_open(fd: c_int) -> Option<libc::stat> {
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &mut found) } == 0).then_some(found)
}

/// What the program's input, output and error were on before C could put others there.
fn began_on() -> &'static [Option<(libc::dev_t, libc::ino_t)>; 3] {
    static BEGAN_ON: std::sync::OnceLock<[Option<(libc::dev_t, libc::ino_t)>; 3]> = std::sync::OnceLock::new();
    BEGAN_ON.get_or_init(|| [0, 1, 2].map(|fd| found_open(fd).map(|found| (found.st_dev, found.st_ino))))
}

/// Whether this is one of `DEVICES`, or where the program's own input or output goes.
fn is_one_of_the_devices(found: &libc::stat) -> bool {
    let is_its_own = |fd: usize| began_on()[fd] == Some((found.st_dev, found.st_ino));
    let is = |device: &std::ffi::CStr| found_at(device.as_ptr()).is_some_and(|device| device.st_rdev == found.st_rdev);
    let kind = found.st_mode & libc::S_IFMT;
    is_its_own(1)
        || is_its_own(2)
        || kind != libc::S_IFREG && is_its_own(0)
        || kind == libc::S_IFCHR && DEVICES.into_iter().any(is)
}

/// Whether nothing keeps what is written to this path, or this process's own output does,
/// by its name: of a call of the program's, a run and its replay say the same.
fn is_a_device(path: *const c_char) -> bool {
    const DEVICES: &[&[u8]] = &[b"full", b"null", b"stderr", b"stdout", b"tty", b"zero"];
    if path.is_null() {
        return false;
    }
    let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
    path.strip_prefix(b"/dev/").is_some_and(|name| DEVICES.contains(&name))
}

/// Whether others may see what is written to a descriptor: all but the program's own input
/// and output, a pipe or a socket with no name, a file with none and `DEVICES`.
fn others_see(fd: c_int) -> bool {
    let Some(found) = found_open(fd) else { return false };
    let is_private = match found.st_mode & libc::S_IFMT {
        // As an `eventfd` is.
        0 | libc::S_IFSOCK => true,
        libc::S_IFIFO => has_no_name(fd, &found),
        libc::S_IFREG => found.st_nlink == 0,
        _ => false,
    };
    !is_private && !is_one_of_the_devices(&found)
}

/// Whether this is the side of a terminal that whoever made the terminal has.
fn is_a_master(fd: c_int) -> bool {
    let master = found_at(c"/dev/ptmx".as_ptr()).map(|master| master.st_rdev);
    found_open(fd).is_some_and(|found| found.st_mode & libc::S_IFMT == libc::S_IFCHR && Some(found.st_rdev) == master)
}

/// Whether a pipe is one that `pipe` made.
#[cfg(target_os = "linux")]
fn has_no_name(fd: c_int, _: &libc::stat) -> bool {
    /// `PIPEFS_MAGIC` of `linux/magic.h`.
    const OF_PIPES: i64 = 0x5049_5045;
    let mut system: libc::statfs = unsafe { std::mem::zeroed() };
    unsafe { libc::fstatfs(fd, &mut system) == 0 && system.f_type as i64 == OF_PIPES }
}

#[cfg(target_os = "macos")]
fn has_no_name(_: c_int, found: &libc::stat) -> bool {
    found.st_nlink == 0
}

/// The flags that memory is mapped with. In a replay what C stores in the memory of a file
/// that others see stays in this process: no call says that it is written.
pub(super) fn unshared(flags: c_int, fd: c_int) -> c_int {
    const KIND: c_int = 0xf;
    if fd < 0 || flags & libc::MAP_ANON != 0 || flags & KIND == libc::MAP_PRIVATE || inside_now() {
        return flags;
    }
    let in_a_replay = MODE.load(Ordering::Relaxed) == REPLAY && program() || apart().is_some();
    let error = unsafe { *errno() };
    let others = in_a_replay && inside(|| others_see(fd));
    unsafe { *errno() = error };
    if !others {
        return flags;
    }
    #[cfg(target_os = "linux")]
    let flags = flags & !libc::MAP_SYNC;
    flags & !KIND | libc::MAP_PRIVATE
}

/// Whether a call with `pid`, made as it is, is on this process: the number of the run may
/// be another's by now.
fn is_its_own(pid: libc::pid_t) -> bool {
    its_own(pid) == Some(pid)
}

/// The number that `pid` has in this process, if it is of the program itself or of one of
/// its threads: in a replay the program has the one of its run.
fn its_own(pid: libc::pid_t) -> Option<libc::pid_t> {
    let process = unsafe { libc::getpid() };
    if pid == process || replaying() && pid != 0 && pid == ITS_PID.load(Ordering::Relaxed) {
        return Some(process);
    }
    #[cfg(target_os = "linux")]
    let thread = pid > 0 && unsafe { libc::syscall(libc::SYS_tgkill, process, pid, 0) } == 0;
    #[cfg(target_os = "macos")]
    let thread = false;
    (pid == 0 || thread).then_some(pid)
}

/// `makes` for a call of the system made by its number, which has this process's own number
/// from here on in the place of the run's.
#[cfg(target_os = "linux")]
pub(super) fn makes_numbered(number: c_long, arguments: &mut [usize; 6]) {
    if HARMLESS_NUMBERS.contains(&number) || apart().is_none() {
        return;
    }
    let numbered = format!("syscall({number})");
    let name = named(number).unwrap_or(&numbered);
    match name {
        "tgkill" | "tkill" | "prlimit" | "sched_setaffinity" | "sched_setattr" | "sched_setparam"
        | "sched_setscheduler" | "setpriority" => left_makes(name, arguments),
        _ => {
            let mut given = arguments.map(|argument| argument as i64);
            makes(name, &mut given);
            *arguments = given.map(|argument| argument as usize);
        }
    }
}

/// `HARMLESS` for the calls of the system by their numbers.
#[cfg(target_os = "linux")]
const HARMLESS_NUMBERS: &[c_long] = &[
    #[cfg(target_arch = "x86_64")]
    libc::SYS_access,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_arch_prctl,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_create,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_wait,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_eventfd,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_getdents,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_getpgrp,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_inotify_init,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lstat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_pause,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_pipe,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_readlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_select,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_stat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_time,
    libc::SYS_brk,
    libc::SYS_capget,
    libc::SYS_chdir,
    libc::SYS_clock_getres,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_close,
    libc::SYS_close_range,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_pwait,
    libc::SYS_epoll_pwait2,
    libc::SYS_eventfd2,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_fadvise64,
    libc::SYS_fchdir,
    libc::SYS_fdatasync,
    libc::SYS_fgetxattr,
    libc::SYS_flistxattr,
    libc::SYS_fstat,
    libc::SYS_fstatfs,
    libc::SYS_fsync,
    libc::SYS_futex,
    libc::SYS_futex_waitv,
    libc::SYS_get_mempolicy,
    libc::SYS_get_robust_list,
    libc::SYS_getcpu,
    libc::SYS_getcwd,
    libc::SYS_getdents64,
    libc::SYS_getegid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getgroups,
    libc::SYS_getitimer,
    libc::SYS_getpeername,
    libc::SYS_getpgid,
    libc::SYS_getpid,
    libc::SYS_getppid,
    libc::SYS_getpriority,
    libc::SYS_getrandom,
    libc::SYS_getresgid,
    libc::SYS_getresuid,
    libc::SYS_getrusage,
    libc::SYS_getsid,
    libc::SYS_getsockname,
    libc::SYS_getsockopt,
    libc::SYS_gettid,
    libc::SYS_gettimeofday,
    libc::SYS_getuid,
    libc::SYS_getxattr,
    libc::SYS_inotify_add_watch,
    libc::SYS_inotify_init1,
    libc::SYS_inotify_rm_watch,
    libc::SYS_lgetxattr,
    libc::SYS_listxattr,
    libc::SYS_llistxattr,
    libc::SYS_lseek,
    libc::SYS_madvise,
    libc::SYS_mbind,
    libc::SYS_membarrier,
    libc::SYS_memfd_create,
    libc::SYS_mincore,
    libc::SYS_mlock,
    libc::SYS_mlock2,
    libc::SYS_mlockall,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_msync,
    libc::SYS_munlock,
    libc::SYS_munlockall,
    libc::SYS_munmap,
    libc::SYS_nanosleep,
    libc::SYS_newfstatat,
    libc::SYS_pidfd_open,
    libc::SYS_pipe2,
    libc::SYS_ppoll,
    libc::SYS_prctl,
    libc::SYS_pread64,
    libc::SYS_preadv,
    libc::SYS_preadv2,
    libc::SYS_pselect6,
    libc::SYS_read,
    libc::SYS_readahead,
    libc::SYS_readlinkat,
    libc::SYS_readv,
    libc::SYS_recvfrom,
    libc::SYS_recvmmsg,
    libc::SYS_recvmsg,
    libc::SYS_restart_syscall,
    libc::SYS_rseq,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigpending,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_rt_sigsuspend,
    libc::SYS_rt_sigtimedwait,
    libc::SYS_sched_get_priority_max,
    libc::SYS_sched_get_priority_min,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_getparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_yield,
    libc::SYS_set_mempolicy,
    libc::SYS_set_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_setitimer,
    libc::SYS_setsockopt,
    libc::SYS_shutdown,
    libc::SYS_sigaltstack,
    libc::SYS_signalfd4,
    libc::SYS_socket,
    libc::SYS_socketpair,
    libc::SYS_statfs,
    libc::SYS_statx,
    libc::SYS_sync_file_range,
    libc::SYS_syncfs,
    libc::SYS_sysinfo,
    libc::SYS_timer_create,
    libc::SYS_timer_delete,
    libc::SYS_timer_getoverrun,
    libc::SYS_timer_gettime,
    libc::SYS_timer_settime,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_gettime,
    libc::SYS_timerfd_settime,
    libc::SYS_times,
    libc::SYS_umask,
    libc::SYS_uname,
    libc::SYS_wait4,
    libc::SYS_waitid,
];

/// The function of a call of the system, of those that may be harmless by what they are
/// given and those a program makes by number most.
#[cfg(target_os = "linux")]
fn named(number: c_long) -> Option<&'static str> {
    #[cfg(target_arch = "x86_64")]
    match number {
        libc::SYS_dup2 => return Some("dup2"),
        libc::SYS_open => return Some("open"),
        libc::SYS_creat => return Some("creat"),
        libc::SYS_unlink => return Some("unlink"),
        libc::SYS_rmdir => return Some("rmdir"),
        libc::SYS_rename => return Some("rename"),
        libc::SYS_mkdir => return Some("mkdir"),
        libc::SYS_mknod => return Some("mknod"),
        libc::SYS_link => return Some("link"),
        libc::SYS_symlink => return Some("symlink"),
        libc::SYS_chmod => return Some("chmod"),
        libc::SYS_chown => return Some("chown"),
        libc::SYS_lchown => return Some("lchown"),
        libc::SYS_utime => return Some("utime"),
        libc::SYS_utimes => return Some("utimes"),
        libc::SYS_futimesat => return Some("futimesat"),
        libc::SYS_fork | libc::SYS_vfork => return Some("fork"),
        libc::SYS_renameat => return Some("renameat"),
        _ => {}
    }
    Some(match number {
        libc::SYS_dup => "dup",
        libc::SYS_dup3 => "dup3",
        libc::SYS_openat => "openat",
        libc::SYS_unlinkat => "unlinkat",
        libc::SYS_renameat2 => "renameat2",
        libc::SYS_mkdirat => "mkdirat",
        libc::SYS_mknodat => "mknodat",
        libc::SYS_linkat => "linkat",
        libc::SYS_symlinkat => "symlinkat",
        libc::SYS_fchmodat => "fchmodat",
        libc::SYS_fchownat => "fchownat",
        libc::SYS_utimensat => "utimensat",
        libc::SYS_truncate => "truncate",
        libc::SYS_ftruncate => "ftruncate",
        libc::SYS_fallocate => "fallocate",
        libc::SYS_fchmod => "fchmod",
        libc::SYS_fchown => "fchown",
        libc::SYS_write => "write",
        libc::SYS_writev => "writev",
        libc::SYS_pwrite64 => "pwrite",
        libc::SYS_pwritev => "pwritev",
        libc::SYS_sendfile => "sendfile",
        libc::SYS_copy_file_range => "copy_file_range",
        libc::SYS_splice => "splice",
        libc::SYS_setxattr => "setxattr",
        libc::SYS_lsetxattr => "lsetxattr",
        libc::SYS_fsetxattr => "fsetxattr",
        libc::SYS_removexattr => "removexattr",
        libc::SYS_lremovexattr => "lremovexattr",
        libc::SYS_fremovexattr => "fremovexattr",
        libc::SYS_connect => "connect",
        libc::SYS_bind => "bind",
        libc::SYS_sendto => "sendto",
        libc::SYS_sendmsg => "sendmsg",
        libc::SYS_kill => "kill",
        libc::SYS_tgkill => "tgkill",
        libc::SYS_tkill => "tkill",
        libc::SYS_prlimit64 => "prlimit",
        libc::SYS_sched_setaffinity => "sched_setaffinity",
        libc::SYS_sched_setattr => "sched_setattr",
        libc::SYS_sched_setparam => "sched_setparam",
        libc::SYS_sched_setscheduler => "sched_setscheduler",
        libc::SYS_setpriority => "setpriority",
        libc::SYS_fcntl => "fcntl",
        libc::SYS_ioctl => "ioctl",
        libc::SYS_flock => "flock",
        libc::SYS_openat2 => "openat2",
        libc::SYS_pwritev2 => "pwritev2",
        libc::SYS_pidfd_send_signal => "pidfd_send_signal",
        libc::SYS_clone | libc::SYS_clone3 => "clone",
        libc::SYS_execve => "execve",
        libc::SYS_execveat => "execveat",
        _ => return None,
    })
}
