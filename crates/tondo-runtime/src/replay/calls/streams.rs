//! C's own streams in a recorded run and in its replay (docs/decisions.md, "C's own
//! streams are the program's in a recording"). The C library makes a stream's calls to
//! the system by itself, where the linker sees none of them. So a stream that the
//! program opens there is one of its own making, as `fopencookie` and `funopen` give
//! them, whose bytes go through the wrappers of `open`, `read`, `write`, `lseek` and
//! `close`: a recording has them by those names, one for each buffer. The child of
//! `popen` starts by the wrapper of `posix_spawn`, and ends by `waitpid`'s. A program that
//! is neither recorded nor replayed has the C library's streams.

use super::*;
use libc::FILE;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::null_mut;

/// What one of these streams is of.
struct Stream {
    fd: c_int,
    /// A replay's, whose descriptor is only a number: where nothing is replayed, as in a
    /// thread of C's own or once the program ends, its calls do nothing.
    replayed: bool,
    way: Way,
    file: *mut FILE,
    /// In a replay, the path of one that only reads, and where the stream is in it.
    path: Option<CString>,
    at: i64,
    /// What it reads and writes in once it is of another file, as the library then makes it
    /// another than the one that the program gave.
    buffer: Vec<u8>,
    /// The child at its other end, of `popen`, or 0.
    child: libc::pid_t,
}

/// These streams that are open, each with its `Stream`.
static OPEN: std::sync::Mutex<BTreeMap<usize, usize>> = std::sync::Mutex::new(BTreeMap::new());

fn open_ones() -> std::sync::MutexGuard<'static, BTreeMap<usize, usize>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a stream is opened to do, as `fopen`'s mode says.
#[derive(Clone, Copy)]
struct Way {
    reads: bool,
    writes: bool,
    appends: bool,
    /// What `open` takes for it.
    flags: c_int,
}

impl Way {
    fn of(mode: *const c_char) -> Option<Way> {
        let mode = unsafe { CStr::from_ptr(mode) }.to_bytes();
        let (both, anew, closes) = Way::asks(mode);
        let first = mode.first().or(cfg!(target_env = "musl").then_some(&0))?;
        let (reads, writes, makes) = match first {
            0 => (false, true, libc::O_CREAT),
            b'r' => (true, both, 0),
            b'w' => (both, true, libc::O_CREAT | libc::O_TRUNC),
            b'a' => (both, true, libc::O_CREAT | libc::O_APPEND),
            _ => return None,
        };
        let mut flags = makes;
        flags |= match (reads, writes) {
            (true, true) => libc::O_RDWR,
            (true, false) => libc::O_RDONLY,
            _ => libc::O_WRONLY,
        };
        if anew {
            flags |= libc::O_EXCL;
        }
        if closes {
            flags |= libc::O_CLOEXEC;
        }
        Some(Way { reads, writes, appends: makes & libc::O_APPEND != 0, flags })
    }

    /// Whether a mode asks to read and write, for a file that is not there, and to close
    /// it in other programs.
    #[cfg(not(target_os = "macos"))]
    fn asks(mode: &[u8]) -> (bool, bool, bool) {
        (mode.contains(&b'+'), mode.contains(&b'x'), mode.contains(&b'e'))
    }

    /// macOS's library reads `b`, `+`, `b` and `x`, in this order, and nothing more.
    #[cfg(target_os = "macos")]
    fn asks(mode: &[u8]) -> (bool, bool, bool) {
        let past = |rest: &[u8], sign: u8| rest.first() == Some(&sign);
        let mut rest = &mode[1.min(mode.len())..];
        rest = &rest[past(rest, b'b') as usize..];
        let both = past(rest, b'+');
        rest = &rest[both as usize..];
        rest = &rest[(both && past(rest, b'b')) as usize..];
        (both, past(rest, b'x'), false)
    }
}

/// Whether a stream is left to the C library: one that glibc reads as wide characters, for
/// which it takes none of a program's own. A replay has it opened again to read, and ends
/// where it writes.
fn left(name: &str, first: usize, mode: *const c_char) -> bool {
    let left = wide() || cfg!(target_env = "gnu") && unsafe { CStr::from_ptr(mode) }.to_bytes().contains(&b',');
    if left {
        left_open(name, first, mode);
    }
    left
}

