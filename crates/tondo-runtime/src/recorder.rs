//! What `tondo trace` records (toolchain 7.5): while a tool traces the
//! program, the runtime's events, each kept by the thread it happens on,
//! and every millisecond of processor time a sample of where a thread is,
//! for a profile. Recording nothing costs a load where each event would be.

use std::cell::{Cell, UnsafeCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Whether threads are sampled: while a tool traces the program, or while
/// a test build profiles its tests.
static SAMPLING: AtomicBool = AtomicBool::new(false);

/// Whether a tool traces the program now.
#[inline]
pub(crate) fn on() -> bool {
    super::tasks::tools::listens(super::tasks::tools::RECORDER)
}

/// Nanoseconds of the monotonic clock, which a signal handler may read, for
/// what the tools are told alone: as `replay::clock`, no recording holds it.
pub(crate) fn now() -> u64 {
    let _outside = super::replay::Outside::enter();
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// The frames of a stack a trace keeps: return addresses, innermost first.
#[derive(Clone, Copy)]
pub(crate) struct Stack {
    frames: [usize; DEPTH],
    count: usize,
}

const DEPTH: usize = 64;

impl Stack {
    pub(crate) const EMPTY: Stack = Stack { frames: [0; DEPTH], count: 0 };

    pub(crate) fn of(addresses: impl Iterator<Item = usize>) -> Stack {
        let mut stack = Stack::EMPTY;
        for address in addresses.take(DEPTH) {
            stack.frames[stack.count] = address;
            stack.count += 1;
        }
        stack
    }

    pub(crate) fn frames(&self) -> &[usize] {
        &self.frames[..self.count]
    }
}

/// The frames an event keeps, as many as it has.
pub(crate) fn frames(addresses: impl Iterator<Item = usize>) -> Box<[usize]> {
    addresses.take(DEPTH).collect()
}

pub(crate) enum Event {
    /// A task started to run on this thread.
    Run {
        task: u64,
    },
    /// It stopped: it finished, waits where the stack says, or let others
    /// run.
    Stop {
        task: u64,
        why: Stop,
    },
    /// A task started another, whose code is at `code`, from `at`.
    Spawn {
        task: u64,
        parent: u64,
        code: usize,
        at: Box<[usize]>,
    },
    /// The collector stopped the workers for `took` nanoseconds.
    Pause {
        took: u64,
    },
    /// A call of C that took `took` nanoseconds, made from `at`.
    Call {
        task: u64,
        took: u64,
        at: Box<[usize]>,
    },
    Panic {
        task: u64,
        message: String,
    },
}

pub(crate) enum Stop {
    Done,
    Waits(Box<[usize]>),
    Yields,
}

/// A thread's events since the tool last took them.
struct Buffer {
    thread: u32,
    kept: Mutex<Kept>,
}

struct Kept {
    events: Vec<(u64, Event)>,
    /// How many it may keep: `SHARE`, and what it took of `FREE`.
    room: usize,
    /// How many it had no room for.
    dropped: u64,
}

static BUFFERS: Mutex<Vec<&'static Buffer>> = Mutex::new(Vec::new());
static THREADS: AtomicU32 = AtomicU32::new(0);
/// Events that a thread always has room for between two reads of the tool. One
/// that makes more takes room for as many again from what is free for all, so
/// that a thread that makes them all may have it all; with none free they are
/// dropped, and counted.
const SHARE: usize = 1 << 10;
/// What is free for all when nothing is recorded.
const COMMON: usize = 1 << 18;
static FREE: AtomicUsize = AtomicUsize::new(COMMON);

thread_local! {
    static BUFFER: Cell<Option<&'static Buffer>> = const { Cell::new(None) };
    static THREAD: Cell<u32> = const { Cell::new(0) };
}

/// This thread's number in a trace, from 1, which the main thread takes
/// first.
pub(crate) fn thread() -> u32 {
    THREAD.with(number_of)
}

pub(crate) fn number_of(thread: &Cell<u32>) -> u32 {
    if thread.get() == 0 {
        thread.set(THREADS.fetch_add(1, Ordering::Relaxed) + 1);
    }
    thread.get()
}

/// Where this thread's number is, for `tasks::Here`.
pub(crate) fn number_here() -> *const Cell<u32> {
    THREAD.with(std::ptr::from_ref)
}

pub(crate) fn record(event: Event) {
    let at = now();
    let buffer = BUFFER.with(|cell| {
        if let Some(buffer) = cell.get() {
            return buffer;
        }
        let kept = Mutex::new(Kept { events: Vec::new(), room: SHARE, dropped: 0 });
        let buffer: &'static Buffer = Box::leak(Box::new(Buffer { thread: thread(), kept }));
        BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).push(buffer);
        cell.set(Some(buffer));
        buffer
    });
    let mut kept = buffer.kept.lock().unwrap_or_else(|e| e.into_inner());
    if kept.events.len() < kept.room || more_room(&mut kept) {
        kept.events.push((at, event));
    } else {
        kept.dropped += 1;
    }
}

/// Takes more room for a thread that has none, if there is some. One that dropped
/// an event drops all until they are taken, so that nothing it has comes after.
#[cold]
fn more_room(kept: &mut Kept) -> bool {
    let took = kept.dropped == 0
        && FREE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |free| free.checked_sub(SHARE)).is_ok();
    kept.room += if took { SHARE } else { 0 };
    took
}

