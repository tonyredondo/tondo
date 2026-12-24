//! The console (docs/refactor.md, phase 5): standard output, an ordered buffer
//! delivered when it fills, at a line when it is a terminal, and as the
//! program ends.

use super::tasks::out_of_tondo;
use super::*;
use std::sync::atomic::AtomicU64;

/// Standard output. `print` and `println` append to this ordered buffer
/// (std.console); it is delivered when it fills, at every line when stdout
/// is a terminal or the program a debug build, by `flush`, and when the
/// program ends, so programs never need to flush.
pub(crate) struct Output {
    pub(crate) buffer: Vec<u8>,
    /// With a region drawn, what the output did not take of a delivery that
    /// waits for no reader (`flush_stdout_ready`), as it is to be written:
    /// it goes before what clears the region. With none it goes back to the
    /// buffer, so that no other delivery looks here.
    pub(crate) late: Vec<u8>,
    /// Whether stdout is a terminal, decided on first use.
    terminal: Option<bool>,
    /// The first delivery failure nobody has observed yet. Output written
    /// after a failure is dropped.
    failed: Option<std::io::ErrorKind>,
    /// The live region at the bottom of a terminal (std.cli): the text of
    /// each of its parts, in the order they came, by number.
    region: Vec<(u64, String)>,
    /// The lines of it on the screen now: what a write clears first.
    drawn: usize,
    /// Whether the cursor is in the middle of a line the program wrote, as
    /// a question's prompt, below which no region is drawn until it ends.
    open: bool,
}

pub(crate) static STDOUT: Mutex<Output> = Mutex::new(Output::new());
pub(crate) const STDOUT_FLUSH_THRESHOLD: usize = 64 * 1024;

impl Output {
    const fn new() -> Output {
        Output {
            buffer: Vec::new(),
            late: Vec::new(),
            terminal: None,
            failed: None,
            region: Vec::new(),
            drawn: 0,
            open: false,
        }
    }

    pub(crate) fn deliver(&mut self) {
        if self.has_region() {
            return self.redraw();
        }
        let bytes = std::mem::take(&mut self.buffer);
        self.write(bytes);
    }

    /// Whether nothing is left to deliver.
    pub(crate) fn is_empty(&self) -> bool {
        self.buffer.is_empty() && self.late.is_empty()
    }

    fn has_region(&self) -> bool {
        self.drawn > 0 || (!self.region.is_empty() && self.terminal == Some(true))
    }

    /// Delivers to `fd`, the standard output, what it takes without waiting
    /// for its reader. The rest stays, first in order, for the next
    /// delivery, which also meets the failure if there is one. Where the
    /// system has no write that does not wait, `asking` first does
    /// (`write_asking`).
    fn deliver_ready(&mut self, fd: i32, asking: bool) {
        if self.failed.is_some() || self.is_empty() {
            return;
        }
        let mut bytes = if self.has_region() { self.redrawn() } else { std::mem::take(&mut self.buffer) };
        bytes.drain(..write_ready(fd, &bytes, asking));
        if !bytes.is_empty() {
            say_it_waits();
        }
        match self.drawn {
            0 => self.buffer = bytes,
            _ => self.late = bytes,
        }
    }

    fn write(&mut self, bytes: Vec<u8>) {
        if self.failed.is_none() && !bytes.is_empty() {
            let mut stdout = std::io::stdout().lock();
            if let Err(error) = stdout.write_all(&bytes).and_then(|()| stdout.flush()) {
                self.failed = Some(error.kind());
            }
        }
    }

    /// Delivers what waits and draws the region below it, in one write so
    /// that nothing flickers: the region drawn before goes first, and comes
    /// back only below a whole line, not after a prompt. Apart from the
    /// deliveries of a program with no region, which would save registers
    /// for it.
    #[inline(never)]
    fn redraw(&mut self) {
        let bytes = self.redrawn();
        self.write(bytes);
    }

