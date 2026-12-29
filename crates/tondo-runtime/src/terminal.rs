//! The terminal of `std.cli` (standard library 14.32): one owner of its
//! mode, a stack whose bottom is the mode the program started with. A
//! `cli.Terminal` pushes its mode, and a question the mode it needs while it
//! asks; whatever ends a level, a return, a cancellation or a panic, puts
//! back the one below. Ctrl-Z gives the terminal back as it was before the
//! program stops, and `fg` takes it again. A change of size, and coming
//! back, send the size to draw at to the channels of `cli.redraws()`; keys
//! are read from standard input while the top level asks for them, and
//! decoded here.

use super::ArrayHeader;
use super::native::{self, NativeObject};
use super::tasks::out_of_tondo;
use super::tasks::{ChannelObject, SenderObject, tondo_rt_channel_new, tondo_rt_sender_new, tondo_rt_sender_release};
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

/// What a level asks of the terminal: keys as they are pressed or lines,
/// shown or not, and, for the program's own, the alternate screen and
/// whether Ctrl-C and Ctrl-Z are signals. A question keeps what the program
/// chose of those two.
#[derive(Clone, Copy)]
struct Mode {
    echo: bool,
    lines: bool,
    screen: bool,
    signals: Option<bool>,
}

struct Level {
    id: u64,
    mode: Mode,
    program: bool,
    keys: Arc<Keys>,
}

/// The keys pressed for a level, decoded, until it ends.
#[derive(Default)]
struct Keys {
    state: Mutex<KeysState>,
    ready: Notify,
}

#[derive(Default)]
struct KeysState {
    queue: VecDeque<i64>,
    /// Something reads them: until then the program reads the input itself.
    wanted: bool,
    ended: bool,
    /// A channel's task has a key that it has not given: the next one waits
    /// for that, as the key comes back when nobody hears the channel.
    given: bool,
}

/// A key on its way to the task that asked: one whose wait was cut as it came
/// leaves it to the next.
struct Coming {
    keys: Arc<Keys>,
    key: Option<i64>,
}

impl Drop for Coming {
    fn drop(&mut self) {
        if self.key.is_some() {
            self.keys.settle(self.key);
        }
    }
}

impl Keys {
    fn state(&self) -> MutexGuard<'_, KeysState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every task that waits for a key is told, as each has a channel to close.
    fn end(&self) {
        self.state().ended = true;
        self.ready.notify_waiters();
    }

    /// The next key, or none once the level ended. Who takes one says what
    /// became of it, by `settle`, before another is given.
    async fn next(self: Arc<Keys>) -> Coming {
        loop {
            // Before the look, so that an end that comes after it is heard.
            let mut told = std::pin::pin!(self.ready.notified());
            told.as_mut().enable();
            {
                let mut state = self.state();
                if state.queue.is_empty() && state.ended {
                    return Coming { keys: self.clone(), key: None };
                }
                if !state.given
                    && let Some(key) = state.queue.pop_front()
                {
                    state.given = true;
                    return Coming { keys: self.clone(), key: Some(key) };
                }
            }
            told.await;
        }
    }

    /// The key taken went to its channel, or comes `back` to be the next one.
    fn settle(&self, back: Option<i64>) {
        let ended = {
            let mut state = self.state();
            state.given = false;
            if let Some(key) = back {
                state.queue.push_front(key);
            }
            state.ended
        };
        if ended { self.ready.notify_waiters() } else { self.ready.notify_one() }
    }
}

struct Stack {
    /// The mode the program started with, kept when the first level came.
    bottom: Option<libc::termios>,
    levels: Vec<Level>,
    /// The alternate screen is shown.
    screen: bool,
    /// How many levels have ended whose text still goes to that screen, which
    /// stays for it (`release`).
    leaving: usize,
    /// The terminal opened again to read its keys without waiting, while a level
    /// may read them, where the system lets it be (`take_bytes`).
    own: Option<OwnedFd>,
    next: u64,
    /// The program is ending, with the terminal given back: the levels its
    /// cleanups end take nothing again.
    ended: bool,
}

static STACK: Mutex<Stack> =
    Mutex::new(Stack { bottom: None, levels: Vec::new(), screen: false, leaving: 0, own: None, next: 1, ended: false });

fn stack() -> MutexGuard<'static, Stack> {
    STACK.lock().unwrap_or_else(|e| e.into_inner())
}

const ENTER_SCREEN: &[u8] = b"\x1b[?1049h";
const LEAVE_SCREEN: &[u8] = b"\x1b[?1049l";

fn write_out(bytes: &[u8]) {
    unsafe { libc::write(1, bytes.as_ptr().cast(), bytes.len()) };
}

impl Stack {
    /// Whether the terminal is not as the program found it.
    fn held(&self) -> bool {
        !self.levels.is_empty() || self.leaving > 0
    }