/// A stream that the C library opens, which the recording says where it writes (`leaves`).
fn left_open(name: &str, first: usize, mode: *const c_char) {
    if inside(|| left_acts(name, &mut [first, mode as usize, 0, 0, 0, 0])) {
        leaves(id(name), name);
    }
}

/// Whether a stream only prints, where the program's output goes or on its terminal. The C
/// library opens it, in a replay too, as what it prints shows there.
fn is_shown(path: *const c_char, mode: *const c_char) -> bool {
    !path.is_null()
        && [c"/dev/stdout", c"/dev/stderr", c"/dev/tty"].contains(&unsafe { CStr::from_ptr(path) })
        && Way::of(mode).is_some_and(|way| !way.reads)
}

/// A stream that C opens where no recording has its calls (`apart`).
fn apart(name: &str, first: usize, mode: *const c_char) {
    left_makes(name, &mut [first, mode as usize, 0, 0, 0, 0]);
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
std::arch::global_asm!(
    ".weak tondo_rr_wide",
    ".pushsection .data.rel.ro.tondo_wide, \"aw\"",
    ".balign 8",
    ".globl tondo_rr_is_wide",
    "tondo_rr_is_wide: .quad tondo_rr_wide",
    ".popsection",
);

/// Whether the program calls what reads or writes a stream as wide characters in glibc,
/// which ends the program where the stream is not the library's own. The linker says so.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn wide() -> bool {
    unsafe extern "C" {
        #[link_name = "tondo_rr_is_wide"]
        static WIDE: usize;
    }
    unsafe { std::ptr::read_volatile(&raw const WIDE) != 0 }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn wide() -> bool {
    false
}

#[cfg(target_os = "linux")]
mod own {
    use super::*;

    #[repr(C)]
    struct Functions {
        read: unsafe extern "C" fn(*mut c_void, *mut c_char, size_t) -> ssize_t,
        write: unsafe extern "C" fn(*mut c_void, *const c_char, size_t) -> ssize_t,
        seek: unsafe extern "C" fn(*mut c_void, *mut libc::off64_t, c_int) -> c_int,
        close: unsafe extern "C" fn(*mut c_void) -> c_int,
    }

    unsafe extern "C" {
        fn fopencookie(cookie: *mut c_void, mode: *const c_char, functions: Functions) -> *mut FILE;
        #[link_name = "__fpurge"]
        pub fn purge(file: *mut FILE);
    }

    unsafe extern "C" fn read(cookie: *mut c_void, buf: *mut c_char, count: size_t) -> ssize_t {
        unsafe { takes(cookie, buf.cast(), count) }
    }

    unsafe extern "C" fn write(cookie: *mut c_void, buf: *const c_char, count: size_t) -> ssize_t {
        let written = unsafe { gives(cookie, buf.cast(), count) };
        moved(unsafe { (*cookie.cast::<Stream>()).file }, written);
        // glibc takes a short count for an error, and asks for 0 where nothing was
        // written; musl takes only what is below 0 for one.
        if cfg!(target_env = "gnu") || written == count { written as ssize_t } else { -1 }
    }

    unsafe extern "C" fn seek(cookie: *mut c_void, at: *mut libc::off64_t, whence: c_int) -> c_int {
        let found = unsafe { moves(cookie, *at, whence) };
        if found < 0 {
            return -1;
        }
        unsafe { *at = found };
        0
    }

    pub fn make(cookie: *mut c_void, way: Way) -> *mut FILE {
        let mode = match (way.reads, way.writes, way.appends) {
            (true, false, _) => c"r",
            (true, true, false) => c"r+",
            (true, true, true) => c"a+",
            (_, _, true) => c"a",
            _ => c"w",
        };
        unsafe { fopencookie(cookie, mode.as_ptr(), Functions { read, write, seek, close: ends }) }
    }

    /// Where a `FILE` has its descriptor, and what is there of a stream of a program's
    /// own: glibc's `bits/types/struct_FILE.h` and musl's `stdio_impl.h`.
    const DESCRIPTOR: (usize, c_int) = if cfg!(target_env = "gnu") { (112, -2) } else { (120, -1) };

    /// Has `fileno` give the stream's descriptor, from a shared library too.
    pub fn names(file: *mut FILE, fd: c_int) {
        let at = unsafe { file.cast::<u8>().add(DESCRIPTOR.0).cast::<c_int>() };
        if unsafe { *at } == DESCRIPTOR.1 {
            unsafe { *at = fd };
        }
    }

    /// Has a stream do what `way` says from here on: both libraries have in its first
    /// word whether it reads no more, 4, writes no more, 8, or appends.
    pub fn turns(file: *mut FILE, way: Way, _: bool) {
        const APPENDS: c_int = if cfg!(target_env = "gnu") { 0x1000 } else { 128 };
        let flags = file.cast::<c_int>();
        let is = |flag, it: bool| if it { flag } else { 0 };
        let does = is(4, !way.reads) | is(8, !way.writes) | is(APPENDS, way.appends);
        unsafe { *flags = *flags & !(12 | APPENDS) | does };
    }

    /// glibc keeps where a stream is, if it knows, and moves it past what it writes only for
    /// a file of its own: after a write, `fseek` from there went as many bytes back.
    fn moved(file: *mut FILE, written: size_t) {
        const PLACE: usize = 144;
        if cfg!(target_env = "gnu") {
            let place = unsafe { file.cast::<u8>().add(PLACE).cast::<i64>() };
            unsafe { *place += if *place < 0 { 0 } else { written as i64 } };
        }
    }
}

#[cfg(target_os = "macos")]
mod own {
    use super::*;

    unsafe extern "C" {
        fn funopen(
            cookie: *const c_void,
            read: Option<unsafe extern "C" fn(*mut c_void, *mut c_char, c_int) -> c_int>,
            write: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int>,
            seek: Option<unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64>,
            close: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
        ) -> *mut FILE;
        #[link_name = "fpurge"]
        pub fn purge(file: *mut FILE) -> c_int;
    }

    unsafe extern "C" fn read(cookie: *mut c_void, buf: *mut c_char, count: c_int) -> c_int {
        unsafe { takes(cookie, buf.cast(), count.max(0) as size_t) as c_int }
    }

    // It asks again for what is left of a short count.
    unsafe extern "C" fn write(cookie: *mut c_void, buf: *const c_char, count: c_int) -> c_int {
        let written = unsafe { gives(cookie, buf.cast(), count.max(0) as size_t) };
        if written == 0 && count > 0 { -1 } else { written as c_int }
    }

    unsafe extern "C" fn seek(cookie: *mut c_void, at: i64, whence: c_int) -> i64 {
        unsafe { moves(cookie, at, whence) }
    }

    pub fn make(cookie: *mut c_void, _: Way) -> *mut FILE {
        // Of both, whichever it does now (`turns`).
        unsafe { funopen(cookie, Some(read), Some(write), Some(seek), Some(ends)) }
    }

    /// `fileno_wrapper` gives it there.
    pub fn names(_: *mut FILE, _: c_int) {}

    /// Has a stream do what `way` says from here on, by its flags, which macOS's `_stdio.h`
    /// has C read. What is not kept is what it had found of its file, as where it was in
    /// it. One of a descriptor that does not append by itself goes to the end to write.
    pub fn turns(file: *mut FILE, way: Way, named: bool) {
        const FLAGS: usize = 16;
        const OWNS_ITS_BUFFER: libc::c_short = 0x80;
        let does = match (way.reads, way.writes) {
            (true, true) => 0x10,
            (true, false) => 4,
            _ => 8,
        };
        let goes = if way.appends && !named { 0x100 } else { 0 };
        let flags = unsafe { file.cast::<u8>().add(FLAGS).cast::<libc::c_short>() };
        unsafe { *flags = *flags & OWNS_ITS_BUFFER | does | goes };
    }
}

/// Whether a call of the stream does nothing.
fn idle(stream: &Stream) -> bool {
    stream.replayed && here() == Here::Pass
}

/// Reads for a stream.
unsafe fn takes(cookie: *mut c_void, buf: *mut c_void, count: size_t) -> ssize_t {
    let stream = unsafe { &mut *cookie.cast::<Stream>() };
    let count = if idle(stream) {
        let Some(file) = again(stream) else {
            apart::cannot("reads a stream that it opened");
            unsafe { *errno() = libc::EBADF };
            return -1;
        };
        let _outside = Outside::enter();
        let count = unsafe { libc::pread(file.as_raw_fd(), buf, count, stream.at) };
        drop(file);
        count
    } else {
        unsafe { read::wrapper(stream.fd, buf, count) }
    };
    stream.at += count.max(0) as i64;
    count
}

/// The file of a stream in a replay, where the recording does not have what it reads: the
/// replay reads it again, as it does what C opens there, if the stream only reads one.
fn again(stream: &Stream) -> Option<std::fs::File> {
    let path = stream.path.as_ref()?;
    let _outside = Outside::enter();
    let flags = libc::O_NONBLOCK | libc::O_NOCTTY;
    let path = Path::new(OsStr::from_bytes(path.to_bytes()));
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    file.metadata().is_ok_and(|found| found.is_file()).then_some(file)
}

/// Writes for a stream all it is given, as the C library's own do, and says how much it
/// did before an error.
unsafe fn gives(cookie: *mut c_void, buf: *const c_void, count: size_t) -> size_t {
    let stream = unsafe { &*cookie.cast::<Stream>() };
    let mut written = 0;
    while written < count {
        let (at, left) = (unsafe { buf.byte_add(written) }, count - written);
        let part = match here() {
            // What the program printed as it ended shows in a replay too.
            Here::Pass if stream.replayed => {
                shown(stream.fd, [(at.cast_mut().cast(), left)]);
                left as ssize_t
            }
            // The stream is locked, and a thread of C that the program waits for may ask
            // for it too: it must not have the program's turn meanwhile (`waiting_inside`).
            Here::Record => {
                let _printing = printing("write", stream.fd as i64);
                let part = inside(|| unsafe { write::real(stream.fd, at, left) });
                let _outside = Outside::enter();
                record(id("write"), part as i64, &[]);
                part
            }
            _ => unsafe { write::wrapper(stream.fd, at, left) },
        };
        if part <= 0 {
            break;
        }
        written += part as usize;
    }
    written
}

unsafe fn moves(cookie: *mut c_void, at: i64, whence: c_int) -> i64 {
    let stream = unsafe { &mut *cookie.cast::<Stream>() };
    let found = if idle(stream) {
        let from = match whence {
            _ if stream.path.is_none() => None,
            libc::SEEK_SET => Some(0),
            libc::SEEK_CUR => Some(stream.at),
            _ => again(stream).and_then(|file| Some(file.metadata().ok()?.len() as i64)),
        };
        from.map(|from| from + at).filter(|at| *at >= 0).unwrap_or_else(|| {
            unsafe { *errno() = libc::ESPIPE };
            -1
        })
    } else {
        unsafe { lseek::wrapper(stream.fd, at, whence) }
    };
    if found >= 0 {
        stream.at = found;
    }
    found
}

unsafe extern "C" fn ends(cookie: *mut c_void) -> c_int {
    let stream = unsafe { Box::from_raw(cookie.cast::<Stream>()) };
    {
        let _outside = Outside::enter();
        open_ones().remove(&(stream.file as usize));
    }
    if idle(&stream) {
        return 0;
    }
    match unsafe { close::wrapper(stream.fd) } {
        // glibc's `fclose` waits for the child too, and the others' do not.
        0 if stream.child != 0 && cfg!(target_env = "gnu") => waited(stream.child),
        closed => closed,
    }
}

/// How the child of a stream ended.
fn waited(child: libc::pid_t) -> c_int {
    let mut status = 0;
    loop {
        if unsafe { waitpid::wrapper(child, &mut status, 0) } >= 0 {
            return status;
        }
        if unsafe { *errno() } != libc::EINTR {
            return -1;
        }
    }
}

/// A stream of `fd`, or none, as where no memory is left. It is of a `path`, or null.
fn stream(fd: c_int, way: Way, path: *const c_char) -> *mut FILE {
    let replayed = here() == Here::Replay;
    let outside = Outside::enter();
    let named = !path.is_null();
    let path = read_again(replayed, way, path);
    let new = Stream { fd, replayed, way, file: null_mut(), path, at: 0, buffer: Vec::new(), child: 0 };
    let cookie = Box::into_raw(Box::new(new));
    let file = own::make(cookie.cast(), way);
    if file.is_null() {
        drop(unsafe { Box::from_raw(cookie) });
        unsafe { *errno() = libc::ENOMEM };
        return file;
    }
    unsafe { (*cookie).file = file };
    open_ones().insert(file as usize, cookie as usize);
    // What is asked of the descriptor is in the recording.
    drop(outside);
    begins(unsafe { &mut *cookie }, named);
    file
}

/// The path of a stream that a replay may read again (`again`).
fn read_again(replayed: bool, way: Way, path: *const c_char) -> Option<CString> {
    (replayed && !way.writes && !path.is_null()).then(|| unsafe { CStr::from_ptr(path) }.into())
}

/// A stream begins on a file, as the library has it: by lines on a terminal, and at the end
/// from the start where it only appends in glibc, or appends at all on macOS to a file that
/// it opened (`named`), as `ftell` says.
fn begins(stream: &mut Stream, named: bool) {
    let (file, fd, way) = (stream.file, stream.fd, stream.way);
    own::turns(file, way, named);
    own::names(file, fd);
    let error = unsafe { *errno() };
    let by_lines = way.writes && unsafe { isatty::wrapper(fd) } == 1;
    if by_lines || !stream.buffer.is_empty() {
        let kind = if by_lines { libc::_IOLBF } else { libc::_IOFBF };
        let buffer = if stream.buffer.is_empty() { null_mut() } else { stream.buffer.as_mut_ptr().cast() };
        unsafe { libc::setvbuf(file, buffer, kind, stream.buffer.len()) };
    }
    if way.appends && (cfg!(target_os = "macos") && named || cfg!(target_env = "gnu") && !way.reads) {
        unsafe { lseek::wrapper(fd, 0, libc::SEEK_END) };
    }
    unsafe { *errno() = error };
}

/// A stream of a descriptor opened for it, which is closed where there is none.
fn made(fd: c_int, way: Way, path: *const c_char) -> *mut FILE {
    let file = stream(fd, way, path);
    if file.is_null() {
        let error = unsafe { *errno() };
        unsafe { close::wrapper(fd) };
        unsafe { *errno() = error };
    }
    file
}

fn invalid() -> *mut FILE {
    unsafe { *errno() = libc::EINVAL };
    null_mut()
}

weak!("fopen", "fdopen", "freopen", "tmpfile", "popen", "pclose");

/// Opens a stream, as the C library does.
#[unsafe(export_name = "tondo_rr_fopen")]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE {
    unsafe extern "C" {
        #[link_name = "tondo_real_fopen"]
        fn real(path: *const c_char, mode: *const c_char) -> *mut FILE;
    }
    if here() == Here::Pass {
        apart("fopen", path as usize, mode);
        return unsafe { real(path, mode) };
    }
    if is_shown(path, mode) || left("fopen", path as usize, mode) {
        return unsafe { real(path, mode) };
    }
    let Some(way) = Way::of(mode) else { return invalid() };
    match unsafe { open::wrapper(path, way.flags, 0o666) } {
        fd if fd < 0 => null_mut(),
        fd => made(fd, way, path),
    }
}

