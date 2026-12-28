//! The console (docs/refactor.md, phase 5): standard output, an ordered buffer
//! delivered when it fills, at a line when it is a terminal, and as the
//! program ends.
//!
//! Two locks, taken in this order. `Turn` is of who delivers, and is held
//! while it writes, which may wait for the output's reader. `STDOUT` guards
//! the buffer and the live region, and is never held across a write that may
//! wait, but in a recorded run and by the report of a crash, which ends the
//! program: a print with room in the buffer does not wait for what delivers.
//! Bytes leave the buffer only in a turn, so they go out in order. A task that
//! delivers has the console's stream too (`io`), as another's print waits for.

use super::tasks::out_of_tondo;
use super::*;
use std::sync::atomic::{AtomicU64, compiler_fence};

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

    /// What waits, as it is to be written, with the region drawn below it.
    fn taken(&mut self) -> Vec<u8> {
        match self.has_region() {
            true => self.redrawn(),
            false => std::mem::take(&mut self.buffer),
        }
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
        let mut bytes = self.taken();
        bytes.drain(..write_ready(fd, &bytes, asking));
        match bytes.is_empty() {
            true => nothing_waits(),
            false => say_it_waits(),
        }
        match self.drawn {
            0 => self.buffer = bytes,
            _ => self.late = bytes,
        }
    }

    /// What waits, and the region below it, in one write so that nothing
    /// flickers: the region drawn before goes first, and comes back only below
    /// a whole line, not after a prompt.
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
    if super::panics::alone_cannot("prints") {
        return;
    }
    let Some(&RegionPart(id)) = super::native::get::<RegionPart>(part) else { return };
    let text = String::from_utf8_lossy(unsafe { str_bytes(&text) }).into_owned();
    out_of_tondo(|| {
        // Elsewhere it writes nothing, and waits for nobody who does.
        let terminal = stdout().on_terminal();
        let turn = terminal.then(turn);
        let mut out = stdout();
        match out.region.iter_mut().find(|(known, _)| *known == id) {
            Some((_, shown)) => *shown = text,
            None => out.region.push((id, text)),
        }
        if let Some(turn) = turn {
            deliver(&turn, out, usize::MAX);
        }
    })
}

/// Ends the part, its last text written above the region, and to the
/// output when it is no terminal.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_region_end(part: *mut super::native::NativeObject) {
    if let Some(&RegionPart(id)) = super::native::get::<RegionPart>(part) {
        out_of_tondo(|| end_part(id, true));
    }
}

/// Ends the part, whose last text takes its place in the output as a line
/// printed: it waits for whoever delivers only where that line would, and if
/// it `waits` at all.
fn end_part(id: u64, waits: bool) {
    let mut out = stdout();
    let Some(text) = out.region.iter().find(|(known, _)| *known == id).map(|(_, text)| text.clone()) else { return };
    let mut turn = None;
    if waits && out.goes_out(text.as_bytes(), true) {
        drop(out);
        #[cfg(test)]
        tests::before_the_turn();
        turn = Some(self::turn());
        out = stdout();
    }
    // Another may have ended it meanwhile, as the program's end does, or shown
    // another text.
    let Some(at) = out.region.iter().position(|(known, _)| *known == id) else { return };
    let (_, text) = out.region.remove(at);
    out.last_text(&text);
    match turn {
        Some(turn) => deliver(&turn, out, usize::MAX),
        None => say_it_waits(),
    }
}

impl Drop for RegionPart {
    fn drop(&mut self) {
        // Not where it is garbage: a dump and every other collection wait for
        // the one that lets it go. Nor on a thread with no task, which has the
        // monitor look: every worker may rest, and none was told of the text.
        let of_a_task = !super::tasks::current().is_null();
        let waits = of_a_task && !super::cycles::collecting_here();
        out_of_tondo(|| {
            // A recorded run that ended may keep the output for good.
            if !super::replay::on() || try_stdout().is_some() {
                end_part(self.0, waits);
            }
        });
        if !of_a_task && STDOUT_WAITS.load(Ordering::Relaxed) {
            super::tasks::watch_busy();
        }
    }
}

