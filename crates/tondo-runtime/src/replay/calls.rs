//! The wrappers, in what `tondo` links on Linux, where the linker gives
//! them the C library's calls (docs/refactor.md, phase 6 gave them a
//! file of their own).

mod apart;

use super::*;
#[cfg(target_os = "linux")]
use apart::makes_numbered;
use apart::{left_acts, left_makes, makes, unshared};
use libc::{c_char, c_int, c_long, c_uint, c_ulong, c_void, size_t, ssize_t};
use std::sync::atomic::AtomicI8;

#[derive(PartialEq)]
enum Here {
    Pass,
    Record,
    Replay,
}

#[inline]
fn here() -> Here {
    match MODE.load(Ordering::Relaxed) {
        OFF => Here::Pass,
        _ if !program() || inside_now() => Here::Pass,
        RECORD => Here::Record,
        _ if past_the_run() => Here::Pass,
        _ => Here::Replay,
    }
}

/// The functions a recording has calls of, to name them.
const NAMES: &[&str] = &[
    "accept",
    "accept4",
    "access",
    "bind",
    "chdir",
    "chmod",
    "chown",
    "clock_gettime",
    "clock_nanosleep",
    "close",
    "closedir",
    "connect",
    "copy_file_range",
    "dirfd",
    "dup",
    "dup2",
    "epoll_create1",
    "epoll_ctl",
    "epoll_wait",
    "eventfd",
    "execv",
    "execve",
    "execvp",
    "faccessat",
    "fchdir",
    "fchmod",
    "fcntl",
    "fcntl64",
    "fdatasync",
    "fdopendir",
    "fexecve",
    "fork",
    "fstat",
    "fstat64",
    "fstatat",
    "fstatat64",
    "fsync",
    "ftruncate",
    "ftruncate64",
    "futimens",
    "getaddrinfo",
    "getcwd",
    "geteuid",
    "gethostname",
    "getpeername",
    "getpid",
    "getppid",
    "getrandom",
    "getsockname",
    "getsockopt",
    "gettimeofday",
    "getuid",
    "inotify_add_watch",
    "inotify_init1",
    "inotify_rm_watch",
    "ioctl",
    "kill",
    "killpg",
    "linkat",
    "listen",
    "lseek",
    "lseek64",
    "lstat",
    "lstat64",
    "memfd_create",
    "mkdir",
    "mkdirat",
    "mmap",
    "mmap64",
    "nanosleep",
    "open",
    "open64",
    "openat",
    "openat64",
    "opendir",
    "pipe",
    "pipe2",
    "poll",
    "posix_spawn",
    "posix_spawnp",
    "ppoll",
    "pread",
    "pread64",
    "preadv",
    "preadv2",
    "pselect",
    "pthread_create",
    "pwrite",
    "pwrite64",
    "pwritev",
    "pwritev2",
    "read",
    "readdir",
    "readdir64",
    "readlink",
    "readlinkat",
    "readv",
    "realpath",
    "recv",
    "recvfrom",
    "recvmsg",
    "rename",
    "renameat",
    "rmdir",
    "sched_getaffinity",
    "select",
    "send",
    "sendfile",
    "sendfile64",
    "sendmsg",
    "sendto",
    "setpgid",
    "setsid",
    "setsockopt",
    "socket",
    "socketpair",
    "splice",
    "stat",
    "stat64",
    "statvfs",
    "statx",
    "symlink",
    "symlinkat",
    "sysconf",
    "tcgetattr",
    "tcsetattr",
    "time",
    "uname",
    "unlink",
    "unlinkat",
    "utimensat",
    "utimes",
    "waitid",
    "waitpid",
    "write",
    "writev",
    "flock",
    "shutdown",
    "sleep",
    "pause",
    "isatty",
    "sysinfo",
    "getrusage",
    "getgid",
    "chroot",
    "fchown",
    "lchown",
    "mkfifo",
    "pathconf",
    "setuid",
    "setgid",
    "setgroups",
    "getpwuid_r",
    "signal",
    "kept",
    "memory",
    "readdir_r",
    "kqueue",
    "kevent",
    "CCRandomGenerateBytes",
    "getentropy",
    "sysctl",
    "sysctlbyname",
    "confstr",
    "statfs",
    "fstatfs",
    "fstatfs64",
    "futimes",
    "fsetattrlist",
    "fclonefileat",
    "fcopyfile",
    "copyfile_state_get",
    "proc_pidinfo",
    "gethostuuid",
    "__dprintf_chk",
    "__mq_open_2",
    "__syslog_chk",
    "__vdprintf_chk",
    "__vsyslog_chk",
    "acct",
    "acl_set_fd",
    "acl_set_file",
    "adjtime",
    "adjtimex",
    "aio_fsync",
    "aio_fsync64",
    "aio_read",
    "aio_read64",
    "aio_write",
    "aio_write64",
    "chflags",
    "clock_adjtime",
    "clock_settime",
    "clone",
    "clonefile",
    "clonefileat",
    "close_range",
    "closefrom",
    "copyfile",
    "creat",
    "daemon",
    "delete_module",
    "dprintf",
    "dup3",
    "exchangedata",
    "execl",
    "execle",
    "execlp",
    "execveat",
    "execvpe",
    "fallocate",
    "fanotify_init",
    "fanotify_mark",
    "fchflags",
    "fchmodat",
    "fchownat",
    "fdopen",
    "fgetxattr",
    "flistxattr",
    "fopen",
    "fopen64",
    "forkpty",
    "fremovefile",
    "fremovexattr",
    "freopen",
    "freopen64",
    "fsconfig",
    "fsetxattr",
    "fsmount",
    "fsopen",
    "fspick",
    "futimesat",
    "getpt",
    "getxattr",
    "init_module",
    "initgroups",
    "klogctl",
    "lchflags",
    "lchmod",
    "lgetxattr",
    "link",
    "lio_listio",
    "lio_listio64",
    "listxattr",
    "llistxattr",
    "lockf",
    "login_tty",
    "logwtmp",
    "lremovexattr",
    "lsetxattr",
    "lutimes",
    "mkdtemp",
    "mkdtempat_np",
    "mkfifoat",
    "mknod",
    "mknodat",
    "mkostemp",
    "mkostemps",
    "mkostempsat_np",
    "mkpath_np",
    "mkpathat_np",
    "mkstemp",
    "mkstemps",
    "mkstempsat_np",
    "mount",
    "mount_setattr",
    "move_mount",
    "mq_getattr",
    "mq_notify",
    "mq_open",
    "mq_receive",
    "mq_send",
    "mq_setattr",
    "mq_timedreceive",
    "mq_timedsend",
    "mq_unlink",
    "msgctl",
    "msgget",
    "msgrcv",
    "msgsnd",
    "name_to_handle_at",
    "ntp_adjtime",
    "open_by_handle_at",
    "open_tree",
    "openat2",
    "openpty",
    "openx_np",
    "pidfd_getfd",
    "pidfd_open",
    "pidfd_send_signal",
    "pidfd_spawn",
    "pidfd_spawnp",
    "pivot_root",
    "popen",
    "posix_fallocate",
    "posix_openpt",
    "process_madvise",
    "process_mrelease",
    "process_vm_readv",
    "process_vm_writev",
    "ptrace",
    "pututline",
    "pututxline",
    "pwritev64v2",
    "quotactl",
    "reboot",
    "recvmmsg",
    "remove",
    "removefile",
    "removexattr",
    "renameat2",
    "renameatx_np",
    "renamex_np",
    "sem_open",
    "sem_unlink",
    "semctl",
    "semget",
    "semop",
    "semtimedop",
    "sendmmsg",
    "setattrlist",
    "setattrlistat",
    "setdomainname",
    "setegid",
    "seteuid",
    "sethostid",
    "sethostname",
    "setns",
    "setpriority",
    "setregid",
    "setresgid",
    "setresuid",
    "setreuid",
    "settimeofday",
    "setxattr",
    "shm_open",
    "shm_unlink",
    "shmat",
    "shmctl",
    "shmget",
    "sigqueue",
    "swapoff",
    "swapon",
    "sync_file_range",
    "syncfs",
    "syslog",
    "system",
    "tcdrain",
    "tcflow",
    "tcflush",
    "tcgetpgrp",
    "tcsendbreak",
    "tcsetpgrp",
    "tee",
    "tmpfile",
    "tmpfile64",
    "truncate",
    "umount",
    "umount2",
    "unmount",
    "updwtmp",
    "updwtmpx",
    "utime",
    "vdprintf",
    "vhangup",
    "vmsplice",
    "vsyslog",
    "wait",
    "wait3",
    "wait4",
    "acl_delete_def_file",
    "acl_set_link_np",
    "addmntent",
    "aio_readv",
    "aio_writev",
    "backtrace_symbols_fd",
    "chmodx_np",
    "connectx",
    "dbm_open",
    "dbopen",
    "execvP",
    "fchmodx_np",
    "ffsctl",
    "fmount",
    "fsctl",
    "lckpwdf",
    "login",
    "logout",
    "mkdirx_np",
    "mkfifox_np",
    "mkstemp_dprotected_np",
    "msgsys",
    "open_dprotected_np",
    "openat_dprotected_np",
    "prlimit",
    "prlimit64",
    "proc_terminate",
    "removefileat",
    "revoke",
    "sched_setaffinity",
    "sched_setattr",
    "sched_setparam",
    "sched_setscheduler",
    "semsys",
    "setmntent",
    "shmsys",
    "tgkill",
    "undelete",
    "__getlogin_r_chk",
    "arc4random",
    "arc4random_buf",
    "arc4random_uniform",
    "clock",
    "clock_getres",
    "eaccess",
    "epoll_pwait",
    "epoll_pwait2",
    "euidaccess",
    "fstatvfs",
    "get_nprocs",
    "getegid",
    "getgroups",
    "getloadavg",
    "getlogin_r",
    "getnameinfo",
    "getpgid",
    "getpgrp",
    "getresgid",
    "getresuid",
    "getsid",
    "if_indextoname",
    "if_nametoindex",
    "mktemp",
    "sigtimedwait",
    "sigwait",
    "sigwaitinfo",
    "times",
    "timespec_get",
    "ttyname_r",
    "wordexp",
];

/// The number a function's calls have in a recording.
const fn id(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash: u32 = 0x811c_9dc5;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

fn errno() -> *mut c_int {
    #[cfg(target_os = "linux")]
    return unsafe { libc::__errno_location() };
    #[cfg(target_os = "macos")]
    return unsafe { libc::__error() };
}

/// Declares the real functions weak, which a C library may not have.
macro_rules! weak {
    ($($name:expr),* $(,)?) => {
        #[cfg(target_os = "linux")]
        std::arch::global_asm!($(concat!(".weak tondo_real_", $name)),*);
        #[cfg(target_os = "macos")]
        std::arch::global_asm!($(concat!(".weak_reference _tondo_real_", $name)),*);
    };
}

// Here, as it uses the one above.
mod streams;

/// Runs the real function, its own calls not recorded. It may be in another's, as a
/// static C library's `execvp` calls `execve`.
fn inside<T>(real: impl FnOnce() -> T) -> T {
    let was = set_inside(true);
    let result = real();
    set_inside(was);
    result
}

/// A write to the standard output or error (`Printing`), if a call of `name`
/// whose first argument is `fd` is one.
fn printing(name: &str, fd: i64) -> Option<Printing> {
    prints(name, fd).then(|| Printing::begin(fd))
}

fn prints(name: &str, fd: i64) -> bool {
    matches!(name, "write" | "writev") && (fd == 1 || fd == 2)
}

/// The first argument of a call, as `printing` takes it.
macro_rules! first {
    () => {
        0
    };
    ($first:expr $(, $rest:expr)*) => {
        $first as i64
    };
}

/// `inside`, for a function that may wait for long: meanwhile a thread
/// of C may run the program, which may be what it waits for. Not while it
/// prints, with the lock of the standard output or error: another thread that
/// prints would wait for that lock with the baton, which this one waits for
/// before it lets the lock go. A thread that is in C has no baton, and gets none: it would
/// keep it there from a thread that C waits for next.
fn waiting_inside<T>(name: &str, real: impl FnOnce() -> T) -> T {
    const WAIT: &[&str] = &[
        "accept",
        "connect",
        "flock",
        "nanosleep",
        "pause",
        "poll",
        "read",
        "readv",
        "recv",
        "recvfrom",
        "recvmsg",
        "sleep",
        "system",
        "wait",
        "wait3",
        "wait4",
        "waitid",
        "waitpid",
        "write",
        "writev",
    ];
    if !WAIT.contains(&name) {
        return inside(real);
    }
    let had = holds();
    waits();
    let result = inside(real);
    if had {
        waited();
    }
    result
}

/// How many bytes an entry has before those of its outputs.
const HEAD: usize = 25;

fn begin_entry(buffer: &mut Vec<u8>, id: u32, result: i64, error: i32, outs: u8) {
    buffer.extend_from_slice(&id.to_le_bytes());
    buffer.extend_from_slice(&TICKS.load(Ordering::Relaxed).to_le_bytes());
    buffer.extend_from_slice(&result.to_le_bytes());
    buffer.extend_from_slice(&error.to_le_bytes());
    buffer.push(outs);
}

/// Records a call: its result, `errno`, and the bytes at each of `outs`.
fn record(id: u32, result: i64, outs: &[(*mut u8, usize)]) {
    let error = unsafe { *errno() };
    let _held = held();
    // What runs meanwhile, as an allocation the profiler watches, is
    // the recording's own.
    let _outside = Outside::enter();
    gave(id, result, outs);
    let mut log = log();
    if log.cut {
        return;
    }
    log.turns = 0;
    let buffer = &mut log.buffer;
    begin_entry(buffer, id, result, error, outs.len() as u8);
    for &(at, length) in outs {
        let length = if at.is_null() { 0 } else { length };
        buffer.extend_from_slice(&(length as u32).to_le_bytes());
        if length > 0 {
            buffer.extend_from_slice(unsafe { std::slice::from_raw_parts(at, length) });
        }
    }
    let full = buffer.len() >= 1 << 20;
    drop(log);
    if full {
        store(true);
    }
    unsafe { *errno() = error };
}

/// The next call of the recording, which must be one of `name`: its
/// result, and the bytes it wrote copied to `outs`, which its result
/// gives. Another call, or none, ends the replay.
fn replay(id: u32, name: &str, outs: impl FnOnce(i64) -> Vec<(*mut u8, usize)>) -> i64 {
    replay_first(id, name, 0, outs).0
}

/// `replay` for a call whose first argument is `first`: a write to the
/// standard output or error is one still to show (`Printing`).
fn replay_first(
    id: u32,
    name: &str,
    first: i64,
    outs: impl FnOnce(i64) -> Vec<(*mut u8, usize)>,
) -> (i64, Option<Printing>) {
    let _held = held();
    let _outside = Outside::enter();
    let mut log = log();
    let Log { recorded, at, .. } = &mut *log;
    let word = |at: usize, size: usize| recorded.get(at..at + size);
    let Some(head) = word(*at, 25) else {
        drop(log);
        ended(&format!("the recording ends before the program calls `{name}`"));
    };
    let called = u32::from_le_bytes(head[0..4].try_into().expect("4 bytes"));
    if called != id {
        let tick = u64::from_le_bytes(head[4..12].try_into().expect("8 bytes"));
        drop(log);
        if called == END {
            if ticks() >= tick {
                ends_here();
            }
            ended(&format!("the program calls `{name}`, and the recorded run ended {tick} probes after the start"));
        }
        let recorded = NAMES.iter().find(|n| self::id(n) == called).map_or("another call".into(), |n| format!("`{n}`"));
        ended(&format!("the program calls `{name}` where the recording has {recorded}, {tick} probes after the start"));
    }
    let result = i64::from_le_bytes(head[12..20].try_into().expect("8 bytes"));
    let error = i32::from_le_bytes(head[20..24].try_into().expect("4 bytes"));
    let count = head[24] as usize;
    let mut next = *at + 25;
    let destinations = outs(result);
    for index in 0..count {
        let Some(length) = word(next, 4) else { break };
        let length = u32::from_le_bytes(length.try_into().expect("4 bytes")) as usize;
        next += 4;
        let bytes = &recorded[next..(next + length).min(recorded.len())];
        if let Some(&(to, room)) = destinations.get(index)
            && !to.is_null()
        {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len().min(room)) };
        }
        next += length;
    }
    *at = next;
    log.turns = 0;
    gave(id, result, &destinations);
    let to = if matches!(name, "write" | "writev") { output(first as c_int) } else { None };
    let printing = to.map(|to| log.prints(to.into(), true));
    let ends = end_comes(&log);
    drop(log);
    if ends {
        watch_the_end();
    }
    unsafe { *errno() = error };
    (result, printing)
}

/// The replay cannot go on: the program stops there for good, or ends
/// when nothing debugs it.
fn ended(why: &str) -> ! {
    set_inside(true);
    crate::debugger::stop_for_good(format!("the replay ends here: {why}"))
}

pub(super) fn waiting() {
    if past_the_run() {
        return;
    }
    let log = log();
    if end_comes(&log) {
        drop(log);
        ends_here();
    }
    if log.at >= log.recorded.len() {
        drop(log);
        set_inside(true);
        crate::debugger::stop_for_good("the replay ends here: the recording ends while the program waits".into())
    }
}

pub(super) fn kept(make: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
    const ID: u32 = id("kept");
    match here() {
        Here::Pass => make(),
        Here::Record => {
            let mut bytes = inside(make);
            record(ID, bytes.len() as i64, &[(bytes.as_mut_ptr(), bytes.len())]);
            bytes
        }
        Here::Replay => {
            let mut bytes = Vec::new();
            replay(ID, "kept", |length| {
                bytes.resize(length.max(0) as usize, 0);
                vec![(bytes.as_mut_ptr(), bytes.len())]
            });
            bytes
        }
    }
}

const MEMORY: u32 = id("memory");

pub(super) fn ran_short(size: usize, collected: bool, came: bool) {
    if here() != Here::Record {
        return;
    }
    let _outside = Outside::enter();
    let mut log = log();
    if log.cut {
        return;
    }
    // There is no memory: what does not fit goes to the file first, as it is.
    if log.buffer.capacity() - log.buffer.len() < HEAD {
        store_in(&mut log, false);
    }
    log.turns = 0;
    let result = (size as i64) << 2 | i64::from(collected) << 1 | i64::from(came);
    begin_entry(&mut log.buffer, MEMORY, result, SINCE.load(Ordering::Relaxed), 0);
    // The program most likely ends here, and what reports it may need memory
    // too, and end it before the rest is written.
    if !came {
        store_in(&mut log, false);
    }
}

/// The probe of the next shortage in the recording, which the allocations of a
/// replay ask for while there is one (`diagnostics::SHORT`).
static SHORT_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// How many allocations the program's thread made since the probe `SINCE_AT`,
/// the last at which it made one. One thread at a time is the program's
/// (`Baton`).
static SINCE: AtomicI32 = AtomicI32::new(0);
static SINCE_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Counts an allocation of the program's thread, and gives which it is since
/// the last probe.
fn count_here(tick: u64) -> i32 {
    let before = if SINCE_AT.swap(tick, Ordering::Relaxed) == tick { SINCE.load(Ordering::Relaxed) } else { 0 };
    let count = before.wrapping_add(1);
    SINCE.store(count, Ordering::Relaxed);
    count
}

