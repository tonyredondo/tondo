//! The orders a test tries (testing 8.10): a seed's order of the tasks on one
//! worker, or the choices a run is given and what it writes for the runner,
//! with the virtual clock of those runs (docs/refactor.md, phase 2).

use super::*;
use crate::config::config;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;

/// `TONDO_RT_SCHEDULE`, a seed in hex (`tondo test --schedules`): the
/// tasks run on one worker, the next one is the seed's choice among those
/// that can run, and each gives way between any two things it does that
/// others can see (`apart`), so each seed meets the program's tasks in
/// another order, and the same seed in the same one.
pub(super) fn exploring() -> Option<&'static AtomicU64> {
    static SEED: std::sync::OnceLock<Option<AtomicU64>> = std::sync::OnceLock::new();
    SEED.get_or_init(|| {
        // A recorded run, and its replay, run in one order, and so does one
        // whose choices are given.
        let given = crate::replay::on() || script().is_some();
        let text = config().schedule.clone().or_else(|| given.then(|| "0".into()))?;
        let seed = u64::from_str_radix(&text, 16).ok()?;
        // Every call that may wait gives way.
        attend(true);
        turn::one_at_a_time();
        Some(AtomicU64::new(seed))
    })
    .as_ref()
}

/// `TONDO_RT_ORDER`, the choices to make, as `0.2.1`, for `tondo test
/// --schedules all`, and after a `/` the tasks to run next, as `5.7`: the
/// rest are the first of each. A task goes by its name, which unlike its
/// number does not depend on the order. `TONDO_RT_ORDER_OUT` names the memory
/// where what the run did goes (`Trace`), so that the runner knows what else
/// it could have done and which of that would differ: a line for each choice,
/// `d <choice> <count> <tasks>`, with the tasks it was among, for a choice of
/// a task; `c <choice> <count>` for one of whether time passes; `s <task>` as a
/// task runs, and `CLOCK` as time passes; `g <task>` as one goes on by itself
/// below C, with no choice; `t <object>` for what it touches;
/// `r <object>` for what it only reads; `l <object>` and `u <object>` for a lock it takes, waiting for it, and lets
/// go of; `h <object>` for what it only comes after; `b` as it waits, and `x`
/// as a cancel ends that wait; `m` when it touches one thing more with no turn
/// of another's between; `n <task>` for one it starts; and `e` last, when it
/// did more than that memory takes.
pub(super) struct Script {
    pub(super) given: Vec<usize>,
    pub(super) made: usize,
    pub(super) next: VecDeque<u64>,
    pub(super) following: bool,
    out: Option<Trace>,
    /// The task chosen last when nothing said which, none for an arm of a
    /// `select`, and how many times in a row: a task that waits by spinning
    /// gives way after `FAIR` of them, and an arm to the next.
    pub(super) last: Option<u64>,
    pub(super) streak: usize,
}

impl Script {
    /// The choice among `count` things: the task to run next, where it is one.
    fn among(&mut self, count: usize, name: Option<&dyn Fn(usize) -> u64>) -> usize {
        let given = self.given.get(self.made);
        // They start at a choice: before it, a task that can run alone ran.
        let wanted = given.is_none() && (count > 1 || self.following);
        let wanted = self.next.front().copied().filter(|_| wanted).zip(name);
        let next = wanted.and_then(|(task, name)| (0..count).position(|at| name(at) == task));
        if next.is_some() {
            self.next.pop_front();
            self.following = true;
        }
        if count < 2 { 0 } else { self.choose(count, next, 'd', name) }
    }

    /// The choice given, or `next`, or by itself the first, unless that one has
    /// gone too long; `kind` is what the runner knows it by.
    fn choose(&mut self, count: usize, next: Option<usize>, kind: char, name: Option<&dyn Fn(usize) -> u64>) -> usize {
        let given = self.given.get(self.made).copied();
        let choice = given.or(next).unwrap_or_else(|| {
            let first = name.map(|name| name(0));
            self.streak = if first == self.last { self.streak + 1 } else { 1 };
            self.last = first;
            if self.streak <= FAIR {
                return 0;
            }
            self.streak = 0;
            name.and_then(|name| (0..count).position(|at| Some(name(at)) != first)).unwrap_or(1)
        }) % count;
        self.made += 1;
        if self.out.is_some() {
            let names = |name: &dyn Fn(usize) -> u64| (0..count).map(|at| name(at).to_string()).collect::<Vec<_>>();
            let tasks = name.map(names).unwrap_or_default().join(",");
            self.says(&format!("{kind} {choice} {count} {tasks}\n"));
        }
        choice
    }

    /// A line of what the run did. With no room for it, neither are those after
    /// it, which say nothing without it.
    fn says(&mut self, line: &str) {
        if self.out.as_mut().is_some_and(|out| out.add(line.as_bytes()).is_none()) {
            self.out = None;
        }
    }
}