/// An event, with its time and thread.
pub(crate) type Recorded = (u64, u32, Event);

/// What the threads recorded since the last time.
#[derive(Default)]
pub(crate) struct Taken {
    /// In the order of their times.
    pub(crate) events: std::vec::IntoIter<Recorded>,
    /// How many more there were, after them, and the threads they were of.
    pub(crate) dropped: u64,
    pub(crate) cut: Vec<u32>,
}

pub(crate) fn take_events() -> Taken {
    let (mut events, mut dropped, mut cut) = (Vec::new(), 0, Vec::new());
    for buffer in BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let empty = Kept { events: Vec::new(), room: SHARE, dropped: 0 };
        let kept = std::mem::replace(&mut *buffer.kept.lock().unwrap_or_else(|e| e.into_inner()), empty);
        FREE.fetch_add(kept.room - SHARE, Ordering::Relaxed);
        dropped += kept.dropped;
        cut.extend((kept.dropped > 0).then_some(buffer.thread));
        events.extend(kept.events.into_iter().map(|(at, event)| (at, buffer.thread, event)));
    }
    events.sort_by_key(|(at, ..)| *at);
    Taken { events: events.into_iter(), dropped, cut }
}

// ---------------------------------------------------------------------------
// Samples
// ---------------------------------------------------------------------------

/// A sample: where a thread was, when. The signal handler that writes it
/// may not allocate or lock, so samples go in a ring made in advance, each
/// slot marked with the sequence number of the sample it holds.
struct Slot {
    written: AtomicU64,
    thread: UnsafeCell<u32>,
    at: UnsafeCell<u64>,
    stack: UnsafeCell<Stack>,
    /// The labels of the task that ran (`labels`).
    labels: UnsafeCell<u32>,
    /// The processor time its thread had taken (`thread_time`).
    cpu: UnsafeCell<u64>,
}

unsafe impl Sync for Slot {}

const SLOTS: usize = 8192;
/// 4 MiB, made when the first trace starts.
static RING: std::sync::atomic::AtomicPtr<Slot> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

fn ring() -> &'static [Slot] {
    let ring = RING.load(Ordering::Acquire);
    match ring.is_null() {
        true => &[],
        false => unsafe { std::slice::from_raw_parts(ring, SLOTS) },
    }
}
/// The sequence number of the next sample, and of the next one to read.
static NEXT: AtomicU64 = AtomicU64::new(0);
static READ: Mutex<u64> = Mutex::new(0);