    /// Whether a `cli.Terminal` has it, or its screen.
    fn taken(&self) -> bool {
        self.leaving > 0 || self.levels.iter().any(|level| level.program)
    }

    /// Sets the terminal to the mode of the top level, or to the bottom's.
    fn apply(&mut self) {
        let Some(bottom) = self.bottom.filter(|_| !self.ended) else { return };
        let mut settings = bottom;
        let screen = self.leaving > 0 || self.levels.iter().any(|level| level.mode.screen);
        if let Some(top) = self.levels.last() {
            let signals = self.levels.iter().rev().find_map(|level| level.mode.signals).unwrap_or(true);
            let flags = &mut settings.c_lflag;
            *flags = if top.mode.echo { *flags | libc::ECHO } else { *flags & !libc::ECHO };
            *flags = if signals { *flags | libc::ISIG } else { *flags & !libc::ISIG };
            if top.mode.lines {
                *flags |= libc::ICANON;
            } else {
                // Each key as it comes, Ctrl-V, Ctrl-S and Ctrl-Q too.
                *flags &= !(libc::ICANON | libc::IEXTEN);
                settings.c_iflag &= !libc::IXON;
                settings.c_cc[libc::VMIN] = 1;
                settings.c_cc[libc::VTIME] = 0;
            }
        }
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &settings) };
        if screen != self.screen {
            // What the program wrote goes to the screen it wrote it on. Only
            // the runtime's own output here, where the lock is held out of
            // Tondo code: another may wait for the host (`written`).
            super::flush_stdout();
            write_out(if screen { ENTER_SCREEN } else { LEAVE_SCREEN });
            self.screen = screen;
        }
    }

    /// Once nothing holds the terminal, Ctrl-Z is the system's again.
    fn left(&mut self) {
        if !self.held() {
            self.own = None;
            unsafe { libc::signal(libc::SIGTSTP, libc::SIG_DFL) };
        }
    }

    /// The terminal as the program found it, the main screen shown, while
    /// a level holds it.
    fn restore(&mut self) {
        if !self.held() {
            return;
        }
        if let Some(bottom) = self.bottom {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &bottom) };
        }
        if self.screen {
            write_out(LEAVE_SCREEN);
            self.screen = false;
        }
    }
}

/// A level of the stack, which a `cli.Terminal` or a question holds: it
/// ends when its last holder goes, or before with `release`.
struct Taken {
    id: u64,
    /// 0 when it took the terminal, 1 without one, 2 when a `cli.Terminal`
    /// already held it, 3 when the system does not let it be set.
    status: i64,
    keys: Arc<Keys>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        // The screen may wait for who reads the output. One that did not take
        // the terminal has no level to end.
        let id = self.id;
        if id != 0 {
            super::cycles::ends(true, move || release(id));
        }
    }
}

/// What the program wrote goes to the screen it wrote it on, before a level
/// changes the screen. Its output may be a stream that waits for the host, as
/// a file is, and the task then switches out: so not in `Stack::apply`, but
/// here, in Tondo code and with no lock held. A failure is the program's to
/// know, at its next `flush` or its end. What another task prints between this
/// and the change may go to either screen: it prints as the screen changes, and
/// nothing orders the two but the program, which can wait for that task first.
fn written() {
    super::io::deliver_output();
}

/// Whether standard input is the process's own and a terminal.
fn input_is_terminal() -> bool {
    super::io::tondo_rt_console_terminal(2) != 0
}

/// Whether it is there to be taken: macOS calls one that is gone a terminal still.
fn terminal_is_there() -> bool {
    input_is_terminal() && !GONE.load(Ordering::SeqCst)
}

/// Whether the terminal shows what is typed, or does not say that it does not.
fn shows() -> bool {
    let mut settings: libc::termios = unsafe { std::mem::zeroed() };
    unsafe { libc::tcgetattr(0, &mut settings) != 0 || settings.c_lflag & libc::ECHO != 0 }
}

/// `terminalTake(echo, lines, screen, signals, program)`: a level of the
/// stack, `signals` -1 to keep the program's. One `cli.Terminal` at a time.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_take(
    echo: u8,
    lines: u8,
    screen: u8,
    signals: i64,
    program: u8,
) -> *mut NativeObject {
    if crate::panics::alone_cannot("takes the terminal") {
        return native::new(Taken { id: 0, status: 1, keys: Arc::default() });
    }
    let keys = Arc::new(Keys::default());
    let given = keys.clone();
    // One that is taken is said at once: its own output may be what waits.
    if screen != 0 && terminal_is_there() && !(program != 0 && out_of_tondo(|| stack().taken())) {
        written();
    }
    // Out of Tondo code with the lock taken there, as the terminal may take
    // no more of what it writes.
    let (id, status) = out_of_tondo(|| take(given, echo != 0, lines != 0, screen != 0, signals, program != 0));
    match status {
        0 => WANTED.notify_waiters(),
        _ => keys.end(),
    }
    native::new(Taken { id, status, keys })
}