pub(super) fn look_for_shortages(log: &Log) {
    let mut at = log.at;
    while let Some(head) = log.recorded.get(at..at + HEAD) {
        if u32::from_le_bytes(head[0..4].try_into().expect("4 bytes")) == MEMORY {
            SHORT_AT.store(u64::from_le_bytes(head[4..12].try_into().expect("8 bytes")), Ordering::Relaxed);
            crate::diagnostics::hook(crate::diagnostics::SHORT);
            return;
        }
        at += HEAD;
        for _ in 0..head[24] {
            let Some(length) = log.recorded.get(at..at + 4) else { break };
            at += 4 + u32::from_le_bytes(length.try_into().expect("4 bytes")) as usize;
        }
    }
    crate::diagnostics::unhook(crate::diagnostics::SHORT);
}

pub(super) fn short_here(size: usize) -> Option<(bool, bool)> {
    let tick = ticks();
    match here() {
        Here::Pass => return None,
        Here::Record => {
            count_here(tick);
            return None;
        }
        Here::Replay if tick < SHORT_AT.load(Ordering::Relaxed) => return None,
        // What the debugger has the program run is not in the recording.
        Here::Replay if crate::debugger::calling_here() => return None,
        Here::Replay => {}
    }
    let count = count_here(tick);
    let _outside = Outside::enter();
    let mut log = log();
    let head = log.recorded.get(log.at..log.at + HEAD)?;
    if u32::from_le_bytes(head[0..4].try_into().expect("4 bytes")) != MEMORY {
        return None;
    }
    let short_at = u64::from_le_bytes(head[4..12].try_into().expect("8 bytes"));
    let result = i64::from_le_bytes(head[12..20].try_into().expect("8 bytes"));
    let short = i32::from_le_bytes(head[20..24].try_into().expect("4 bytes"));
    if tick == short_at && count < short {
        return None;
    }
    if (tick, count, result >> 2) != (short_at, short, size as i64) {
        drop(log);
        ended(&format!(
            "the recorded run found no memory for {} bytes, {short_at} probes after the start, and the replay \
             cannot tell which of its allocations that was",
            result >> 2
        ));
    }
    (log.at, log.turns) = (log.at + HEAD, 0);
    look_for_shortages(&log);
    let ends = end_comes(&log);
    drop(log);
    if ends {
        watch_the_end();
    }
    Some((result & 2 != 0, result & 1 != 0))
}

/// A signal the worker takes at a turn, which a replay gives there.
pub(super) fn signal_came(turn: u64, signal: i32) {
    let mut byte = signal as u8;
    record(id("signal"), turn as i64, &[(&mut byte, 1)]);
}

pub(super) fn signal_waits(turn: u64) -> bool {
    let log = log();
    let Some(head) = log.recorded.get(log.at..log.at + 25) else { return false };
    let called = u32::from_le_bytes(head[0..4].try_into().expect("4 bytes"));
    let at = i64::from_le_bytes(head[12..20].try_into().expect("8 bytes"));
    called == id("signal") && at == turn as i64
}

pub(super) fn signal_at(turn: u64) -> Option<i32> {
    if !signal_waits(turn) {
        return None;
    }
    let mut byte = 0u8;
    replay(id("signal"), "signal", |_| vec![(&mut byte, 1)]);
    Some(byte as i32)
}

/// The bytes of a buffer of `room` that the result says a call filled:
/// none on an error, and never past the buffer, whatever a recording says
/// (`fits` ends such a replay).
fn filled(at: *mut c_void, result: i64, room: usize) -> (*mut u8, usize) {
    (at.cast(), (result.max(0) as usize).min(room))
}

/// The parts of `iov` that `result` bytes fill, in order.
fn spread(iov: *const libc::iovec, count: c_int, result: i64) -> Vec<(*mut u8, usize)> {
    let mut left = result.max(0) as usize;
    let mut outs = Vec::new();
    for index in 0..count.max(0) as usize {
        let part = unsafe { *iov.add(index) };
        let length = part.iov_len.min(left);
        outs.push((part.iov_base.cast(), length));
        left -= length;
    }
    outs
}

fn of<T>(at: *mut T) -> (*mut u8, usize) {
    (at.cast(), std::mem::size_of::<T>())
}

/// A socket address and its length, which a call wrote.
fn address(at: *mut libc::sockaddr, length: *mut libc::socklen_t) -> [(*mut u8, usize); 2] {
    let room = if length.is_null() { 0 } else { (unsafe { *length }) as usize };
    [(at.cast(), room), of(length)]
}

/// Defines `tondo_rr_<name>`, which passes the call to `tondo_real_<name>`
/// on other threads, records it on the program's, or replays it; `outs`
/// gives, from the result, what the call writes where.
macro_rules! wrap {
    ($name:ident ($($arg:ident: $ty:ty),*) -> $ret:ty, |$result:ident| $outs:expr) => {
        wrap!($name ($($arg: $ty),*) -> $ret, |$result| $outs, |_r| {});
    };
    ($name:ident ($($arg:ident: $ty:ty),*) -> $ret:ty, |$result:ident| $outs:expr, |$replayed:ident| $after:expr) => {
        #[allow(non_snake_case, clippy::missing_safety_doc)]
        pub mod $name {
            use super::*;
            // Weak: a C library without it, as musl without the `*64`
            // functions, leaves it out.
            weak!(stringify!($name));
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                pub fn real($($arg: $ty),*) -> $ret;
            }
            #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
            pub unsafe extern "C" fn wrapper($($arg: $ty),*) -> $ret {
                const ID: u32 = id(stringify!($name));
                let outs = |$result: i64| -> Vec<(*mut u8, usize)> {
                    let _ = $result;
                    $outs.into_iter().collect()
                };
                match here() {
                    Here::Pass => {
                        makes(stringify!($name), &mut [$($arg as i64),*]);
                        unsafe { real($($arg),*) }
                    }
                    Here::Record => {
                        let printing = printing(stringify!($name), first!($($arg),*));
                        let result = match printing {
                            Some(_) => inside(|| unsafe { real($($arg),*) }),
                            None => waiting_inside(stringify!($name), || unsafe { real($($arg),*) }),
                        };
                        let _outside = Outside::enter();
                        record(ID, result as i64, &outs(result as i64));
                        result
                    }
                    Here::Replay => {
                        let ($replayed, _printing) = replay_first(ID, stringify!($name), first!($($arg),*), outs);
                        // Only a replay does it, and what it allocates.
                        let _outside = Outside::enter();
                        $after;
                        $replayed as $ret
                    }
                }
            }
        }
    };
}

/// `wrap!` for a function of C whose last argument is variadic, as
/// `open`'s mode and `fcntl`'s argument: the real one is called so. On
/// Apple's arm64 such an argument is on the stack, where a function of
/// Rust does not look: `tondo_rr_<name>` loads it into `$register`, the
/// one after the fixed arguments, and goes on to the wrapper.
macro_rules! wrap_variadic {
    ($register:literal, $name:ident ($($arg:ident: $ty:ty),*; $last:ident: $lty:ty) -> $ret:ty, |$result:ident| $outs:expr) => {
        #[allow(non_snake_case, clippy::missing_safety_doc)]
        pub mod $name {
            use super::*;
            weak!(stringify!($name));
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                pub fn real($($arg: $ty),*, ...) -> $ret;
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            std::arch::global_asm!(concat!(
                ".globl _tondo_rr_", stringify!($name), "\n",
                ".p2align 2\n",
                "_tondo_rr_", stringify!($name), ":\n",
                "ldr ", $register, ", [sp]\n",
                "b _tondo_rr_", stringify!($name), "_fixed\n",
            ));
            #[cfg_attr(
                all(target_os = "macos", target_arch = "aarch64"),
                unsafe(export_name = concat!("tondo_rr_", stringify!($name), "_fixed"))
            )]
            #[cfg_attr(
                not(all(target_os = "macos", target_arch = "aarch64")),
                unsafe(export_name = concat!("tondo_rr_", stringify!($name)))
            )]
            pub unsafe extern "C" fn wrapper($($arg: $ty),*, $last: $lty) -> $ret {
                const ID: u32 = id(stringify!($name));
                let outs = |$result: i64| -> Vec<(*mut u8, usize)> {
                    let _ = $result;
                    $outs.into_iter().collect()
                };
                match here() {
                    Here::Pass => {
                        let mut arguments = [$($arg as i64),*, $last as i64];
                        makes(stringify!($name), &mut arguments);
                        let [$($arg),*, _] = arguments;
                        unsafe { real($($arg as $ty),*, $last) }
                    }
                    Here::Record => {
                        let result = inside(|| unsafe { real($($arg),*, $last) });
                        let _outside = Outside::enter();
                        record(ID, result as i64, &outs(result as i64));
                        result
                    }
                    Here::Replay => replay(ID, stringify!($name), outs) as $ret,
                }
            }
        }
    };
}

/// What a call writes nowhere.
fn none(_: i64) -> [(*mut u8, usize); 0] {
    []
}

/// A replayed write of `room` bytes that the recording says wrote more:
/// the program diverged from its recording, and would cut its buffer past
/// its end at the count the call gives back.
fn wrote(written: i64, room: usize) {
    if written > room as i64 {
        ended(&format!("the program writes {room} bytes where the recording wrote {written}"));
    }
}

/// A replayed read into room for `room` that the recording says gave more:
/// the recording is not the program's, and the count the call gives back
/// would take the program past its buffer.
fn fits(given: i64, room: usize, what: &str) {
    if given > room as i64 {
        ended(&format!("the program has room for {room} {what} where the recording gave {given}"));
    }
}

/// How many bytes the parts of `iov` hold.
fn room(iov: *const libc::iovec, count: c_int) -> usize {
    (0..count.max(0) as usize).map(|index| unsafe { (*iov.add(index)).iov_len }).sum()
}

/// What each number is that the program got or changed: a copy of its output, 1, or of its
/// error, 2, or something else, `NO_OUTPUT`. 1 and 2 are those to begin with, and of any
/// other that is 0 here nothing is known, as of one that the program was started with. A
/// run notes it as its replay does, which may begin from a copy of it (`--last`): with no
/// lock, which that copy could have taken for good, or a handler find taken by its thread.
static OUTPUTS: [AtomicI8; 1 << 16] = [const { AtomicI8::new(0) }; 1 << 16];
const NO_OUTPUT: i8 = -1;

fn known(number: c_int) -> Option<i8> {
    match OUTPUTS.get(number as usize)?.load(Ordering::Relaxed) {
        0 => (1..=2).contains(&number).then_some(number as i8),
        what => Some(what),
    }
}

/// Which it is, 1 or 2, if what the program writes to `number` is its output or its error.
fn output(number: c_int) -> Option<c_int> {
    known(number).filter(|&what| what != NO_OUTPUT).map(c_int::from)
}

/// 1 or 2 in the place of one that nothing is known of is the output still, as where the
/// program puts its terminal there.
fn is_now(number: c_int, what: Option<i8>) {
    if let Some(at) = OUTPUTS.get(number as usize) {
        at.store(what.unwrap_or(0), Ordering::Relaxed);
        if replaying() {
            goes_there_too(number);
        }
    }
}

/// `/dev/null`, and what this replay has as its own output and error, by numbers that the
/// program's do not move: 1 and 2 before it is one.
static OWN: [AtomicI32; 3] = [AtomicI32::new(-1), AtomicI32::new(1), AtomicI32::new(2)];

pub(super) fn own(output: c_int) -> c_int {
    OWN[output as usize].load(Ordering::Relaxed)
}

/// This process is a replay from here on, with its output and error at 1 and 2.
pub(super) fn keeps_its_own() {
    inside(|| unsafe {
        OWN[0].store(libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC), Ordering::Relaxed);
        for number in 1..=2 {
            let kept = libc::fcntl(number, libc::F_DUPFD_CLOEXEC, 3);
            OWN[number as usize].store(if kept == -1 { number } else { kept }, Ordering::Relaxed);
        }
    });
    // Where the run had them, in a copy of it.
    (1..=2).for_each(goes_there_too);
}

/// The C library writes in 1 and 2 by itself, as `printf` does, which no recording has and a
/// replay does again. So they are in the replay what the program made of them, and
/// `/dev/null` where they are no output.
fn goes_there_too(number: c_int) {
    if (1..=2).contains(&number) {
        let to = own(output(number).unwrap_or(0));
        let error = unsafe { *errno() };
        inside(|| unsafe { libc::dup2(to, number) });
        unsafe { *errno() = error };
    }
}

/// What `open` of `path` gives.
fn opened(path: *const c_char, number: i64) {
    if number >= 0 {
        let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
        let numbered = path.strip_prefix(b"/dev/fd/").or(path.strip_prefix(b"/proc/self/fd/"));
        let what = match path {
            b"/dev/stdout" => known(1),
            b"/dev/stderr" => known(2),
            _ if path.starts_with(b"/dev/tty") || path.starts_with(b"/dev/pts/") => None,
            _ => match numbered.and_then(|n| std::str::from_utf8(n).ok()?.parse().ok()) {
                Some(number) => known(number),
                None => Some(NO_OUTPUT),
            },
        };
        is_now(number as c_int, what);
    }
}

/// The calls that give the program a number for something new, besides `open`, and those
/// that give two.
const GIVE_ONE: &[u32] = &[
    id("accept"),
    id("accept4"),
    id("creat"),
    id("dirfd"),
    id("epoll_create1"),
    id("eventfd"),
    id("inotify_init1"),
    id("kqueue"),
    id("memfd_create"),
    id("mkostemp"),
    id("mkostemps"),
    id("mkstemp"),
    id("mkstemps"),
    id("pidfd_getfd"),
    id("pidfd_open"),
    id("socket"),
    id("tmpfile"),
];
const GIVE_TWO: &[u32] = &[id("pipe"), id("pipe2"), id("socketpair")];

/// `first` to `last` were closed: what takes one of them by a call that is not here, as a
/// descriptor that came by a socket, is no output.
fn closed(first: c_uint, last: c_uint) {
    (first..=last.min(OUTPUTS.len() as c_uint - 1)).for_each(|number| is_now(number as c_int, Some(NO_OUTPUT)));
}

/// A number that a call gives was closed until then, whatever closed it, so it is no output
/// any more. A copy of one is (`duplicated`).
fn gave(id: u32, result: i64, outs: &[(*mut u8, usize)]) {
    if result < 0 {
    } else if GIVE_ONE.contains(&id) {
        is_now(result as c_int, Some(NO_OUTPUT));
    } else if GIVE_TWO.contains(&id)
        && let Some(&(two, _)) = outs.first()
    {
        for number in unsafe { two.cast::<[c_int; 2]>().read_unaligned() } {
            is_now(number, Some(NO_OUTPUT));
        }
    }
}

/// What a write to the standard output or error, or to a copy of one, wrote in the run,
/// `parts` of what the program gave it, shows in a replay too: all of it, whatever this
/// output takes at once, and nothing of a write that failed. `errno` stays the
/// recording's.
fn shown(fd: c_int, parts: impl IntoIterator<Item = (*mut u8, usize)>) {
    if !shows() {
        return;
    }
    let Some(fd) = output(fd).map(own) else { return };
    let error = unsafe { *errno() };
    inside(|| {
        for (at, length) in parts {
            let mut written = 0;
            while written < length {
                match unsafe { write::real(fd, at.add(written).cast(), length - written) } {
                    count @ 1.. => written += count as usize,
                    0 => return,
                    _ => match std::io::Error::last_os_error().kind() {
                        std::io::ErrorKind::Interrupted => {}
                        std::io::ErrorKind::WouldBlock => {
                            let mut takes = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
                            unsafe { libc::poll(&mut takes, 1, -1) };
                        }
                        _ => return,
                    },
                }
            }
        }
    });
    unsafe { *errno() = error };
}