/// The samples a profile or a trace took of the threads, since the start.
pub(crate) fn taken() -> u64 {
    NEXT.load(Ordering::Relaxed)
}
const BUSY: u64 = u64::MAX;

/// The handler of `SIGPROF`, which the processor time of the process
/// raises every millisecond on the thread that runs.
pub(crate) extern "C" fn sample(signal: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    if unsafe { crate::handlers::passed(signal, sample as *const () as usize, info, context) } {
        return;
    }
    // A handler leaves `errno` as it found it.
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    #[cfg(target_os = "macos")]
    let errno = unsafe { libc::__error() };
    let saved = unsafe { *errno };
    // Its calls come when the processor time says, which a recording does
    // not repeat: they are not the program's.
    let _outside = crate::replay::Outside::enter();
    let here = crate::tasks::Here::interrupted();
    let (_, pc, fp, _) = unsafe { crate::trace::faulted(here.as_ref(), info, context) };
    // A dump asks a thread that runs on where it is with this signal too.
    if let Some(here) = &here {
        crate::tasks::answer_where(here, pc, fp);
    }
    // On macOS a worker is signalled whether it runs or waits: only one
    // that runs a task makes a sample.
    if !SAMPLING.load(Ordering::Relaxed) {
        unsafe { *errno = saved };
        return;
    }
    HEARD.fetch_add(1, Ordering::Relaxed);
    if cfg!(target_os = "macos") && here.is_none_or(|here| here.current().is_null()) {
        IDLE.fetch_add(1, Ordering::Relaxed);
        unsafe { *errno = saved };
        return;
    }
    // On Linux the signal comes to whichever thread runs: one that serves
    // the tools, as the one that sends this profile to its tool, is not the
    // program, and its time is the profile's own.
    if cfg!(target_os = "linux") && here.is_some_and(|here| here.serves_tools()) {
        IDLE.fetch_add(1, Ordering::Relaxed);
        unsafe { *errno = saved };
        return;
    }
    // In C, which may keep no frame pointers, the trace goes on from where
    // the program called it. The place it stopped at is kept one past it,
    // as the return addresses after it are, which name the call before.
    let stack = Stack::of(std::iter::once(pc + 1).chain(crate::trace::interrupted_at(here.as_ref(), pc, fp)));
    let ring = ring();
    if ring.is_empty() {
        unsafe { *errno = saved };
        return;
    }
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let slot = &ring[sequence as usize % SLOTS];
    slot.written.store(BUSY, Ordering::Relaxed);
    std::sync::atomic::fence(Ordering::Release);
    unsafe {
        // One that never came into a library's runtime has no number.
        let number = || (libc::pthread_self() as usize >> 8) as u32 | 1 << 31;
        *slot.thread.get() = here.map_or_else(number, |here| here.thread());
        *slot.at.get() = now();
        *slot.stack.get() = stack;
        *slot.labels.get() = here.map_or(0, |here| here.labels());
        *slot.cpu.get() = thread_time();
    }
    slot.written.store(sequence + 1, Ordering::Release);
    unsafe { *errno = saved };
}

/// A sample: when, on which thread, where, the labels of its task, and the
/// processor time its thread had taken.
pub(crate) type Sample = (u64, u32, Stack, u32, u64);

/// The processor time the thread that runs has taken, in nanoseconds, as a
/// signal handler may ask for it: one call to the kernel, no lock.
fn thread_time() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// The processor time each sample stands for, in nanoseconds: what its
/// thread took since that thread's sample before, or `period` for a
/// thread's first, or one whose clock did not move. A round of the
/// sampler that came late, or a sample that was lost, then still counts
/// the time that passed.
pub(crate) fn weights(samples: &[(u32, u64)], period: i64) -> Vec<i64> {
    let mut before: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    samples
        .iter()
        .map(|&(thread, cpu)| match before.insert(thread, cpu) {
            Some(last) if cpu > last => (cpu - last) as i64,
            _ => period,
        })
        .collect()
}