/// The number of the new level, 0 for none, and its status.
fn take(keys: Arc<Keys>, echo: bool, lines: bool, screen: bool, signals: i64, program: bool) -> (u64, i64) {
    let mut stack = stack();
    let status = if !terminal_is_there() {
        1
    } else if program && stack.taken() {
        2
    } else {
        0
    };
    if status != 0 {
        return (0, status);
    }
    if stack.levels.is_empty() {
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut settings) } != 0 {
            return (0, 3);
        }
        stack.bottom = Some(settings);
        started();
        // Ctrl-Z gives the terminal back before the program stops.
        super::signals::catch(libc::SIGTSTP);
    }
    if !lines && stack.own.is_none() {
        stack.own = super::console::opened_again(0, libc::O_RDONLY);
    }
    let id = stack.next;
    stack.next += 1;
    let mode = Mode { echo, lines, screen, signals: (signals >= 0).then_some(signals != 0) };
    stack.levels.push(Level { id, mode, program, keys });
    stack.apply();
    // A question that hides what is typed asks nothing where it would show.
    if !echo && !program && shows() {
        stack.levels.pop();
        stack.apply();
        stack.left();
        return (0, 3);
    }
    (id, 0)
}

/// `terminalStatus`: 0 when the level took the terminal, 1 when there is
/// none, 2 when a `cli.Terminal` already held it, 3 when it cannot be set.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_status(object: *mut NativeObject) -> i64 {
    native::get::<Taken>(object).map_or(1, |taken| taken.status)
}

/// `terminalRelease`: ends the level now; its keys end with it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_release(object: *mut NativeObject) {
    if let Some(taken) = native::get::<Taken>(object)
        && !crate::panics::alone_cannot("lets go of the terminal")
    {
        release(taken.id);
    }
}

/// Ends a level, its keys with it. What the program wrote on its screen goes
/// there first. An output that the program replaced may wait for the very task
/// that reads the keys, as a compressor over a pipe does whose reader begins
/// once they end: there the level goes and its keys end, and the screen alone
/// stays until the text is delivered, or that fails; no other `cli.Terminal`
/// takes it before. With the program's own output the text goes first, so that
/// what a task prints as its keys end is on the main screen.
fn release(id: u64) {
    if id == 0 {
        return;
    }
    let screen = out_of_tondo(|| {
        let stack = stack();
        !stack.ended && stack.levels.iter().any(|level| level.id == id && level.mode.screen)
    });
    let stays = screen && super::io::output_replaced();
    if screen && !stays {
        written();
    }
    let released = out_of_tondo(|| {
        let mut stack = stack();
        let at = stack.levels.iter().position(|level| level.id == id)?;
        let level = stack.levels.remove(at);
        stack.leaving += usize::from(stays);
        stack.apply();
        stack.left();
        Some(level.keys)
    });
    // Once the lock is let go: the task that this wakes may end the program,
    // which takes it to give the terminal back.
    let Some(keys) = released else { return };
    keys.end();
    WANTED.notify_waiters();
    if stays {
        written();
        out_of_tondo(|| {
            let mut stack = stack();
            stack.leaving -= 1;
            stack.apply();
            stack.left();
        });
    }
}

/// Once: the signals that change the terminal are caught. The runtime gives
/// the terminal back wherever the program ends (`give_back`), not from
/// `atexit`, which a program linked without a C compiler does not have.
fn started() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        super::signals::start();
        super::signals::catch(libc::SIGWINCH);
        super::signals::catch(libc::SIGCONT);
    });
}

/// The terminal as the program found it, when the program ends, before
/// what it says of a panic, so that it shows on the main screen: also from
/// a crash, so it does not wait for long for a lock another thread holds, or
/// this one.
pub(crate) fn give_back() {
    // What the live region last showed stays, the cursor below it.
    super::console::region_finish();
    if let Some(mut stack) = super::tasks::soon(&STACK) {
        stack.restore();
        stack.ended = true;
    }
}

/// Runs `f`, as `exec`, with the terminal as the program found it, and
/// takes it again if `f` returns.
pub(crate) fn around<T>(f: impl FnOnce() -> T) -> T {
    out_of_tondo(|| stack().restore());
    let result = f();
    out_of_tondo(|| {
        let mut stack = stack();
        if stack.held() {
            stack.apply();
        }
    });
    result
}

/// On Ctrl-Z, from the thread of the signals: gives the terminal back and
/// stops the program as the system would, and takes it again on `fg`.
pub(crate) fn suspend() {
    stack().restore();
    unsafe {
        libc::signal(libc::SIGTSTP, libc::SIG_DFL);
        libc::raise(libc::SIGTSTP);
    }
    // Running again, or never stopped, as a program no shell controls is
    // not; it may have let the terminal go meanwhile.
    let mut stack = stack();
    if stack.held() {
        stack.apply();
        super::signals::catch(libc::SIGTSTP);
    }
}