    fn redrawn(&mut self) -> Vec<u8> {
        let mut bytes = self.cleared();
        if !self.buffer.is_empty() {
            self.open = self.buffer.last() != Some(&b'\n');
            bytes.append(&mut self.buffer);
        }
        if !self.open && !self.region.is_empty() {
            let columns = super::terminal::size().map_or(80, |(columns, _)| columns as usize);
            let lines: Vec<String> = self
                .region
                .iter()
                .flat_map(|(_, text)| text.lines())
                .map(|line| clipped(line, columns.saturating_sub(1).max(1)))
                .collect();
            self.drawn = lines.len();
            bytes.extend_from_slice(lines.join("\n").as_bytes());
        }
        bytes
    }

    /// What takes the region off the screen, leaving the cursor where it
    /// started, after what is left to write of it.
    fn cleared(&mut self) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.late);
        if self.drawn > 1 {
            bytes.extend_from_slice(format!("\r\x1b[{}A", self.drawn - 1).as_bytes());
        }
        if self.drawn > 0 {
            bytes.extend_from_slice(b"\r\x1b[J");
        }
        self.drawn = 0;
        bytes
    }
}

/// A line of the region, cut to `room` columns of the terminal, its styles'
/// codes kept and closed.
fn clipped(line: &str, room: usize) -> String {
    let (mut out, mut used, mut escaping, mut styled) = (String::new(), 0, false, false);
    for c in line.chars() {
        if escaping {
            escaping = c != 'm';
        } else if c == '\x1b' {
            escaping = true;
            styled = true;
        } else {
            let wide = super::text::columns(c);
            if used + wide > room {
                break;
            }
            used += wide;
        }
        out.push(c);
    }
    if styled {
        out.push_str("\x1b[0m");
    }
    out
}

/// The parts of the live region, which ends a part when its value goes
/// (std.cli's `Live` and progress).
pub(crate) struct RegionPart(u64);

static PARTS: AtomicU64 = AtomicU64::new(1);

/// A new part of the live region, empty until shown.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_region_new() -> *mut super::native::NativeObject {
    super::native::new(RegionPart(PARTS.fetch_add(1, Ordering::Relaxed)))
}

/// Shows `text` as the part: on a terminal at once, in place, and
/// elsewhere only when it ends.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_region_show(part: *mut super::native::NativeObject, text: *const Str) {
    let Some(&RegionPart(id)) = super::native::get::<RegionPart>(part) else { return };
    let text = String::from_utf8_lossy(unsafe { str_bytes(&text) }).into_owned();
    out_of_tondo(|| {
        let mut out = stdout();
        out.on_terminal();
        match out.region.iter_mut().find(|(known, _)| *known == id) {
            Some((_, shown)) => *shown = text,
            None => out.region.push((id, text)),
        }
        if out.terminal == Some(true) {
            out.redraw();
        }
    })
}

/// Ends the part, its last text written above the region, and to the
/// output when it is no terminal.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_region_end(part: *mut super::native::NativeObject) {
    if let Some(&RegionPart(id)) = super::native::get::<RegionPart>(part) {
        out_of_tondo(|| end_part(&mut stdout(), id));
    }
}

fn end_part(out: &mut Output, id: u64) {
    let Some(at) = out.region.iter().position(|(known, _)| *known == id) else { return };
    let (_, text) = out.region.remove(at);
    out.last_text(&text);
    out.deliver();
}

impl Drop for RegionPart {
    fn drop(&mut self) {
        // As the program ends the region may be another's to finish.
        out_of_tondo(|| {
            if let Some(mut out) = try_stdout() {
                end_part(&mut out, self.0);
            }
        })
    }
}

/// Draws the region again, as at a new size of the terminal.
pub(crate) fn region_redraw() {
    out_of_tondo(|| {
        let mut out = stdout();
        if !out.region.is_empty() && out.terminal == Some(true) {
            out.redraw();
        }
    })
}