/// The samples taken since the last time, and how many were lost because
/// the ring went round before the tool took them.
pub(crate) fn take_samples() -> (Vec<Sample>, u64) {
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let next = NEXT.load(Ordering::Acquire);
    let mut lost = 0;
    if next - *read > SLOTS as u64 {
        lost = next - *read - SLOTS as u64;
        *read = next - SLOTS as u64;
    }
    let mut out = Vec::new();
    let ring = ring();
    while *read < next && !ring.is_empty() {
        let slot = &ring[*read as usize % SLOTS];
        let before = slot.written.load(Ordering::Acquire);
        if before != *read + 1 {
            // Still being written: the next time.
            if before == BUSY || before <= *read {
                break;
            }
            lost += 1;
            *read += 1;
            continue;
        }
        let copied =
            unsafe { (*slot.at.get(), *slot.thread.get(), *slot.stack.get(), *slot.labels.get(), *slot.cpu.get()) };
        std::sync::atomic::fence(Ordering::Acquire);
        if slot.written.load(Ordering::Relaxed) == before {
            out.push(copied);
        } else {
            lost += 1;
        }
        *read += 1;
    }
    (out, lost)
}

// ---------------------------------------------------------------------------
// Starting and stopping
// ---------------------------------------------------------------------------

/// The handler of `SIGPROF` there was before, while this one is installed.
static BEFORE: Mutex<Option<libc::sigaction>> = Mutex::new(None);

/// Installs the handler of `SIGPROF`, once until a library's end.
pub(crate) fn install() {
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    if before.is_some() && (!crate::library() || crate::handlers::serves_again(libc::SIGPROF, true)) {
        return;
    }
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = sample as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
        libc::sigemptyset(&mut action.sa_mask);
        let mut previous: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGPROF, &action, &mut previous);
        *before = Some(previous);
    }
}

/// At a library's end: sampling stops, and the handler of `SIGPROF` there
/// was before comes back (`handlers::leave`).
pub(crate) fn give_back() {
    if SAMPLING.load(Ordering::SeqCst) {
        stop();
    }
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(previous) = &*before
        && crate::handlers::leave(libc::SIGPROF, sample as *const () as usize, previous)
    {
        *before = None;
    }
}

/// Runs `change` on the handler of `SIGPROF` there was before, if this one is
/// installed and no other thread changes it.
pub(crate) fn kept(change: impl FnOnce(&mut libc::sigaction) -> i32) -> Option<i32> {
    crate::handlers::unless_busy(&BEFORE)?.as_mut().map(change)
}

pub(crate) fn start() {
    super::tasks::tools::listen(super::tasks::tools::RECORDER, true);
    sample_threads();
}

pub(crate) fn stop() {
    stop_sampling();
    super::tasks::tools::listen(super::tasks::tools::RECORDER, false);
}

/// While the threads are sampled: the rounds of macOS's sampling thread,
/// the signals the threads heard, and those that found no task running,
/// which say why a profile took no sample.
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static HEARD: AtomicU64 = AtomicU64::new(0);
static IDLE: AtomicU64 = AtomicU64::new(0);
/// The processor time the process had taken when the sampling started.
static STARTED_TIME: AtomicU64 = AtomicU64::new(0);

/// The processor time the whole process has taken, in nanoseconds.
fn process_time() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// The rounds of the sampling thread (macOS), the signals heard and those
/// that found no task, since the sampling started, and the processor time
/// the process took since then: none says a program that waited.
pub(crate) fn sampled_counts() -> (u64, u64, u64, u64) {
    let taken = process_time().saturating_sub(STARTED_TIME.load(Ordering::Relaxed));
    (ROUNDS.load(Ordering::Relaxed), HEARD.load(Ordering::Relaxed), IDLE.load(Ordering::Relaxed), taken)
}