/// What a run did, in memory that it shares with the runner: a line waits
/// for no disk, and stays there however the process ends.
struct Trace {
    file: File,
    /// The last piece of the file, the only one mapped, where that ends, and
    /// how much of it is written.
    piece: &'static mut [u8],
    end: usize,
    used: usize,
}

impl Trace {
    const PIECE: usize = 256 * 1024;
    /// All it takes, some half a million choices: an order that never ends
    /// would fill the memory of the machine, the runner's first, which holds
    /// several times as much of each.
    const MOST: usize = 32 * 1024 * 1024;
    const CUT: &[u8; 2] = b"e\n";

    /// The memory that `TONDO_RT_ORDER_OUT` names, for the test's process: the
    /// first of the executable `<device>:<inode>`, as a program that starts
    /// that one has the variable too, and so do those that the test starts.
    fn taken(name: &str) -> Option<Self> {
        let at = name.match_indices(':').nth(1)?.0;
        let ours = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
        if identity(&ours) != name[..at] {
            return None;
        }
        let file = opened(&name[at + 1..])?;
        if file.metadata().ok()?.len() != 0 {
            return None;
        }
        Self::new(file)
    }

    /// The first piece is there from the start, which tells the runner that
    /// the process took it.
    fn new(file: File) -> Option<Self> {
        let piece = Self::piece(&file, 0, Self::PIECE)?;
        Some(Self { file, piece, end: Self::PIECE, used: 0 })
    }

    /// The `size` bytes from `at` on, which the file then has.
    fn piece(file: &File, at: usize, size: usize) -> Option<&'static mut [u8]> {
        // Not of the program that a recording is of.
        let _outside = crate::replay::Outside::enter();
        let (access, descriptor) = (libc::PROT_READ | libc::PROT_WRITE, file.as_raw_fd());
        let from = at as libc::off_t;
        let piece = unsafe { libc::mmap(std::ptr::null_mut(), size, access, libc::MAP_SHARED, descriptor, from) };
        if piece == libc::MAP_FAILED {
            return None;
        }
        file.set_len((at + size) as u64).ok()?;
        Some(unsafe { std::slice::from_raw_parts_mut(piece.cast(), size) })
    }

    fn put(&mut self, bytes: &[u8]) {
        self.piece[self.used..][..bytes.len()].copy_from_slice(bytes);
        self.used += bytes.len();
    }

    /// The end of each piece has room to say that there is no other. The next
    /// takes the whole line, as one that names every task that can run may be
    /// longer than `PIECE`.
    fn add(&mut self, line: &[u8]) -> Option<()> {
        let left = self.piece.len() - self.used;
        if line.len() + Self::CUT.len() <= left {
            self.put(line);
            return Some(());
        }
        let size = (line.len() + Self::CUT.len()).next_multiple_of(Self::PIECE);
        let next = (self.end + size <= Self::MOST).then(|| Self::piece(&self.file, self.end, size)).flatten();
        let Some(next) = next else {
            self.put(Self::CUT);
            return None;
        };
        let (now, rest) = line.split_at(line.len().min(left));
        self.put(now);
        // With no gap before the next piece, as a zero there ends what is read.
        self.put(&b"\n\n"[..self.piece.len() - self.used]);
        self.goes_to(next);
        self.put(rest);
        Some(())
    }

    fn goes_to(&mut self, next: &'static mut [u8]) {
        let _outside = crate::replay::Outside::enter();
        (self.end, self.used) = (self.end + next.len(), 0);
        let last = std::mem::replace(&mut self.piece, next);
        unsafe { libc::munmap(last.as_mut_ptr().cast(), last.len()) };
    }
}

/// Which file it is.
fn identity(found: &std::fs::Metadata) -> String {
    format!("{}:{}", found.dev(), found.ino())
}

/// The memory of the runner's that a variable names, `<device>:<inode>:<path>`:
/// none when another file has that path by now.
fn opened(name: &str) -> Option<File> {
    let at = name.match_indices(':').nth(1)?.0;
    let file = File::options().read(true).write(true).open(&name[at + 1..]).ok()?;
    (identity(&file.metadata().ok()?) == name[..at]).then_some(file)
}

/// How many times in a row a run given its choices takes the same task, or
/// the first arm of a `select`, by itself while another can go: no scheduler
/// leaves a task spinning for ever, nor a `select` taking one arm, so
/// neither does an order (testing 8.10).
pub(super) const FAIR: usize = 1000;