/// A stream of a descriptor the program has.
#[unsafe(export_name = "tondo_rr_fdopen")]
pub unsafe extern "C" fn fdopen(fd: c_int, mode: *const c_char) -> *mut FILE {
    unsafe extern "C" {
        #[link_name = "tondo_real_fdopen"]
        fn real(fd: c_int, mode: *const c_char) -> *mut FILE;
    }
    if here() == Here::Pass {
        apart("fdopen", fd as usize, mode);
        return unsafe { real(fd, mode) };
    }
    if left("fdopen", fd as usize, mode) {
        return unsafe { real(fd, mode) };
    }
    let Some(mut way) = Way::of(mode) else { return invalid() };
    let error = unsafe { *errno() };
    let flags = unsafe { fcntl::wrapper(fd, libc::F_GETFL, 0) };
    // musl asks nothing of the descriptor.
    let asks = !cfg!(target_env = "musl");
    if !asks {
        unsafe { *errno() = error };
    }
    if asks && flags < 0 {
        return null_mut();
    }
    let access = flags & libc::O_ACCMODE;
    if asks && (way.reads && access == libc::O_WRONLY || way.writes && access == libc::O_RDONLY) {
        return invalid();
    }
    if cfg!(target_os = "macos") {
        // Its library leaves the descriptor as it is, and goes to the end itself (`turns`).
        way.appends &= flags & libc::O_APPEND == 0;
    } else if way.appends && flags >= 0 && flags & libc::O_APPEND == 0 {
        unsafe { fcntl::wrapper(fd, libc::F_SETFL, (flags | libc::O_APPEND) as usize) };
    }
    // glibc takes no `e` here.
    if way.flags & libc::O_CLOEXEC != 0 && !cfg!(target_env = "gnu") {
        unsafe { fcntl::wrapper(fd, libc::F_SETFD, libc::FD_CLOEXEC as usize) };
    }
    stream(fd, way, null_mut())
}