/// Draws the region again, as at a new size of the terminal.
pub(crate) fn region_redraw() {
    out_of_tondo(|| {
        let draws = |out: &Output| !out.region.is_empty() && out.terminal == Some(true);
        if !draws(&stdout()) {
            return;
        }
        let turn = turn();
        let out = stdout();
        if draws(&out) {
            deliver(&turn, out, usize::MAX);
        }
    })
}

/// Before a prompt reads a line: the cursor is at its end, and the region
/// comes back below the line typed once it is read.
pub(crate) fn region_read() {
    out_of_tondo(|| {
        let draws = |out: &Output| out.open && !out.region.is_empty();
        if !draws(&stdout()) {
            return;
        }
        let turn = turn();
        let mut out = stdout();
        if draws(&out) {
            out.open = false;
            deliver(&turn, out, usize::MAX);
        }
    })
}

/// Writes what a part of the region last showed as the program ends, a
/// panic too, with the cursor below it: no screen is left half drawn. The
/// report of a crash may come after it, so it waits for the output's reader
/// only as `flush_before_errors` does, and the rest goes as the program ends:
/// all of it while another delivers, in its place after what that one took.
pub(crate) fn region_finish() {
    let turn = free_turn();
    let Some(mut out) = soon_stdout() else { return };
    let parts = std::mem::take(&mut out.region);
    if parts.is_empty() {
        return;
    }
    parts.iter().for_each(|(_, text)| out.last_text(text));
    match turn {
        None => say_it_waits(),
        Some(turn) if errors_come_after() => deliver(&turn, out, usize::MAX),
        Some(_turn) => out.deliver_ready(libc::STDOUT_FILENO, true),
    }
}