pub(super) fn script() -> Option<&'static Mutex<Script>> {
    static SCRIPT: std::sync::OnceLock<Option<Mutex<Script>>> = std::sync::OnceLock::new();
    SCRIPT
        .get_or_init(|| {
            let text = config().order.clone()?;
            let mut out = None;
            let text = match text.strip_prefix("in:") {
                // Kept in a recording, as the memory is gone when it replays.
                // A program that the test starts takes none, and makes the
                // first of each choice.
                Some(name) => {
                    let taken = crate::replay::kept(|| {
                        out = config().order_out.as_deref().and_then(Trace::taken);
                        let text = out.as_ref().and_then(|_| std::io::read_to_string(opened(name)?).ok());
                        text.unwrap_or_default().into()
                    });
                    String::from_utf8(taken).unwrap_or_default()
                }
                None => {
                    out = config().order_out.as_deref().and_then(Trace::taken);
                    text
                }
            };
            let (given, next) = text.split_once('/').unwrap_or((&text, ""));
            // `2*5` is five choices of 2.
            let given = given
                .split('.')
                .flat_map(|choice| {
                    let (choice, times) = choice.split_once('*').unwrap_or((choice, "1"));
                    let times = times.parse().unwrap_or(1);
                    choice.parse().ok().map(|choice| std::iter::repeat_n(choice, times)).into_iter().flatten()
                })
                .collect();
            let next = next.split('.').filter_map(|task| task.parse().ok()).collect();
            crate::diagnostics::hook(crate::diagnostics::ORDERED);
            Some(Mutex::new(Script { given, made: 0, next, following: false, out, last: None, streak: 0 }))
        })
        .as_ref()
}

/// Whether what the run does goes to the runner.
#[cold]
#[inline(never)]
pub(super) fn noting() -> bool {
    script().is_some()
}

pub(super) fn noted(line: String) {
    let Some(script) = script() else { return };
    script.lock().unwrap_or_else(|e| e.into_inner()).says(&line);
}

/// How many objects had each address before the one there now, of those that
/// were touched.
static BEFORE: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());