/// On `fg`, from the thread of the signals: the terminal in the program's
/// mode again. The redraw comes after, at the worker's turn.
pub(crate) fn resume() {
    let mut stack = stack();
    if stack.held() {
        stack.apply();
    }
}

// ---------------------------------------------------------------------------
// The size, and redrawing
// ---------------------------------------------------------------------------

/// The columns and rows of the terminal of the console's output.
pub(crate) fn size() -> Option<(i64, i64)> {
    if super::io::tondo_rt_console_terminal(0) == 0 {
        return None;
    }
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } != 0 || size.ws_col == 0 || size.ws_row == 0 {
        return None;
    }
    Some((i64::from(size.ws_col), i64::from(size.ws_row)))
}

/// `terminalSize`: the columns and the rows, or nothing without a terminal.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_size(region: *mut crate::regions::Region) -> *mut ArrayHeader {
    match size() {
        Some((columns, rows)) => crate::arrays::int_array_in(region, &[columns, rows]),
        None => crate::arrays::int_array_in(region, &[]),
    }
}

/// The senders of the channels `cli.redraws()` gave.
static REDRAWS: Mutex<Vec<Sender>> = Mutex::new(Vec::new());
/// Whether one is left, which a change of size may wake a task waiting on.
static LISTENING: AtomicBool = AtomicBool::new(false);

struct Sender(*mut SenderObject);

unsafe impl Send for Sender {}

/// `terminalRedraws`: a channel of the sizes to draw at, a `cli.Size` each,
/// two `Int`s; closed at once when the output is not a terminal. A terminal
/// that reports no size yet, as 0 by 0, gives one when it has one.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_redraws() -> *mut ChannelObject {
    let channel = unsafe { tondo_rt_channel_new(1, 1, 16, 8, None, None, std::ptr::null(), 0) };
    let sender = unsafe { tondo_rt_sender_new(channel) };
    if crate::panics::alone_cannot("listens to the terminal") || super::io::tondo_rt_console_terminal(0) == 0 {
        unsafe { tondo_rt_sender_release(sender) };
        return channel;
    }
    started();
    REDRAWS.lock().unwrap_or_else(|e| e.into_inner()).push(Sender(sender));
    LISTENING.store(true, Ordering::SeqCst);
    channel
}

/// A change of size, or the program back from a stop: each channel gets
/// the size of now, in place of one it has not given yet; none while the
/// terminal reports no size.
pub(crate) fn redraw() {
    let Some((columns, rows)) = size() else { return };
    let mut value = [columns, rows];
    let mut senders = REDRAWS.lock().unwrap_or_else(|e| e.into_inner());
    senders.retain(|sender| {
        let heard = unsafe { !super::tasks::unheard(sender.0) };
        if !heard {
            unsafe { tondo_rt_sender_release(sender.0) };
        }
        heard
    });
    for sender in senders.iter() {
        unsafe { super::tasks::offer_latest(sender.0, value.as_mut_ptr().cast()) };
    }
    LISTENING.store(!senders.is_empty(), Ordering::SeqCst);
    drop(senders);
    super::console::region_redraw();
}

/// Whether a channel of redraws is left: a task waiting on it waits for the
/// person at the terminal, which is no deadlock.
pub(crate) fn listening() -> bool {
    LISTENING.load(Ordering::SeqCst)
}

/// Lets go of the channels, when the program ends.
pub(crate) fn end() {
    for sender in REDRAWS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        unsafe { tondo_rt_sender_release(sender.0) };
    }
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// A level's wish for keys changed, or the top level did.
static WANTED: Notify = Notify::const_new();

/// The keys of a level, which `terminalKey` reads, as a value of its own: a
/// task that forwards them holds it, not the level.
struct KeysOf(Arc<Keys>);

/// `terminalKeys`: what reads the keys of the level, from now on.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_keys(object: *mut NativeObject) -> *mut NativeObject {
    let taken = native::get::<Taken>(object).filter(|_| !crate::panics::alone_cannot("reads the terminal's keys"));
    let keys = taken.map_or_else(
        || {
            let keys = Arc::new(Keys::default());
            keys.end();
            keys
        },
        |taken| taken.keys.clone(),
    );
    if !keys.state().ended {
        keys.state().wanted = true;
        reading();
        WANTED.notify_waiters();
        // After the level is there, for `read_keys`, which ends those it finds.
        if GONE.load(Ordering::SeqCst) {
            keys.end();
        }
    }
    native::new(KeysOf(keys))
}

/// The keys of a question ended: that the level did is an answer, and that the
/// task that forwards them did not run, or was cancelled first, is none. The
/// question ends then at its next checkpoint as a wait cut short does.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_ended(object: *mut NativeObject) {
    if native::get::<Taken>(object).is_some_and(|taken| !taken.keys.state().ended) {
        crate::tasks::given_nothing();
    }
}