/// Opens another file for a stream, which keeps its descriptor. One of the C library's is
/// the library's to open, and so are the standard ones; one of ours is not, wherever this
/// is called: glibc's own ends the program with it.
#[unsafe(export_name = "tondo_rr_freopen")]
pub unsafe extern "C" fn freopen(path: *const c_char, mode: *const c_char, file: *mut FILE) -> *mut FILE {
    unsafe extern "C" {
        #[link_name = "tondo_real_freopen"]
        fn real(path: *const c_char, mode: *const c_char, file: *mut FILE) -> *mut FILE;
    }
    let ours = open_ones().get(&(file as usize)).copied();
    let way = Way::of(mode);
    let ours = ours.map(|cookie| unsafe { &mut *(cookie as *mut Stream) });
    let Some(stream) = ours else {
        match here() {
            Here::Pass => apart("freopen", path as usize, mode),
            _ => left_open("freopen", path as usize, mode),
        }
        // musl's calls `fopen`, and takes from its stream all but what makes it one of ours.
        return inside(|| unsafe { real(path, mode, file) });
    };
    if idle(stream) {
        apart::cannot("calls `freopen` with a stream that it opened");
    }
    let fails = |stream: &mut Stream| {
        let error = unsafe { *errno() };
        if cfg!(target_env = "gnu") {
            // An older one keeps the stream, which may be given another file.
            unsafe { close::wrapper(std::mem::replace(&mut stream.fd, -1)) };
        } else {
            unsafe { libc::fclose(file) };
        }
        unsafe { *errno() = error };
        null_mut()
    };
    unsafe { libc::fflush(file) };
    let same = path.is_null();
    if !same || !cfg!(target_env = "musl") {
        unsafe { own::purge(file) };
    }
    let Some(way) = way else {
        invalid();
        return fails(stream);
    };
    // glibc opens the same file again, and so empties it, or begins at its start.
    let again = (same && cfg!(target_env = "gnu")).then(|| format!("/proc/self/fd/{}\0", stream.fd));
    let path = again.as_ref().map_or(path, |path| path.as_ptr().cast());
    if path.is_null() {
        if !keeps_its_file(stream.fd, way) {
            return fails(stream);
        }
        if cfg!(target_env = "musl") {
            // It reads and writes as it did.
            return file;
        }
        if way.flags & libc::O_TRUNC != 0 {
            unsafe { ftruncate::wrapper(stream.fd, 0) };
        }
    } else {
        if cfg!(target_os = "macos") {
            // Its library closes the one it had first, whose number the other takes.
            unsafe { close::wrapper(std::mem::replace(&mut stream.fd, -1)) };
        }
        let fd = unsafe { open::wrapper(path, way.flags, 0o666) };
        if fd < 0 {
            return fails(stream);
        }
        if stream.fd < 0 {
            stream.fd = fd;
        } else {
            unsafe { dup2::wrapper(fd, stream.fd) };
            unsafe { close::wrapper(fd) };
            if way.flags & libc::O_CLOEXEC != 0 {
                unsafe { fcntl::wrapper(stream.fd, libc::F_SETFD, libc::FD_CLOEXEC as usize) };
            }
        }
    }
    {
        let _outside = Outside::enter();
        let path = if same { stream.path.take() } else { read_again(stream.replayed, way, path) };
        (stream.way, stream.path, stream.at) = (way, path, 0);
        if !cfg!(target_env = "musl") {
            stream.buffer = vec![0; 4096];
        }
    }
    begins(stream, true);
    unsafe { libc::clearerr(file) };
    file
}