/// Before a prompt reads a line: the cursor is at its end, and the region
/// comes back below the line typed once it is read.
pub(crate) fn region_read() {
    out_of_tondo(|| {
        let mut out = stdout();
        if out.open && !out.region.is_empty() {
            out.open = false;
            out.redraw();
        }
    })
}

/// Writes what a part of the region last showed as the program ends, a
/// panic too, with the cursor below it: no screen is left half drawn. The
/// report of a crash may come after it, so it waits for the output's reader
/// only as `flush_before_errors` does, and the rest goes as the program ends.
pub(crate) fn region_finish() {
    let Some(mut out) = try_stdout() else { return };
    let parts = std::mem::take(&mut out.region);
    if parts.is_empty() {
        return;
    }
    parts.iter().for_each(|(_, text)| out.last_text(text));
    match errors_come_after() {
        true => out.deliver(),
        false => out.deliver_ready(libc::STDOUT_FILENO, true),
    }
}

/// Before standard error writes on a terminal: the region leaves the
/// screen, and comes back below what it wrote.
pub(crate) fn region_around(write: impl FnOnce()) {
    let Some(mut out) = try_stdout() else { return write() };
    if out.drawn == 0 {
        drop(out);
        return write();
    }
    let cleared = out.cleared();
    out.write(cleared);
    write();
    out.redraw();
}

pub(crate) fn stdout() -> std::sync::MutexGuard<'static, Output> {
    STDOUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// The standard output, unless another holds it.