/// What the runner knows an object by: its address, and another number for
/// each object that has it later. Tasks that touch only objects of their own
/// would else count as sharing them, and every order of theirs as one to try.
pub(super) fn named(object: usize) -> u64 {
    let before = *BEFORE.lock().unwrap_or_else(|e| e.into_inner()).entry(object).or_default();
    (object as u64).wrapping_add(before.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// The object that had these `size` bytes at `address` went, and another may
/// come there: `size` is no more than its own, as a neighbour that kept its
/// address with another name would hide what its tasks share.
pub(crate) fn address_gone(address: usize, size: usize) {
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    before.range_mut(address..address + size).for_each(|(_, before)| *before += 1);
}

/// The running task touched something other tasks may touch, for the runner
/// to try the orders in which that comes the other way around. An object that
/// may be touched goes with `Objects::gone_at`.
#[inline(always)]
pub(crate) fn touch(object: usize) {
    if crate::race::on() {
        touched(object);
    }
}

#[cold]
#[inline(never)]
pub(super) fn touched(object: usize) {
    tells('t', object);
}

/// Apart from its callers, as is all that only a run that explores orders
/// does: one that does not pays for the question alone.
#[cold]
#[inline(never)]
fn tells(how: char, object: usize) {
    TOUCHED.store(true, Ordering::Relaxed);
    if noting() {
        noted(format!("{how} {}\n", named(object)));
    }
}

/// Whether the task that runs touched something since it got its turn.
static TOUCHED: AtomicBool = AtomicBool::new(false);

/// A task gets its turn: it has touched nothing yet.
pub(super) fn begins() {
    TOUCHED.store(false, Ordering::Relaxed);
}

/// The running task goes on, with the turn of the program that its thread
/// waited for below C (`turn`): what it touches from here is a step of its own,
/// and not of the task that ran last. No choice of the order gave it the turn,
/// nor can one, which the runner is told, as an order that named it would wait
/// for it in vain. So not every order is tried, as is said of any that enters C
/// (`OUTSIDE`).
pub(super) fn goes_on() {
    let Some(task) = (unsafe { current().as_ref() }) else { return };
    begins();
    tools::note(|| format!("g {}\n", task.name));
}

/// Before the running task touches something, while exploring orders: it gives
/// way if it touched something since it got its turn. So no step touches more
/// than one thing, and any other task can come between two that a task
/// touches, as with several workers (testing 8.10). It must hold no lock of
/// the runtime's.
#[inline(always)]
pub(crate) fn apart() {
    if crate::race::on() {
        comes_apart();
    }
}

#[cold]
#[inline(never)]
fn comes_apart() {
    if !TOUCHED.load(Ordering::Relaxed) || exploring().is_none() {
        return;
    }
    // With frames of C on its stack, or as it collects cycles, it goes on,
    // which the runner is told: not every order is tried.
    if stays(current()) || crate::cycles::collecting_here() {
        return in_one_step();
    }
    give_way();
}

/// `reads`, in the step it is in.
pub(crate) fn reads_here(object: usize) {
    if crate::race::on() {
        tells('r', object);
    }
}

/// The running task touches more than one thing in the step it is in, which
/// the runner is told: not every order is tried.
pub(crate) fn in_one_step() {
    tools::note(|| "m\n".to_string());
}

#[cold]
#[inline(never)]
fn tells_apart(how: char, object: usize) {
    comes_apart();
    tells(how, object);
}

/// The running task uses something that others share, in a step of its own.
#[inline(always)]
pub(crate) fn uses(object: usize) {
    if crate::race::on() {
        tells_apart('t', object);
    }
}

/// `uses`, to read it alone: two that read it come to the same either way.
#[inline(always)]
pub(crate) fn reads(object: usize) {
    if crate::race::on() {
        tells_apart('r', object);
    }
}

/// `uses`, to take a lock, waiting while it is taken, and to let go of one:
/// who waits for it cannot tell when it came between the two. Under a deadline
/// it can, as that may end the wait before the lock is let go of.
#[inline]
pub(crate) fn takes(object: usize) {
    if crate::race::on() {
        tells_apart(if in_time() { 't' } else { 'l' }, object);
    }
}

/// The running task waits for another to end, which it only comes after
/// whenever it asks, but under a deadline, as in `takes`.
pub(super) fn follows(object: usize) {
    if !crate::race::on() {
        return;
    }
    if in_time() {
        uses(object);
    } else {
        tools::note(|| format!("h {}\n", named(object)));
    }
}

/// Whether a deadline may end the waits of the running task.
pub(crate) fn in_time() -> bool {
    unsafe { current().as_ref() }.is_some_and(|task| !task.withins.is_empty())
}

#[inline]
pub(crate) fn frees(object: usize) {
    if crate::race::on() {
        tells_apart('u', object);
    }
}

/// The running task asks whether it must stop, in a step of its own: whether
/// it was cancelled, and whether its deadline passed.
#[inline(always)]
pub(crate) fn asks() {
    if crate::race::on() {
        asks_apart();
    }
}

/// `touch` of a task, by its name: whether it was cancelled, which its own
/// steps ask and the one that cancels it says. A function of its own, by whose
/// name the compiler's tests know it from what else is touched.
#[cold]
#[inline(never)]
fn task_touched(task: &Task) {
    tells('t', task.name as usize);
}

#[inline(always)]
pub(super) fn touch_task(task: &Task) {
    if crate::race::on() {
        task_touched(task);
    }
}

#[cold]
#[inline(never)]
fn asks_apart() {
    let Some(task) = (unsafe { current().as_ref() }) else { return };
    comes_apart();
    task_touched(task);
    if !task.withins.is_empty() {
        tells('r', CLOCK);
    }
}

/// The clock of a run given its choices, as the runner knows it: what a task
/// touches when it asks for the time or sets a timer, and who touches it as
/// time passes. No address nor task has that number.
const CLOCK: usize = 2;

/// The running task reads the clock, in a step of its own.
#[inline]
pub(crate) fn asks_time() {
    reads(CLOCK);
}

/// It does in the step it is in.
#[inline]
pub(super) fn takes_time() {
    if crate::race::on() {
        tells('r', CLOCK);
    }
}

/// What every task reaches outside the program, as files and sockets, in the
/// orders of a test: what the program cannot see the identity of.
pub(super) const OUTSIDE: usize = 0;

/// Whether the running test reached outside the program, which a run of it
/// in another order would change again (testing 8.10).
pub(crate) static REACHED_OUTSIDE: AtomicBool = AtomicBool::new(false);

/// A test calls something that reaches outside the program.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_outside() {
    REACHED_OUTSIDE.store(true, Ordering::Relaxed);
    uses(OUTSIDE);
}

/// How far a run given its choices is ahead of the clock.
pub(super) static AHEAD: AtomicU64 = AtomicU64::new(0);

/// What the clock says, which a run given its choices moves itself.
pub(crate) fn clock_now() -> Instant {
    Instant::now() + Duration::from_nanos(AHEAD.load(Ordering::Relaxed))
}

/// How far the clock of a run given its choices is ahead, in nanoseconds.
pub(crate) fn ahead() -> u64 {
    AHEAD.load(Ordering::Relaxed)
}

/// How many tasks wait for what only the machine can give, in a run given its
/// choices, whose clock does not jump meanwhile. Each moves it by itself, never the
/// thread that ends its wait: whether time passes is a choice, and the choices of an
/// order are not to depend on which of two threads came first. As it goes down a task
/// runs, after which the worker looks at the clock, so no wake is owed for it.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// While it lasts, a task waits for what only the machine can give: the network, a
/// process, a call of C.
pub(crate) struct ClockHeld(bool);

impl Drop for ClockHeld {
    fn drop(&mut self) {
        if self.0 {
            HELD.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// The running task is to wait for the machine, until it lets go of this; not where
/// `really` says that it is no such wait.
pub(crate) fn holds_clock(really: impl FnOnce() -> bool) -> ClockHeld {
    let held = script().is_some() && really();
    if held {
        HELD.fetch_add(1, Ordering::SeqCst);
    }
    ClockHeld(held)
}

/// `holds_clock` for the call of C that this thread makes or goes on with, before it
/// gives the turn away, until `c_is_back`: said once for each, as a call back lets go
/// of it while the program's code runs.
pub(super) fn c_goes_on() {
    std::mem::forget(holds_clock(|| !kept().clock_held.replace(true)));
}

/// C returned, or calls back: with the turn, as who has it may look at the clock.
pub(super) fn c_is_back() {
    drop(ClockHeld(kept().clock_held.replace(false)));
}

/// Whether time passes as on the machine, as a task waits for it.
fn is_held() -> bool {
    HELD.load(Ordering::SeqCst) != 0
}

/// In a run given its choices nothing waits for the clock: time goes to the
/// next timer once no task can run, and sooner is one more choice, so that a
/// timeout that comes before an answer is an order like any other. When the
/// task to run next cannot, it waits for that. While a task waits for the machine
/// time does neither, or a limit would come before an answer that is on its way,
/// and one that the machine's clock measures after what it is to end: the timers
/// that are due come, and no other.
pub(super) fn time_passes(queue: &mut Queue) {
    if is_held() {
        while timers::waited(queue) && queue.timers.peek().is_some_and(|timer| timer.at <= clock_now()) {
            timers::fire(queue, clock_wakes());
        }
        return;
    }
    if !timers::waited(queue) {
        return;
    }
    let sooner = || {
        let mut script = script()?.lock().unwrap_or_else(|e| e.into_inner());
        let next = script.next.front().copied().filter(|_| script.made >= script.given.len());
        let can = |next| queue.runnable.iter().any(|&task| unsafe { (*task).name } == next);
        let passes = next.is_some_and(|next| !can(next));
        if next == Some(CLOCK as u64) {
            script.next.pop_front();
        }
        script.following |= passes;
        Some(queue.runnable.is_empty() || script.choose(2, passes.then_some(1), 'c', None) == 1)
    };
    if sooner() == Some(true) {
        to_next_timer(queue);
    }
}

/// Time passes up to the next timer, which ends its wait: a step of the
/// clock's, that touches the task it wakes. One timer at a time and by nothing
/// else, as the time that the machine takes is no choice of the order.
fn to_next_timer(queue: &mut Queue) {
    let Some(at) = queue.timers.peek().map(|timer| timer.at) else { return };
    let left = at.saturating_duration_since(clock_now());
    AHEAD.fetch_add(left.as_nanos() as u64, Ordering::Relaxed);
    timers::fire(queue, clock_wakes());
}

/// A step of the clock's, and what it touches of the task that it wakes.
pub(super) fn clock_wakes() -> impl FnOnce(*mut Task) {
    tools::note(|| format!("s {CLOCK}\nt {CLOCK}\n"));
    |task| tools::note(|| format!("t {0}\nn {0}\n", unsafe { (*task).name }))
}

/// A choice among `count` things, when the run is given its choices: of
/// tasks, `name` gives each one's. Only what is asked for is named, as a run
/// with thousands that can run makes a choice among them at each step.
pub(super) fn scripted(count: usize, name: Option<&dyn Fn(usize) -> u64>) -> Option<usize> {
    Some(script()?.lock().unwrap_or_else(|e| e.into_inner()).among(count, name))
}

/// Whether the running task runs a breakpoint's condition in a run that is recorded or
/// replayed (`ALONE`). It gives its turn to no other task and draws nothing of the
/// order's, as neither is of the run.
pub(crate) fn runs_alone() -> bool {
    crate::replay::on() && unsafe { current().as_ref() }.is_some_and(|task| task.is_showing(ALONE))
}

/// After a task reads a cell of `std.sync`, while exploring orders: by the
/// seed, it drops below the others and they run, so that a write of theirs
/// comes before its own and a lost update does not depend on chance.
pub(crate) fn may_lose_update() {
    let Some(seed) = exploring().filter(|_| !runs_alone()) else { return };
    // The choice of the task to run next covers it, given the choices.
    if script().is_none() && seeded(seed).is_multiple_of(2) {
        if let Some(task) = unsafe { current().as_mut() } {
            task.priority = 1;
        }
        give_way();
    }
}

/// Where the system leaves a window between two steps another task can see,
/// while exploring orders: a socket bound and not yet listening, or a signal
/// sent to the program and not yet arrived. By the seed, the window lasts:
/// a pause of a few milliseconds, or, given its choices, the clock moved to
/// the next timer, as one more choice, unless it is held; and the other tasks run
/// first. So a window of microseconds is as wide as a task that polls needs, and the
/// seed that shows it shows it again (testing 8.10).
pub(crate) fn window() {
    let Some(seed) = exploring().filter(|_| !runs_alone()) else { return };
    let lasts = match script() {
        Some(_) => scripted(2, None) == Some(1),
        None => seeded(seed).is_multiple_of(2),
    };
    if !lasts {
        return;
    }
    match script() {
        Some(_) if is_held() => {} // Other tasks may run, but their timers have to wait.
        Some(_) => {
            let mut queue = queue();
            if timers::waited(&mut queue) {
                to_next_timer(&mut queue);
            }
        }
        None => std::thread::sleep(Duration::from_millis(1 + seeded(seed) % 20)),
    }
    if let Some(task) = unsafe { current().as_mut() } {
        task.priority = 1;
    }
    give_way();
}

/// Where the order of two tasks can change without a wait nor anything that
/// the running one touches, while exploring orders: a task spawned, which may
/// go first.
pub(crate) fn may_switch() {
    if exploring().is_some() {
        give_way();
    }
}

/// Where the task to run next is among those that can, while exploring
/// orders (testing 8.10), by PCT or, with one seed in four, at random: each
/// task has a priority the seed gives
/// as it starts, the highest runs, and at two of its steps, which the seed
/// chooses within a scale it chooses too, the task that would run drops
/// below all, so that an order that needs a task to stop at a few given
/// steps comes with a probability that does not fall with the program's
/// length.
pub(super) fn prioritized(seed: &AtomicU64, queue: &mut Queue) -> usize {
    let runnable = &queue.runnable;
    if script().is_some() {
        let name = |at: usize| unsafe { (*runnable[at]).name };
        let mut behind = BEHIND.lock().unwrap_or_else(|e| e.into_inner());
        return after_others(&mut behind, runnable.len(), &name, |count, name| {
            scripted(count, Some(name)).unwrap_or(0)
        });
    }
    let chosen = by_priority(seed, runnable);
    queue.fairness.fair(runnable.len(), chosen, |at| unsafe { ((*runnable[at]).name, (*runnable[at]).priority) })
}

/// The seeded worker counts its choices under the queue lock. A group
/// that alternates can pass another task forever without any one of
/// them running twice in a row, so count passes of the head too.
pub(super) struct Fairness {
    last: u64,
    streak: usize,
    passed: usize,
}

impl Fairness {
    pub(super) const fn new() -> Self {
        Self { last: 0, streak: 0, passed: 0 }
    }

    /// Keep the next task by priority after a streak (testing 8.10).
    /// If that passes the head once more, the very next turn is its.
    /// A task made runnable always joins at the back, so giving the
    /// head its turn eventually reaches every task already in the queue.
    fn fair(&mut self, count: usize, chosen: usize, task: impl Fn(usize) -> (u64, u64)) -> usize {
        if count < 2 {
            *self = Self::new();
            return chosen;
        }
        let next = if self.streak == FAIR && task(chosen).0 == self.last {
            (0..count).filter(|&at| at != chosen).max_by_key(|&at| task(at).1).unwrap()
        } else if self.passed >= FAIR {
            0
        } else {
            chosen
        };
        let name = task(next).0;
        self.streak = if name == self.last { self.streak + 1 } else { 1 };
        self.last = name;
        self.passed = if next == 0 { 0 } else { self.passed + 1 };
        next
    }
}

/// The task a seed's priorities choose among `runnable` (PCT), or, in one
/// seed of four, one at random.
fn by_priority(seed: &AtomicU64, runnable: &VecDeque<*mut Task>) -> usize {
    static STEPS: AtomicU64 = AtomicU64::new(0);
    static CHANGES: std::sync::OnceLock<[u64; 2]> = std::sync::OnceLock::new();
    let changes = CHANGES.get_or_init(|| {
        // From a few steps, as a short test has, to a long one's.
        let scale = 1 << (2 + seeded(seed) % 18);
        [1 + seeded(seed) % scale, 1 + seeded(seed) % scale]
    });
    // One seed in four chooses at random at every step instead: what comes
    // of a change in the right step comes far more often in a short test.
    static WALKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *WALKS.get_or_init(|| seeded(seed).is_multiple_of(4)) {
        return seeded(seed) as usize % runnable.len();
    }
    let step = STEPS.fetch_add(1, Ordering::Relaxed) + 1;
    let priority = |at: usize| unsafe { (*runnable[at]).priority };
    let highest = (0..runnable.len()).max_by_key(|&at| priority(at)).unwrap_or(0);
    // A change: below every priority a task starts with, and below the
    // earlier changes'.
    if let Some(change) = changes.iter().position(|&c| c == step) {
        let task = runnable[highest];
        unsafe { (*task).priority = (changes.len() - change) as u64 };
        return (0..runnable.len()).max_by_key(|&at| priority(at)).unwrap_or(0);
    }
    highest
}

/// Whether the tasks run on one thread in an order a seed gives, where
/// nothing that runs meanwhile on another thread may change what they do.
pub(crate) fn deterministic() -> bool {
    exploring().is_some()
}

/// The priority a task starts with while exploring orders by a seed: one
/// the seed gives, above every priority a change gives (`prioritized`).
pub(super) fn first_priority(seed: &AtomicU64) -> u64 {
    seeded(seed) | 1 << 63
}

/// The next number of the seed's sequence (SplitMix64).
pub(super) fn seeded(state: &AtomicU64) -> u64 {
    let mut z = state.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The task that goes after every other that can run, by its name, and how many
/// more turns they have before its own.
static BEHIND: Mutex<Option<(u64, usize)>> = Mutex::new(None);

/// In a run given its choices, the other tasks that can run go before the
/// running one, for some turns: a test's own, once it is over, waits for them.
/// The order chooses among them alone, as what it had yet to say of the test's
/// may name that one for as long as it waits, and they would have no turn.
pub(crate) fn others_first() {
    let Some(task) = (unsafe { current().as_ref() }).filter(|_| script().is_some()) else { return };
    // A tenth of those that one that never ends has while the test's sleeps.
    let behind = (task.name, FAIR / 10);
    *BEHIND.lock().unwrap_or_else(|e| e.into_inner()) = Some(behind);
    give_way();
    *BEHIND.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The test runner is about to sleep to look again for tasks it left.
/// If only a lock wait can end, its limit is on the machine's clock.
/// Jumping from one look to the next would spend the whole test's allowance
/// before that limit. Leave a timer of the program free to wake the holder.
pub(crate) fn test_poll_clock() -> ClockHeld {
    holds_clock(|| {
        let mut queue = queue();
        !queue.limits.is_empty() && queue.runnable.is_empty() && !timers::waited(&mut queue)
    })
}

/// Which of `count` tasks goes, `behind` after the others: `choose` takes one of
/// those it is given. It is asked for a task that goes alone too, as that is a
/// step of the order, which says who goes at each.
fn after_others(
    behind: &mut Option<(u64, usize)>,
    count: usize,
    name: &dyn Fn(usize) -> u64,
    choose: impl FnOnce(usize, &dyn Fn(usize) -> u64) -> usize,
) -> usize {
    let last = behind.as_ref().and_then(|&(last, _)| (0..count).find(|&at| name(at) == last));
    let Some((last, (_, turns))) = last.zip(behind.as_mut()) else { return choose(count, name) };
    if count == 1 || *turns == 0 {
        choose(1, &|_| name(last));
        return last;
    }
    *turns -= 1;
    let other = |at: usize| at + usize::from(at >= last);
    other(choose(count - 1, &|at| name(other(at))))
}

/// Puts the running task back among those that can run, and lets the
/// worker choose again; not with C frames on its stack, which stay on
/// their thread, nor from a condition that runs alone.
pub(super) fn give_way() {
    let task = current();
    if task.is_null() {
        return;
    }
    if stays(task) || runs_alone() {
        return;
    }
    unsafe {
        // The worker sees a task notified while switching out, and makes
        // it runnable again.
        (*task).state.store(NOTIFIED, Ordering::Release);
        switch(&mut (*task).sp, *home());
    }
}

#[cfg(test)]
mod tests {
    use super::{FAIR, Fairness, Script, Trace, identity};
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicU64;

    /// A window may give another task a turn even when a wait for the machine
    /// keeps the clock from jumping to the next timer.
    #[test]
    fn a_window_still_offers_a_turn_while_the_clock_is_held() {
        let path = "tasks::orders::tests::a_window_still_offers_a_turn_while_the_clock_is_held";
        if !crate::passes_alone(path, None) {
            return;
        }
        // In the child before it starts a worker, choose the long window twice.
        unsafe { std::env::set_var("TONDO_RT_ORDER", "1.1") };
        unsafe extern "C" fn main() -> i32 {
            let made = || super::script().unwrap().lock().unwrap().made;
            let wait = super::Wait::new();
            let held = super::holds_clock(|| true);
            assert!(super::add_timer(super::Duration::from_secs(3600), wait.clone(), 0));
            let before = made();
            super::window();
            assert!(made() > before, "the window offered no choice");
            assert_eq!(super::ahead(), 0, "the held clock jumped");
            drop(held);
            super::window();
            assert_eq!(wait.index(), 0, "the free clock did not reach the timer");
            0
        }
        assert_eq!(super::run_main(main), 0);
    }

    /// A new file of the test's, which goes with its last user.
    fn file(name: &str) -> (std::path::PathBuf, std::fs::File) {
        let path = std::env::temp_dir().join(format!("tondo-{name}-{}", std::process::id()));
        let file = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    /// What a run says is in the file as it says it, whole across its pieces,
    /// and after it only zeros; and what is past the most it takes is not,
    /// which its last line says.
    #[test]
    fn what_a_run_did_is_in_the_file_across_its_pieces() {
        let (path, given) = file("trace");
        let mut trace = Trace::new(given).unwrap();
        let mut said = Vec::new();
        // Lines of every length, so that they end everywhere in a piece.
        let mut steps = (0..).map(|step: usize| format!("t {step}{}\n", "0".repeat(step % 23)));
        // The lines there, of which an empty one says nothing, and the rest.
        let there = || {
            let all = std::fs::read_to_string(&path).unwrap();
            let (lines, rest) = all.split_at(all.find('\0').unwrap_or(all.len()));
            assert!(rest.bytes().all(|byte| byte == 0));
            (
                lines.lines().filter(|line| !line.is_empty()).map(|line| format!("{line}\n")).collect::<Vec<_>>(),
                all.len(),
            )
        };
        while trace.end <= 3 * Trace::PIECE {
            said.extend(steps.next());
            trace.add(said.last().unwrap().as_bytes()).unwrap();
        }
        assert!(there() == (said.clone(), 4 * Trace::PIECE));
        // One longer than a piece, and one that leaves nothing of its last.
        let longer: fn(&Trace) -> usize = |_| 2 * Trace::PIECE + 7;
        let whole: fn(&Trace) -> usize = |trace| trace.piece.len() - trace.used + Trace::PIECE;
        for length in [longer, whole] {
            let length = length(&trace);
            said.push(format!("d {}\n", "7".repeat(length - 3)));
            trace.add(said.last().unwrap().as_bytes()).unwrap();
            assert!(there().0 == said, "a line of {length}");
        }
        for line in steps {
            if trace.add(line.as_bytes()).is_none() {
                break;
            }
            said.push(line);
        }
        said.push("e\n".into());
        assert!(there() == (said, Trace::MOST));
        std::fs::remove_file(&path).unwrap();
    }

    /// The memory goes to the first process of the test's executable: not to
    /// one that starts it, as an `--exec`, nor to those that the test starts,
    /// nor to anything by the path of what is gone.
    #[test]
    fn only_the_process_of_the_test_takes_the_order() {
        let (path, given) = file("taken");
        let name = identity(&given.metadata().unwrap());
        let ours = identity(&std::env::current_exe().unwrap().metadata().unwrap());
        let of = |executable: &str, file: &str| Trace::taken(&format!("{executable}:{file}:{}", path.display()));
        assert!(of(&name, &name).is_none(), "another executable took it");
        assert!(of(&ours, &ours).is_none(), "another file was taken for it");
        assert!(of(&ours, &name).is_some());
        assert!(of(&ours, &name).is_none(), "it was taken twice");
        std::fs::remove_file(&path).unwrap();
        assert!(of(&ours, &name).is_none());
    }

    /// The tasks to run next are followed also where one goes after the others:
    /// its own turn, alone or once theirs are over, is a step of the order like
    /// any, and those after it are not a step behind.
    #[test]
    fn an_order_is_followed_past_the_task_that_goes_last() {
        for (turns, ready) in [(1, [1, 2]), (5, [2, 1])] {
            // Past its first choice, from which they are followed.
            let next = VecDeque::from([2, 1, 4, 3]);
            let mut script =
                Script { given: vec![0], made: 1, next, following: true, out: None, last: None, streak: 0 };
            let mut goes = |behind: &mut Option<(u64, usize)>, ready: &[u64]| {
                let at = super::after_others(behind, ready.len(), &|at| ready[at], |count, name| {
                    script.among(count, Some(name))
                });
                ready[at]
            };
            let mut behind = Some((1, turns));
            assert_eq!(goes(&mut behind, &ready), 2);
            // Alone, or its turns over with another that can run.
            assert_eq!(goes(&mut behind, if turns == 1 { &[2, 1] } else { &[1] }), 1);
            assert_eq!(goes(&mut None, &[3, 4]), 4, "{turns} turns");
            assert_eq!(goes(&mut None, &[1, 3]), 3, "{turns} turns");
        }
    }

    /// Two tasks take turns in front of three others. Each pick moves
    /// the task to the back as it gives way. No choice changes until
    /// the head has been passed a thousand times, then each head runs.
    #[test]
    fn alternating_tasks_give_every_waiter_a_turn() {
        let mut fairness = Fairness::new();
        let mut ready = VecDeque::from([1, 2, 3, 4, 5]);
        for head in 1..=3 {
            for step in 0..=FAIR {
                let name = 4 + (step % 2) as u64;
                let chosen = ready.iter().position(|&task| task == name).unwrap();
                let at = fairness.fair(ready.len(), chosen, |i| (ready[i], ready[i]));
                let ran = ready.remove(at).unwrap();
                assert_eq!(ran, if step == FAIR { head } else { name });
                ready.push_back(ran);
            }
        }
    }

    /// A streak and a wait can reach their bounds on the same step.
    /// The next priority goes first, then the task that waited.
    #[test]
    fn the_next_priority_still_follows_a_streak() {
        let mut fairness = Fairness::new();
        let mut ready = VecDeque::from([(1, 10), (2, 20), (3, 30)]);
        for expected in std::iter::repeat_n(3, 1000).chain([2, 1]) {
            let chosen = ready.iter().position(|&(name, _)| name == 3).unwrap();
            let at = fairness.fair(ready.len(), chosen, |i| ready[i]);
            let ran = ready.remove(at).unwrap();
            assert_eq!(ran.0, expected);
            ready.push_back(ran);
        }
    }

    /// Every task starts above the two changes, whose priorities are 1 and
    /// 2, and where the seed puts it, which differs from task to task.
    #[test]
    fn tasks_start_above_the_changes_where_the_seed_puts_them() {
        let seed = AtomicU64::new(7);
        let firsts: Vec<u64> = (0..1000).map(|_| super::first_priority(&seed)).collect();
        assert!(firsts.iter().all(|&first| first > 2));
        let distinct: std::collections::HashSet<u64> = firsts.iter().copied().collect();
        assert!(distinct.len() > 990, "{} distinct priorities of 1000", distinct.len());
    }
}