/// Has the file that a stream has be one that `way` opens again, as `freopen` with no path
/// does, if it can be.
#[cfg(target_os = "linux")]
fn keeps_its_file(fd: c_int, way: Way) -> bool {
    let keeps = way.flags & !(libc::O_CREAT | libc::O_EXCL | libc::O_TRUNC | libc::O_CLOEXEC);
    unsafe { fcntl::wrapper(fd, libc::F_SETFL, keeps as usize) >= 0 }
}

#[cfg(target_os = "macos")]
fn keeps_its_file(fd: c_int, way: Way) -> bool {
    let flags = unsafe { fcntl::wrapper(fd, libc::F_GETFL, 0) };
    if flags < 0 {
        return false;
    }
    let access = flags & libc::O_ACCMODE;
    if access != libc::O_RDWR && access != way.flags & libc::O_ACCMODE {
        unsafe { *errno() = libc::EBADF };
        return false;
    }
    let keeps = flags & !libc::O_APPEND | way.flags & libc::O_APPEND;
    if keeps != flags && unsafe { fcntl::wrapper(fd, libc::F_SETFL, keeps as usize) } < 0 {
        return false;
    }
    if !way.appends {
        unsafe { lseek::wrapper(fd, 0, libc::SEEK_SET) };
    }
    true
}