/// `terminalKey`: the next key, as `key_code` gives it, or -1 once the
/// level ended or the task is cancelled.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_key(object: *mut NativeObject) -> i64 {
    let Some(KeysOf(keys)) = native::get::<KeysOf>(object) else { return -1 };
    super::http::bring(keys.clone().next()).and_then(|mut coming| coming.key.take()).unwrap_or(-1)
}

/// `terminalKeyHeard`: whether somebody hears the channel that the key just
/// given goes to; with nobody, it is the next one of the level's again.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_terminal_key_heard(object: *mut NativeObject, key: i64, heard: bool) {
    if let Some(KeysOf(keys)) = native::get::<KeysOf>(object) {
        keys.settle((!heard).then_some(key));
    }
}

/// Once: the task that reads standard input while the top level wants
/// keys, on the runtime of the host, which a recorded run drives from its
/// own thread, so that the keys are in the recording.
fn reading() {
    static READING: std::sync::Once = std::sync::Once::new();
    READING.call_once(|| {
        super::http::runtime().spawn(read_keys());
    });
}

/// The keys of the top level, when it reads keys.
fn top_wanting(stack: &Stack) -> Option<Arc<Keys>> {
    let top = stack.levels.last()?;
    (!top.mode.lines && top.keys.state().wanted).then(|| top.keys.clone())
}

/// How many bytes standard input has to read now.
fn available() -> usize {
    let mut count: libc::c_int = 0;
    match unsafe { libc::ioctl(0, libc::FIONREAD, &mut count) } {
        0 => count.max(0) as usize,
        _ => 0,
    }
}

/// How often the task that reads the keys asks again for those that the system
/// refuses it, and where it does not tell when one comes.
const REFUSED_PACE: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether standard input would give something, if only its end, where the system does not
/// tell when: macOS's `kqueue` and `poll` refuse `/dev/tty`, and its `select` does not.
fn readable() -> bool {
    unsafe {
        let mut input: libc::fd_set = std::mem::zeroed();
        libc::FD_SET(0, &mut input);
        let mut now = libc::timeval { tv_sec: 0, tv_usec: 0 };
        libc::select(1, &mut input, std::ptr::null_mut(), std::ptr::null_mut(), &mut now) > 0
    }
}

/// Whether the terminal gives lines, where a read of nothing is a Ctrl-D and not its end;
/// or none where it does not say, as one that is gone.
fn in_lines() -> Option<bool> {
    let mut settings: libc::termios = unsafe { std::mem::zeroed() };
    (unsafe { libc::tcgetattr(0, &mut settings) } == 0).then_some(settings.c_lflag & libc::ICANON != 0)
}

/// How a read of the keys went.
enum Took {
    /// What there was, which may be nothing.
    Bytes,
    /// The system refused it for now, or it is to be tried again after a pause.
    Refused,
    /// The terminal is gone.
    End,
}

/// Reads what standard input has, for the level that wants keys, and says how that
/// went: under the stack's lock, so that a question that comes after takes what is typed
/// after it. So the read does not wait: a Ctrl-Z may have discarded what there was, and
/// needs that lock to stop the program. The flag for that is of an opening of our own, as
/// every process with this input shares its. With `untold` the end is to be found here.
fn take_bytes(pending: &mut Vec<u8>, untold: bool) -> Option<(Arc<Keys>, Took)> {
    use std::io::ErrorKind::{Interrupted, WouldBlock};
    let stack = stack();
    let keys = top_wanting(&stack)?;
    let mut count = available();
    if count == 0 {
        // Read only where it may be the end, which gives nothing at once: in the
        // background any read stops the program.
        if !untold || !readable() {
            return Some((keys, Took::Bytes));
        }
        if stack.own.is_none() {
            return Some((keys, if in_lines().is_none() { Took::End } else { Took::Refused }));
        }
        count = 1;
    }
    super::tasks::stalls::here(super::tasks::stalls::Point::Typed);
    let input = stack.own.as_ref().map_or(0, AsRawFd::as_raw_fd);
    // Asked before: where C handles the signal that the read sends, the system makes the
    // read again by itself, for good, and with it this holds the lock.
    if super::io::refused(input) {
        return Some((keys, Took::Refused));
    }
    let start = pending.len();
    pending.resize(start + count, 0);
    let read = unsafe { libc::read(input, pending[start..].as_mut_ptr().cast(), count) };
    let refused = read < 0 && !matches!(std::io::Error::last_os_error().kind(), Interrupted | WouldBlock);
    let took = match read {
        1.. => Took::Bytes,
        0 if untold && in_lines() != Some(true) => Took::End,
        // As macOS's `/dev/tty` once the session has no terminal, its leader gone too: in
        // the background, where a read is refused as well, the terminal still answers.
        ..0 if untold && refused && in_lines().is_none() => Took::End,
        _ if untold || refused => Took::Refused,
        _ => Took::Bytes,
    };
    pending.truncate(start + read.max(0) as usize);
    Some((keys, took))
}