/// Microseconds of processor time between two samples of the threads,
/// which `profile.startCpu(every:)` sets before they start.
pub(crate) static CPU_EVERY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1000);

/// Instructions a thread runs between two of its samples, when a profile
/// samples by instructions rather than by time (Linux), or 0.
pub(crate) static INSTRUCTIONS_EVERY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many instructions a sample of a profile by instructions stands for.
pub(crate) const INSTRUCTIONS_PERIOD: u64 = 1_000_000;

/// Samples by instructions, while a profile does, the threads started since
/// the last time.
pub(crate) fn sample_new_threads() {
    let period = INSTRUCTIONS_EVERY.load(Ordering::Relaxed);
    if period > 0 && SAMPLING.load(Ordering::Relaxed) {
        crate::counters::sample_instructions(period);
    }
}

/// Samples the threads every `CPU_EVERY` of processor time, without
/// recording events.
pub(crate) fn sample_threads() {
    install();
    if RING.load(Ordering::Acquire).is_null() {
        RING.store(crate::zeroed(SLOTS), Ordering::Release);
    }
    if SAMPLING.swap(true, Ordering::SeqCst) {
        return;
    }
    for count in [&ROUNDS, &HEARD, &IDLE] {
        count.store(0, Ordering::Relaxed);
    }
    STARTED_TIME.store(process_time(), Ordering::Relaxed);
    // macOS sends the signal of the process's processor time to whichever
    // thread it likes, mostly the main one, however idle; a thread of the
    // runtime signals each worker every millisecond instead.
    let period = INSTRUCTIONS_EVERY.load(Ordering::Relaxed);
    if period > 0 {
        crate::counters::sample_instructions(period);
    } else if cfg!(target_os = "macos") {
        let _ = crate::tasks::try_spawn_thread(Some(64 * 1024), || {
            while SAMPLING.load(Ordering::Relaxed) {
                ROUNDS.fetch_add(1, Ordering::Relaxed);
                crate::tasks::signal_workers(libc::SIGPROF);
                std::thread::sleep(std::time::Duration::from_micros(CPU_EVERY.load(Ordering::Relaxed) as u64));
            }
        });
    } else {
        timer(CPU_EVERY.load(Ordering::Relaxed));
    }
}

pub(crate) fn stop_sampling() {
    timer(0);
    crate::counters::stop_sampling_instructions();
    SAMPLING.store(false, Ordering::SeqCst);
}

/// Raises `SIGPROF` every `micros` of the process's processor time, or
/// never with 0.
fn timer(micros: i64) {
    let every = libc::timeval { tv_sec: (micros / 1_000_000) as _, tv_usec: (micros % 1_000_000) as _ };
    let timer = libc::itimerval { it_interval: every, it_value: every };
    unsafe { libc::setitimer(libc::ITIMER_PROF, &timer, std::ptr::null_mut()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread that records it all has all the room there is, any other has some
    /// still, and what finds none is counted, until the tool takes what they have.
    #[test]
    fn the_events_kept_are_bounded_over_the_threads() {
        const PATH: &str = "recorder::tests::the_events_kept_are_bounded_over_the_threads";
        if !crate::alone_in_process(PATH, |status, _, said| assert!(status.success(), "{status}: {said}")) {
            return;
        }
        let records = |count| (0..count).for_each(|_| record(Event::Pause { took: 1 }));
        let took = |taken: Taken| (taken.events.len(), taken.dropped, taken.cut.len());
        records(COMMON + 2 * SHARE);
        std::thread::spawn(move || records(SHARE)).join().unwrap();
        assert_eq!(took(take_events()), (COMMON + 2 * SHARE, SHARE as u64, 1));
        records(COMMON + SHARE);
        assert_eq!(took(take_events()), (COMMON + SHARE, 0, 0));
    }
}