/// A stream of a file with no name. The recording has its descriptor.
#[unsafe(export_name = "tondo_rr_tmpfile")]
pub unsafe extern "C" fn tmpfile() -> *mut FILE {
    unsafe extern "C" {
        #[link_name = "tondo_real_tmpfile"]
        fn real() -> *mut FILE;
    }
    const ID: u32 = id("tmpfile");
    let way = Way { reads: true, writes: true, appends: false, flags: libc::O_RDWR };
    let fd = match here() {
        Here::Pass => return unsafe { real() },
        _ if left("tmpfile", 0, c"w+".as_ptr()) => return unsafe { real() },
        Here::Record => {
            // The library knows where such a file goes: its descriptor is copied.
            let fd = inside(|| unsafe {
                let made = real();
                if made.is_null() {
                    return -1;
                }
                let fd = libc::dup(libc::fileno(made));
                libc::fclose(made);
                fd
            });
            record(ID, fd as i64, &[]);
            fd
        }
        Here::Replay => replay(ID, "tmpfile", none_vec) as c_int,
    };
    if fd < 0 { null_mut() } else { made(fd, way, null_mut()) }
}

/// A stream of what a command prints, or of what it reads. What the child has of the
/// program's is what the C library leaves it: no other stream of `popen`, so that each
/// command sees the end of its own.
#[unsafe(export_name = "tondo_rr_popen")]
pub unsafe extern "C" fn popen(command: *const c_char, mode: *const c_char) -> *mut FILE {
    unsafe extern "C" {
        #[link_name = "tondo_real_popen"]
        fn real(command: *const c_char, mode: *const c_char) -> *mut FILE;
        #[cfg_attr(target_os = "macos", link_name = "environ")]
        static environ: *const *mut c_char;
    }
    let asked = unsafe { CStr::from_ptr(mode) }.to_bytes();
    let has = |one: u8| asked.contains(&one);
    // macOS's reads and writes the one stream, by a socket.
    let both = cfg!(target_os = "macos") && asked == b"r+";
    if here() == Here::Pass {
        makes("popen", &mut []);
        return unsafe { real(command, mode) };
    }
    if both {
        left_open("popen", 0, mode);
    }
    if both || left("popen", 0, mode) {
        return unsafe { real(command, mode) };
    }
    let takes = match asked.first() {
        // musl reads no further.
        Some(first) if cfg!(target_env = "musl") => b"rw".contains(first),
        _ if cfg!(target_os = "macos") => matches!(asked, b"r" | b"w"),
        _ => has(b'r') != has(b'w') && !(cfg!(target_env = "gnu") && asked.iter().any(|one| !b"rwe".contains(one))),
    };
    if !takes {
        return invalid();
    }
    let reads = asked[0] == b'r' || !cfg!(target_env = "musl") && has(b'r');
    let Some([ours, theirs]) = ends_of_a_pipe(reads) else { return null_mut() };
    let others: Vec<c_int> = {
        let open = open_ones();
        let streams = open.values().map(|cookie| unsafe { &*(*cookie as *const Stream) });
        streams.filter(|stream| stream.child != 0).map(|stream| stream.fd).collect()
    };
    let mut child = 0;
    let error = unsafe {
        let mut actions = std::mem::zeroed();
        libc::posix_spawn_file_actions_init(&mut actions);
        let to = c_int::from(reads);
        libc::posix_spawn_file_actions_adddup2(&mut actions, theirs, to);
        for other in others.into_iter().filter(|other| *other != to) {
            libc::posix_spawn_file_actions_addclose(&mut actions, other);
        }
        // glibc's takes a command that starts as an option for one.
        let start: &[_] = if cfg!(target_env = "gnu") { &[c"sh", c"-c", c"--"] } else { &[c"sh", c"-c"] };
        let start = start.iter().map(|word| word.as_ptr().cast_mut());
        let arguments: Vec<*mut c_char> = start.chain([command.cast_mut(), null_mut()]).collect();
        let shell = c"/bin/sh".as_ptr();
        let error = posix_spawn::wrapper(&mut child, shell, &actions, std::ptr::null(), arguments.as_ptr(), environ);
        libc::posix_spawn_file_actions_destroy(&mut actions);
        close::wrapper(theirs);
        error
    };
    if error != 0 {
        unsafe { close::wrapper(ours) };
        unsafe { *errno() = error };
        return null_mut();
    }
    if !has(b'e') {
        unsafe { fcntl::wrapper(ours, libc::F_SETFD, 0) };
    }
    let flags = if reads { libc::O_RDONLY } else { libc::O_WRONLY };
    let file = made(ours, Way { reads, writes: !reads, appends: false, flags }, null_mut());
    if let Some(cookie) = open_ones().get(&(file as usize)) {
        unsafe { (*(*cookie as *mut Stream)).child = child };
    }
    file
}