/// The terminal is gone, as when its window is closed: no key comes any more. Only what
/// the system says of its other end tells it, and nothing else that fails.
static GONE: AtomicBool = AtomicBool::new(false);

/// The keys that a terminal has, given to the level that wants them for as long as it is
/// there: then those of every level end, as they do when it is given back.
async fn read_keys() {
    give_keys().await;
    GONE.store(true, Ordering::SeqCst);
    stack().levels.iter().for_each(|level| level.keys.end());
}

/// Until the terminal is gone.
async fn give_keys() {
    use tokio::io::{Interest, unix::AsyncFd};
    // Standard input stays open while the program runs. The system may refuse to tell of
    // it, as macOS's does of `/dev/tty`: it is looked at now and then.
    let input = unsafe { AsyncFd::register_with_interest(0 as std::os::fd::RawFd, Interest::READABLE) }.ok();
    // Whether standard input has something to read, once it has, or none will come: a
    // terminal that is gone is ready for good, and has none.
    let bytes_come = || async {
        let Some(input) = &input else {
            while available() == 0 && !readable() {
                tokio::time::sleep(REFUSED_PACE).await;
            }
            return true;
        };
        loop {
            let Ok(mut guard) = input.readable().await else {
                // The host's runtime ends, and this task with it.
                std::future::pending::<()>().await;
                continue;
            };
            if available() > 0 {
                return true;
            }
            if guard.ready().is_read_closed() {
                return false;
            }
            guard.clear_ready();
        }
    };
    let mut pending = Vec::new();
    loop {
        let changed = WANTED.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let Some((keys, took)) = take_bytes(&mut pending, input.is_none()) else {
            pending.clear();
            changed.await;
            continue;
        };
        let (codes, used) = decode(&pending, matches!(took, Took::End));
        pending.drain(..used);
        let deliver = |codes: Vec<i64>| {
            if !codes.is_empty() {
                keys.state().queue.extend(codes);
                keys.ready.notify_one();
            }
        };
        deliver(codes);
        if matches!(took, Took::End) {
            return;
        }
        if matches!(took, Took::Refused) {
            // In the background, where the signal that would stop the program is
            // ignored or handled by C, or no shell would bring it back: the keys stay
            // there, and nothing says when the program may read them.
            _ = tokio::time::timeout(REFUSED_PACE, changed).await;
            continue;
        }
        if !pending.is_empty() {
            // A sequence cut short: the rest comes at once, or a lone
            // Escape is told from the start of one by the pause after it.
            let rest = tokio::time::timeout(std::time::Duration::from_millis(30), bytes_come()).await;
            // Where it is looked at now and then, the rest may be there untold.
            if rest != Ok(true) && available() == 0 {
                let (codes, used) = decode(&pending, true);
                pending.drain(..used);
                deliver(codes);
            }
            continue;
        }
        tokio::select! {
            came = bytes_come() => if !came {
                return;
            },
            _ = changed => {}
        }
    }
}

// The keys of `cli.Key`, as `terminalKey` gives them: the variant above 32
// bits, and below the character or the number of a function key.
const CHAR: i64 = 0;
const CTRL: i64 = 1;
const ALT: i64 = 2;
const ENTER: i64 = 3;
const TAB: i64 = 4;
const BACK_TAB: i64 = 5;
const BACKSPACE: i64 = 6;
const DELETE: i64 = 7;
const INSERT: i64 = 8;
const ESCAPE: i64 = 9;
const UP: i64 = 10;
const DOWN: i64 = 11;
const LEFT: i64 = 12;
const RIGHT: i64 = 13;
const HOME: i64 = 14;
const END: i64 = 15;
const PAGE_UP: i64 = 16;
const PAGE_DOWN: i64 = 17;
const FUNCTION: i64 = 18;

fn key(variant: i64, value: u32) -> i64 {
    (variant << 32) | i64::from(value)
}

/// The keys of the bytes, and how many bytes they took. A sequence cut
/// short at the end is left for more bytes, unless `last`: then an Escape
/// is a key of its own.
fn decode(bytes: &[u8], last: bool) -> (Vec<i64>, usize) {
    let mut keys = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match one(&bytes[at..], last) {
            Some((code, used)) => {
                keys.extend(code);
                at += used;
            }
            None => break,
        }
    }
    (keys, at)
}