pub(crate) fn try_stdout() -> Option<std::sync::MutexGuard<'static, Output>> {
    match STDOUT.try_lock() {
        Ok(out) => Some(out),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

impl Output {
    fn on_terminal(&mut self) -> bool {
        *self.terminal.get_or_insert_with(|| std::io::IsTerminal::is_terminal(&std::io::stdout()))
    }

    /// Whether `bytes`, once printed, are delivered at once. A test's output
    /// must survive a crash, so a test build delivers it as it comes; a debug
    /// or live build's goes at every line, as to a terminal, for the tool
    /// that reads it.
    fn goes_out(&mut self, bytes: &[u8], newline: bool) -> bool {
        let lines = self.on_terminal() || debugger::built() || live::on();
        self.buffer.len() + bytes.len() + newline as usize >= STDOUT_FLUSH_THRESHOLD
            || (lines && (newline || bytes.contains(&b'\n')))
            || testing::ACTIVE.load(Ordering::Relaxed)
    }

    fn append(&mut self, bytes: &[u8], newline: bool) {
        self.buffer.extend_from_slice(bytes);
        if newline {
            self.buffer.push(b'\n');
        }
    }

    /// The last text of a part of the region, which ends.
    fn last_text(&mut self, text: &str) {
        if !text.is_empty() {
            self.append(text.as_bytes(), true);
        }
    }
}

/// Prints `bytes`, out of Tondo code, as it may wait for the output's reader.
pub(crate) fn console_append(bytes: &[u8]) {
    let mut out = stdout();
    let goes_out = out.goes_out(bytes, false);
    out.append(bytes, false);
    match goes_out {
        true => out.deliver(),
        false => say_it_waits(),
    }
}

/// Prints `bytes` when that only adds them to the buffer, which waits for
/// nothing; otherwise prints nothing and gives false.
pub(crate) fn console_gather(bytes: &[u8], newline: bool) -> bool {
    let Some(mut out) = try_stdout() else { return false };
    if out.goes_out(bytes, newline) {
        return false;
    }
    out.append(bytes, newline);
    say_it_waits();
    true
}

/// Output is waiting in the buffer: a program with nothing left to do lets it go.
pub(crate) static STDOUT_WAITS: AtomicBool = AtomicBool::new(false);

/// Said under the output's lock, after what a thread that delivers said under
/// it (`flush_stdout_idle`), which whoever reads this sees too.
fn say_it_waits() {
    STDOUT_WAITS.store(true, Ordering::Release);
}

/// Whether there is output to deliver, which says so once.
pub(crate) fn stdout_waits() -> bool {
    STDOUT_WAITS.swap(false, Ordering::SeqCst)
}

/// Delivers pending output, waiting for its reader out of Tondo code.
pub fn flush_stdout() {
    out_of_tondo(|| stdout().deliver());
}

/// Delivers what the program wrote before something goes to standard error,
/// as an error it prints or the report of its panic. Where the two meet it
/// waits for the output's reader, so that each keeps its place, and gives
/// true. Where they are two files no order shows, and the errors do not wait
/// for a reader of the output's, nor for who holds it: it delivers what the
/// output takes at once, and the rest goes later.
pub(crate) fn flush_before_errors() -> bool {
    if try_stdout().is_some_and(|out| out.is_empty() && out.drawn == 0) {
        return false;
    }
    if errors_come_after() {
        flush_stdout();
        return true;
    }
    if let Some(mut out) = try_stdout() {
        out.deliver_ready(libc::STDOUT_FILENO, true);
    }
    false
}

/// Whether what goes to standard error waits for the output before it: the
/// two are one file, as one pipe with `2>&1`, or a terminal, however each was
/// opened. Asked for each write, as C may put another file at either. And in
/// a run that is recorded or replayed, whose writes have as many bytes in the
/// one as in the other. A signal's handler asks too.
pub(crate) fn errors_come_after() -> bool {
    let file = |fd| {
        let mut about: libc::stat = unsafe { std::mem::zeroed() };
        (unsafe { libc::fstat(fd, &mut about) } == 0).then_some((about.st_dev, about.st_ino))
    };
    let (out, errors) = (libc::STDOUT_FILENO, libc::STDERR_FILENO);
    super::replay::on()
        || file(out).is_some_and(|out| file(errors) == Some(out))
        || unsafe { libc::isatty(out) == 1 && libc::isatty(errors) == 1 }
}

/// Delivers what the program wrote as its last worker stops, which goes on:
/// what the output takes without waiting for its reader goes at once, and a
/// thread of the runtime, one at a time, waits with the rest. That one gets
/// to all there is once it has the output's lock, and says that it is done
/// before it lets the lock go: what is written later is told again. A run
/// that is recorded or replayed has its worker wait, for the same bytes at
/// each delivery in both.
pub(crate) fn flush_stdout_idle() {
    static HANDED: AtomicBool = AtomicBool::new(false);
    if super::replay::on() {
        return flush_stdout();
    }
    if HANDED.load(Ordering::SeqCst) {
        return;
    }
    // None behind a write that waits for the reader: the thread waits for it.
    if let Some(mut out) = stdout_unless_full(libc::STDOUT_FILENO) {
        match out.failed {
            Some(_) => out.deliver(),
            None => out.deliver_ready(libc::STDOUT_FILENO, true),
        }
        STDOUT_WAITS.store(false, Ordering::SeqCst);
        if out.is_empty() {
            return;
        }
    }
    if HANDED.swap(true, Ordering::SeqCst) {
        return;
    }
    let rest = || {
        let mut out = stdout();
        out.deliver();
        HANDED.store(false, Ordering::SeqCst);
    };
    if super::tasks::try_spawn_thread(Some(64 * 1024), rest).is_err() {
        HANDED.store(false, Ordering::SeqCst);
        flush_stdout();
    }
}

/// `flush_stdout` in parts, with `taken` called after each: whoever waits for
/// this knows a slow reader from one that takes nothing. A recorded run whose
/// end keeps the output for good (`replay::keeps_the_output`) has nothing here
/// that its recording has.
pub(crate) fn flush_by_parts(taken: impl Fn()) {
    let mut out = loop {
        if !super::replay::on() {
            break stdout();
        }
        if let Some(out) = try_stdout() {
            break out;
        }
        if super::replay::keeps_the_output() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let bytes = if out.has_region() { out.redrawn() } else { std::mem::take(&mut out.buffer) };
    for part in bytes.chunks(4096) {
        out.write(part.to_vec());
        taken();
    }
}

/// Delivers what the program printed before a task of it stops at a
/// breakpoint, as far as the output takes it without waiting for its reader:
/// that may be the tool that waits for the stop. Nothing in a run that is
/// recorded or replayed: the program's own next write would then have fewer
/// bytes than in the other, where no stop came there.
pub(crate) fn flush_stdout_ready() {
    if super::replay::on() {
        return;
    }
    if let Some(mut out) = stdout_unless_full(libc::STDOUT_FILENO) {
        out.deliver_ready(libc::STDOUT_FILENO, false);
    }
}

/// The standard output, `fd`, once whoever holds it lets it go: a thread that
/// appends or writes does in a moment, unless its write waits for a reader,
/// when the output takes no more. What it holds then goes before the rest,
/// and the rest with the next delivery. Nothing wakes this wait, so it asks
/// at a pace; its cap bounds a holder that waits for something else.
fn stdout_unless_full(fd: i32) -> Option<std::sync::MutexGuard<'static, Output>> {
    const CAP: std::time::Duration = std::time::Duration::from_secs(1);
    let asked = std::time::Instant::now();
    loop {
        if let Some(out) = try_stdout() {
            return Some(out);
        }
        let mut takes = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
        if unsafe { libc::poll(&mut takes, 1, 0) } == 0 || asked.elapsed() > CAP {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
}

/// Writes what `fd` takes of `bytes` without waiting for its reader, and says
/// how much. Not by asking `poll` before each write: another writer of the
/// same pipe may fill it in between, and the write then waits. Nor by the
/// flag of `fd` itself, which every process with that output shares: a pipe
/// or a terminal is opened again, for a flag of its own, or, where it may not
/// be, as one another user made, the write alone is told not to wait. What
/// allows neither, as a pipe or a socket on macOS, takes nothing here, or
/// what `asking` first gives. A file has no reader to wait for.
fn write_ready(fd: i32, bytes: &[u8], asking: bool) -> usize {
    use std::os::fd::AsRawFd;
    let mut about: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut about) } != 0 {
        return 0;
    }
    let kind = about.st_mode & libc::S_IFMT;
    let own = (kind == libc::S_IFIFO || kind == libc::S_IFCHR).then(|| opened_again(fd));
    if asking && cfg!(not(target_os = "linux")) && kind != libc::S_IFREG && !matches!(own, Some(Some(_))) {
        return write_asking(fd, bytes);
    }
    let mut written = 0;
    while written < bytes.len() {
        let left = &bytes[written..];
        let (at, length) = (left.as_ptr().cast::<libc::c_void>(), left.len());
        let count = match &own {
            Some(Some(own)) => unsafe { libc::write(own.as_raw_fd(), at, length) },
            Some(None) => write_alone_ready(fd, left),
            None if kind == libc::S_IFSOCK => send_ready(fd, left),
            None => unsafe { libc::write(fd, at, length) },
        };
        match count {
            1.. => written += count as usize,
            0 => break,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    written
}

/// Writes what `fd` takes of `bytes`, asking it before each part, no larger
/// than what has room where it says that it takes more, and says how much:
/// for a system with no write that does not wait. Another writer of the same
/// pipe may fill it in between, and the write then waits as any does. It
/// only calls the system, as a signal's handler may.
pub(crate) fn write_asking(fd: i32, bytes: &[u8]) -> usize {
    let mut about: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut about) } != 0 {
        return 0;
    }
    // A slow terminal of macOS says so with room for some hundred bytes.
    let part = if about.st_mode & libc::S_IFMT == libc::S_IFCHR { 64 } else { libc::PIPE_BUF };
    let mut written = 0;
    while written < bytes.len() {
        let mut takes = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
        let left = &bytes[written..];
        let count = match unsafe { libc::poll(&mut takes, 1, 0) } {
            1 if takes.revents & libc::POLLOUT != 0 => unsafe {
                libc::write(fd, left.as_ptr().cast(), left.len().min(part))
            },
            asked => asked.min(0) as isize,
        };
        match count {
            1.. => written += count as usize,
            0 => break,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    written
}

/// One send to the socket `fd` that does not wait, where the system has it:
/// macOS takes `MSG_DONTWAIT` and waits for the reader all the same.
#[cfg(target_os = "linux")]
fn send_ready(fd: i32, bytes: &[u8]) -> isize {
    unsafe { libc::send(fd, bytes.as_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) }
}

#[cfg(not(target_os = "linux"))]
fn send_ready(fd: i32, bytes: &[u8]) -> isize {
    write_alone_ready(fd, bytes)
}

/// The pipe or terminal of `fd` opened again, with a flag of its own not to
/// wait: by its descriptor's path on Linux, and elsewhere, where that path
/// gives the same opening, a terminal by its name.
fn opened_again(fd: i32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    #[cfg(target_os = "linux")]
    let path = std::ffi::CString::new(format!("/proc/self/fd/{fd}")).ok()?;
    #[cfg(not(target_os = "linux"))]
    let path = {
        let mut name = [0; 256];
        if unsafe { libc::ttyname_r(fd, name.as_mut_ptr(), name.len()) } != 0 {
            return None;
        }
        unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_owned()
    };
    let flags = libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    let own = unsafe { libc::open(path.as_ptr(), flags) };
    (own >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(own) })
}

/// One write to `fd` that does not wait, where the system has it: -1 where
/// it does not.
#[cfg(target_os = "linux")]
fn write_alone_ready(fd: i32, bytes: &[u8]) -> isize {
    let part = libc::iovec { iov_base: bytes.as_ptr().cast_mut().cast(), iov_len: bytes.len() };
    unsafe { libc::syscall(libc::SYS_pwritev2, fd, &part, 1, -1_i64, -1_i64, libc::RWF_NOWAIT) as isize }
}

#[cfg(not(target_os = "linux"))]
fn write_alone_ready(_: i32, _: &[u8]) -> isize {
    // Not a signal's end of a call, which would be tried again.
    unsafe { *libc::__error() = libc::ENOTSUP };
    -1
}

/// The first failure to deliver standard output since the last call.
pub(crate) fn stdout_failure() -> std::io::Result<()> {
    stdout().failed.take().map_or(Ok(()), |kind| Err(kind.into()))
}

/// Delivers pending output when the program ends. A failure nobody observed
/// is reported on stderr and makes the process exit with status 1.
pub fn finish_stdout() -> Option<i32> {
    let failed = io::finish();
    let late = out_of_tondo(|| {
        let mut out = stdout();
        out.deliver();
        out.failed.take()
    });
    let kind = failed.or(late)?;
    let variant = match kind {
        std::io::ErrorKind::NotConnected | std::io::ErrorKind::BrokenPipe => "Closed",
        std::io::ErrorKind::InvalidData => "InvalidData",
        _ => "Host",
    };
    let _ = writeln!(std::io::stderr(), "error: standard output: io.IoError.{variant}");
    Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const CLOSED: &str = "a pipe that may not be opened again";

    /// Reads what is there now.
    fn there(from: &mut std::fs::File) -> Vec<u8> {
        let mut bytes = vec![0; 1 << 20];
        unsafe { libc::fcntl(from.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        let mut all = Vec::new();
        while let Ok(count @ 1..) = from.read(&mut bytes) {
            all.extend_from_slice(&bytes[..count]);
        }
        all
    }

    /// Both ends of an output nobody reads: a pipe, one that may not be
    /// opened again, as another user's, a socket, and a terminal that passes
    /// bytes as they are.
    fn outputs() -> Vec<(&'static str, std::fs::File, OwnedFd)> {
        let (mut pipe, mut closed, mut socket, mut terminal) = ([0; 2], [0; 2], [0; 2], [0; 2]);
        unsafe {
            assert_eq!(libc::pipe(pipe.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(closed.as_mut_ptr()), 0);
            // macOS has no such pipe: there, none may be opened again.
            #[cfg(target_os = "linux")]
            assert_eq!(libc::fchmod(closed[1], 0), 0);
            assert_eq!(libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, socket.as_mut_ptr()), 0);
            let mut raw: libc::termios = std::mem::zeroed();
            libc::cfmakeraw(&mut raw);
            let [reader, writer] = &mut terminal;
            // Linux takes it to read, macOS to write.
            let raw = std::ptr::from_mut(&mut raw);
            assert_eq!(libc::openpty(reader, writer, std::ptr::null_mut(), raw, std::ptr::null_mut()), 0);
        }
        let named = [("a pipe", pipe), (CLOSED, closed), ("a socket", socket), ("a terminal", terminal)];
        let owned =
            |[reader, writer]: [i32; 2]| unsafe { (std::fs::File::from_raw_fd(reader), OwnedFd::from_raw_fd(writer)) };
        named
            .map(|(name, ends)| {
                let (reader, writer) = owned(ends);
                (name, reader, writer)
            })
            .into()
    }

    /// An output nobody reads takes a part and does not wait; the rest goes
    /// next, in order and once, before what is printed later, and nobody
    /// else's flag of the output changes. One that asks first takes a part
    /// of any output where the system has no write that does not wait.
    #[test]
    fn a_delivery_that_does_not_wait_keeps_the_rest_in_order() {
        for (name, mut reader, writer, asking) in
            [false, true].into_iter().flat_map(|asking| outputs().into_iter().map(move |(n, r, w)| (n, r, w, asking)))
        {
            let fd = writer.as_raw_fd();
            let printed: Vec<u8> = (0..60_000).flat_map(|line| format!("line {line}\n").into_bytes()).collect();
            let mut out = Output::new();
            out.buffer.extend_from_slice(&printed);
            out.deliver_ready(fd, asking);
            let no_way = match cfg!(target_os = "macos") {
                true => name != "a terminal" && !asking,
                false => name == CLOSED,
            };
            if no_way && out.buffer == printed {
                // A system with no write that does not wait there, as macOS,
                // and Linux before 6.5 for its pipes: it takes nothing.
                continue;
            }
            assert!(!out.buffer.is_empty() && out.buffer.len() < printed.len(), "{name}: {} left", out.buffer.len());
            out.buffer.extend_from_slice(b"later\n");
            let mut read = Vec::new();
            while !out.buffer.is_empty() {
                read.extend(there(&mut reader));
                out.deliver_ready(fd, asking);
            }
            read.extend(there(&mut reader));
            assert!(read == [&printed[..], b"later\n"].concat(), "{name}: {} bytes read", read.len());
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert_eq!(flags & libc::O_NONBLOCK, 0, "{name}");
        }
    }

    /// Asking before each part, which a signal's handler may do, takes a part
    /// of every output nobody reads, on every system, and does not wait.
    #[test]
    fn what_asks_first_waits_for_no_reader() {
        for (name, mut reader, writer) in outputs() {
            let fd = writer.as_raw_fd();
            let printed: Vec<u8> = (0..60_000).flat_map(|line| format!("line {line}\n").into_bytes()).collect();
            let mut written = write_asking(fd, &printed);
            assert!(0 < written && written < printed.len(), "{name}: {written} written");
            let mut read = Vec::new();
            while written < printed.len() {
                read.extend(there(&mut reader));
                written += write_asking(fd, &printed[written..]);
            }
            read.extend(there(&mut reader));
            assert!(read == printed, "{name}: {} bytes read", read.len());
        }
    }

    /// The rest of a delivery cut within the live region goes as it was to
    /// be written, before the region is cleared and drawn again.
    #[test]
    fn a_region_cut_by_a_full_terminal_is_whole_once_read() {
        let drawn = |read_between: bool| {
            let (_, mut reader, writer) = outputs().pop().unwrap();
            let fd = writer.as_raw_fd();
            let mut out = Output::new();
            out.terminal = Some(true);
            out.region.push((1, "working\n".repeat(3)));
            let mut read = Vec::new();
            for text in ["x".repeat(30_000) + "\n", "next\n".into()] {
                out.buffer.extend_from_slice(text.as_bytes());
                out.deliver_ready(fd, false);
                while read_between && !out.late.is_empty() {
                    read.extend(there(&mut reader));
                    out.late.drain(..write_ready(fd, &out.late, false));
                }
            }
            while !out.late.is_empty() {
                read.extend(there(&mut reader));
                out.late.drain(..write_ready(fd, &out.late, false));
            }
            read.extend(there(&mut reader));
            read
        };
        let read = drawn(true);
        assert!(read.ends_with(b"next\nworking\nworking\nworking"), "{} bytes", read.len());
        assert!(read == drawn(false), "the same bytes, read late or at once");
    }

    /// A thread that writes what nobody reads holds the output: a stop does
    /// not wait for it, and one that holds it for a moment it waits for.
    #[test]
    fn an_output_held_by_a_write_that_waits_is_left() {
        let (_, mut reader, writer) = outputs().remove(2);
        let fd = writer.as_raw_fd();
        let (held, holds) = std::sync::mpsc::channel();
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let out = stdout();
            held.send(()).unwrap();
            goes.recv().unwrap();
            drop(out);
        });
        holds.recv().unwrap();
        // Full, by a flag that the wait does not look at.
        unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
        while unsafe { libc::write(fd, [b'x'; 4096].as_ptr().cast(), 4096) } > 0 {}
        assert!(stdout_unless_full(fd).is_none(), "a full output is not waited for");
        there(&mut reader);
        go.send(()).unwrap();
        // One that takes more is, for as long as the holder may need.
        while stdout_unless_full(fd).is_none() {}
        holder.join().unwrap();
    }

    /// The errors wait for the output where the two meet now, whatever they
    /// were before: C may put another file at either.
    #[test]
    fn what_the_errors_meet_is_asked_for_each_write() {
        const PATH: &str = "console::tests::what_the_errors_meet_is_asked_for_each_write";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        let put = |file: &OwnedFd, at: i32| assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), at) }, at);
        let [own_output, own_errors] = [1, 2].map(|fd| unsafe { OwnedFd::from_raw_fd(libc::dup(fd)) });
        let mut found = Vec::new();
        let (_one, one) = std::io::pipe().unwrap();
        let (_two, two) = std::io::pipe().unwrap();
        let (one, two) = (OwnedFd::from(one), OwnedFd::from(two));
        for (output, errors) in [(&one, &one), (&one, &two), (&two, &two)] {
            put(output, 1);
            put(errors, 2);
            found.push(errors_come_after());
        }
        // One terminal opened twice, as by its name.
        let (_, _reader, terminal) = outputs().pop().unwrap();
        let mut name = [0; 256];
        assert_eq!(unsafe { libc::ttyname_r(terminal.as_raw_fd(), name.as_mut_ptr(), name.len()) }, 0);
        let again = unsafe { OwnedFd::from_raw_fd(libc::open(name.as_ptr(), libc::O_WRONLY | libc::O_NOCTTY)) };
        for errors in [&again, &one] {
            put(&terminal, 1);
            put(errors, 2);
            found.push(errors_come_after());
        }
        unsafe { libc::close(2) };
        found.push(errors_come_after());
        put(&own_output, 1);
        put(&own_errors, 2);
        assert_eq!(found, [true, false, true, true, false, false]);
    }
}