/// The two ends of a pipe, the program's and its child's, which no other program that
/// starts meanwhile has. The child's is not the descriptor it is to be in the child: as
/// that one, it would close there.
fn ends_of_a_pipe(reads: bool) -> Option<[c_int; 2]> {
    let mut ends = [0; 2];
    #[cfg(target_os = "linux")]
    let made = unsafe { pipe2::wrapper(&mut ends, libc::O_CLOEXEC) };
    #[cfg(target_os = "macos")]
    let made = unsafe {
        let made = pipe::wrapper(&mut ends);
        if made == 0 {
            for end in ends {
                fcntl::wrapper(end, libc::F_SETFD, libc::FD_CLOEXEC as usize);
            }
        }
        made
    };
    if made != 0 {
        return None;
    }
    let [ours, mut theirs] = if reads { ends } else { [ends[1], ends[0]] };
    if theirs == c_int::from(reads) {
        let higher = unsafe { fcntl::wrapper(theirs, libc::F_DUPFD_CLOEXEC, 3) };
        let error = unsafe { *errno() };
        unsafe { close::wrapper(theirs) };
        if higher < 0 {
            unsafe { close::wrapper(ours) };
            unsafe { *errno() = error };
            return None;
        }
        theirs = higher;
    }
    Some([ours, theirs])
}