/// The key the bytes start with, and how many it took; none for a sequence
/// cut short, and no key for one this does not know.
fn one(bytes: &[u8], last: bool) -> Option<(Option<i64>, usize)> {
    let first = bytes[0];
    let simple = |code| Some((Some(code), 1));
    match first {
        b'\r' | b'\n' => simple(key(ENTER, 0)),
        b'\t' => simple(key(TAB, 0)),
        0x7f | 0x08 => simple(key(BACKSPACE, 0)),
        0x1b => escape(bytes, last),
        0 => simple(key(CTRL, ' ' as u32)),
        1..=26 => simple(key(CTRL, u32::from(b'a' + first - 1))),
        28..=31 => simple(key(CTRL, u32::from(b"\\]^_"[usize::from(first - 28)]))),
        _ => {
            let length = match first {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            if bytes.len() < length {
                return if last { Some((None, bytes.len())) } else { None };
            }
            let character = std::str::from_utf8(&bytes[..length]).ok().and_then(|text| text.chars().next());
            Some((character.map(|c| key(CHAR, c as u32)), length))
        }
    }
}

/// A key that starts with Escape: an arrow or another key of a sequence,
/// Alt with a character, or Escape alone.
fn escape(bytes: &[u8], last: bool) -> Option<(Option<i64>, usize)> {
    let Some(&second) = bytes.get(1) else {
        return if last { Some((Some(key(ESCAPE, 0)), 1)) } else { None };
    };
    match second {
        b'[' => {
            // CSI: parameters, then the byte that ends it.
            let Some(end) = bytes[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                return if last { Some((Some(key(ALT, '[' as u32)), 2)) } else { None };
            };
            let parameters = std::str::from_utf8(&bytes[2..2 + end]).unwrap_or("");
            let number = parameters.split(';').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(1);
            let code = match bytes[2 + end] {
                b'A' => Some(key(UP, 0)),
                b'B' => Some(key(DOWN, 0)),
                b'C' => Some(key(RIGHT, 0)),
                b'D' => Some(key(LEFT, 0)),
                b'H' => Some(key(HOME, 0)),
                b'F' => Some(key(END, 0)),
                b'Z' => Some(key(BACK_TAB, 0)),
                b'P' => Some(key(FUNCTION, 1)),
                b'Q' => Some(key(FUNCTION, 2)),
                b'R' => Some(key(FUNCTION, 3)),
                b'S' => Some(key(FUNCTION, 4)),
                b'~' => match number {
                    1 | 7 => Some(key(HOME, 0)),
                    2 => Some(key(INSERT, 0)),
                    3 => Some(key(DELETE, 0)),
                    4 | 8 => Some(key(END, 0)),
                    5 => Some(key(PAGE_UP, 0)),
                    6 => Some(key(PAGE_DOWN, 0)),
                    11..=15 => Some(key(FUNCTION, number - 10)),
                    17..=21 => Some(key(FUNCTION, number - 11)),
                    23..=24 => Some(key(FUNCTION, number - 12)),
                    _ => None,
                },
                _ => None,
            };
            Some((code, 3 + end))
        }
        b'O' => {
            let Some(&third) = bytes.get(2) else {
                return if last { Some((Some(key(ALT, 'O' as u32)), 2)) } else { None };
            };
            let code = match third {
                b'A' => Some(key(UP, 0)),
                b'B' => Some(key(DOWN, 0)),
                b'C' => Some(key(RIGHT, 0)),
                b'D' => Some(key(LEFT, 0)),
                b'H' => Some(key(HOME, 0)),
                b'F' => Some(key(END, 0)),
                b'P'..=b'S' => Some(key(FUNCTION, u32::from(third - b'P') + 1)),
                _ => None,
            };
            Some((code, 3))
        }
        // Escape, then a key that is not a character: Escape alone.
        0x1b | 0..=31 | 0x7f => Some((Some(key(ESCAPE, 0)), 1)),
        _ => match one(&bytes[1..], last)? {
            (Some(code), used) if code >> 32 == CHAR => Some((Some(key(ALT, code as u32)), used + 1)),
            _ => Some((Some(key(ESCAPE, 0)), 1)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<(i64, u32)> {
        decode(bytes, true).0.into_iter().map(|code| (code >> 32, code as u32)).collect()
    }

    #[test]
    fn sequences_become_keys() {
        assert_eq!(keys(b"a\x1b[A\x1b[B\x1bOC\x1b[D"), [(CHAR, 'a' as u32), (UP, 0), (DOWN, 0), (RIGHT, 0), (LEFT, 0)]);
        assert_eq!(keys(b"\x1b[1;5A"), [(UP, 0)], "Ctrl with an arrow is the arrow");
        assert_eq!(keys(b"\x1b[3~\x1b[5~\x1b[6~\x1b[2~"), [(DELETE, 0), (PAGE_UP, 0), (PAGE_DOWN, 0), (INSERT, 0)]);
        assert_eq!(keys(b"\x1bOP\x1b[15~\x1b[24~"), [(FUNCTION, 1), (FUNCTION, 5), (FUNCTION, 12)]);
        assert_eq!(keys(b"\x1b[H\x1b[F\x1b[1~\x1b[4~"), [(HOME, 0), (END, 0), (HOME, 0), (END, 0)]);
        assert_eq!(keys(b"\r\t\x7f\x1b[Z"), [(ENTER, 0), (TAB, 0), (BACKSPACE, 0), (BACK_TAB, 0)]);
        assert_eq!(keys(b"\x03\x1a\x00"), [(CTRL, 'c' as u32), (CTRL, 'z' as u32), (CTRL, ' ' as u32)]);
        assert_eq!(keys(b"\x1bx\x1b\xc3\xb1"), [(ALT, 'x' as u32), (ALT, 'ñ' as u32)]);
        assert_eq!(keys("ñ€".as_bytes()), [(CHAR, 'ñ' as u32), (CHAR, '€' as u32)]);
        assert_eq!(keys(b"\x1b"), [(ESCAPE, 0)]);
        assert_eq!(keys(b"\x1b\x1b[A"), [(ESCAPE, 0), (UP, 0)]);
    }

    #[test]
    fn a_sequence_cut_short_waits_for_the_rest() {
        assert_eq!(decode(b"a\x1b", false), (vec![key(CHAR, 'a' as u32)], 1));
        assert_eq!(decode(b"\x1b[1;", false).1, 0);
        assert_eq!(decode(b"\xc3", false).1, 0);
        assert_eq!(decode(b"\x1b[", true).0, [key(ALT, '[' as u32)]);
    }

    /// Two channels of the keys of one level get them in order, one that nobody
    /// hears gives its key to the other, as does one whose wait was cut with
    /// the key on its way, and both close when the level ends.
    #[test]
    fn two_channels_share_the_keys_and_both_end() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};
        let keys = Arc::new(Keys::default());
        type Next = Pin<Box<dyn Future<Output = Coming>>>;
        // The key that comes, taken; none while it waits, and -1 at the end.
        let poll = |next: &mut Next| match next.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(mut coming) => Some(coming.key.take().unwrap_or(-1)),
            Poll::Pending => None,
        };
        let two = || -> (Next, Next) { (Box::pin(keys.clone().next()), Box::pin(keys.clone().next())) };
        let (mut one, mut other) = two();
        assert_eq!((poll(&mut one), poll(&mut other)), (None, None));
        keys.state().queue.extend([1, 2, 3]);
        keys.ready.notify_one();
        assert_eq!(poll(&mut one), Some(1));
        assert_eq!(poll(&mut other), None, "the first may come back");
        keys.settle(Some(1));
        assert_eq!(poll(&mut other), Some(1));
        keys.settle(None);
        let (mut one, mut other) = two();
        assert!(one.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready(), "given, and then cut");
        assert_eq!(poll(&mut other), Some(2));
        keys.settle(None);
        let (mut one, mut other) = two();
        assert_eq!(poll(&mut one), Some(3));
        keys.settle(None);
        one = Box::pin(keys.clone().next());
        assert_eq!((poll(&mut one), poll(&mut other)), (None, None));
        keys.end();
        assert_eq!((poll(&mut one), poll(&mut other)), (Some(-1), Some(-1)));
    }

    /// For the tests of the program's end, which leave the process's one stack
    /// as it was.
    static ENDS: Mutex<()> = Mutex::new(());

    /// Whether the program's end gave the terminal back, for a test that then
    /// lets the next one take it.
    fn given_back() -> bool {
        std::mem::take(&mut stack().ended)
    }

    /// A task that ends the program as its keys end gives the terminal back:
    /// the end of a level wakes it with nothing held. Here what wakes the task
    /// ends the program there and then, on the thread that releases.
    #[test]
    fn the_end_of_the_keys_may_end_the_program() {
        struct Ends;
        impl std::task::Wake for Ends {
            fn wake(self: Arc<Self>) {
                give_back();
            }
        }
        let _one = ENDS.lock().unwrap_or_else(|e| e.into_inner());
        let keys = Arc::new(Keys::default());
        let id = {
            let mut stack = stack();
            let id = stack.next;
            stack.next += 1;
            let mode = Mode { echo: true, lines: true, screen: false, signals: None };
            stack.levels.push(Level { id, mode, program: true, keys: keys.clone() });
            id
        };
        let waker = std::task::Waker::from(Arc::new(Ends));
        let mut next = Box::pin(keys.next());
        assert!(next.as_mut().poll(&mut std::task::Context::from_waker(&waker)).is_pending());
        release(id);
        assert!(given_back(), "the terminal was not given back");
    }

    /// The program's end waits a little for who has the terminal's lock, as
    /// one that takes a level or its keys has.
    #[test]
    fn the_programs_end_waits_for_who_changes_the_terminal() {
        let _one = ENDS.lock().unwrap_or_else(|e| e.into_inner());
        let held = stack();
        let (ask, asked) = std::sync::mpsc::channel();
        let (let_go, gone) = std::sync::mpsc::channel::<()>();
        let ends = std::thread::spawn(move || {
            crate::tasks::once_waited(std::time::Duration::ZERO, move || {
                ask.send(()).unwrap();
                gone.recv().unwrap();
            });
            give_back();
        });
        let waited = asked.recv().is_ok();
        drop(held);
        let _ = let_go.send(());
        ends.join().unwrap();
        assert!(waited && given_back(), "the terminal was not given back");
    }
}