/// Before standard error writes on a terminal: the region leaves the
/// screen, and comes back below what it wrote.
pub(crate) fn region_around(write: impl FnOnce()) {
    let Some(turn) = free_turn() else { return write() };
    let Some(mut out) = soon_stdout() else { return write() };
    if out.drawn == 0 {
        drop((out, turn));
        return write();
    }
    let cleared = out.cleared();
    let kept = send(&turn, out, &cleared, usize::MAX);
    write();
    deliver(&turn, kept.unwrap_or_else(stdout), usize::MAX);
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

/// The standard output in a moment, as nothing that waits holds it; not where
/// a recorded run writes with it, nor where this thread has it, as in the
/// handler of a crash.
fn soon_stdout() -> Option<Held> {
    match super::replay::on() {
        true => try_stdout(),
        false => super::tasks::soon(&STDOUT),
    }
}

/// The turn to deliver the output, of one thread at a time.
static DELIVERS: Mutex<()> = Mutex::new(());
/// The thread that has it, or 0: a signal's handler on that thread does not
/// wait for it. Only that handler has to find its thread here, and it runs on
/// the thread that wrote it, whose own stores it sees in their order, so they
/// are relaxed, with a fence that keeps the compiler from moving them past what
/// is done in the turn. A handler elsewhere reads 0 or a thread that is not its
/// own: each thread writes only itself here, and takes itself out before it
/// lets go of the lock.
static DELIVERER: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Turn {
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Turn {
    fn of(held: std::sync::MutexGuard<'static, ()>) -> Turn {
        DELIVERER.store(super::tasks::this_thread(), Ordering::Relaxed);
        compiler_fence(Ordering::SeqCst);
        Turn { _held: held }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        compiler_fence(Ordering::SeqCst);
        DELIVERER.store(0, Ordering::Relaxed);
    }
}

/// The thread whose crash asks for the turn, or 0: the others leave it to that
/// one, which takes no place among those that wait for the lock.
static CRASHING: AtomicUsize = AtomicUsize::new(0);

fn a_crash_asks() -> bool {
    let crashing = CRASHING.load(Ordering::SeqCst);
    crashing != 0 && crashing != super::tasks::this_thread()
}

/// The turn to deliver, once whoever has it has written what it took, which
/// may wait for the output's reader: out of Tondo code.
pub(crate) fn turn() -> Turn {
    loop {
        let turn = Turn::of(DELIVERS.lock().unwrap_or_else(|e| e.into_inner()));
        if !a_crash_asks() {
            return turn;
        }
        drop(turn);
        // Until the crash has it, or its report ends the program.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The turn to deliver, unless another has it or a crash asks for it.
pub(crate) fn free_turn() -> Option<Turn> {
    if a_crash_asks() {
        return None;
    }
    match DELIVERS.try_lock() {
        Ok(held) => Some(Turn::of(held)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Turn::of(e.into_inner())),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The turn to deliver, for the report of a crash in its signal's handler,
/// which waits for no lock: it asks at a pace while another thread writes to a
/// slow reader, after which nobody else takes the turn, and the report's alarm
/// bounds that. None where the crash is of
/// the thread that has the turn; nor where the output's own lock does not come
/// in a moment, as this thread has it, whom the one with the turn may wait for,
/// or a recorded run writes with it.
pub(crate) fn turn_at_crash() -> Option<Turn> {
    drop(super::tasks::soon(&STDOUT)?);
    let me = super::tasks::this_thread();
    if DELIVERER.load(Ordering::Relaxed) == me {
        return None;
    }
    CRASHING.store(me, Ordering::SeqCst);
    loop {
        if let Some(turn) = free_turn() {
            CRASHING.store(0, Ordering::SeqCst);
            return Some(turn);
        }
        let pace = libc::timespec { tv_sec: 0, tv_nsec: 1_000_000 };
        unsafe { libc::nanosleep(&pace, std::ptr::null_mut()) };
    }
}

/// Writes what waits with `write`, for the report of a crash, and says whether
/// some is left. The output's own lock is not waited for longer than a moment:
/// the crash may be of the thread that has it.
pub(crate) fn deliver_at_crash(_turn: &Turn, write: fn(i32, &[u8]) -> usize) -> bool {
    let Some(mut out) = super::tasks::soon(&STDOUT) else { return false };
    let taken = write(libc::STDOUT_FILENO, &out.late);
    out.late.drain(..taken);
    if out.late.is_empty() {
        let taken = write(libc::STDOUT_FILENO, &out.buffer);
        out.buffer.drain(..taken);
    }
    !out.is_empty()
}

/// The bytes of a part, where who waits for the output counts them.
const PART: usize = 4096;
/// The writes to the output that ended: whoever waits for the output to go
/// knows a slow reader from one that takes nothing. Only who has the turn adds
/// to it, so it is read and stored; who looks at it wants to see it change, and
/// nothing else by it.
static WRITES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn writes() -> usize {
    WRITES.load(Ordering::Relaxed)
}

type Held = std::sync::MutexGuard<'static, Output>;

/// Delivers what waits in `out`, in writes of up to `part` bytes.
fn deliver(turn: &Turn, mut out: Held, part: usize) {
    let bytes = out.taken();
    nothing_waits();
    drop(send(turn, out, &bytes, part));
}

/// Writes `bytes`, taken from `out` in this turn, with `out` let go of. A
/// recorded run keeps it, so that what prints meanwhile waits, as in its
/// replay, and each delivery has the same bytes in both: it gives it back.
fn send(_turn: &Turn, out: Held, bytes: &[u8], part: usize) -> Option<Held> {
    let failed = out.failed.is_some();
    let mut kept = super::replay::on().then_some(out);
    if failed {
        return kept;
    }
    for part in bytes.chunks(part) {
        let written = {
            let mut to = std::io::stdout().lock();
            to.write_all(part).and_then(|()| to.flush())
        };
        if let Err(error) = written {
            kept.get_or_insert_with(stdout).failed = Some(error.kind());
            break;
        }
        WRITES.store(WRITES.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    }
    kept
}

/// Delivers what waits and keeps the turn, for a frame of a test's written
/// after it.
pub(crate) fn delivered() -> Turn {
    let turn = turn();
    deliver(&turn, stdout(), usize::MAX);
    turn
}

impl Output {
    fn on_terminal(&mut self) -> bool {
        *self.terminal.get_or_insert_with(|| std::io::IsTerminal::is_terminal(&std::io::stdout()))
    }

    /// Whether `bytes`, once printed, are delivered at once. A test's output
    /// must survive a crash, so a test build delivers it as it comes; a debug
    /// or live build's goes at every line, as to a terminal, for the tool
    /// that reads it. Within each print, as a call costs it a tenth of its
    /// instructions.
    #[inline]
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
/// One that finds the buffer full waits for its turn and adds them then, if
/// nobody made room meanwhile: however many wait, each adds its own to a
/// buffer just delivered.
pub(crate) fn console_append(bytes: &[u8]) {
    let mut out = stdout();
    let mut turn = None;
    if out.goes_out(bytes, false) {
        drop(out);
        turn = Some(self::turn());
        out = stdout();
    }
    let goes_out = out.goes_out(bytes, false);
    out.append(bytes, false);
    match turn {
        Some(turn) if goes_out => deliver(&turn, out, usize::MAX),
        _ => say_it_waits(),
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

/// Said under the output's lock by whoever took all of it to deliver: what
/// is printed meanwhile comes after, and says that it waits.
fn nothing_waits() {
    STDOUT_WAITS.store(false, Ordering::SeqCst);
}

/// Who has the rest of the output, which waits for its reader
/// (`flush_stdout_idle`): no thread; one of the runtime; or one, and the
/// program rested again since it began a delivery.
static REST: AtomicUsize = AtomicUsize::new(NOBODY);
const NOBODY: usize = 0;
const HANDED: usize = 1;
const AGAIN: usize = 2;

/// Whether output waits that nobody delivers: one that waits for its reader
/// has a thread that does.
pub(crate) fn stdout_unseen() -> bool {
    STDOUT_WAITS.load(Ordering::SeqCst) && REST.load(Ordering::SeqCst) == NOBODY
}

/// Whether there is output to deliver, which says so once.
pub(crate) fn stdout_waits() -> bool {
    STDOUT_WAITS.swap(false, Ordering::SeqCst)
}

/// Delivers pending output, waiting for its reader out of Tondo code.
pub fn flush_stdout() {
    out_of_tondo(|| drop(delivered()));
}

/// Delivers what the program wrote before something goes to standard error,
/// as an error it prints or the report of its panic. Where the two meet it
/// waits for the output's reader, so that each keeps its place, and gives
/// true. Where they are two files no order shows, and the errors do not wait
/// for a reader of the output's, nor for who holds it: it delivers what the
/// output takes at once, and the rest goes later.
pub(crate) fn flush_before_errors() -> bool {
    let turn = free_turn();
    if turn.is_some() && try_stdout().is_some_and(|out| out.is_empty() && out.drawn == 0) {
        return false;
    }
    if errors_come_after() {
        drop(turn);
        flush_stdout();
        return true;
    }
    if turn.is_some()
        && let Some(mut out) = try_stdout()
    {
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

/// Held while the program writes an error, so that a crash's dump in the error
/// output is not cut by one. Rust's own lock on it cannot be asked for without
/// waiting, and panics where a signal finds this thread in its write.
static ERRORS: Mutex<()> = Mutex::new(());

/// Writes an error that the program prints.
pub(crate) fn write_error(data: &[u8]) -> std::io::Result<()> {
    let _held = ERRORS.lock().unwrap_or_else(|e| e.into_inner());
    std::io::stderr().write_all(data)
}

/// Writes to the error output what the runtime says by itself where the program's own
/// code runs: after the error that another thread writes, for as long as that takes,
/// and with no `SIGPIPE` where the reader is gone.
pub(crate) fn tell(text: &[u8]) {
    let _held = ERRORS.lock().unwrap_or_else(|e| e.into_inner());
    let _ = super::quiet::quietly(libc::STDERR_FILENO, || std::io::stderr().write_all(text));
}

/// Writes what the report of a crash says to the error output, for its signal's
/// handler: after the error that another thread writes, unless that takes more
/// than a moment, as when the crash is of the thread that writes it.
pub(crate) fn tell_at_crash(text: &[u8]) {
    let _held = super::tasks::soon(&ERRORS);
    super::trace::write_all(libc::STDERR_FILENO, text);
}

/// `tell_at_crash`, for a program that goes on or ends with a status of its own:
/// a reader that is gone, also as this writes, raises no `SIGPIPE`, which would
/// end it with another.
pub(crate) fn tell_if_read(text: &[u8]) {
    let _held = super::tasks::soon(&ERRORS);
    tells_quietly(text);
}

fn tells_quietly(text: &[u8]) {
    let fd = libc::STDERR_FILENO;
    let _ = super::quiet::quietly(fd, || match super::trace::write_all(fd, text) == text.len() {
        true => Ok(()),
        false => Err(std::io::Error::last_os_error()),
    });
}

/// `tell_if_read`, for a thread that waits for nothing: not while another writes an
/// error, nor where a write waits for a reader. Whether it told.
pub(crate) fn tell_if_free(text: &[u8]) -> bool {
    let held = ERRORS.try_lock();
    let free = held.is_ok() && polled(libc::STDERR_FILENO) == libc::POLLOUT;
    if free {
        tells_quietly(text);
    }
    free
}

/// `tell_if_read`, for a thread that the end of the program waits for, or that
/// ends it: a reader that is there and takes nothing has only so long. With no
/// thread to be had for that it is written here, where it has not to wait.
pub(crate) fn tell_in_time(text: String) {
    let says = text.clone();
    let told = super::tasks::while_it_goes(|| 0, move || tell_if_read(says.as_bytes()));
    if !told && polled(libc::STDERR_FILENO) == libc::POLLOUT {
        tell_if_read(text.as_bytes());
    }
}

/// What `poll` says of writing to `fd`: 0 where a write would wait for a reader.
pub(crate) fn polled(fd: i32) -> i16 {
    let mut asked = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
    unsafe { libc::poll(&mut asked, 1, 0) };
    asked.revents
}

/// Delivers what the program wrote as its last worker stops, which goes on:
/// what the output takes without waiting for its reader goes at once, and a
/// thread of the runtime, one at a time, waits with the rest. It delivers again
/// only if the program rested again meanwhile: one that goes on printing fills
/// the buffer, and its next rest is told of what is left (`stdout_waits`). A run
/// that is recorded or replayed has its worker wait, for the same bytes at
/// each delivery in both.
pub(crate) fn flush_stdout_idle() {
    if super::replay::on() {
        return flush_stdout();
    }
    let told = |rest: usize| (rest != NOBODY).then_some(AGAIN);
    if REST.fetch_update(Ordering::SeqCst, Ordering::SeqCst, told).is_ok() {
        return;
    }
    // None behind a write that waits for the reader: the thread waits for it.
    if let Some(turn) = turn_unless_full(libc::STDOUT_FILENO) {
        let mut out = stdout();
        match out.failed {
            // Nobody reads it: it goes nowhere.
            Some(_) => _ = out.taken(),
            None => out.deliver_ready(libc::STDOUT_FILENO, true),
        }
        STDOUT_WAITS.store(false, Ordering::SeqCst);
        if out.is_empty() {
            return;
        }
        drop(out);
        drop(turn);
    }
    let hands = |rest: usize| Some(if rest == NOBODY { HANDED } else { AGAIN });
    if REST.fetch_update(Ordering::SeqCst, Ordering::SeqCst, hands) != Ok(NOBODY) {
        return;
    }
    let rest = || {
        loop {
            flush_by_parts();
            if REST.compare_exchange(HANDED, NOBODY, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return;
            }
            REST.store(HANDED, Ordering::SeqCst);
        }
    };
    if super::tasks::try_spawn_thread(Some(64 * 1024), rest).is_err() {
        REST.store(NOBODY, Ordering::SeqCst);
        flush_stdout();
    }
}

/// `flush_stdout` in parts, which `writes` counts. A recorded run whose end
/// keeps the output for good (`replay::keeps_the_output`) has nothing here
/// that its recording has.
pub(crate) fn flush_by_parts() {
    let turn = loop {
        if !super::replay::on() {
            break turn();
        }
        if let Some(turn) = free_turn() {
            break turn;
        }
        if super::replay::keeps_the_output() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    deliver(&turn, stdout(), PART);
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
    if let Some(_turn) = turn_unless_full(libc::STDOUT_FILENO) {
        stdout().deliver_ready(libc::STDOUT_FILENO, false);
    }
}

/// The turn to deliver to the standard output, `fd`, once whoever has it lets
/// it go: a thread that writes does in a moment, unless its write waits for a
/// reader, when the output takes no more. What it took then goes before the
/// rest, and the rest with the next delivery. Nothing wakes this wait, so it
/// asks at a pace; its cap bounds a holder that waits for something else.
fn turn_unless_full(fd: i32) -> Option<Turn> {
    const CAP: std::time::Duration = std::time::Duration::from_secs(1);
    let asked = std::time::Instant::now();
    loop {
        if let Some(turn) = free_turn() {
            return Some(turn);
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
/// flag of `fd` itself, which every process with that output shares: to a
/// pipe the write alone is told not to wait, and where the system has no such
/// write for it, or for a terminal, what `fd` is of is opened again, for a
/// flag of its own. What allows neither, as a pipe or a socket on macOS,
/// takes nothing here, or what `asking` first gives. A file and `/dev/null`
/// have no reader to wait for.
fn write_ready(fd: i32, bytes: &[u8], asking: bool) -> usize {
    use std::os::fd::AsRawFd;
    let mut about: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut about) } != 0 {
        return 0;
    }
    let kind = if is_null(&about) { libc::S_IFREG } else { about.st_mode & libc::S_IFMT };
    let mut own = (kind == libc::S_IFCHR).then(|| opened_again(fd, libc::O_WRONLY)).flatten();
    if asking && cfg!(not(target_os = "linux")) && kind != libc::S_IFREG && own.is_none() {
        return write_asking(fd, bytes);
    }
    let mut written = 0;
    while written < bytes.len() {
        let left = &bytes[written..];
        let (at, length) = (left.as_ptr().cast::<libc::c_void>(), left.len());
        let count = match &own {
            Some(own) => unsafe { libc::write(own.as_raw_fd(), at, length) },
            None if kind == libc::S_IFSOCK => send_ready(fd, left),
            None if kind == libc::S_IFIFO || kind == libc::S_IFCHR => write_alone_ready(fd, left),
            None => unsafe { libc::write(fd, at, length) },
        };
        match count {
            1.. => written += count as usize,
            0 => break,
            _ => match std::io::Error::last_os_error().kind() {
                std::io::ErrorKind::Interrupted => {}
                std::io::ErrorKind::WouldBlock => break,
                // A pipe on a system older than that write for pipes.
                _ if kind == libc::S_IFIFO && own.is_none() => {
                    own = opened_again(fd, libc::O_WRONLY);
                    if own.is_none() {
                        break;
                    }
                }
                _ => break,
            },
        }
    }
    written
}

/// Whether that is of `/dev/null`, which takes all that it is given.
fn is_null(about: &libc::stat) -> bool {
    static NULL: std::sync::LazyLock<Option<libc::dev_t>> = std::sync::LazyLock::new(|| {
        let mut null: libc::stat = unsafe { std::mem::zeroed() };
        (unsafe { libc::stat(c"/dev/null".as_ptr(), &mut null) } == 0).then_some(null.st_rdev)
    });
    about.st_mode & libc::S_IFMT == libc::S_IFCHR && *NULL == Some(about.st_rdev)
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

/// The pipe or terminal of `fd` opened again for `access`, with a flag of its own
/// not to wait: by its descriptor's path on Linux, and elsewhere, where that path
/// gives the same opening, a terminal by its name.
pub(crate) fn opened_again(fd: i32, access: i32) -> Option<std::os::fd::OwnedFd> {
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
    let flags = access | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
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
    told(io::finish())
}

/// `finish_stdout` as `process.exit` does it, which leaves the tasks where they
/// are: a stream that the program itself put in the console may wait for one of
/// them, as a compressor over a pipe that nobody reads, or another may have it
/// and wait. So what such a stream holds and its close, which may write too, have
/// the time that cleanups have. The output of the system is waited for, by whoever
/// ends the program, also where only the errors go to a stream of its own. In a
/// run in a given order it is this task that waits, as another thread would change
/// the order.
pub(crate) fn finish_the_programs() {
    let bounded = io::any_replaced() && !super::tasks::deterministic() && !super::replay::on();
    if bounded && !io::output_replaced() {
        io::deliver_output();
    }
    if !bounded || !out_of_tondo(|| super::tasks::while_it_may(|| _ = finish_stdout())) {
        let _ = finish_stdout();
    }
}

/// Delivers pending output, and reports on stderr the failure of that or the
/// one that `failed` a stream over it.
pub(crate) fn told(failed: Option<std::io::ErrorKind>) -> Option<i32> {
    let late = out_of_tondo(|| {
        let _turn = delivered();
        stdout().failed.take()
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

    /// A thread that writes what nobody reads has the turn: a stop does not
    /// wait for it, and one that has it for a moment it waits for.
    #[test]
    fn an_output_held_by_a_write_that_waits_is_left() {
        let (_, mut reader, writer) = outputs().remove(2);
        let fd = writer.as_raw_fd();
        let (held, holds) = std::sync::mpsc::channel();
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let turn = turn();
            held.send(()).unwrap();
            goes.recv().unwrap();
            drop(turn);
        });
        holds.recv().unwrap();
        // Full, by a flag that the wait does not look at.
        unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
        while unsafe { libc::write(fd, [b'x'; 4096].as_ptr().cast(), 4096) } > 0 {}
        assert!(turn_unless_full(fd).is_none(), "a full output is not waited for");
        there(&mut reader);
        go.send(()).unwrap();
        // One that takes more is, for as long as the holder may need.
        while turn_unless_full(fd).is_none() {}
        holder.join().unwrap();
    }

    /// A part let go by a thread with no task, as the collector's, waits for
    /// nobody who delivers, and its text is in its place for the next delivery.
    #[test]
    fn a_part_let_go_with_no_task_waits_for_nobody() {
        const PATH: &str = "console::tests::a_part_let_go_with_no_task_waits_for_nobody";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        // Each line is delivered as it comes.
        testing::ACTIVE.store(true, Ordering::SeqCst);
        stdout().region.push((7, "its last text".into()));
        let held = turn();
        let (gone, goes) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(RegionPart(7));
            let _ = gone.send(());
        });
        // The time only bounds a hang.
        let went = goes.recv_timeout(std::time::Duration::from_secs(600));
        let buffer = std::mem::take(&mut stdout().buffer);
        drop(held);
        assert!(went.is_ok(), "it waited for the turn");
        assert_eq!(String::from_utf8_lossy(&buffer), "its last text\n");
    }

    /// Whether those who end a part meet once they read its text, and where.
    static MEETS: AtomicBool = AtomicBool::new(false);
    static MEETING: std::sync::Barrier = std::sync::Barrier::new(3);

    pub(super) fn before_the_turn() {
        if MEETS.load(Ordering::SeqCst) {
            MEETING.wait();
        }
    }

    /// Two that end one part, as a task and the end of the program, write its
    /// last text once: both read it, and then ask for the turn.
    #[test]
    fn a_part_that_two_end_is_written_once() {
        const PATH: &str = "console::tests::a_part_that_two_end_is_written_once";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        const ROUNDS: usize = 200;
        testing::ACTIVE.store(true, Ordering::SeqCst);
        MEETS.store(true, Ordering::SeqCst);
        let (mut reader, writer) = std::io::pipe().unwrap();
        let writer = OwnedFd::from(writer);
        let own = unsafe { OwnedFd::from_raw_fd(libc::dup(1)) };
        assert_eq!(unsafe { libc::dup2(writer.as_raw_fd(), 1) }, 1);
        // Read from the first round: a pipe of macOS takes 512 bytes and no
        // more once the pipes of the system hold 16 MiB.
        let reading = std::thread::spawn(move || {
            let mut read = String::new();
            reader.read_to_string(&mut read).unwrap();
            read
        });
        for round in 0..ROUNDS {
            stdout().region.push((7, format!("text {round}")));
            let held = turn();
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| end_part(7, true));
                }
                MEETING.wait();
                drop(held);
            });
        }
        assert_eq!(unsafe { libc::dup2(own.as_raw_fd(), 1) }, 1);
        drop(writer);
        let read = reading.join().unwrap();
        assert_eq!(read, (0..ROUNDS).map(|round| format!("text {round}\n")).collect::<String>());
    }

    /// Whoever delivers without a pause leaves the turn to the report of a
    /// crash that asks for it, and a crash of the thread that has the turn does
    /// not ask.
    #[test]
    fn a_crash_has_the_next_turn() {
        const PATH: &str = "console::tests::a_crash_has_the_next_turn";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        static HAD: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        let had = |who| HAD.lock().unwrap().push(who);
        let first = turn();
        assert!(turn_at_crash().is_none());
        let crash = std::thread::spawn(move || {
            let turn = turn_at_crash();
            had("the crash");
            drop(turn);
        });
        while CRASHING.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        drop(first);
        let next = turn();
        had("who delivers");
        drop(next);
        crash.join().unwrap();
        assert_eq!(*HAD.lock().unwrap(), ["the crash", "who delivers"]);
    }

    /// What is written for a program at rest tells each part that was read,
    /// by which its end knows a slow reader.
    #[test]
    fn what_is_written_at_rest_tells_its_parts() {
        const PATH: &str = "console::tests::what_is_written_at_rest_tells_its_parts";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        let (_, mut reader, writer) = outputs().remove(0);
        let own = unsafe { OwnedFd::from_raw_fd(libc::dup(1)) };
        let put = |file: &OwnedFd| assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), 1) }, 1);
        let waits = |flags: i32| unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, flags) };
        waits(libc::O_NONBLOCK);
        let mut held = 0;
        while let count @ 1.. = unsafe { libc::write(writer.as_raw_fd(), [b'x'; PART].as_ptr().cast(), PART) } {
            held += count as usize;
        }
        waits(0);
        put(&writer);
        let (before, text) = (writes(), b"y".repeat(5 * PART));
        stdout().buffer.extend_from_slice(&text);
        flush_stdout_idle();
        let mut read = vec![0; held + text.len()];
        reader.read_exact(&mut read).unwrap();
        // Whoever wrote it is done.
        drop(turn());
        put(&own);
        assert!(read[held..] == text);
        assert_eq!(writes() - before, 5);
    }

    /// With no thread to be had, what is told in time is written where there is
    /// room for it, and is no wait where there is none. Nor does a thread that waits
    /// for nothing wait there, or for another that writes an error.
    #[test]
    fn what_is_told_in_time_needs_no_thread() {
        const PATH: &str = "console::tests::what_is_told_in_time_needs_no_thread";
        if !alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        let own = unsafe { OwnedFd::from_raw_fd(libc::dup(2)) };
        let put = |file: &OwnedFd| assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), 2) }, 2);
        let (_, mut reader, writer) = outputs().remove(0);
        put(&writer);
        crate::tasks::THREADS_REFUSED.store(true, Ordering::SeqCst);
        tell_in_time("told\n".into());
        assert!(tell_if_free(b"free\n"));
        let another = ERRORS.lock().unwrap();
        assert!(!tell_if_free(b"held\n"));
        drop(another);
        let told = there(&mut reader);
        let waits = |flags: i32| unsafe { libc::fcntl(2, libc::F_SETFL, flags) };
        waits(libc::O_NONBLOCK);
        while unsafe { libc::write(2, [b'x'; PART].as_ptr().cast(), PART) } > 0 {}
        waits(0);
        tell_in_time("not told\n".into());
        assert!(!tell_if_free(b"full\n"));
        let after = there(&mut reader);
        put(&own);
        assert_eq!(told, b"told\nfree\n");
        assert!(after.iter().all(|&byte| byte == b'x'));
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