wrap!(read(fd: c_int, buf: *mut c_void, count: size_t) -> ssize_t, |r| [filled(buf, r, count)], |r| fits(
    r, count, "bytes"
));
wrap!(
    pread(fd: c_int, buf: *mut c_void, count: size_t, offset: libc::off_t) -> ssize_t,
    |r| [filled(buf, r, count)],
    |r| fits(r, count, "bytes")
);
#[cfg(target_os = "linux")]
wrap!(
    pread64(fd: c_int, buf: *mut c_void, count: size_t, offset: libc::off_t) -> ssize_t,
    |r| [filled(buf, r, count)],
    |r| fits(r, count, "bytes")
);
wrap!(
    readv(fd: c_int, iov: *const libc::iovec, count: c_int) -> ssize_t,
    |r| spread(iov, count, r),
    |r| fits(r, room(iov, count), "bytes")
);
wrap!(
    preadv(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t) -> ssize_t,
    |r| spread(iov, count, r),
    |r| fits(r, room(iov, count), "bytes")
);
wrap!(
    recv(fd: c_int, buf: *mut c_void, length: size_t, flags: c_int) -> ssize_t,
    |r| [filled(buf, r, length)],
    |r| fits(r, length, "bytes")
);
wrap!(
    recvfrom(
        fd: c_int,
        buf: *mut c_void,
        length: size_t,
        flags: c_int,
        from: *mut libc::sockaddr,
        from_length: *mut libc::socklen_t
    ) -> ssize_t,
    |r| std::iter::once(filled(buf, r, length)).chain(address(from, from_length)),
    |r| fits(r, length, "bytes")
);
wrap!(recvmsg(fd: c_int, message: *mut libc::msghdr, flags: c_int) -> ssize_t, |r| {
    let m = unsafe { &mut *message };
    let mut outs = spread(m.msg_iov, m.msg_iovlen as c_int, r);
    outs.push((m.msg_name.cast(), m.msg_namelen as usize));
    outs.push(of(&mut m.msg_namelen));
    outs.push((m.msg_control.cast(), m.msg_controllen as usize));
    outs.push(of(&mut m.msg_controllen));
    outs.push(of(&mut m.msg_flags));
    outs
}, |r| {
    let m = unsafe { &*message };
    fits(r, room(m.msg_iov, m.msg_iovlen as c_int), "bytes")
});
wrap!(write(fd: c_int, buf: *const c_void, count: size_t) -> ssize_t, |r| none(r), |r| {
    wrote(r, count);
    shown(fd, [filled(buf.cast_mut(), r, count)])
});
wrap!(writev(fd: c_int, iov: *const libc::iovec, count: c_int) -> ssize_t, |r| none(r), |r| {
    wrote(r, room(iov, count));
    shown(fd, spread(iov, count, r))
});
wrap!(pwrite(fd: c_int, buf: *const c_void, count: size_t, offset: libc::off_t) -> ssize_t, |r| none(r), |r| wrote(
    r, count
));
#[cfg(target_os = "linux")]
wrap!(pwrite64(fd: c_int, buf: *const c_void, count: size_t, offset: libc::off_t) -> ssize_t, |r| none(r), |r| wrote(
    r, count
));
wrap!(pwritev(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t) -> ssize_t, |r| none(r), |r| wrote(
    r,
    room(iov, count)
));
#[cfg(target_os = "linux")]
wrap!(
    preadv2(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t, flags: c_int) -> ssize_t,
    |r| spread(iov, count, r),
    |r| fits(r, room(iov, count), "bytes")
);
#[cfg(target_os = "linux")]
wrap!(
    pwritev2(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t, flags: c_int) -> ssize_t,
    |r| none(r),
    |r| {
        wrote(r, room(iov, count));
        // At no offset it writes where the descriptor is, as `writev` does.
        if offset == -1 {
            shown(fd, spread(iov, count, r));
        }
    }
);
wrap!(send(fd: c_int, buf: *const c_void, length: size_t, flags: c_int) -> ssize_t, |r| none(r), |r| wrote(r, length));
wrap!(
    sendto(
        fd: c_int,
        buf: *const c_void,
        length: size_t,
        flags: c_int,
        to: *const libc::sockaddr,
        to_length: libc::socklen_t
    ) -> ssize_t,
    |r| none(r),
    |r| wrote(r, length)
);
wrap!(sendmsg(fd: c_int, message: *const libc::msghdr, flags: c_int) -> ssize_t, |r| none(r), |r| {
    let message = unsafe { &*message };
    wrote(r, room(message.msg_iov, message.msg_iovlen as c_int))
});
#[cfg(target_os = "linux")]
wrap!(sendfile(out: c_int, input: c_int, offset: *mut libc::off_t, count: size_t) -> ssize_t, |r| [of(offset)]);
#[cfg(target_os = "linux")]
wrap!(sendfile64(out: c_int, input: c_int, offset: *mut libc::off_t, count: size_t) -> ssize_t, |r| [of(offset)]);
#[cfg(target_os = "linux")]
wrap!(
    splice(
        input: c_int,
        input_offset: *mut libc::loff_t,
        out: c_int,
        out_offset: *mut libc::loff_t,
        length: size_t,
        flags: c_uint
    ) -> ssize_t,
    |r| [of(input_offset), of(out_offset)]
);
wrap!(accept(fd: c_int, from: *mut libc::sockaddr, length: *mut libc::socklen_t) -> c_int, |r| address(from, length));
#[cfg(target_os = "linux")]
wrap!(
    accept4(fd: c_int, from: *mut libc::sockaddr, length: *mut libc::socklen_t, flags: c_int) -> c_int,
    |r| address(from, length)
);
wrap!(connect(fd: c_int, to: *const libc::sockaddr, length: libc::socklen_t) -> c_int, |r| none(r));
wrap!(bind(fd: c_int, to: *const libc::sockaddr, length: libc::socklen_t) -> c_int, |r| none(r));
wrap!(listen(fd: c_int, backlog: c_int) -> c_int, |r| none(r));
wrap!(socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int, |r| none(r));
wrap!(socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut [c_int; 2]) -> c_int, |r| [of(pair)]);
wrap!(getsockname(fd: c_int, at: *mut libc::sockaddr, length: *mut libc::socklen_t) -> c_int, |r| address(at, length));
wrap!(getpeername(fd: c_int, at: *mut libc::sockaddr, length: *mut libc::socklen_t) -> c_int, |r| address(at, length));
wrap!(
    getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, length: *mut libc::socklen_t) -> c_int,
    |r| address(value.cast(), length)
);
wrap!(
    setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: libc::socklen_t) -> c_int,
    |r| none(r)
);
wrap_variadic!("x2", open(path: *const c_char, flags: c_int; mode: c_uint) -> c_int, |r| {
    opened(path, r);
    none(r)
});
#[cfg(target_os = "linux")]
wrap_variadic!("x2", open64(path: *const c_char, flags: c_int; mode: c_uint) -> c_int, |r| {
    opened(path, r);
    none(r)
});
wrap_variadic!("x3", openat(dir: c_int, path: *const c_char, flags: c_int; mode: c_uint) -> c_int, |r| {
    opened(path, r);
    none(r)
});
#[cfg(target_os = "linux")]
wrap_variadic!("x3", openat64(dir: c_int, path: *const c_char, flags: c_int; mode: c_uint) -> c_int, |r| {
    opened(path, r);
    none(r)
});
wrap!(close(fd: c_int) -> c_int, |r| {
    if r == 0 {
        closed(fd as c_uint, fd as c_uint);
    }
    none(r)
});
wrap!(stat(path: *const c_char, out: *mut libc::stat) -> c_int, |r| [of(out)]);
#[cfg(target_os = "linux")]
wrap!(stat64(path: *const c_char, out: *mut libc::stat) -> c_int, |r| [of(out)]);
wrap!(lstat(path: *const c_char, out: *mut libc::stat) -> c_int, |r| [of(out)]);
#[cfg(target_os = "linux")]
wrap!(lstat64(path: *const c_char, out: *mut libc::stat) -> c_int, |r| [of(out)]);
wrap!(fstat(fd: c_int, out: *mut libc::stat) -> c_int, |r| [of(out)]);
#[cfg(target_os = "linux")]
wrap!(fstat64(fd: c_int, out: *mut libc::stat) -> c_int, |r| [of(out)]);
wrap!(fstatat(dir: c_int, path: *const c_char, out: *mut libc::stat, flags: c_int) -> c_int, |r| [of(out)]);
#[cfg(target_os = "linux")]
wrap!(fstatat64(dir: c_int, path: *const c_char, out: *mut libc::stat, flags: c_int) -> c_int, |r| [of(out)]);
// What a file system is, which cap-std asks of `/proc` before it sets
// permissions through it on Linux.
wrap!(fstatfs(fd: c_int, out: *mut libc::statfs) -> c_int, |r| [of(out)]);
#[cfg(target_os = "linux")]
wrap!(fstatfs64(fd: c_int, out: *mut libc::statfs) -> c_int, |r| [of(out)]);
wrap!(statfs(path: *const c_char, out: *mut libc::statfs) -> c_int, |r| [of(out)]);
wrap!(statvfs(path: *const c_char, out: *mut libc::statvfs) -> c_int, |r| [of(out)]);
wrap!(fstatvfs(fd: c_int, out: *mut libc::statvfs) -> c_int, |r| [of(out)]);
wrap!(access(path: *const c_char, mode: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(eaccess(path: *const c_char, mode: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(euidaccess(path: *const c_char, mode: c_int) -> c_int, |r| none(r));
// Whether `.` may be searched, which cap-std asks of a directory as it
// resolves a `..` itself.
wrap!(faccessat(dir: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int, |r| none(r));
wrap!(chdir(path: *const c_char) -> c_int, |r| none(r));
wrap!(fchdir(dir: c_int) -> c_int, |r| none(r));
wrap!(chmod(path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(fchmod(fd: c_int, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(chown(path: *const c_char, user: libc::uid_t, group: libc::gid_t) -> c_int, |r| none(r));
wrap!(mkdir(path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(mkdirat(dir: c_int, path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(rmdir(path: *const c_char) -> c_int, |r| none(r));
wrap!(unlink(path: *const c_char) -> c_int, |r| none(r));
wrap!(unlinkat(dir: c_int, path: *const c_char, flags: c_int) -> c_int, |r| none(r));
wrap!(rename(from: *const c_char, to: *const c_char) -> c_int, |r| none(r));
wrap!(
    renameat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char) -> c_int,
    |r| none(r)
);
wrap!(symlink(target: *const c_char, path: *const c_char) -> c_int, |r| none(r));
wrap!(symlinkat(target: *const c_char, dir: c_int, path: *const c_char) -> c_int, |r| none(r));
wrap!(
    linkat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_int) -> c_int,
    |r| none(r)
);
wrap!(
    readlink(path: *const c_char, buf: *mut c_char, size: size_t) -> ssize_t,
    |r| [filled(buf.cast(), r, size)],
    |r| fits(r, size, "bytes")
);
wrap!(
    readlinkat(dir: c_int, path: *const c_char, buf: *mut c_char, size: size_t) -> ssize_t,
    |r| [filled(buf.cast(), r, size)],
    |r| fits(r, size, "bytes")
);
wrap!(ftruncate(fd: c_int, length: libc::off_t) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(ftruncate64(fd: c_int, length: libc::off_t) -> c_int, |r| none(r));
wrap!(truncate(path: *const c_char, length: libc::off_t) -> c_int, |r| none(r));
wrap!(creat(path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(link(from: *const c_char, to: *const c_char) -> c_int, |r| none(r));
wrap!(remove(path: *const c_char) -> c_int, |r| none(r));
wrap!(mknod(path: *const c_char, mode: libc::mode_t, device: libc::dev_t) -> c_int, |r| none(r));
wrap!(mknodat(dir: c_int, path: *const c_char, mode: libc::mode_t, device: libc::dev_t) -> c_int, |r| none(r));
wrap!(mkfifoat(dir: c_int, path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(fchmodat(dir: c_int, path: *const c_char, mode: libc::mode_t, flags: c_int) -> c_int, |r| none(r));
wrap!(
    fchownat(dir: c_int, path: *const c_char, user: libc::uid_t, group: libc::gid_t, flags: c_int) -> c_int,
    |r| none(r)
);
wrap!(lockf(fd: c_int, command: c_int, length: libc::off_t) -> c_int, |r| none(r));
// Each writes the name it made over the pattern it was given.
wrap!(mkstemp(pattern: *mut c_char) -> c_int, |r| [text(pattern)]);
wrap!(mkostemp(pattern: *mut c_char, flags: c_int) -> c_int, |r| [text(pattern)]);
wrap!(mkstemps(pattern: *mut c_char, suffix: c_int) -> c_int, |r| [text(pattern)]);
wrap!(mkostemps(pattern: *mut c_char, suffix: c_int, flags: c_int) -> c_int, |r| [text(pattern)]);

/// The names that a file system keeps with a file: what is read of them, and what is
/// changed.
#[cfg(target_os = "linux")]
mod attributes {
    use super::*;
    wrap!(getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, room: size_t) -> ssize_t,
        |r| [filled(value, r, room)]);
    wrap!(lgetxattr(path: *const c_char, name: *const c_char, value: *mut c_void, room: size_t) -> ssize_t,
        |r| [filled(value, r, room)]);
    wrap!(fgetxattr(fd: c_int, name: *const c_char, value: *mut c_void, room: size_t) -> ssize_t,
        |r| [filled(value, r, room)]);
    wrap!(listxattr(path: *const c_char, names: *mut c_char, room: size_t) -> ssize_t,
        |r| [filled(names.cast(), r, room)]);
    wrap!(llistxattr(path: *const c_char, names: *mut c_char, room: size_t) -> ssize_t,
        |r| [filled(names.cast(), r, room)]);
    wrap!(flistxattr(fd: c_int, names: *mut c_char, room: size_t) -> ssize_t, |r| [filled(names.cast(), r, room)]);
    wrap!(setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: size_t, flags: c_int)
        -> c_int, |r| none(r));
    wrap!(lsetxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: size_t, flags: c_int)
        -> c_int, |r| none(r));
    wrap!(fsetxattr(fd: c_int, name: *const c_char, value: *const c_void, size: size_t, flags: c_int) -> c_int,
        |r| none(r));
    wrap!(removexattr(path: *const c_char, name: *const c_char) -> c_int, |r| none(r));
    wrap!(lremovexattr(path: *const c_char, name: *const c_char) -> c_int, |r| none(r));
    wrap!(fremovexattr(fd: c_int, name: *const c_char) -> c_int, |r| none(r));
}

/// The same of macOS, which says where in the value too, and how to follow a link.
#[cfg(target_os = "macos")]
mod attributes {
    use super::*;
    wrap!(
        getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            room: size_t,
            from: u32,
            options: c_int
        ) -> ssize_t,
        |r| [filled(value, r, room)]
    );
    wrap!(
        fgetxattr(
            fd: c_int,
            name: *const c_char,
            value: *mut c_void,
            room: size_t,
            from: u32,
            options: c_int
        ) -> ssize_t,
        |r| [filled(value, r, room)]
    );
    wrap!(listxattr(path: *const c_char, names: *mut c_char, room: size_t, options: c_int) -> ssize_t,
        |r| [filled(names.cast(), r, room)]);
    wrap!(flistxattr(fd: c_int, names: *mut c_char, room: size_t, options: c_int) -> ssize_t,
        |r| [filled(names.cast(), r, room)]);
    wrap!(
        setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: size_t,
            from: u32,
            options: c_int
        ) -> c_int,
        |r| none(r)
    );
    wrap!(
        fsetxattr(
            fd: c_int,
            name: *const c_char,
            value: *const c_void,
            size: size_t,
            from: u32,
            options: c_int
        ) -> c_int,
        |r| none(r)
    );
    wrap!(removexattr(path: *const c_char, name: *const c_char, options: c_int) -> c_int, |r| none(r));
    wrap!(fremovexattr(fd: c_int, name: *const c_char, options: c_int) -> c_int, |r| none(r));
}

/// A text of C's, with its end.
fn text(at: *mut c_char) -> (*mut u8, usize) {
    (at.cast(), if at.is_null() { 0 } else { (unsafe { libc::strlen(at) }) + 1 })
}

weak!("mkdtemp");

/// As `mkstemp`, but it gives the pattern back.
#[unsafe(export_name = "tondo_rr_mkdtemp")]
pub unsafe extern "C" fn mkdtemp_wrapper(pattern: *mut c_char) -> *mut c_char {
    unsafe extern "C" {
        #[link_name = "tondo_real_mkdtemp"]
        fn real(pattern: *mut c_char) -> *mut c_char;
    }
    const ID: u32 = id("mkdtemp");
    match here() {
        Here::Pass => {
            makes("mkdtemp", &mut []);
            unsafe { real(pattern) }
        }
        Here::Record => {
            let made = inside(|| unsafe { real(pattern) });
            record(ID, !made.is_null() as i64, &[text(pattern)]);
            made
        }
        Here::Replay => match replay(ID, "mkdtemp", |_| vec![text(pattern)]) {
            0 => std::ptr::null_mut(),
            _ => pattern,
        },
    }
}

#[cfg(target_os = "linux")]
wrap!(
    renameat2(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> c_int,
    |r| none(r)
);
#[cfg(target_os = "linux")]
wrap!(fallocate(fd: c_int, mode: c_int, offset: libc::off_t, length: libc::off_t) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(posix_fallocate(fd: c_int, offset: libc::off_t, length: libc::off_t) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(syncfs(fd: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(sync_file_range(fd: c_int, offset: libc::off_t, length: libc::off_t, flags: c_uint) -> c_int, |r| none(r));
wrap!(fsync(fd: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(fdatasync(fd: c_int) -> c_int, |r| none(r));
wrap!(lseek(fd: c_int, offset: libc::off_t, whence: c_int) -> libc::off_t, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(lseek64(fd: c_int, offset: libc::off_t, whence: c_int) -> libc::off_t, |r| none(r));
wrap!(
    utimensat(dir: c_int, path: *const c_char, times: *const libc::timespec, flags: c_int) -> c_int,
    |r| none(r)
);
wrap!(futimens(fd: c_int, times: *const libc::timespec) -> c_int, |r| none(r));
wrap!(utimes(path: *const c_char, times: *const libc::timeval) -> c_int, |r| none(r));
wrap!(lutimes(path: *const c_char, times: *const libc::timeval) -> c_int, |r| none(r));
wrap!(futimes(fd: c_int, times: *const libc::timeval) -> c_int, |r| none(r));
wrap!(utime(path: *const c_char, times: *const libc::utimbuf) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(futimesat(dir: c_int, path: *const c_char, times: *const libc::timeval) -> c_int, |r| none(r));
wrap!(dup(fd: c_int) -> c_int, |r| {
    duplicated(fd, r);
    none(r)
});
wrap!(dup2(from: c_int, to: c_int) -> c_int, |r| {
    duplicated(from, r);
    none(r)
});
#[cfg(target_os = "linux")]
wrap!(dup3(from: c_int, to: c_int, flags: c_int) -> c_int, |r| {
    duplicated(from, r);
    none(r)
});
#[cfg(target_os = "linux")]
wrap!(close_range(first: c_uint, last: c_uint, flags: c_int) -> c_int, |r| {
    if r == 0 && flags & libc::CLOSE_RANGE_CLOEXEC as c_int == 0 {
        closed(first, last);
    }
    none(r)
});
/// What a question about a lock of a file writes: the lock that is in its way, or
/// that none is, which SQLite asks before it opens the index of a WAL.
fn held_lock(command: c_int, argument: usize, result: i64) -> Option<(*mut u8, usize)> {
    let asks = matches!(command, libc::F_GETLK | libc::F_OFD_GETLK);
    (asks && result == 0).then(|| of(argument as *mut libc::flock))
}

wrap_variadic!("x2", fcntl(fd: c_int, command: c_int; argument: usize) -> c_int, |r| {
    if matches!(command, libc::F_DUPFD | libc::F_DUPFD_CLOEXEC) {
        duplicated(fd, r);
    }
    held_lock(command, argument, r)
});
#[cfg(target_os = "linux")]
wrap_variadic!("x2", fcntl64(fd: c_int, command: c_int; argument: usize) -> c_int, |r| {
    if matches!(command, libc::F_DUPFD | libc::F_DUPFD_CLOEXEC) {
        duplicated(fd, r);
    }
    held_lock(command, argument, r)
});
/// How many bytes of a file a recording keeps of a map of it. A read says what
/// the program took; a map does not say what of it will be read, and one of a
/// large file would fill the disk.
const MAP_KEPT: usize = 256 << 20;

/// What an entry of `mmap` has before the bytes: which of these it is, how many
/// bytes of the file the map shows, and how long the file was.
type Mapped = [u64; 3];
const KEPT: u64 = 0;
/// A device, or memory that processes share: other than a file, what it holds
/// is not what it held when it was mapped.
const NO_FILE: u64 = 1;
const TOO_LARGE: u64 = 2;
const UNREAD: u64 = 3;

/// The bytes that a map of `length` bytes of `fd` from `offset` on shows, up to
/// the end of the file. Read from the descriptor: the map may not be readable,
/// and faults past that end.
fn mapped(fd: c_int, offset: libc::off_t, length: size_t) -> (Mapped, Vec<u8>) {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let file = unsafe { libc::fstat(fd, &mut stat) } == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFREG;
    // Linux gives the memory that processes share as files of its own.
    #[cfg(target_os = "linux")]
    let file = file
        && !std::fs::read_link(format!("/proc/self/fd/{fd}"))
            .is_ok_and(|name| name.starts_with("/dev/shm") || name.to_string_lossy().starts_with("/memfd:"));
    if !file {
        return ([NO_FILE, 0, 0], Vec::new());
    }
    let size = stat.st_size.max(0) as u64;
    let shown = size.saturating_sub(offset as u64).min(whole_pages(length) as u64) as usize;
    if shown > MAP_KEPT {
        return ([TOO_LARGE, shown as u64, size], Vec::new());
    }
    let mut bytes = vec![0; shown];
    let mut read = 0;
    while read < shown {
        let at = offset + read as libc::off_t;
        match unsafe { libc::pread(fd, bytes[read..].as_mut_ptr().cast(), shown - read, at) } {
            count @ 1.. => read += count as usize,
            // Cut short meanwhile.
            0 => break,
            _ if unsafe { *errno() } == libc::EINTR => {}
            _ => return ([UNREAD, shown as u64, size], Vec::new()),
        }
    }
    bytes.truncate(read);
    ([KEPT, shown as u64, size], bytes)
}

/// `length` up to the end of its last page, which a map shows whole.
fn whole_pages(length: size_t) -> size_t {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as size_t;
    length.checked_next_multiple_of(page).unwrap_or(length)
}

/// The flags of a map that goes where the program says and nowhere else.
#[cfg(target_os = "linux")]
const PLACED: c_int = libc::MAP_FIXED | libc::MAP_FIXED_NOREPLACE;
#[cfg(target_os = "macos")]
const PLACED: c_int = libc::MAP_FIXED;

/// Where a replay has a map of `length` bytes: memory of its own, at `place` if
/// nothing else is there, or whatever is there with `PLACED`. Private whatever
/// the run's was, as nothing else runs in a replay, and its checkpoints are
/// copies of the process that keep the memory they were made with.
fn map_again(place: *mut c_void, length: size_t, flags: c_int) -> *mut c_void {
    let flags = flags & PLACED | libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
    unsafe { libc::mmap(place, length, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) }
}

/// The memory of a replay that stands for a map of a file, or for one that
/// processes share: from where to where, and whether the run's was shared. Only a
/// call of the program locks it, with the baton and `Outside`: a map that is made
/// meanwhile, to allocate or in a handler, is the runtime's and passes, and nobody
/// else holds it as the process is copied.
#[cfg(target_os = "linux")]
static STANDS: std::sync::Mutex<Vec<(usize, usize, bool)>> = std::sync::Mutex::new(Vec::new());

/// The `length` bytes at `at` stand for a map, shared or not, or for none: what
/// they stood for before is gone.
#[cfg(target_os = "linux")]
fn stands(at: *mut c_void, length: size_t, shared: Option<bool>) {
    let _outside = Outside::enter();
    let (from, to) = (at as usize, at as usize + whole_pages(length));
    let mut all = STANDS.lock().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() && shared.is_none() {
        return;
    }
    let parts =
        |(start, end, shared): (usize, usize, bool)| [(start, end.min(from), shared), (start.max(to), end, shared)];
    let left = all.drain(..).flat_map(parts).filter(|&(start, end, _)| start < end).collect();
    *all = left;
    all.extend(shared.map(|shared| (from, to, shared)));
}
/// macOS drops nothing that the program sees go.
#[cfg(target_os = "macos")]
fn stands(_at: *mut c_void, _length: size_t, _shared: Option<bool>) {}

/// What a replay answers to a `madvise` that lets go of pages where it has memory
/// for a map, which has no file to read them from again: nothing if none is
/// there. A shared map has what the file has, and keeps it. A private one would
/// lose what the program wrote and have the file's again, and a file may be cut.
#[cfg(target_os = "linux")]
fn lets_go(place: *mut c_void, length: size_t, advice: c_int) -> Option<c_int> {
    const DONTNEED_LOCKED: c_int = 24;
    let drops = matches!(advice, libc::MADV_DONTNEED | DONTNEED_LOCKED);
    if !drops && !matches!(advice, libc::MADV_FREE | libc::MADV_REMOVE) {
        return None;
    }
    let (from, to, over): (_, _, Vec<_>) = {
        let _outside = Outside::enter();
        let (from, to) = (place as usize, place as usize + whole_pages(length));
        let all = STANDS.lock().unwrap_or_else(|e| e.into_inner());
        (from, to, all.iter().copied().filter(|&(start, end, _)| start < to && from < end).collect())
    };
    match over[..] {
        [] => None,
        // Only of memory that is the process's own.
        _ if advice == libc::MADV_FREE => {
            unsafe { *errno() = libc::EINVAL };
            Some(-1)
        }
        [(start, end, true)] if drops && start <= from && to <= end => Some(0),
        _ => ended("the program lets go with `madvise` of pages that it mapped, which a recording has only once"),
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::missing_safety_doc)]
pub mod madvise {
    use super::*;
    weak!("madvise");
    unsafe extern "C" {
        #[link_name = "tondo_real_madvise"]
        fn real(place: *mut c_void, length: size_t, advice: c_int) -> c_int;
    }
    #[unsafe(export_name = "tondo_rr_madvise")]
    pub unsafe extern "C" fn wrapper(place: *mut c_void, length: size_t, advice: c_int) -> c_int {
        let answer = if here() == Here::Replay { lets_go(place, length, advice) } else { None };
        answer.unwrap_or_else(|| unsafe { real(place, length, advice) })
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::missing_safety_doc)]
pub mod munmap {
    use super::*;
    weak!("munmap");
    unsafe extern "C" {
        #[link_name = "tondo_real_munmap"]
        fn real(place: *mut c_void, length: size_t) -> c_int;
    }
    #[unsafe(export_name = "tondo_rr_munmap")]
    pub unsafe extern "C" fn wrapper(place: *mut c_void, length: size_t) -> c_int {
        let result = unsafe { real(place, length) };
        if result == 0 && here() == Here::Replay {
            stands(place, length, None);
        }
        result
    }
}

/// `mmap` of a file, whose bytes a recording keeps as they were when it was
/// mapped. One of memory alone is the process's own, and passes.
#[allow(clippy::too_many_arguments)]
fn map(
    name: &str,
    place: *mut c_void,
    length: size_t,
    protection: c_int,
    flags: c_int,
    fd: c_int,
    offset: libc::off_t,
    real: impl FnOnce() -> *mut c_void,
) -> *mut c_void {
    let (file, shared) = (flags & libc::MAP_ANON == 0, flags & libc::MAP_SHARED != 0);
    let (here, id) = (here(), id(name));
    match here {
        Here::Record if file && fd >= 0 => {
            let at = inside(real);
            let _outside = Outside::enter();
            if at == libc::MAP_FAILED {
                record(id, -1, &[]);
                return at;
            }
            MAPPED.store(true, Ordering::Relaxed);
            let error = unsafe { *errno() };
            let (mut what, mut bytes) = mapped(fd, offset, length);
            unsafe { *errno() = error };
            record(id, at as i64, &[of(&mut what), (bytes.as_mut_ptr(), bytes.len())]);
            at
        }
        Here::Replay if file && fd >= 0 => {
            let (mut what, mut at): (Mapped, _) = ([0; 3], libc::MAP_FAILED);
            let result = replay(id, name, |result| {
                if result == -1 {
                    return Vec::new();
                }
                // What the program put there before is its own, and is
                // elsewhere than in the run.
                let place = if flags & PLACED != 0 { place } else { result as *mut c_void };
                at = map_again(place, length, flags);
                let to = if at == libc::MAP_FAILED { std::ptr::null_mut() } else { at.cast() };
                vec![of(&mut what), (to, whole_pages(length))]
            });
            if result == -1 {
                return libc::MAP_FAILED;
            }
            let [kind, shown, size] = what;
            match kind {
                KEPT => {}
                NO_FILE => ended("the program maps a device or shared memory, whose bytes a recording does not keep"),
                TOO_LARGE => ended(&format!(
                    "the program maps {shown} bytes of a file of {size}, and a recording keeps the bytes of a map \
                     of up to {MAP_KEPT}"
                )),
                _ => ended(&format!("the recorded run could not read the file of {size} bytes that it mapped")),
            }
            let error = unsafe { *errno() };
            if at == libc::MAP_FAILED || unsafe { libc::mprotect(at, length, protection) } != 0 {
                let why = std::io::Error::last_os_error();
                ended(&format!("no memory for the {length} bytes of a file that the program maps: {why}"));
            }
            stands(at, length, Some(shared));
            unsafe { *errno() = error };
            at
        }
        // Memory that processes share, which the debugger's copies would too. As the
        // program asks for it but for that: what the system refuses, it refused.
        Here::Replay if !file && shared => {
            let flags = flags & !(libc::MAP_SHARED | libc::MAP_PRIVATE) | libc::MAP_PRIVATE;
            let at = unsafe { libc::mmap(place, length, protection, flags, fd, offset) };
            if at != libc::MAP_FAILED {
                stands(at, length, Some(true));
            }
            at
        }
        _ => {
            let at = real();
            if at == libc::MAP_FAILED {
                return at;
            }
            if here == Here::Replay {
                stands(at, length, None);
            } else if (file || shared) && (here == Here::Record || MODE.load(Ordering::Relaxed) == OFF) {
                // A copy of the program would share it, and what C mapped before
                // `main` as well.
                MAPPED.store(true, Ordering::Relaxed);
            }
            at
        }
    }
}

macro_rules! wrap_map {
    ($name:ident) => {
        #[allow(clippy::missing_safety_doc)]
        pub mod $name {
            use super::*;
            weak!(stringify!($name));
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                fn real(
                    place: *mut c_void,
                    length: size_t,
                    protection: c_int,
                    flags: c_int,
                    fd: c_int,
                    offset: libc::off_t,
                ) -> *mut c_void;
            }
            #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
            pub unsafe extern "C" fn wrapper(
                place: *mut c_void,
                length: size_t,
                protection: c_int,
                flags: c_int,
                fd: c_int,
                offset: libc::off_t,
            ) -> *mut c_void {
                let flags = if here() == Here::Pass { unshared(flags, fd) } else { flags };
                map(stringify!($name), place, length, protection, flags, fd, offset, || unsafe {
                    real(place, length, protection, flags, fd, offset)
                })
            }
        }
    };
}
wrap_map!(mmap);
#[cfg(target_os = "linux")]
wrap_map!(mmap64);
wrap_variadic!("x2", ioctl(fd: c_int, request: c_ulong; argument: *mut c_void) -> c_int, |r| [(
    argument.cast::<u8>(),
    // What the requests the runtime makes write: a count, a terminal's
    // size or settings.
    match request {
        r if r == libc::FIONREAD as c_ulong => std::mem::size_of::<c_int>(),
        r if r == libc::TIOCGWINSZ as c_ulong => std::mem::size_of::<libc::winsize>(),
        #[cfg(target_os = "linux")]
        r if r == libc::TCGETS as c_ulong => std::mem::size_of::<libc::termios>(),
        #[cfg(target_os = "macos")]
        r if r == libc::TIOCGETA as c_ulong => std::mem::size_of::<libc::termios>(),
        _ => 0,
    }
)]);
wrap!(tcgetattr(fd: c_int, out: *mut libc::termios) -> c_int, |r| [of(out)]);
wrap!(tcsetattr(fd: c_int, when: c_int, settings: *const libc::termios) -> c_int, |r| none(r));
wrap!(tcdrain(fd: c_int) -> c_int, |r| none(r));
wrap!(tcflow(fd: c_int, action: c_int) -> c_int, |r| none(r));
wrap!(tcflush(fd: c_int, queue: c_int) -> c_int, |r| none(r));
wrap!(tcsendbreak(fd: c_int, length: c_int) -> c_int, |r| none(r));
wrap!(tcgetpgrp(fd: c_int) -> libc::pid_t, |r| none(r));
wrap!(tcsetpgrp(fd: c_int, group: libc::pid_t) -> c_int, |r| none(r));
wrap!(pipe(fds: *mut [c_int; 2]) -> c_int, |r| [of(fds)]);
#[cfg(target_os = "linux")]
wrap!(pipe2(fds: *mut [c_int; 2], flags: c_int) -> c_int, |r| [of(fds)]);
#[cfg(target_os = "linux")]
wrap!(eventfd(initial: c_uint, flags: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(memfd_create(name: *const c_char, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(epoll_create1(flags: c_int) -> c_int, |r| {
    if r >= 0 {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        registry.get_or_insert_with(Registry::default).instances.insert(r as c_int, r as c_int);
    }
    none(r)
});
#[cfg(target_os = "linux")]
wrap!(epoll_ctl(epoll: c_int, op: c_int, fd: c_int, event: *mut libc::epoll_event) -> c_int, |r| {
    if r == 0 {
        registered(epoll, op, fd, event);
    }
    none(r)
});
wrap!(poll(fds: *mut libc::pollfd, count: libc::nfds_t, timeout: c_int) -> c_int, |r| [(
    fds.cast::<u8>(),
    count as usize * std::mem::size_of::<libc::pollfd>()
)]);
/// The words of a set of descriptors that a call with `count` of them writes: a
/// program may give no more of the set.
fn watched(set: *mut libc::fd_set, count: c_int) -> (*mut u8, usize) {
    #[cfg(target_os = "linux")]
    type Word = c_long;
    #[cfg(target_os = "macos")]
    type Word = i32;
    (set.cast(), (count.max(0) as usize).div_ceil(Word::BITS as usize) * std::mem::size_of::<Word>())
}

/// The calls that wait for descriptors, or for none.
macro_rules! waits_on {
    ($($name:ident($($arg:ident: $ty:ty),*), $asks:expr, $mask:expr, $outs:expr;)*) => {$(
        #[allow(clippy::missing_safety_doc)]
        pub mod $name {
            use super::*;
            weak!(stringify!($name));
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                fn real($($arg: $ty),*) -> c_int;
            }
            #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
            pub unsafe extern "C" fn wrapper($($arg: $ty),*) -> c_int {
                let real = || unsafe { real($($arg),*) };
                waited_on(id(stringify!($name)), stringify!($name), $asks, $mask, || $outs.into_iter().collect(), real)
            }
        }
    )*};
}

/// A wait of `name` on descriptors, if it `asks` of any. One of C's for time or a signal
/// alone is made again in a replay: it ends as C's own threads and handlers have it, which
/// the recording does not know. Nor is it within the recorder's own call: a handler of C's
/// that runs meanwhile is the program's.
fn waited_on(
    id: u32,
    name: &str,
    asks: bool,
    mask: *const libc::sigset_t,
    outs: impl FnOnce() -> Vec<(*mut u8, usize)>,
    real: impl FnOnce() -> c_int,
) -> c_int {
    match here() {
        Here::Pass => {
            makes(name, &mut []);
            real()
        }
        _ if !asks && !holds() => {
            waits_again(name);
            real()
        }
        Here::Record => {
            let result = outside(real);
            record(id, result as i64, &outs());
            result
        }
        Here::Replay => {
            let result = replay(id, name, |_| outs()) as c_int;
            if result == -1 && unsafe { *errno() } == libc::EINTR {
                interrupted(name, mask);
            }
            result
        }
    }
}

/// A wait of C's that the replay makes again begins. In a loop until a signal that nothing
/// sends here, as that of a child's end, none is the last: the replay says so once, after
/// `STUCK` of them with nothing of the recording used, and goes on, as a loop of so many
/// turns, or until a thread is done, looks the same. What C computes between two, or a
/// debugger that holds it there, counts for a second at most.
fn waits_again(name: &str) {
    use std::time::{Duration, Instant};
    static WAITED: Mutex<Option<((usize, u64), Instant, Duration)>> = Mutex::new(None);
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if here() != Here::Replay || holds() || SAID.load(Ordering::Relaxed) {
        return;
    }
    let error = unsafe { *errno() };
    {
        let _outside = Outside::enter();
        let place = (log().at, TICKS.load(Ordering::Relaxed));
        let mut waited = WAITED.lock().unwrap_or_else(|e| e.into_inner());
        let so_far = match *waited {
            Some((at, last, so_far)) if at == place => so_far + last.elapsed().min(Duration::from_secs(1)),
            _ => Duration::ZERO,
        };
        *waited = Some((place, Instant::now(), so_far));
        // The profiler's own is for `SIGPROF`.
        let handles = || (1..32).any(|signal| signal != libc::SIGPROF && crate::signals::by_c(signal));
        if so_far >= STUCK && handles() && !SAID.swap(true, Ordering::Relaxed) {
            let said = format!(
                "tondo: the replay has waited over {} s in `{name}` with nothing of the recording used: a signal \
                 that came to the run from outside, as `SIGCHLD` as a child ends, does not come in a replay\n",
                STUCK.as_secs()
            );
            unsafe { libc::write(own(2), said.as_ptr().cast(), said.len()) };
        }
    }
    unsafe { *errno() = error };
}

/// `waiting_inside`, for a wait in which a handler of C's may run and call what a
/// recording has.
fn outside(real: impl FnOnce() -> c_int) -> c_int {
    let had = holds();
    waits();
    let result = real();
    if had {
        let error = unsafe { *errno() };
        waited();
        unsafe { *errno() = error };
    }
    result
}

/// A signal ended this wait in the run. One that the thread holds back and `mask` lets in
/// is here too, and its handler runs now. Of another nothing says which it was: the replay
/// ends, if C has a handler that it may have run.
fn interrupted(name: &str, mask: *const libc::sigset_t) {
    #[cfg(target_os = "linux")]
    let came = || {
        unsafe extern "C" {
            #[link_name = "tondo_real_syscall"]
            fn real(number: c_long, ...) -> c_long;
        }
        let mut none = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe {
            real(libc::SYS_ppoll, std::ptr::null::<libc::pollfd>(), 0usize, &raw mut none, mask, OF_SIGNALS) == -1
        }
    };
    #[cfg(target_os = "macos")]
    let came = || {
        unsafe extern "C" {
            #[link_name = "tondo_real_pselect"]
            fn real(
                count: c_int,
                reads: *mut libc::fd_set,
                writes: *mut libc::fd_set,
                faults: *mut libc::fd_set,
                timeout: *const libc::timespec,
                mask: *const libc::sigset_t,
            ) -> c_int;
        }
        let no = std::ptr::null_mut();
        let mut there = unsafe { std::mem::zeroed() };
        unsafe { libc::sigpending(&mut there) };
        let let_in = |signal| unsafe { libc::sigismember(&there, signal) == 1 && libc::sigismember(mask, signal) == 0 };
        // The system looks for no signal in a wait whose time is over as it begins. One
        // that is there ends this at once; one that comes later is not the run's.
        let most = libc::timespec { tv_sec: 1, tv_nsec: 0 };
        (1..32).any(let_in) && unsafe { real(0, no, no, no, &most, mask) == -1 }
    };
    if inside(|| (1..32).any(crate::signals::by_c)) && (mask.is_null() || !came()) {
        ended(&format!("a signal ended a wait of the program's by `{name}`, and a recording does not have which"));
    }
    unsafe { *errno() = libc::EINTR };
}

/// The bytes of a set of signals that Linux takes.
#[cfg(target_os = "linux")]
const OF_SIGNALS: usize = 8;

#[cfg(target_os = "linux")]
waits_on! {
    ppoll(fds: *mut libc::pollfd, count: libc::nfds_t, timeout: *const libc::timespec, mask: *const libc::sigset_t),
        count > 0, mask, [(fds.cast::<u8>(), count as usize * std::mem::size_of::<libc::pollfd>())];
}
waits_on! {
    select(
        count: c_int,
        reads: *mut libc::fd_set,
        writes: *mut libc::fd_set,
        faults: *mut libc::fd_set,
        timeout: *mut libc::timeval
    ),
        // Linux leaves in the timeout what was left of it.
        count > 0, std::ptr::null(),
        [watched(reads, count), watched(writes, count), watched(faults, count), of(timeout)];
    pselect(
        count: c_int,
        reads: *mut libc::fd_set,
        writes: *mut libc::fd_set,
        faults: *mut libc::fd_set,
        timeout: *const libc::timespec,
        mask: *const libc::sigset_t
    ),
        count > 0, mask, [watched(reads, count), watched(writes, count), watched(faults, count)];
}
#[cfg(target_os = "linux")]
wrap!(inotify_init1(flags: c_int) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(inotify_rm_watch(fd: c_int, watch: c_int) -> c_int, |r| none(r));
wrap!(clock_gettime(clock: libc::clockid_t, out: *mut libc::timespec) -> c_int, |r| [of(out)]);
wrap!(gettimeofday(out: *mut libc::timeval, zone: *mut c_void) -> c_int, |r| [of(out)]);
wrap!(time(out: *mut libc::time_t) -> libc::time_t, |r| [of(out)]);
wrap!(nanosleep(wanted: *const libc::timespec, left: *mut libc::timespec) -> c_int, |r| [of(left)]);
#[cfg(target_os = "linux")]
wrap!(
    clock_nanosleep(clock: libc::clockid_t, flags: c_int, wanted: *const libc::timespec, left: *mut libc::timespec) -> c_int,
    |r| [of(left)]
);
#[cfg(target_os = "linux")]
wrap!(
    getrandom(buf: *mut c_void, length: size_t, flags: c_uint) -> ssize_t,
    |r| [filled(buf, r, length)],
    |r| fits(r, length, "bytes")
);
wrap!(clock_getres(clock: libc::clockid_t, out: *mut libc::timespec) -> c_int, |r| [of(out)]);
wrap!(timespec_get(out: *mut libc::timespec, base: c_int) -> c_int, |r| [of(out)]);
wrap!(times(out: *mut libc::tms) -> libc::clock_t, |r| [of(out)]);
wrap!(clock() -> libc::clock_t, |r| none(r));
wrap!(arc4random() -> u32, |r| none(r));
wrap!(arc4random_uniform(bound: u32) -> u32, |r| none(r));
wrap!(getentropy(buf: *mut c_void, length: size_t) -> c_int, |r| [(buf.cast::<u8>(), length)]);

weak!("arc4random_buf");

/// Random bytes, with no result.
#[unsafe(export_name = "tondo_rr_arc4random_buf")]
pub unsafe extern "C" fn arc4random_buf_wrapper(buf: *mut c_void, length: size_t) {
    unsafe extern "C" {
        #[link_name = "tondo_real_arc4random_buf"]
        fn real(buf: *mut c_void, length: size_t);
    }
    const ID: u32 = id("arc4random_buf");
    match here() {
        Here::Pass => unsafe { real(buf, length) },
        Here::Record => {
            inside(|| unsafe { real(buf, length) });
            record(ID, length as i64, &[(buf.cast(), length)]);
        }
        Here::Replay => {
            let given = replay(ID, "arc4random_buf", |given| vec![filled(buf, given, length)]);
            fits(given, length, "bytes");
        }
    }
}

wrap!(uname(out: *mut libc::utsname) -> c_int, |r| [of(out)]);
wrap!(gethostname(name: *mut c_char, length: size_t) -> c_int, |r| [(name.cast::<u8>(), length)]);
wrap!(sysconf(name: c_int) -> c_long, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(sched_getaffinity(pid: libc::pid_t, size: size_t, mask: *mut libc::cpu_set_t) -> c_int, |r| [(
    mask.cast::<u8>(),
    size
)]);
weak!(
    "getpid",
    "fork",
    "execv",
    "execve",
    "execvp",
    "fexecve",
    "execvpe",
    "execveat",
    "clone",
    "syscall",
    "getcwd",
    "realpath",
    "opendir",
    "fdopendir",
    "readdir",
    "readdir64",
    "getaddrinfo",
    "freeaddrinfo",
    "pthread_create"
);

/// The process's ID in the run, once a replay gave it to the program.
static ITS_PID: AtomicI32 = AtomicI32::new(0);

/// The process's ID; the first call says the linker gave the program
/// these wrappers.
#[unsafe(export_name = "tondo_rr_getpid")]
pub unsafe extern "C" fn getpid_wrapper() -> libc::pid_t {
    unsafe extern "C" {
        #[link_name = "tondo_real_getpid"]
        fn real() -> libc::pid_t;
    }
    WRAPPED.store(true, Ordering::Relaxed);
    match here() {
        Here::Pass => unsafe { real() },
        Here::Record => {
            let pid = inside(|| unsafe { real() });
            record(id("getpid"), pid as i64, &[]);
            pid
        }
        Here::Replay => {
            let pid = replay(id("getpid"), "getpid", none_vec) as libc::pid_t;
            ITS_PID.store(pid, Ordering::Relaxed);
            pid
        }
    }
}
wrap!(getppid() -> libc::pid_t, |r| none(r));
wrap!(getuid() -> libc::uid_t, |r| none(r));
wrap!(geteuid() -> libc::uid_t, |r| none(r));

weak!("kill", "killpg");
#[cfg(target_os = "linux")]
weak!("sigqueue");

#[unsafe(export_name = "tondo_rr_kill")]
pub unsafe extern "C" fn kill_wrapper(pid: libc::pid_t, signal: c_int) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_kill"]
        fn real(pid: libc::pid_t, signal: c_int) -> c_int;
    }
    sent("kill", pid, signal, None, || unsafe { real(pid, signal) })
}

#[unsafe(export_name = "tondo_rr_killpg")]
pub unsafe extern "C" fn killpg_wrapper(group: libc::pid_t, signal: c_int) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_killpg"]
        fn real(group: libc::pid_t, signal: c_int) -> c_int;
    }
    sent("killpg", -group, signal, None, || unsafe { real(group, signal) })
}

#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_sigqueue")]
pub unsafe extern "C" fn sigqueue_wrapper(pid: libc::pid_t, signal: c_int, value: *mut c_void) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_sigqueue"]
        fn real(pid: libc::pid_t, signal: c_int, value: *mut c_void) -> c_int;
    }
    sent("sigqueue", pid, signal, Some(value), || unsafe { real(pid, signal, value) })
}

/// Where a signal goes that the program sends, which its recording has.
#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Goes {
    /// To others, or to the runtime, which takes it at a turn of its worker.
    Away,
    /// To a handler of C's of the program itself. It runs here before the call is over,
    /// in the run and in the replay, and what it calls is in the recording.
    Here,
    /// To such a handler and to others, or where this thread holds the signal back: the
    /// handler runs on any thread, at any time, and the replay ends.
    Anywhere,
}

/// Where `signal` goes, sent to `pid` as `kill` takes it.
fn goes(pid: libc::pid_t, signal: c_int) -> Goes {
    let group = [0, -1, -unsafe { libc::getpgrp() }].contains(&pid);
    let own = group || pid == PROCESS.load(Ordering::Relaxed);
    if !own || !(1..32).contains(&signal) && !real_time(signal) || !crate::signals::by_c(signal) {
        return Goes::Away;
    }
    let mut held = unsafe { std::mem::zeroed() };
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut held) };
    if group || unsafe { libc::sigismember(&held, signal) } == 1 { Goes::Anywhere } else { Goes::Here }
}

/// Whether it is a signal of a program's own beyond the usual ones.
fn real_time(signal: c_int) -> bool {
    #[cfg(target_os = "linux")]
    return (libc::SIGRTMIN()..=libc::SIGRTMAX()).contains(&signal);
    #[cfg(target_os = "macos")]
    {
        let _ = signal;
        false
    }
}

/// Sends a signal, with the value of `sigqueue`.
fn sent(
    name: &'static str,
    pid: libc::pid_t,
    signal: c_int,
    value: Option<*mut c_void>,
    real: impl FnOnce() -> c_int,
) -> c_int {
    let mut to = Goes::Away as u8;
    let result = match here() {
        Here::Pass => {
            makes(name, &mut [pid as i64, signal as i64]);
            return real();
        }
        Here::Record => {
            to = inside(|| goes(pid, signal)) as u8;
            let result = if to == Goes::Here as u8 { 0 } else { inside(real) };
            record(id(name), result as i64, &[of(&mut to)]);
            result
        }
        Here::Replay => replay(id(name), name, |_| vec![of(&mut to)]) as c_int,
    };
    if to == Goes::Here as u8 {
        comes(pid, signal, value);
    } else if to == Goes::Anywhere as u8 && result == 0 && here() == Here::Replay {
        ended(&format!("the program sends itself a signal by `{name}`, whose handler may run on any thread"));
    }
    result
}

/// Has a handler of C's take `signal` on this thread, before it returns, as one that
/// `pid` sent. What the handler calls is the program's.
fn comes(pid: libc::pid_t, signal: c_int, value: Option<*mut c_void>) {
    let error = unsafe { *errno() };
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            #[link_name = "tondo_real_syscall"]
            fn real(number: c_long, ...) -> c_long;
        }
        // The first words of a `siginfo_t` of 64 bits.
        #[repr(C)]
        struct Sent {
            signal: c_int,
            error: c_int,
            code: c_int,
            _pad: c_int,
            pid: libc::pid_t,
            uid: libc::uid_t,
            value: *mut c_void,
            _rest: [usize; 12],
        }
        let (code, value) = value.map_or((libc::SI_USER, std::ptr::null_mut()), |value| (libc::SI_QUEUE, value));
        let (process, thread, uid) = inside(|| unsafe { (libc::getpid(), libc::gettid(), libc::getuid()) });
        let sent = Sent { signal, error: 0, code, _pad: 0, pid, uid, value, _rest: [0; 12] };
        // A sandbox may refuse it, and then the handler finds less of who sent it.
        if unsafe { real(libc::SYS_rt_tgsigqueueinfo, process, thread, signal, &raw const sent) } != 0 {
            unsafe { libc::raise(signal) };
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = value;
        if here() == Here::Replay {
            inside(|| relayed(pid, signal));
        }
        unsafe { libc::raise(signal) };
    }
    unsafe { *errno() = error };
}

/// What `relays` is to do for each signal: C's own action, and who sent it in the run.
/// None is let go of, as another thread may take one meanwhile.
#[cfg(target_os = "macos")]
static RELAYED: [std::sync::atomic::AtomicPtr<(libc::sigaction, libc::pid_t)>; 32] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; 32];

/// Has C's handler of `signal` find `pid` as who sends the next one: macOS says that it
/// is this process, whose number the program has from the run.
#[cfg(target_os = "macos")]
fn relayed(pid: libc::pid_t, signal: c_int) {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) };
    if action.sa_flags & libc::SA_SIGINFO == 0 {
        return;
    }
    if action.sa_sigaction == relays as *const () as usize {
        // Another thread sends it too, and its own has not come yet.
        action = unsafe { (*RELAYED[signal as usize].load(Ordering::SeqCst)).0 };
    }
    RELAYED[signal as usize].store(Box::into_raw(Box::new((action, pid))), Ordering::SeqCst);
    action.sa_sigaction = relays as *const () as usize;
    unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
}

#[cfg(target_os = "macos")]
extern "C" fn relays(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let (action, pid) = unsafe { *RELAYED[signal as usize].load(Ordering::SeqCst) };
    // In place again before the handler runs, which may ask for it or change it, unless
    // the system took it out, as one for a single signal: not of `SIGILL` nor `SIGTRAP`.
    let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
    unsafe { libc::sigaction(signal, std::ptr::null(), &mut now) };
    if now.sa_sigaction == relays as *const () as usize {
        unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
    }
    // The system names no sender of a signal that a fault may make, as `SIGILL`.
    if unsafe { (*info).si_pid } != 0 {
        unsafe { (*info).si_pid = pid };
    }
    unsafe { crate::handlers::call(action.sa_sigaction, signal, info, context) };
}

weak!("sigwait");
#[cfg(target_os = "linux")]
weak!("sigwaitinfo", "sigtimedwait");

/// Takes one of `signals` once it comes, by the system's own call, which says who sent it
/// as it is: glibc's functions do not.
#[cfg(target_os = "linux")]
fn taken(
    signals: *const libc::sigset_t,
    came: *mut libc::siginfo_t,
    timeout: *const libc::timespec,
    goes_on: bool,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_syscall"]
        fn real(number: c_long, ...) -> c_long;
    }
    loop {
        let taken = unsafe { real(libc::SYS_rt_sigtimedwait, signals, came, timeout, OF_SIGNALS) } as c_int;
        if taken != -1 || !goes_on || unsafe { *errno() } != libc::EINTR {
            return taken;
        }
    }
}

/// A wait of `name` for one of `signals`, which gives it, or -1. The replay takes the
/// signal too where it sends it again, as `raise` and the timers do, or it would end the
/// program once it lets it in.
#[cfg(target_os = "linux")]
fn waited_signal(
    name: &str,
    signals: *const libc::sigset_t,
    came: *mut libc::siginfo_t,
    timeout: *const libc::timespec,
    goes_on: bool,
) -> c_int {
    let mut found: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = match here() {
        Here::Pass => {
            makes(name, &mut []);
            taken(signals, &mut found, timeout, goes_on)
        }
        Here::Record => {
            let result = outside(|| taken(signals, &mut found, timeout, goes_on));
            record(id(name), result as i64, &[of(&mut found)]);
            result
        }
        Here::Replay => {
            let result = replay(id(name), name, |_| vec![of(&mut found)]) as c_int;
            let error = unsafe { *errno() };
            if result > 0 {
                let timer = [libc::SIGALRM, libc::SIGVTALRM, libc::SIGPROF].contains(&result);
                let again = match found.si_code {
                    libc::SI_TKILL | libc::SI_TIMER => true,
                    libc::SI_KERNEL => timer,
                    _ => false,
                };
                let mut only = unsafe { std::mem::zeroed() };
                unsafe { libc::sigemptyset(&mut only) };
                unsafe { libc::sigaddset(&mut only, result) };
                let none = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                taken(&only, std::ptr::null_mut(), if again { std::ptr::null() } else { &none }, true);
            }
            unsafe { *errno() = error };
            result
        }
    };
    if result > 0 && !came.is_null() {
        if cfg!(target_env = "gnu") && found.si_code == libc::SI_TKILL {
            found.si_code = libc::SI_USER;
        }
        unsafe { *came = found };
    }
    result
}

#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_sigwait")]
pub unsafe extern "C" fn sigwait_wrapper(signals: *const libc::sigset_t, came: *mut c_int) -> c_int {
    let error = unsafe { *errno() };
    let result = match waited_signal("sigwait", signals, std::ptr::null_mut(), std::ptr::null(), true) {
        -1 => unsafe { *errno() },
        signal => {
            unsafe { *came = signal };
            0
        }
    };
    unsafe { *errno() = error };
    result
}

#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_sigwaitinfo")]
pub unsafe extern "C" fn sigwaitinfo_wrapper(signals: *const libc::sigset_t, came: *mut libc::siginfo_t) -> c_int {
    waited_signal("sigwaitinfo", signals, came, std::ptr::null(), cfg!(target_env = "musl"))
}

#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_sigtimedwait")]
pub unsafe extern "C" fn sigtimedwait_wrapper(
    signals: *const libc::sigset_t,
    came: *mut libc::siginfo_t,
    timeout: *const libc::timespec,
) -> c_int {
    waited_signal("sigtimedwait", signals, came, timeout, cfg!(target_env = "musl"))
}

/// macOS does not say who sent it. The replay takes the signal too if it is there, or is
/// a timer's.
#[cfg(target_os = "macos")]
#[unsafe(export_name = "tondo_rr_sigwait")]
pub unsafe extern "C" fn sigwait_wrapper(signals: *const libc::sigset_t, came: *mut c_int) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_sigwait"]
        fn real(signals: *const libc::sigset_t, came: *mut c_int) -> c_int;
    }
    let mut taken = 0;
    match here() {
        Here::Pass => unsafe { real(signals, came) },
        Here::Record => {
            let result = outside(|| unsafe { real(signals, came) });
            record(id("sigwait"), result as i64, &[of(came)]);
            result
        }
        Here::Replay => {
            let result = replay(id("sigwait"), "sigwait", |_| vec![of(came)]) as c_int;
            let signal = unsafe { *came };
            let (mut there, mut only) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
            unsafe { libc::sigpending(&mut there) };
            let timer = [libc::SIGALRM, libc::SIGVTALRM, libc::SIGPROF].contains(&signal);
            if result == 0 && (timer || unsafe { libc::sigismember(&there, signal) } == 1) {
                unsafe { libc::sigemptyset(&mut only) };
                unsafe { libc::sigaddset(&mut only, signal) };
                unsafe { real(&only, &mut taken) };
            }
            result
        }
    }
}

/// musl's `usleep` calls its `nanosleep`, which a recording has. A wait of C's for time is
/// made again (`waited_on`).
#[unsafe(export_name = "tondo_rr_usleep")]
pub unsafe extern "C" fn usleep_wrapper(wanted: libc::useconds_t) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_nanosleep"]
        fn real(wanted: *const libc::timespec, left: *mut libc::timespec) -> c_int;
    }
    waits_again("usleep");
    let wanted = libc::timespec { tv_sec: (wanted / 1_000_000).into(), tv_nsec: (wanted % 1_000_000 * 1000).into() };
    unsafe { real(&wanted, std::ptr::null_mut()) }
}

#[cfg(target_os = "linux")]
wrap!(pidfd_open(pid: libc::pid_t, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(pidfd_getfd(pidfd: c_int, fd: c_int, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(pidfd_send_signal(pidfd: c_int, signal: c_int, info: *mut libc::siginfo_t, flags: c_uint) -> c_int, |r| none(r));
wrap!(setsid() -> libc::pid_t, |r| none(r));
wrap!(setpgid(pid: libc::pid_t, group: libc::pid_t) -> c_int, |r| none(r));
wrap!(waitpid(pid: libc::pid_t, status: *mut c_int, options: c_int) -> libc::pid_t, |r| [of(status)]);
wrap!(wait(status: *mut c_int) -> libc::pid_t, |r| [of(status)]);
wrap!(wait3(status: *mut c_int, options: c_int, used: *mut libc::rusage) -> libc::pid_t, |r| [of(status), of(used)]);
wrap!(
    wait4(pid: libc::pid_t, status: *mut c_int, options: c_int, used: *mut libc::rusage) -> libc::pid_t,
    |r| [of(status), of(used)]
);
wrap!(system(command: *const c_char) -> c_int, |r| none(r));
wrap!(
    waitid(kind: libc::idtype_t, id: libc::id_t, info: *mut libc::siginfo_t, options: c_int) -> c_int,
    |r| [of(info)]
);
wrap!(
    posix_spawn(
        pid: *mut libc::pid_t,
        path: *const c_char,
        actions: *const libc::posix_spawn_file_actions_t,
        attributes: *const libc::posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char
    ) -> c_int,
    |r| [of(pid)]
);
wrap!(
    posix_spawnp(
        pid: *mut libc::pid_t,
        file: *const c_char,
        actions: *const libc::posix_spawn_file_actions_t,
        attributes: *const libc::posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char
    ) -> c_int,
    |r| [of(pid)]
);
#[cfg(target_os = "linux")]
wrap!(
    pidfd_spawn(
        pidfd: *mut c_int,
        path: *const c_char,
        actions: *const libc::posix_spawn_file_actions_t,
        attributes: *const libc::posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char
    ) -> c_int,
    |r| [of(pidfd)]
);
#[cfg(target_os = "linux")]
wrap!(
    pidfd_spawnp(
        pidfd: *mut c_int,
        file: *const c_char,
        actions: *const libc::posix_spawn_file_actions_t,
        attributes: *const libc::posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char
    ) -> c_int,
    |r| [of(pidfd)]
);

/// A child the program forks is not the program: it records nothing.
#[unsafe(export_name = "tondo_rr_fork")]
pub unsafe extern "C" fn fork_wrapper() -> libc::pid_t {
    unsafe extern "C" {
        #[link_name = "tondo_real_fork"]
        fn real() -> libc::pid_t;
    }
    forked(|| unsafe { real() })
}

#[cfg(target_os = "linux")]
weak!("_Fork");

/// `fork` with none of what C asked to run at one.
#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr__Fork")]
pub unsafe extern "C" fn bare_fork_wrapper() -> libc::pid_t {
    unsafe extern "C" {
        #[link_name = "tondo_real__Fork"]
        fn real() -> libc::pid_t;
    }
    forked(|| unsafe { real() })
}

fn forked(real: impl FnOnce() -> libc::pid_t) -> libc::pid_t {
    const ID: u32 = id("fork");
    match here() {
        Here::Pass => {
            makes("fork", &mut []);
            real()
        }
        Here::Record => {
            let pid = inside(real);
            if pid == 0 {
                set_program(false);
                MODE.store(OFF, Ordering::Relaxed);
                return 0;
            }
            record(ID, pid as i64, &[]);
            pid
        }
        Here::Replay => replay(ID, "fork", none_vec) as libc::pid_t,
    }
}

/// A child of `vfork` runs in the program's memory until it is another: its calls would
/// go to the program's recording, or come from it, with the locks they take. It is a
/// child of `fork`, which a program that keeps to POSIX does not tell from it.
#[unsafe(export_name = "tondo_rr_vfork")]
pub unsafe extern "C" fn vfork_wrapper() -> libc::pid_t {
    unsafe { fork_wrapper() }
}

/// A child, or a thread of the program's own making, which no recording has. The
/// child's calls are not recorded: it has this thread's word that they are within a
/// call, in its own memory or, where it shares it, as its parent waits.
#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_clone")]
pub unsafe extern "C" fn clone_wrapper(
    start: extern "C" fn(*mut c_void) -> c_int,
    stack: *mut c_void,
    flags: c_int,
    argument: *mut c_void,
    parent: *mut libc::pid_t,
    locals: *mut c_void,
    child: *mut libc::pid_t,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_clone"]
        fn real(
            start: extern "C" fn(*mut c_void) -> c_int,
            stack: *mut c_void,
            flags: c_int,
            argument: *mut c_void,
            ...
        ) -> c_int;
    }
    const ID: u32 = id("clone");
    let real = || unsafe { real(start, stack, flags, argument, parent, locals, child) };
    let tells = if flags & libc::CLONE_PARENT_SETTID != 0 { parent } else { std::ptr::null_mut() };
    match here() {
        _ if flags & libc::CLONE_THREAD != 0 => real(),
        Here::Pass => {
            makes("clone", &mut []);
            real()
        }
        Here::Record => {
            let pid = inside(real);
            record(ID, pid as i64, &[of(tells)]);
            pid
        }
        Here::Replay => replay(ID, "clone", |_| vec![of(tells)]) as c_int,
    }
}

/// The calls that make the program another, each its function's and what it makes of
/// `becomes`.
macro_rules! becomes {
    ($($name:ident($($argument:ident: $kind:ty),*);)*) => {$(
        #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
        pub unsafe extern "C" fn $name($($argument: $kind),*) -> c_int {
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                fn real($($argument: $kind),*) -> c_int;
            }
            becomes(id(stringify!($name)), stringify!($name), || unsafe { real($($argument),*) })
        }
    )*};
}

becomes! {
    execv(path: *const c_char, arguments: *const *const c_char);
    execve(path: *const c_char, arguments: *const *const c_char, environment: *const *const c_char);
    execvp(program: *const c_char, arguments: *const *const c_char);
}
#[cfg(target_os = "linux")]
becomes! {
    fexecve(fd: c_int, arguments: *const *const c_char, environment: *const *const c_char);
    execvpe(program: *const c_char, arguments: *const *const c_char, environment: *const *const c_char);
    execveat(
        dir: c_int,
        path: *const c_char,
        arguments: *const *const c_char,
        environment: *const *const c_char,
        flags: c_int
    );
}

/// A program that becomes another takes with it the memory its last calls wait in,
/// so its recording is written first, and ends at this call. One that cannot goes
/// on, and that is written at once too: a recording that ends here, as of a program
/// killed later, would be of one that did become another.
fn becomes(id: u32, name: &str, real: impl FnOnce() -> c_int) -> c_int {
    // The child of a static C library's `posix_spawn` calls this with the program's
    // memory: the lock it took would stay taken.
    if inside(|| unsafe { libc::getpid() }) != PROCESS.load(Ordering::Relaxed) {
        makes(name, &mut []);
        return real();
    }
    match here() {
        Here::Pass => {
            makes(name, &mut []);
            real()
        }
        Here::Record => {
            // Held until then, so that no other thread is writing the file.
            let mut log = log();
            if log.cut {
                // The run ends here, by another thread, which has said so.
                drop(log);
                stands_cut();
            }
            store_in(&mut log, true);
            // What the other program takes of the processor is not the run's.
            busy_to_the_end();
            let result = inside(real);
            let error = unsafe { *errno() };
            busy_goes_on();
            drop(log);
            unsafe { *errno() = error };
            record(id, result as i64, &[]);
            store(true);
            unsafe { *errno() = error };
            result
        }
        Here::Replay => {
            let held = held();
            let log = log();
            if log.at >= log.recorded.len() {
                drop(log);
                became_another();
            }
            drop(log);
            drop(held);
            replay(id, name, none_vec) as c_int
        }
    }
}

fn none_vec(_: i64) -> Vec<(*mut u8, usize)> {
    Vec::new()
}

#[cfg(target_os = "linux")]
/// The raw system calls the Rust library makes itself: those that read the
/// world are recorded; those of memory and of the threads' own waits are
/// not.
#[unsafe(export_name = "tondo_rr_syscall")]
pub unsafe extern "C" fn syscall_wrapper(
    number: c_long,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
) -> c_long {
    unsafe extern "C" {
        #[link_name = "tondo_real_syscall"]
        fn made(number: c_long, ...) -> c_long;
    }
    let passed = matches!(
        number,
        libc::SYS_futex
            | libc::SYS_gettid
            | libc::SYS_membarrier
            | libc::SYS_rseq
            | libc::SYS_sched_yield
            | libc::SYS_mmap
            | libc::SYS_munmap
            | libc::SYS_mprotect
            | libc::SYS_madvise
            | libc::SYS_mremap
            | libc::SYS_rt_sigprocmask
            | libc::SYS_rt_sigaction
            | libc::SYS_sigaltstack
    );
    let d = if number == libc::SYS_mmap { unshared(d as c_int, e as c_int) as usize } else { d };
    let real = || unsafe { made(number, a, b, c, d, e, f) };
    let here = if passed { Here::Pass } else { here() };
    let id = id("syscall") ^ number as u32;
    let outs = |result: i64| -> Vec<(*mut u8, usize)> {
        match number {
            libc::SYS_getrandom => vec![filled(a as *mut c_void, result, b)],
            // The entries of a directory, as the counters read them.
            libc::SYS_getdents64 => vec![filled(b as *mut c_void, result, c)],
            // `struct statx`, 256 bytes.
            libc::SYS_statx => vec![(e as *mut u8, 256)],
            _ => Vec::new(),
        }
    };
    match here {
        Here::Pass => {
            // This process's own number is in the place of the run's.
            let mut arguments = [a, b, c, d, e, f];
            if !passed {
                makes_numbered(number, &mut arguments);
            }
            let [a, b, c, d, e, f] = arguments;
            unsafe { made(number, a, b, c, d, e, f) }
        }
        Here::Record => {
            let result = inside(real);
            let _outside = Outside::enter();
            record(id, result as i64, &outs(result as i64));
            result
        }
        Here::Replay => {
            let result = replay(id, "syscall", outs);
            match number {
                libc::SYS_getrandom => fits(result, b, "bytes"),
                libc::SYS_getdents64 => fits(result, c, "bytes"),
                _ => {}
            }
            result as c_long
        }
    }
}

/// A path the C library writes into `buffer`, or into memory it allocates
/// when `buffer` is null, as `getcwd` and `realpath` do.
fn path_call(name: &str, buffer: *mut c_char, room: usize, real: impl FnOnce() -> *mut c_char) -> *mut c_char {
    let id = id(name);
    match here() {
        Here::Pass => real(),
        Here::Record => {
            let written = inside(real);
            let length = if written.is_null() { 0 } else { (unsafe { libc::strlen(written) }) + 1 };
            record(id, !written.is_null() as i64, &[(written.cast(), length)]);
            written
        }
        Here::Replay => {
            let mut text = Vec::new();
            let found = replay(id, name, |found| {
                text = vec![0u8; if found != 0 { libc::PATH_MAX as usize + 1 } else { 0 }];
                vec![(text.as_mut_ptr(), text.len())]
            });
            if found == 0 {
                return std::ptr::null_mut();
            }
            let length = text.iter().position(|&b| b == 0).unwrap_or(text.len()) + 1;
            let into = if buffer.is_null() { unsafe { libc::malloc(length).cast::<c_char>() } } else { buffer };
            if !buffer.is_null() && length > room {
                unsafe { *errno() = libc::ERANGE };
                return std::ptr::null_mut();
            }
            unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), into.cast::<u8>(), length) };
            into
        }
    }
}

#[unsafe(export_name = "tondo_rr_getcwd")]
pub unsafe extern "C" fn getcwd_wrapper(buffer: *mut c_char, size: size_t) -> *mut c_char {
    unsafe extern "C" {
        #[link_name = "tondo_real_getcwd"]
        fn real(buffer: *mut c_char, size: size_t) -> *mut c_char;
    }
    path_call("getcwd", buffer, size, || unsafe { real(buffer, size) })
}

#[unsafe(export_name = "tondo_rr_realpath")]
pub unsafe extern "C" fn realpath_wrapper(path: *const c_char, resolved: *mut c_char) -> *mut c_char {
    unsafe extern "C" {
        #[link_name = "tondo_real_realpath"]
        fn real(path: *const c_char, resolved: *mut c_char) -> *mut c_char;
    }
    path_call("realpath", resolved, libc::PATH_MAX as usize, || unsafe { real(path, resolved) })
}

/// A directory a replay reads: none is open, and its entries come from
/// the recording, one at a time, in this buffer.
#[repr(C)]
struct Entry([u8; std::mem::size_of::<libc::dirent>()]);

/// This thread's entry, which a replayed `readdir` gives, as the C
/// library's is the stream's. Never inlined, and taken once the entry is
/// replayed: taking the baton may stop for the debugger, which runs the
/// program's code, and the task go on on another thread, where an address
/// taken before is the old thread's.
#[inline(never)]
fn entry_buffer() -> *mut u8 {
    thread_local! {
        static ENTRY: std::cell::UnsafeCell<Entry> =
            const { std::cell::UnsafeCell::new(Entry([0; std::mem::size_of::<libc::dirent>()])) };
    }
    ENTRY.with(|buffer| buffer.get().cast::<u8>())
}

/// A directory opened to be read: in a replay, the address it had,
/// which only these wrappers read.
fn open_dir(name: &str, real: impl FnOnce() -> *mut libc::DIR) -> *mut libc::DIR {
    match here() {
        Here::Pass => real(),
        Here::Record => {
            let dir = inside(real);
            record(id(name), dir as i64, &[]);
            dir
        }
        Here::Replay => replay(id(name), name, none_vec) as *mut libc::DIR,
    }
}

#[unsafe(export_name = "tondo_rr_opendir")]
pub unsafe extern "C" fn opendir_wrapper(path: *const c_char) -> *mut libc::DIR {
    unsafe extern "C" {
        #[link_name = "tondo_real_opendir"]
        fn real(path: *const c_char) -> *mut libc::DIR;
    }
    open_dir("opendir", || unsafe { real(path) })
}

#[unsafe(export_name = "tondo_rr_fdopendir")]
pub unsafe extern "C" fn fdopendir_wrapper(fd: c_int) -> *mut libc::DIR {
    unsafe extern "C" {
        #[link_name = "tondo_real_fdopendir"]
        fn real(fd: c_int) -> *mut libc::DIR;
    }
    open_dir("fdopendir", || unsafe { real(fd) })
}

fn read_entry(name: &str, real: impl FnOnce() -> *mut libc::dirent) -> *mut libc::dirent {
    let id = id(name);
    let size = std::mem::size_of::<libc::dirent>();
    match here() {
        Here::Pass => real(),
        Here::Record => {
            let entry = inside(real);
            record(id, !entry.is_null() as i64, &[(entry.cast(), size)]);
            entry
        }
        Here::Replay => {
            let mut entry = Entry([0; std::mem::size_of::<libc::dirent>()]);
            match replay(id, name, |_| vec![(entry.0.as_mut_ptr(), size)]) {
                0 => std::ptr::null_mut(),
                _ => {
                    let to = entry_buffer();
                    unsafe { std::ptr::copy_nonoverlapping(entry.0.as_ptr(), to, size) };
                    to.cast()
                }
            }
        }
    }
}

#[unsafe(export_name = "tondo_rr_readdir")]
pub unsafe extern "C" fn readdir_wrapper(dir: *mut libc::DIR) -> *mut libc::dirent {
    unsafe extern "C" {
        #[link_name = "tondo_real_readdir"]
        fn real(dir: *mut libc::DIR) -> *mut libc::dirent;
    }
    read_entry("readdir", || unsafe { real(dir) })
}

#[cfg(target_os = "linux")]
#[unsafe(export_name = "tondo_rr_readdir64")]
pub unsafe extern "C" fn readdir64_wrapper(dir: *mut libc::DIR) -> *mut libc::dirent {
    unsafe extern "C" {
        #[link_name = "tondo_real_readdir64"]
        fn real(dir: *mut libc::DIR) -> *mut libc::dirent;
    }
    read_entry("readdir64", || unsafe { real(dir) })
}

wrap!(closedir(dir: *mut libc::DIR) -> c_int, |r| none(r));
wrap!(flock(fd: c_int, operation: c_int) -> c_int, |r| none(r));
wrap!(shutdown(fd: c_int, how: c_int) -> c_int, |r| none(r));
wrap!(sleep(seconds: c_uint) -> c_uint, |r| none(r));
wrap!(pause() -> c_int, |r| none(r));
wrap!(isatty(fd: c_int) -> c_int, |r| none(r));
wrap!(ttyname_r(fd: c_int, name: *mut c_char, room: size_t) -> c_int, |r| [(name.cast::<u8>(), if r == 0 { room } else { 0 })]);
wrap!(if_nametoindex(name: *const c_char) -> c_uint, |r| none(r));
wrap!(getlogin_r(name: *mut c_char, room: size_t) -> c_int, |r| [(name.cast::<u8>(), if r == 0 { room } else { 0 })]);
wrap!(
    getnameinfo(
        address: *const libc::sockaddr,
        length: libc::socklen_t,
        host: *mut c_char,
        host_room: libc::socklen_t,
        service: *mut c_char,
        service_room: libc::socklen_t,
        flags: c_int
    ) -> c_int,
    |r| [
        (host.cast::<u8>(), if r == 0 { host_room as usize } else { 0 }),
        (service.cast(), if r == 0 { service_room as usize } else { 0 })
    ]
);
#[cfg(target_os = "linux")]
wrap!(get_nprocs() -> c_int, |r| none(r));

weak!("if_indextoname", "mktemp");

#[unsafe(export_name = "tondo_rr_if_indextoname")]
pub unsafe extern "C" fn if_indextoname_wrapper(index: c_uint, name: *mut c_char) -> *mut c_char {
    unsafe extern "C" {
        #[link_name = "tondo_real_if_indextoname"]
        fn real(index: c_uint, name: *mut c_char) -> *mut c_char;
    }
    path_call("if_indextoname", name, libc::IF_NAMESIZE, || unsafe { real(index, name) })
}

/// A name that no file had in the run.
#[unsafe(export_name = "tondo_rr_mktemp")]
pub unsafe extern "C" fn mktemp_wrapper(pattern: *mut c_char) -> *mut c_char {
    unsafe extern "C" {
        #[link_name = "tondo_real_mktemp"]
        fn real(pattern: *mut c_char) -> *mut c_char;
    }
    path_call("mktemp", pattern, unsafe { libc::strlen(pattern) } + 1, || unsafe { real(pattern) })
}
wrap!(getloadavg(out: *mut f64, count: c_int) -> c_int, |r| [filled(out.cast(), r * 8, count.max(0) as usize * 8)]);
#[cfg(target_os = "linux")]
wrap!(sysinfo(out: *mut libc::sysinfo) -> c_int, |r| [of(out)]);
wrap!(getrusage(who: c_int, out: *mut libc::rusage) -> c_int, |r| [of(out)]);
wrap!(getgid() -> libc::gid_t, |r| none(r));
wrap!(getegid() -> libc::gid_t, |r| none(r));
wrap!(getpgid(pid: libc::pid_t) -> libc::pid_t, |r| none(r));
wrap!(getpgrp() -> libc::pid_t, |r| none(r));
wrap!(getsid(pid: libc::pid_t) -> libc::pid_t, |r| none(r));
wrap!(
    getgroups(count: c_int, groups: *mut libc::gid_t) -> c_int,
    // Asked for none, it says how many there are and writes none.
    |r| [filled(groups.cast(), r * 4, count.max(0) as usize * 4)]
);
#[cfg(target_os = "linux")]
wrap!(getresuid(own: *mut libc::uid_t, user: *mut libc::uid_t, saved: *mut libc::uid_t) -> c_int, |r| [
    of(own),
    of(user),
    of(saved)
]);
#[cfg(target_os = "linux")]
wrap!(getresgid(own: *mut libc::gid_t, group: *mut libc::gid_t, saved: *mut libc::gid_t) -> c_int, |r| [
    of(own),
    of(group),
    of(saved)
]);
wrap!(chroot(path: *const c_char) -> c_int, |r| none(r));
wrap!(fchown(fd: c_int, user: libc::uid_t, group: libc::gid_t) -> c_int, |r| none(r));
wrap!(lchown(path: *const c_char, user: libc::uid_t, group: libc::gid_t) -> c_int, |r| none(r));
wrap!(mkfifo(path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
wrap!(pathconf(path: *const c_char, name: c_int) -> c_long, |r| none(r));
wrap!(setuid(user: libc::uid_t) -> c_int, |r| none(r));
wrap!(setgid(group: libc::gid_t) -> c_int, |r| none(r));
wrap!(seteuid(user: libc::uid_t) -> c_int, |r| none(r));
wrap!(setegid(group: libc::gid_t) -> c_int, |r| none(r));
wrap!(setreuid(real_one: libc::uid_t, user: libc::uid_t) -> c_int, |r| none(r));
wrap!(setregid(real_one: libc::gid_t, group: libc::gid_t) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(setresuid(real_one: libc::uid_t, user: libc::uid_t, saved: libc::uid_t) -> c_int, |r| none(r));
#[cfg(target_os = "linux")]
wrap!(setresgid(real_one: libc::gid_t, group: libc::gid_t, saved: libc::gid_t) -> c_int, |r| none(r));
wrap!(setgroups(count: size_t, groups: *const libc::gid_t) -> c_int, |r| none(r));

weak!("getpwuid_r");

/// A user's entry, whose strings are in `buffer`: in a replay, where
/// the recorded buffer was, moved to where this one is.
#[unsafe(export_name = "tondo_rr_getpwuid_r")]
pub unsafe extern "C" fn getpwuid_r_wrapper(
    user: libc::uid_t,
    entry: *mut libc::passwd,
    buffer: *mut c_char,
    size: size_t,
    found: *mut *mut libc::passwd,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_getpwuid_r"]
        fn real(
            user: libc::uid_t,
            entry: *mut libc::passwd,
            buffer: *mut c_char,
            size: size_t,
            found: *mut *mut libc::passwd,
        ) -> c_int;
    }
    const ID: u32 = id("getpwuid_r");
    let real = || unsafe { real(user, entry, buffer, size, found) };
    match here() {
        Here::Pass => real(),
        Here::Record => {
            let result = inside(real);
            let mut at = buffer as usize;
            let mut there = unsafe { (*found).is_null() } as usize;
            record(ID, result as i64, &[of(entry), (buffer.cast(), size), of(&mut at), of(&mut there)]);
            result
        }
        Here::Replay => {
            let (mut at, mut missing) = (0usize, 0usize);
            let result =
                replay(ID, "getpwuid_r", |_| vec![of(entry), (buffer.cast(), size), of(&mut at), of(&mut missing)]);
            let moved = |text: *mut c_char| -> *mut c_char {
                if text.is_null() {
                    text
                } else {
                    (text as usize).wrapping_sub(at).wrapping_add(buffer as usize) as *mut c_char
                }
            };
            unsafe {
                let e = &mut *entry;
                e.pw_name = moved(e.pw_name);
                e.pw_passwd = moved(e.pw_passwd);
                e.pw_gecos = moved(e.pw_gecos);
                e.pw_dir = moved(e.pw_dir);
                e.pw_shell = moved(e.pw_shell);
                #[cfg(target_os = "macos")]
                {
                    e.pw_class = moved(e.pw_class);
                }
                *found = if missing != 0 { std::ptr::null_mut() } else { entry };
            }
            result as c_int
        }
    }
}
// `struct statx`, 256 bytes.
#[cfg(target_os = "linux")]
wrap!(
    statx(dir: c_int, path: *const c_char, flags: c_int, mask: c_uint, out: *mut c_void) -> c_int,
    |r| [(out.cast::<u8>(), 256)]
);
#[cfg(target_os = "linux")]
wrap!(
    copy_file_range(
        input: c_int,
        input_offset: *mut libc::loff_t,
        out: c_int,
        out_offset: *mut libc::loff_t,
        length: size_t,
        flags: c_uint
    ) -> ssize_t,
    |r| [of(input_offset), of(out_offset)]
);

weak!("dlsym");

/// The functions the Rust library and rustix look up as they run, as
/// `statx` on Linux and `renameat` on macOS, which the linker cannot give
/// their wrappers: the lookup gives them.
#[unsafe(export_name = "tondo_rr_dlsym")]
pub unsafe extern "C" fn dlsym_wrapper(handle: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe extern "C" {
        #[link_name = "tondo_real_dlsym"]
        fn real(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let found = unsafe { real(handle, name) };
    if found.is_null() {
        return found;
    }
    match unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes() {
        #[cfg(target_os = "linux")]
        b"statx" => statx::wrapper as *mut c_void,
        #[cfg(target_os = "linux")]
        b"copy_file_range" => copy_file_range::wrapper as *mut c_void,
        #[cfg(target_os = "linux")]
        b"getrandom" => getrandom::wrapper as *mut c_void,
        // What rustix looks up there for an older macOS that lacks it.
        #[cfg(target_os = "macos")]
        b"renameat" => renameat::wrapper as *mut c_void,
        #[cfg(target_os = "macos")]
        b"unlinkat" => unlinkat::wrapper as *mut c_void,
        #[cfg(target_os = "macos")]
        b"linkat" => linkat::wrapper as *mut c_void,
        #[cfg(target_os = "macos")]
        b"utimensat" => utimensat::wrapper as *mut c_void,
        #[cfg(target_os = "macos")]
        b"futimens" => futimens::wrapper as *mut c_void,
        #[cfg(target_os = "macos")]
        b"faccessat" => faccessat::wrapper as *mut c_void,
        _ => found,
    }
}
wrap!(dirfd(dir: *mut libc::DIR) -> c_int, |r| none(r));

/// The addresses of a name, in a list the C library allocates: recorded as
/// the parts of each, and made again in a replay in one allocation, which
/// `freeaddrinfo` frees.
#[unsafe(export_name = "tondo_rr_getaddrinfo")]
pub unsafe extern "C" fn getaddrinfo_wrapper(
    node: *const c_char,
    service: *const c_char,
    hints: *const libc::addrinfo,
    out: *mut *mut libc::addrinfo,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_getaddrinfo"]
        fn real(
            node: *const c_char,
            service: *const c_char,
            hints: *const libc::addrinfo,
            out: *mut *mut libc::addrinfo,
        ) -> c_int;
    }
    const ID: u32 = id("getaddrinfo");
    const PART: usize = 4 * 4 + 128;
    match here() {
        Here::Pass => unsafe { real(node, service, hints, out) },
        Here::Record => {
            let result = inside(|| unsafe { real(node, service, hints, out) });
            let _outside = Outside::enter();
            let mut parts = Vec::new();
            let mut at = if result == 0 { unsafe { *out } } else { std::ptr::null_mut() };
            while let Some(info) = unsafe { at.as_ref() } {
                let mut part = [0u8; PART];
                for (index, value) in
                    [info.ai_flags, info.ai_family, info.ai_socktype, info.ai_protocol].iter().enumerate()
                {
                    part[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
                let length = (info.ai_addrlen as usize).min(128);
                part[16..16 + length]
                    .copy_from_slice(unsafe { std::slice::from_raw_parts(info.ai_addr.cast(), length) });
                parts.push(((length as u32).to_le_bytes(), part));
                at = info.ai_next;
            }
            let mut bytes: Vec<u8> = Vec::new();
            for (length, part) in &parts {
                bytes.extend_from_slice(length);
                bytes.extend_from_slice(part);
            }
            record(ID, result as i64, &[(bytes.as_mut_ptr(), bytes.len())]);
            result
        }
        Here::Replay => {
            let mut bytes = Vec::new();
            let result = replay(ID, "getaddrinfo", |_| {
                bytes.resize(64 * (PART + 4), 0u8);
                vec![(bytes.as_mut_ptr(), bytes.len())]
            });
            let _outside = Outside::enter();
            if result != 0 {
                return result as c_int;
            }
            // The parts the recording holds end with a zero length.
            let parts: Vec<&[u8]> = bytes.chunks(PART + 4).take_while(|chunk| chunk[..4] != [0, 0, 0, 0]).collect();
            let node = std::mem::size_of::<libc::addrinfo>() + 128;
            let memory = unsafe { libc::calloc(parts.len().max(1), node) }.cast::<u8>();
            for (index, chunk) in parts.iter().enumerate() {
                let length = u32::from_le_bytes(chunk[..4].try_into().expect("4 bytes")) as usize;
                let part = &chunk[4..];
                let word = |at: usize| c_int::from_le_bytes(part[at..at + 4].try_into().expect("4 bytes"));
                unsafe {
                    let info = memory.add(index * node).cast::<libc::addrinfo>();
                    let address = memory.add(index * node + std::mem::size_of::<libc::addrinfo>());
                    std::ptr::copy_nonoverlapping(part[16..].as_ptr(), address, length);
                    (*info).ai_flags = word(0);
                    (*info).ai_family = word(4);
                    (*info).ai_socktype = word(8);
                    (*info).ai_protocol = word(12);
                    (*info).ai_addrlen = length as libc::socklen_t;
                    (*info).ai_addr = address.cast();
                    (*info).ai_next = if index + 1 < parts.len() {
                        memory.add((index + 1) * node).cast()
                    } else {
                        std::ptr::null_mut()
                    };
                }
            }
            unsafe { *out = memory.cast() };
            0
        }
    }
}

#[unsafe(export_name = "tondo_rr_freeaddrinfo")]
pub unsafe extern "C" fn freeaddrinfo_wrapper(list: *mut libc::addrinfo) {
    unsafe extern "C" {
        #[link_name = "tondo_real_freeaddrinfo"]
        fn real(list: *mut libc::addrinfo);
    }
    match here() {
        Here::Replay => unsafe { libc::free(list.cast()) },
        _ => unsafe { real(list) },
    }
}

/// What each descriptor is registered with in each epoll, and back: what
/// a program registers may be an address, as tokio's are, which another
/// run has elsewhere, so a recording has each event by its descriptor.
/// An epoll is the one its copies are, as mio registers with one.
#[derive(Default)]
struct Registry {
    instances: std::collections::BTreeMap<c_int, c_int>,
    data: std::collections::BTreeMap<(c_int, c_int), u64>,
    fds: std::collections::BTreeMap<(c_int, u64), c_int>,
    /// A kqueue's: what each descriptor and filter is registered with.
    #[cfg(target_os = "macos")]
    filters: std::collections::BTreeMap<(c_int, usize, i16), usize>,
}

impl Registry {
    fn instance(&self, epoll: c_int) -> c_int {
        self.instances.get(&epoll).copied().unwrap_or(epoll)
    }
}

static REGISTRY: std::sync::Mutex<Option<Registry>> = std::sync::Mutex::new(None);

/// `copy` is a copy of `fd`, which may be an output or an epoll.
fn duplicated(fd: c_int, copy: i64) {
    if copy >= 0 {
        is_now(copy as c_int, known(fd));
    }
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(registry) = registry.as_mut() else { return };
    let copy = copy as c_int;
    match registry.instances.get(&fd).copied() {
        Some(instance) if copy >= 0 => registry.instances.insert(copy, instance),
        _ => registry.instances.remove(&copy),
    };
}

#[cfg(target_os = "linux")]
fn registered(epoll: c_int, op: c_int, fd: c_int, event: *mut libc::epoll_event) {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let registry = registry.get_or_insert_with(Registry::default);
    let epoll = registry.instance(epoll);
    if let Some(data) = registry.data.remove(&(epoll, fd)) {
        registry.fds.remove(&(epoll, data));
    }
    if op != libc::EPOLL_CTL_DEL && !event.is_null() {
        let data = unsafe { event.read_unaligned() }.u64;
        registry.data.insert((epoll, fd), data);
        registry.fds.insert((epoll, data), fd);
    }
}

#[cfg(target_os = "linux")]
/// Each event's data as its descriptor, or `back` as what this run
/// registered for the descriptor.
fn translated(epoll: c_int, events: *mut libc::epoll_event, count: c_int, back: bool) {
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(registry) = registry.as_ref() else { return };
    let epoll = registry.instance(epoll);
    for at in 0..count.max(0) as usize {
        let event = unsafe { events.add(at) };
        let mut read = unsafe { event.read_unaligned() };
        let data = read.u64;
        let found = match back {
            false => registry.fds.get(&(epoll, data)).map(|&fd| fd as u64),
            true => registry.data.get(&(epoll, data as c_int)).copied(),
        };
        if let Some(found) = found {
            read.u64 = found;
            unsafe { event.write_unaligned(read) };
        }
    }
}

/// The calls that wait for an epoll's events, which differ in what they take past where
/// the events go.
#[cfg(target_os = "linux")]
macro_rules! waits_events {
    ($($name:ident($($arg:ident: $ty:ty),*), $mask:expr;)*) => {$(
        weak!(stringify!($name));
        #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
        pub unsafe extern "C" fn $name(epoll: c_int, events: *mut libc::epoll_event, most: c_int, $($arg: $ty),*) -> c_int {
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                fn real(epoll: c_int, events: *mut libc::epoll_event, most: c_int, $($arg: $ty),*) -> c_int;
            }
            let real = || unsafe { real(epoll, events, most, $($arg),*) };
            events_of(id(stringify!($name)), stringify!($name), epoll, events, most, $mask, real)
        }
    )*};
}

#[cfg(target_os = "linux")]
waits_events! {
    epoll_wait(timeout: c_int), std::ptr::null();
    epoll_pwait(timeout: c_int, mask: *const libc::sigset_t), mask;
    epoll_pwait2(timeout: *const libc::timespec, mask: *const libc::sigset_t), mask;
}

#[cfg(target_os = "linux")]
fn events_of(
    id: u32,
    name: &str,
    epoll: c_int,
    events: *mut libc::epoll_event,
    most: c_int,
    mask: *const libc::sigset_t,
    real: impl FnOnce() -> c_int,
) -> c_int {
    let size = std::mem::size_of::<libc::epoll_event>();
    match here() {
        Here::Pass => real(),
        Here::Record => {
            let result = if mask.is_null() { inside(real) } else { outside(real) };
            let error = unsafe { *errno() };
            let _outside = Outside::enter();
            let count = result.max(0) as usize;
            let mut kept: Vec<libc::epoll_event> =
                (0..count).map(|at| unsafe { events.add(at).read_unaligned() }).collect();
            translated(epoll, kept.as_mut_ptr(), result, false);
            unsafe { *errno() = error };
            record(id, result as i64, &[(kept.as_mut_ptr().cast(), count * size)]);
            result
        }
        Here::Replay => {
            let room = most.max(0) as usize;
            let result = replay(id, name, |r| vec![(events.cast::<u8>(), (r.max(0) as usize).min(room) * size)]);
            fits(result, room, "events");
            let result = result as c_int;
            translated(epoll, events, result, true);
            if result == -1 && !mask.is_null() && unsafe { *errno() } == libc::EINTR {
                interrupted(name, mask);
            }
            result
        }
    }
}

/// A thread the program starts, and which of them it is.
struct Started {
    start: extern "C" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
    made: u64,
}

extern "C" fn started(what: *mut c_void) -> *mut c_void {
    let what = unsafe { Box::from_raw(what.cast::<Started>()) };
    MADE.set(what.made);
    (what.start)(what.argument)
}

/// A thread the program starts: the recording marks where, and a replay
/// starts it again, as what it does is not recorded.
#[unsafe(export_name = "tondo_rr_pthread_create")]
pub unsafe extern "C" fn pthread_create_wrapper(
    thread: *mut libc::pthread_t,
    attributes: *const libc::pthread_attr_t,
    start: extern "C" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_pthread_create"]
        fn real(
            thread: *mut libc::pthread_t,
            attributes: *const libc::pthread_attr_t,
            start: extern "C" fn(*mut c_void) -> *mut c_void,
            argument: *mut c_void,
        ) -> c_int;
    }
    const ID: u32 = id("pthread_create");
    static MADE_SO_FAR: AtomicU64 = AtomicU64::new(0);
    let start_it = || {
        let made = MADE_SO_FAR.fetch_add(1, Ordering::Relaxed) + 1;
        let what = Box::into_raw(Box::new(Started { start, argument, made }));
        let result = inside(|| unsafe { real(thread, attributes, started, what.cast()) });
        if result != 0 {
            drop(unsafe { Box::from_raw(what) });
        }
        result
    };
    match here() {
        Here::Pass => unsafe { real(thread, attributes, start, argument) },
        Here::Record => {
            record(ID, 0, &[]);
            THREADED.store(true, Ordering::Relaxed);
            start_it()
        }
        Here::Replay => {
            replay(ID, "pthread_create", none_vec);
            THREADED.store(true, Ordering::Relaxed);
            start_it()
        }
    }
}

/// The names glibc's headers give a call in C compiled with `_FORTIFY_SOURCE`,
/// as Ubuntu's compiler does by itself: they take the room of the buffer too, or
/// that no mode was given, check it, and make the call inside the C library, past
/// the wrappers. Each makes that check here and goes on to the call's own wrapper,
/// so a recording has the call by one name however the C was compiled. What does not
/// pass the check goes to the function itself, which ends the program.
#[cfg(target_os = "linux")]
macro_rules! checked {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty, $passes:expr => $call:expr;)*) => {$(
        weak!(stringify!($name));
        #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
            unsafe extern "C" {
                #[link_name = concat!("tondo_real_", stringify!($name))]
                fn real($($arg: $ty),*) -> $ret;
            }
            if $passes { unsafe { $call } } else { unsafe { real($($arg),*) } }
        }
    )*};
}

#[cfg(target_os = "linux")]
checked! {
    __read_chk(fd: c_int, buf: *mut c_void, count: size_t, room: size_t) -> ssize_t,
        count <= room => read::wrapper(fd, buf, count);
    __pread_chk(fd: c_int, buf: *mut c_void, count: size_t, offset: libc::off_t, room: size_t) -> ssize_t,
        count <= room => pread::wrapper(fd, buf, count, offset);
    __pread64_chk(fd: c_int, buf: *mut c_void, count: size_t, offset: libc::off_t, room: size_t) -> ssize_t,
        count <= room => pread64::wrapper(fd, buf, count, offset);
    __recv_chk(fd: c_int, buf: *mut c_void, length: size_t, room: size_t, flags: c_int) -> ssize_t,
        length <= room => recv::wrapper(fd, buf, length, flags);
    __recvfrom_chk(
        fd: c_int,
        buf: *mut c_void,
        length: size_t,
        room: size_t,
        flags: c_int,
        from: *mut libc::sockaddr,
        from_length: *mut libc::socklen_t
    ) -> ssize_t,
        length <= room => recvfrom::wrapper(fd, buf, length, flags, from, from_length);
    __poll_chk(fds: *mut libc::pollfd, count: libc::nfds_t, timeout: c_int, room: size_t) -> c_int,
        count as usize <= room / std::mem::size_of::<libc::pollfd>() => poll::wrapper(fds, count, timeout);
    __ppoll_chk(
        fds: *mut libc::pollfd,
        count: libc::nfds_t,
        timeout: *const libc::timespec,
        mask: *const libc::sigset_t,
        room: size_t
    ) -> c_int,
        count as usize <= room / std::mem::size_of::<libc::pollfd>() => ppoll::wrapper(fds, count, timeout, mask);
    __getgroups_chk(count: c_int, groups: *mut libc::gid_t, room: size_t) -> c_int,
        count >= 0 && count as usize <= room / 4 => getgroups::wrapper(count, groups);
    __getlogin_r_chk(name: *mut c_char, size: size_t, room: size_t) -> c_int,
        size <= room => getlogin_r::wrapper(name, size);
    __ttyname_r_chk(fd: c_int, name: *mut c_char, size: size_t, room: size_t) -> c_int,
        size <= room => ttyname_r::wrapper(fd, name, size);
    __readlink_chk(path: *const c_char, buf: *mut c_char, size: size_t, room: size_t) -> ssize_t,
        size <= room => readlink::wrapper(path, buf, size);
    __readlinkat_chk(dir: c_int, path: *const c_char, buf: *mut c_char, size: size_t, room: size_t) -> ssize_t,
        size <= room => readlinkat::wrapper(dir, path, buf, size);
    __getcwd_chk(buffer: *mut c_char, size: size_t, room: size_t) -> *mut c_char,
        size <= room => getcwd_wrapper(buffer, size);
    __realpath_chk(path: *const c_char, resolved: *mut c_char, room: size_t) -> *mut c_char,
        room >= libc::PATH_MAX as usize => realpath_wrapper(path, resolved);
    __gethostname_chk(name: *mut c_char, length: size_t, room: size_t) -> c_int,
        length <= room => gethostname::wrapper(name, length);
    __open_2(path: *const c_char, flags: c_int) -> c_int,
        !needs_mode(flags) => open::wrapper(path, flags, 0);
    __open64_2(path: *const c_char, flags: c_int) -> c_int,
        !needs_mode(flags) => open64::wrapper(path, flags, 0);
    __openat_2(dir: c_int, path: *const c_char, flags: c_int) -> c_int,
        !needs_mode(flags) => openat::wrapper(dir, path, flags, 0);
    __openat64_2(dir: c_int, path: *const c_char, flags: c_int) -> c_int,
        !needs_mode(flags) => openat64::wrapper(dir, path, flags, 0);
}

/// Whether an `open` with these flags may make a file, for which it takes a mode.
#[cfg(target_os = "linux")]
fn needs_mode(flags: c_int) -> bool {
    flags & libc::O_CREAT != 0 || flags & libc::O_TMPFILE == libc::O_TMPFILE
}

/// The names glibc gives a call where a file's offset has 64 bits, as
/// `_FILE_OFFSET_BITS=64` asks, which here it always has: each is the plain
/// call, by whose name a recording has it.
#[cfg(target_os = "linux")]
macro_rules! same {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty = $plain:ident;)*) => {$(
        #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
            unsafe { $plain::wrapper($($arg),*) }
        }
    )*};
}

#[cfg(target_os = "linux")]
same! {
    preadv64(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t) -> ssize_t = preadv;
    pwritev64(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t) -> ssize_t = pwritev;
    preadv64v2(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t, flags: c_int) -> ssize_t = preadv2;
    pwritev64v2(fd: c_int, iov: *const libc::iovec, count: c_int, offset: libc::off_t, flags: c_int) -> ssize_t = pwritev2;
    statvfs64(path: *const c_char, out: *mut libc::statvfs) -> c_int = statvfs;
    fstatvfs64(fd: c_int, out: *mut libc::statvfs) -> c_int = fstatvfs;
    statfs64(path: *const c_char, out: *mut libc::statfs) -> c_int = statfs;
    creat64(path: *const c_char, mode: libc::mode_t) -> c_int = creat;
    truncate64(path: *const c_char, length: libc::off_t) -> c_int = truncate;
    fallocate64(fd: c_int, mode: c_int, offset: libc::off_t, length: libc::off_t) -> c_int = fallocate;
    posix_fallocate64(fd: c_int, offset: libc::off_t, length: libc::off_t) -> c_int = posix_fallocate;
    lockf64(fd: c_int, command: c_int, length: libc::off_t) -> c_int = lockf;
    mkstemp64(pattern: *mut c_char) -> c_int = mkstemp;
    mkostemp64(pattern: *mut c_char, flags: c_int) -> c_int = mkostemp;
    mkstemps64(pattern: *mut c_char, suffix: c_int) -> c_int = mkstemps;
    mkostemps64(pattern: *mut c_char, suffix: c_int, flags: c_int) -> c_int = mkostemps;
}

/// The calls that act on the world and that no recording has: files changed past the
/// calls it has, other programs, other processes, the system. The run makes each, and
/// notes it; a replay ends there and says which it is, as it must make none.
macro_rules! left_out {
    ($($name:ident)*) => {$(
        weak!(stringify!($name));
        #[allow(non_snake_case)]
        #[unsafe(naked)]
        #[unsafe(export_name = concat!("tondo_rr_", stringify!($name)))]
        pub unsafe extern "C" fn $name() {
            // Its arguments stay as they came, as many as they are and of any type,
            // for the function itself.
            #[cfg(target_arch = "x86_64")]
            std::arch::naked_asm!(
                "push rbp",
                "mov rbp, rsp",
                "mov r11d, {id}",
                "call {notes}",
                "pop rbp",
                #[cfg(target_os = "linux")]
                concat!("jmp tondo_real_", stringify!($name), "@PLT"),
                #[cfg(target_os = "macos")]
                concat!("jmp _tondo_real_", stringify!($name)),
                id = const id(stringify!($name)),
                notes = sym notes,
            );
            #[cfg(target_arch = "aarch64")]
            std::arch::naked_asm!(
                "stp x29, x30, [sp, #-16]!",
                "mov x29, sp",
                "movz w16, #{low}",
                "movk w16, #{high}, lsl #16",
                "bl {notes}",
                "ldp x29, x30, [sp], #16",
                #[cfg(target_os = "linux")]
                concat!("b tondo_real_", stringify!($name)),
                #[cfg(target_os = "macos")]
                concat!("b _tondo_real_", stringify!($name)),
                low = const id(stringify!($name)) & 0xffff,
                high = const id(stringify!($name)) >> 16,
                notes = sym notes,
            );
        }
    )*};
}

/// `left_noted` for the call whose number is in `r11` or `x16`, with its arguments kept.
#[unsafe(naked)]
unsafe extern "C" fn notes() {
    #[cfg(target_arch = "x86_64")]
    std::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rax",
        "push r9",
        "push r8",
        "push rcx",
        "push rdx",
        "push rsi",
        "push rdi",
        "sub rsp, 136",
        "movups [rsp], xmm0",
        "movups [rsp + 16], xmm1",
        "movups [rsp + 32], xmm2",
        "movups [rsp + 48], xmm3",
        "movups [rsp + 64], xmm4",
        "movups [rsp + 80], xmm5",
        "movups [rsp + 96], xmm6",
        "movups [rsp + 112], xmm7",
        "mov edi, r11d",
        "lea rsi, [rsp + 136]",
        "call {noted}",
        "movups xmm0, [rsp]",
        "movups xmm1, [rsp + 16]",
        "movups xmm2, [rsp + 32]",
        "movups xmm3, [rsp + 48]",
        "movups xmm4, [rsp + 64]",
        "movups xmm5, [rsp + 80]",
        "movups xmm6, [rsp + 96]",
        "movups xmm7, [rsp + 112]",
        "add rsp, 136",
        "pop rdi",
        "pop rsi",
        "pop rdx",
        "pop rcx",
        "pop r8",
        "pop r9",
        "pop rax",
        "pop rbp",
        "ret",
        noted = sym left_noted,
    );
    #[cfg(target_arch = "aarch64")]
    std::arch::naked_asm!(
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "sub sp, sp, #208",
        "stp x0, x1, [sp]",
        "stp x2, x3, [sp, #16]",
        "stp x4, x5, [sp, #32]",
        "stp x6, x7, [sp, #48]",
        "str x8, [sp, #64]",
        "stp q0, q1, [sp, #80]",
        "stp q2, q3, [sp, #112]",
        "stp q4, q5, [sp, #144]",
        "stp q6, q7, [sp, #176]",
        "mov w0, w16",
        "mov x1, sp",
        "bl {noted}",
        "ldp q0, q1, [sp, #80]",
        "ldp q2, q3, [sp, #112]",
        "ldp q4, q5, [sp, #144]",
        "ldp q6, q7, [sp, #176]",
        "ldp x0, x1, [sp]",
        "ldp x2, x3, [sp, #16]",
        "ldp x4, x5, [sp, #32]",
        "ldp x6, x7, [sp, #48]",
        "ldr x8, [sp, #64]",
        "add sp, sp, #208",
        "ldp x29, x30, [sp], #16",
        "ret",
        noted = sym left_noted,
    );
}

/// A call of a function that no recording has, by its number and its first arguments.
unsafe extern "C" fn left_noted(id: u32, arguments: *mut usize) {
    let Some(&name) = NAMES.iter().find(|name| self::id(name) == id) else { return };
    // Those that go in registers, as every one that is read here does.
    let arguments = unsafe { std::slice::from_raw_parts_mut(arguments, 6) };
    let here = here();
    if here == Here::Pass {
        return left_makes(name, arguments);
    }
    let error = unsafe { *errno() };
    let acts = inside(|| left_acts(name, arguments));
    unsafe { *errno() = error };
    if acts {
        leaves(id, name);
    }
}

/// The name that the program's C has of a call, whose checked one the C compiler writes
/// where `_FORTIFY_SOURCE` is on: `vdprintf` for `__vdprintf_chk`, `open` for `__open_2`.
fn written(name: &str) -> &str {
    let checked = name.strip_prefix("__").and_then(|name| name.strip_suffix("_chk").or(name.strip_suffix("_2")));
    checked.unwrap_or(name)
}

/// The program makes a call that no recording has: its run notes it, and its replay ends.
fn leaves(id: u32, name: &str) {
    match here() {
        Here::Pass => {}
        Here::Record => {
            let error = unsafe { *errno() };
            record(id, 0, &[]);
            // The program may be another after it, with the memory its last calls wait in.
            if name.starts_with("exec") {
                store(true);
            }
            unsafe { *errno() = error };
        }
        Here::Replay => {
            let name = written(name);
            replay(id, name, none_vec);
            ended(&format!("the program calls `{name}`, which a recording does not have"));
        }
    }
}

left_out! {
    acct adjtime aio_fsync aio_read aio_write backtrace_symbols_fd clock_settime daemon dprintf
    execl execle execlp forkpty initgroups lio_listio login login_tty logout logwtmp mount msgctl msgget
    msgrcv msgsnd openpty posix_openpt ptrace pututxline quotactl reboot sem_open sem_unlink
    semctl semget semop sethostname setpriority settimeofday shm_open shm_unlink shmat shmctl shmget
    syslog vdprintf vsyslog wordexp
}
#[cfg(target_os = "linux")]
left_out! {
    __dprintf_chk __mq_open_2 __syslog_chk __vdprintf_chk __vsyslog_chk addmntent adjtimex
    aio_fsync64 aio_read64 aio_write64 clock_adjtime closefrom delete_module fanotify_init
    fanotify_mark fsconfig fsmount fsopen fspick getpt init_module klogctl lckpwdf lio_listio64
    mount_setattr move_mount mq_getattr mq_notify mq_open mq_receive mq_send mq_setattr
    mq_timedreceive mq_timedsend mq_unlink name_to_handle_at ntp_adjtime open_by_handle_at open_tree
    openat2 pivot_root prlimit prlimit64 process_madvise process_mrelease process_vm_readv
    process_vm_writev pututline recvmmsg sched_setaffinity sched_setattr sched_setparam
    sched_setscheduler semtimedop sendmmsg setdomainname sethostid setmntent setns swapoff swapon
    tee tgkill umount umount2 updwtmp updwtmpx vhangup vmsplice
}
#[cfg(target_os = "macos")]
left_out! {
    acl_delete_def_file acl_set_fd acl_set_file acl_set_link_np aio_readv aio_writev chmodx_np
    connectx dbm_open dbopen exchangedata execvP fchmodx_np ffsctl fmount fremovefile fsctl
    mkdirx_np mkdtempat_np mkfifox_np mkostempsat_np mkpath_np mkpathat_np mkstemp_dprotected_np
    mkstempsat_np msgsys open_dprotected_np openat_dprotected_np openx_np proc_terminate removefile
    removefileat revoke semsys sendfile setattrlist setattrlistat shmsys undelete unmount
}

// macOS's own calls.

#[cfg(target_os = "macos")]
weak!("readdir_r");

/// The way the Rust library reads a directory on macOS, as some of its
/// versions do: an entry, and whether there was one.
#[cfg(target_os = "macos")]
#[unsafe(export_name = "tondo_rr_readdir_r")]
pub unsafe extern "C" fn readdir_r_wrapper(
    dir: *mut libc::DIR,
    entry: *mut libc::dirent,
    found: *mut *mut libc::dirent,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_readdir_r"]
        fn real(dir: *mut libc::DIR, entry: *mut libc::dirent, found: *mut *mut libc::dirent) -> c_int;
    }
    const ID: u32 = id("readdir_r");
    match here() {
        Here::Pass => unsafe { real(dir, entry, found) },
        Here::Record => {
            let result = inside(|| unsafe { real(dir, entry, found) });
            let mut there = u8::from(!unsafe { *found }.is_null());
            record(ID, result as i64, &[of(entry), of(&mut there)]);
            result
        }
        Here::Replay => {
            let mut there = 0u8;
            let result = replay(ID, "readdir_r", |_| vec![of(entry), of(&mut there)]);
            unsafe { *found = if there != 0 { entry } else { std::ptr::null_mut() } };
            result as c_int
        }
    }
}