/// Closes a stream of `popen` and says how its command ended.
#[unsafe(export_name = "tondo_rr_pclose")]
pub unsafe extern "C" fn pclose(file: *mut FILE) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_pclose"]
        fn real(file: *mut FILE) -> c_int;
    }
    let child = open_ones().get(&(file as usize)).map_or(0, |cookie| {
        let stream = unsafe { &mut *(*cookie as *mut Stream) };
        std::mem::take(&mut stream.child)
    });
    if child == 0 {
        return unsafe { real(file) };
    }
    unsafe { libc::fclose(file) };
    waited(child)
}

/// The names glibc gives them for a file's offset of 64 bits, which here it always has.
#[cfg(target_os = "linux")]
mod wide_offsets {
    use super::*;

    #[unsafe(export_name = "tondo_rr_fopen64")]
    pub unsafe extern "C" fn fopen64(path: *const c_char, mode: *const c_char) -> *mut FILE {
        unsafe { fopen(path, mode) }
    }

    #[unsafe(export_name = "tondo_rr_freopen64")]
    pub unsafe extern "C" fn freopen64(path: *const c_char, mode: *const c_char, file: *mut FILE) -> *mut FILE {
        unsafe { freopen(path, mode, file) }
    }

    #[unsafe(export_name = "tondo_rr_tmpfile64")]
    pub unsafe extern "C" fn tmpfile64() -> *mut FILE {
        unsafe { tmpfile() }
    }
}

#[cfg(target_os = "macos")]
weak!("fileno");

/// The descriptor of a stream, which macOS's own does not know of one of ours.
#[cfg(target_os = "macos")]
#[unsafe(export_name = "tondo_rr_fileno")]
pub unsafe extern "C" fn fileno(file: *mut FILE) -> c_int {
    unsafe extern "C" {
        #[link_name = "tondo_real_fileno"]
        fn real(file: *mut FILE) -> c_int;
    }
    let ours = open_ones().get(&(file as usize)).copied();
    match ours {
        Some(cookie) => unsafe { (*(cookie as *const Stream)).fd },
        None => unsafe { real(file) },
    }
}