#[cfg(target_os = "macos")]
wrap!(kqueue() -> c_int, |r| {
    if r >= 0 {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        registry.get_or_insert_with(Registry::default).instances.insert(r as c_int, r as c_int);
    }
    none(r)
});
#[cfg(target_os = "macos")]
wrap!(CCRandomGenerateBytes(bytes: *mut c_void, count: size_t) -> c_int, |r| [(bytes.cast::<u8>(), count)]);
#[cfg(target_os = "macos")]
wrap!(
    sysctl(name: *mut c_int, count: c_uint, old: *mut c_void, length: *mut size_t, new: *mut c_void, new_length: size_t) -> c_int,
    |r| [of(length), (old.cast::<u8>(), if length.is_null() { 0 } else { unsafe { *length } })]
);
#[cfg(target_os = "macos")]
wrap!(
    sysctlbyname(name: *const c_char, old: *mut c_void, length: *mut size_t, new: *mut c_void, new_length: size_t) -> c_int,
    |r| [of(length), (old.cast::<u8>(), if length.is_null() { 0 } else { unsafe { *length } })]
);
#[cfg(target_os = "macos")]
wrap!(confstr(name: c_int, buf: *mut c_char, length: size_t) -> size_t, |r| [(
    buf.cast::<u8>(),
    length.min(r.max(0) as usize)
)]);
#[cfg(target_os = "macos")]
wrap!(chflags(path: *const c_char, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(lchflags(path: *const c_char, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(fchflags(fd: c_int, flags: c_uint) -> c_int, |r| none(r));
wrap!(lchmod(path: *const c_char, mode: libc::mode_t) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(
    renameatx_np(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> c_int,
    |r| none(r)
);
#[cfg(target_os = "macos")]
wrap!(clonefile(from: *const c_char, to: *const c_char, flags: u32) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(
    clonefileat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: u32) -> c_int,
    |r| none(r)
);
#[cfg(target_os = "macos")]
wrap!(copyfile(from: *const c_char, to: *const c_char, state: *mut c_void, flags: u32) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(
    fsetattrlist(fd: c_int, list: *mut c_void, buffer: *mut c_void, size: size_t, options: c_ulong) -> c_int,
    |r| none(r)
);
#[cfg(target_os = "macos")]
wrap!(fclonefileat(from: c_int, dir: c_int, to: *const c_char, flags: u32) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(fcopyfile(from: c_int, to: c_int, state: *mut c_void, flags: u32) -> c_int, |r| none(r));
#[cfg(target_os = "macos")]
wrap!(copyfile_state_get(state: *mut c_void, flag: u32, out: *mut c_void) -> c_int, |r| [(
    out.cast::<u8>(),
    std::mem::size_of::<libc::off_t>()
)]);
#[cfg(target_os = "macos")]
wrap!(
    proc_pidinfo(pid: c_int, flavor: c_int, argument: u64, buffer: *mut c_void, size: c_int) -> c_int,
    |r| [filled(buffer, r, size.max(0) as usize)],
    |r| fits(r, size.max(0) as usize, "bytes")
);
#[cfg(target_os = "macos")]
wrap!(gethostuuid(id: *mut [u8; 16], wait: *const libc::timespec) -> c_int, |r| [of(id)]);

/// The registrations of a kqueue's changes, as this run makes them.
#[cfg(target_os = "macos")]
fn noted(kq: c_int, changes: *const libc::kevent, count: c_int) {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let registry = registry.get_or_insert_with(Registry::default);
    let kq = registry.instance(kq);
    for at in 0..count.max(0) as usize {
        let change = unsafe { changes.add(at).read_unaligned() };
        let key = (kq, change.ident, change.filter);
        if change.flags & libc::EV_DELETE != 0 {
            registry.filters.remove(&key);
        } else {
            registry.filters.insert(key, change.udata as usize);
        }
    }
}

/// The events a replay gives, with what this run registered for each
/// descriptor and filter: what a program registers may be an address,
/// as tokio's are, which another run has elsewhere.
#[cfg(target_os = "macos")]
fn given(kq: c_int, events: *mut libc::kevent, count: c_int) {
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(registry) = registry.as_ref() else { return };
    let kq = registry.instance(kq);
    for at in 0..count.max(0) as usize {
        let mut event = unsafe { events.add(at).read_unaligned() };
        if let Some(&udata) = registry.filters.get(&(kq, event.ident, event.filter)) {
            event.udata = udata as *mut c_void;
            unsafe { events.add(at).write_unaligned(event) };
        }
    }
}

#[cfg(target_os = "macos")]
weak!("kevent");

/// A kqueue's changes and events, in one call: the changes are noted
/// before the call, which may write its events over them, as mio's
/// receipts are.
#[cfg(target_os = "macos")]
#[unsafe(export_name = "tondo_rr_kevent")]
pub unsafe extern "C" fn kevent_wrapper(
    kq: c_int,
    changes: *const libc::kevent,
    change_count: c_int,
    events: *mut libc::kevent,
    event_count: c_int,
    timeout: *const libc::timespec,
) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_kevent"]
        fn real(
            kq: c_int,
            changes: *const libc::kevent,
            change_count: c_int,
            events: *mut libc::kevent,
            event_count: c_int,
            timeout: *const libc::timespec,
        ) -> c_int;
    }
    const ID: u32 = id("kevent");
    let size = std::mem::size_of::<libc::kevent>();
    let real = || unsafe { real(kq, changes, change_count, events, event_count, timeout) };
    match here() {
        Here::Pass => real(),
        Here::Record => {
            {
                let _outside = Outside::enter();
                noted(kq, changes, change_count);
            }
            let result = inside(real);
            let _outside = Outside::enter();
            record(ID, result as i64, &[(events.cast(), result.max(0) as usize * size)]);
            result
        }
        Here::Replay => {
            {
                let _outside = Outside::enter();
                noted(kq, changes, change_count);
            }
            let room = event_count.max(0) as usize;
            let result = replay(ID, "kevent", |r| vec![(events.cast::<u8>(), (r.max(0) as usize).min(room) * size)]);
            fits(result, room, "events");
            let result = result as c_int;
            let _outside = Outside::enter();
            given(kq, events, result);
            result
        }
    }
}
