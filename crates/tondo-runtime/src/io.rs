//! `std.io` and the console streams (standard library 10.3, 19.1). A stream
//! is one object behind `fs.File`, `io.Writer` and `io.Reader`; work that
//! may block runs on host threads while the task waits, so it never holds a
//! worker.

use super::sync::TaskLock;
use super::tasks::{HOST_WORK, TURN, Wait, blocked_in, current};
use super::{ArrayHeader, LIVE_OBJECTS, Str, str_bytes};
use crate::array_items;
use std::collections::{BTreeSet, VecDeque};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

// ---------------------------------------------------------------------------
// Host threads
// ---------------------------------------------------------------------------

type Job = Box<dyn FnOnce() + Send>;

struct Pool {
    /// The jobs queued, each with whether it is long work, which goes first:
    /// there is a thread for each long job, idle or starting, and one that
    /// took a short job instead would leave the long one behind it. Only a
    /// close that was refused a thread of its own stays behind (`alone`).
    jobs: VecDeque<(Job, bool)>,
    /// The long jobs queued or running, whose threads are not among those
    /// of short work.
    long: usize,
    idle: usize,
    threads: usize,
    /// Threads of the pool started that have not taken its lock yet: each
    /// will take a job queued, as an idle one would.
    starting: usize,
    /// Closes that run on threads of their own (`alone`), which a drain
    /// waits for too.
    alone: usize,
    /// Set as the last drain of a library's end returns, until the library
    /// starts again: no drain will look at the queue then.
    last_drained: bool,
}

impl Pool {
    /// Whether nothing is queued nor running.
    fn rests(&self) -> bool {
        self.jobs.is_empty() && self.idle == self.threads && self.alone == 0
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    jobs: VecDeque::new(),
    long: 0,
    idle: 0,
    threads: 0,
    starting: 0,
    alone: 0,
    last_drained: false,
});
static WORK: Condvar = Condvar::new();
/// Threads for short host work. Work that may wait indefinitely, such as
/// reading a terminal or a pipe, may always start another, which is not
/// one of these: what waits for somebody else never keeps short work, which
/// ends by itself, from a thread.
const MOST_THREADS: usize = 64;

/// Whether any work on the host is under way.
pub(crate) fn works() -> bool {
    HOST_WORK.load(Ordering::SeqCst) > 0 || !locked_pool().rests()
}

/// Runs a host operation on a thread of the pool while the current task
/// waits; directly outside a task, and in a recorded run, whose calls are
/// those of its one thread (toolchain 7.6), where a wait holds the other
/// tasks; and in an order of the tasks, which the time of a thread would
/// change, unless it is `long` work, which may wait indefinitely. The task
/// waits until the work has run, so the work may borrow, as a scoped
/// thread's does.
pub(crate) fn host<R: Send + 'static>(long: bool, job: impl FnOnce() -> R + Send) -> R {
    crate::cycles::none_collecting("a host operation runs");
    if current().is_null() || super::replay::on() {
        return job();
    }
    super::tasks::stop_point();
    if !long && super::tasks::deterministic() {
        return super::tasks::beside_the_turn(job);
    }
    let result = Arc::new(Mutex::new(None));
    let wait = Wait::new();
    let (slot, waiting) = (result.clone(), wait.clone());
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    // A virtual clock does not move while its tasks wait on the host.
    let virtual_clock = super::clock::host_begins();
    let _held = super::tasks::holds_clock(|| true);
    let work: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
        // Calling `job` drops what it borrows, before the task goes on.
        let value = job();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        // The task is runnable before the work ends, so no worker can
        // see a moment with neither and report a deadlock.
        Wait::fire(waiting, 0);
        super::clock::host_ended(virtual_clock);
        super::tasks::host_work_ended();
    });
    // SAFETY: only the work claims `wait`, after `job` has run, and
    // `block_fully` returns only once it delivered the claim, even for a
    // cancelled task.
    submit(unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + '_>, Job>(work) }, long);
    wait.block_fully();
    result.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the host operation finished")
}

/// Like `host` for long work, but a cancelled task stops waiting: it calls
/// `on_cancel`, which makes the work end soon, and goes on at once. It
/// gives the work's result, or `None` when the wait was cancelled, a
/// deadline or a `recover`'s alarm too, after which a native gives back
/// nothing and calls `panics::start_noted` (11.15). With `give_up`, the
/// task does not wait at all, as if it were cancelled at once.
///
/// The work and what ends the wait race for the task's `Wait`, whose word
/// `fired` changes only by a compare-and-exchange from none
/// (`Wait::claim`): the work claims it with 0 once its result is in the
/// slot, a cancel, a deadline or an alarm with their own. The first
/// decides. The task reads the slot only when the work claimed it; when
/// the work lost, it takes its result back and drops it on its own thread,
/// and goes on to its end, unwaited. So the work owns all it uses, and
/// holds a count of any object of the program it reads, which it lets go
/// of there: it writes nothing the task may have gone past.
pub(crate) fn host_cancellable<R: Send + 'static>(
    job: impl FnOnce() -> R + Send + 'static,
    on_cancel: impl FnOnce(),
    give_up: bool,
) -> Option<R> {
    crate::cycles::none_collecting("a host operation runs");
    if current().is_null() || super::replay::on() {
        return Some(job());
    }
    let result = Arc::new(Mutex::new(None));
    let wait = Wait::new();
    let (slot, waiting) = (result.clone(), wait.clone());
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let virtual_clock = super::clock::host_begins();
    let _held = super::tasks::holds_clock(|| true);
    submit(
        Box::new(move || {
            let value = job();
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
            super::tasks::stalls::here(super::tasks::stalls::Point::Give);
            if !Wait::fire(waiting, 0) {
                drop(slot.lock().unwrap_or_else(|e| e.into_inner()).take());
            }
            super::clock::host_ended(virtual_clock);
            super::tasks::host_work_ended();
        }),
        true,
    );
    // Giving up, the task claims its wait itself, or, when the work claimed
    // it first, waits for its delivery, as any wait does.
    let cancelled = if give_up && wait.claim_own(super::tasks::CANCELLED) {
        true
    } else {
        super::tasks::blocked_on_host(&wait, || wait.block()) == super::tasks::CANCELLED
    };
    if cancelled {
        on_cancel();
        return None;
    }
    Some(result.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the host operation finished"))
}

/// What work that may be asked to stop leaves: its result, and the wait of
/// the task that asked, once it waits for the end.
struct Ending<R> {
    value: Option<R>,
    asked: Option<Arc<Wait>>,
}

/// Like `host` for long work, but a cancelled task calls `stop`, which asks
/// the work to end soon, and then waits until it has: for work on what the
/// task's cleanups use next, as a connection. It gives `None` then, as
/// `host_cancellable` does, whether the work saw the request or had done
/// all it was asked: the caller learns that from what it worked on.
///
/// In a `defer` the work runs whole, as that of `host` does, whether the
/// cancel came before it or comes meanwhile: what it does is not to depend
/// on which was first. Only the deadline of a `within` that a `defer`
/// entered stops it, its own or a nearer one around it.
///
/// It runs whole too in a recorded run and its replay, whose one thread
/// makes the call, and in an order of the tasks, whose clock would go on to
/// the deadline while the work runs. There it is still a thread's, which
/// ends when it does, so such an order is not the same twice: of SQLite, only
/// what `sqlite/orders.rs` leaves to it.
pub(crate) fn host_stopped<R: Send + 'static>(
    job: impl FnOnce() -> R + Send + 'static,
    stop: impl FnOnce(),
) -> Option<R> {
    if current().is_null() || super::replay::on() || super::tasks::deterministic() || super::tasks::cleans_whole() {
        return Some(host(true, job));
    }
    let ending = Arc::new(Mutex::new(Ending { value: None, asked: None }));
    let wait = Wait::new();
    let (slot, waiting) = (ending.clone(), wait.clone());
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let virtual_clock = super::clock::host_begins();
    let _held = super::tasks::holds_clock(|| true);
    submit(
        Box::new(move || {
            let value = job();
            super::tasks::stalls::here(super::tasks::stalls::Point::Give);
            // The task that asked is in the slot, or finds the value there.
            let asked = {
                let mut ending = slot.lock().unwrap_or_else(|e| e.into_inner());
                ending.value = Some(value);
                ending.asked.take()
            };
            Wait::fire(asked.unwrap_or(waiting), 0);
            super::clock::host_ended(virtual_clock);
            super::tasks::host_work_ended();
        }),
        true,
    );
    let value = || ending.lock().unwrap_or_else(|e| e.into_inner()).value.take();
    if wait.block() != super::tasks::CANCELLED {
        return Some(value().expect("the host operation finished"));
    }
    stop();
    let end = Wait::new();
    let ended = {
        let mut ending = ending.lock().unwrap_or_else(|e| e.into_inner());
        ending.asked = ending.value.is_none().then(|| end.clone());
        ending.asked.is_none()
    };
    if !ended {
        end.block_fully();
    }
    drop(value());
    None
}

/// What `future` gives, polled on the current task, which parks between
/// polls without holding its worker until the future's waker notifies it;
/// `None` when the task is cancelled first, which drops the future.
pub(crate) fn wait_for<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
    wait_in(true, true, || true, future)
}

/// `wait_for`, for a call that brings something or takes a turn: `None`, with
/// nothing begun, in a task that is to stop (`tasks::refused`). What only gives
/// something out waits without it, as it goes on while there is room.
pub(crate) fn bring<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
    bring_held(|| true, future)
}

/// `bring`, which holds the clock of an order while `holds` says so (`wait_in`).
pub(crate) fn bring_held<T>(holds: impl Fn() -> bool, future: impl std::future::Future<Output = T>) -> Option<T> {
    // Built before the task is asked, not in the first poll, which takes what
    // is there: a cancel that came as it was built would not be seen. Not for a
    // task that is to stop already.
    if super::http::running().is_none() && !current().is_null() {
        if super::tasks::refused() {
            return None;
        }
        super::http::runtime();
    }
    if super::tasks::refused() { None } else { wait_in(true, true, holds, future) }
}

/// The failure of a read that is not made (`tasks::refused`), which the check
/// after it lets go of.
const REFUSED: i64 = 3;

/// `wait_for`, polling in the runtime's context or, where the future needs
/// none, as our sockets' readiness, without entering it each time. `holds` says each
/// time that it parks whether that holds the clock of an order. A pipe
/// counts its own waits on the host and the virtual clock (`outside` is false).
fn wait_in<T>(
    context: bool,
    outside: bool,
    holds: impl Fn() -> bool,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    use std::task::{Poll, Waker};
    crate::cycles::none_collecting("a future is waited for");
    if current().is_null() {
        return super::http::outside(future);
    }
    // Before its first poll, which may give a socket to the workers' poller, whose calls
    // would be taken for the run's.
    if super::panics::alone_cannot("waits") {
        return None;
    }
    let mut future = std::pin::pin!(future);
    loop {
        let wait = Wait::new();
        let waker = Waker::from(wait.clone());
        let (polled, let_go) = poll_once(future.as_mut(), &waker, context);
        // Not here, between the poll that gave the waker away and the wait
        // it wakes: a wait of closing would take the wake meant for that one.
        close_later(let_go);
        if let Poll::Ready(value) = polled {
            // The future may keep the waker, and wake it later: the task
            // ends the wait first, as it waits on it no more.
            wait.leave();
            return Some(value);
        }
        HOST_WORK.fetch_add(usize::from(outside), Ordering::SeqCst);
        // A pipe itself knows when its other end is outside the program.
        let virtual_clock = if outside { super::clock::host_begins() } else { 0 };
        let held = super::tasks::holds_clock(&holds);
        let woken = wait.block();
        drop(held);
        super::clock::host_ended(virtual_clock);
        HOST_WORK.fetch_sub(usize::from(outside), Ordering::SeqCst);
        // A task cancelled since its wake stops too, before another poll or
        // try takes what came, a piece or a connection, which nobody would
        // have.
        if woken == super::tasks::CANCELLED || super::tasks::stops() {
            // What called gives back nothing, and the check after it stops
            // the code, whatever the call gives (11.15).
            super::panics::start_noted();
            return None;
        }
    }
}

/// Gives the pool a job: one the system gives no thread for, when it needs
/// one, ends the program, as on a thread of its own would what waits for
/// it, or what it closes; so a job queued has a thread idle, or one that
/// starts, for it, and a later job may count on that thread. Once a
/// library's end has begun to end its host's futures, the job waits in the
/// queue instead, as long as a drain is to come, which owns it: it starts
/// threads for the jobs queued, or runs them itself. After the last drain,
/// none will, and the program ends again.
pub(crate) fn submit(job: Job, long: bool) {
    submit_in(locked_pool(), job, long);
}

/// `submit` of long work unless a library's end has begun, which it reads
/// under the lock that queues the job: the end begins before its first
/// drain takes that lock, so a job queued is queued before that drain,
/// which waits for it. False, with nothing queued, once the end has begun.
fn submit_before_the_end(job: Job) -> bool {
    let pool = locked_pool();
    #[cfg(test)]
    if let Some(before) = BEFORE_THE_END_IS_READ.lock().unwrap_or_else(|e| e.into_inner()).take() {
        before();
    }
    if super::server::ending() {
        return false;
    }
    submit_in(pool, job, true);
    true
}

/// What a read or a wait gives a thread that is neither a task nor a turn
/// once a library's end has stopped it: not `Interrupted`, which says to
/// ask again, as the readers of gzip and zstd do in their loops, where a
/// read the end stopped would give it again at once, and for good.
pub(crate) const STOPPED: ErrorKind = ErrorKind::Other;

/// For the tests: what `submit_before_the_end` runs under the pool's lock
/// before it reads whether the end has begun.
#[cfg(test)]
static BEFORE_THE_END_IS_READ: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// `submit`, under the pool's lock taken already.
fn submit_in(pool: MutexGuard<'_, Pool>, job: Job, long: bool) {
    queued(queue_in(pool, job, long));
}

/// Ends the program when a job queued has no thread and no drain to come.
fn queued(thread: Result<(), NotStarted>) {
    if let Err(refused) = thread
        && !refused.drain_to_come
    {
        super::panics::runtime_fault("cannot start a thread");
    }
}

/// A thread of the pool that the system did not start: why, and whether a
/// drain of a library's end will still look at the queue, where the job
/// that asked for it waits.
#[cfg_attr(test, derive(Debug))]
struct NotStarted {
    error: std::io::Error,
    drain_to_come: bool,
}

/// Queues a job, under the pool's lock taken already, and starts a thread
/// for it when no thread of the pool is idle or starting for it: past the
/// bound of short work, among whose threads those of long jobs do not
/// count, only for `long` work. A thread the system will not
/// start leaves the job queued and gives why, for `submit` to end the
/// program or leave it to the drain.
fn queue_in(mut pool: MutexGuard<'_, Pool>, job: Job, long: bool) -> Result<(), NotStarted> {
    match long {
        true => pool.jobs.push_front((job, true)),
        false => pool.jobs.push_back((job, false)),
    }
    pool.long += usize::from(long);
    thread_for(pool, long)
}

/// The thread of the job that `queue_in` queued, and with it of those before.
fn thread_for(pool: MutexGuard<'_, Pool>, long: bool) -> Result<(), NotStarted> {
    if pool.idle + pool.starting >= pool.jobs.len() {
        drop(pool);
        WORK.notify_one();
        return Ok(());
    }
    if !long && pool.threads >= MOST_THREADS + pool.long {
        return Ok(());
    }
    start(pool)
}

/// Starts a thread of the pool, counted as starting until it takes the
/// pool's lock, and not at all when the system will not start it. Whether
/// a drain is to come is read under the lock that takes the start back,
/// which the last drain takes as it returns: it returns only with no job
/// queued nor thread starting, so a job queued before has a drain.
fn start(mut pool: MutexGuard<'_, Pool>) -> Result<(), NotStarted> {
    pool.threads += 1;
    pool.starting += 1;
    drop(pool);
    let Err(error) = super::tasks::try_spawn_thread(Some(256 * 1024), serve) else {
        return Ok(());
    };
    let mut pool = locked_pool();
    pool.threads -= 1;
    pool.starting -= 1;
    Err(NotStarted { error, drain_to_come: super::server::ending() && !pool.last_drained })
}

/// The library starts again: the drains of its next end own the queue
/// again.
pub(crate) fn open() {
    locked_pool().last_drained = false;
}

/// The threads of the pool.
#[cfg(test)]
pub(crate) fn threads() -> usize {
    locked_pool().threads
}

fn locked_pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until the pool has no job queued and none running, nor a close
/// on a thread of its own, for a library's end, while the runtime of HTTP
/// and the workers' poll that a job may wait in still run. When jobs wait
/// and no thread of the pool is idle or starting, it starts another, past
/// the bound of short work: they may all wait on what a job behind them
/// would close, as the ends of 64 processes whose output a reply read
/// through a pipe, which only the close of that pipe lets go on, and a job
/// run after the other in one thread could wait on the next. A thread the
/// system refuses as at its limit is asked for again a millisecond later,
/// as the host's call to end the library does not end it, for `END_WAIT`
/// from the first refusal of each shortage, a while that ends when no job
/// waits without a thread, as when one of the pool took it; past it, or at
/// once for another refusal, it runs the jobs queued on this thread, one
/// after the other, after saying so: one that waits on a job behind it
/// then waits for good. Its first wait is noted (`tasks::stalls::note_now`),
/// as `draining-first` or `draining-last`, for a test to end what a job
/// waits on only then and know which drain waited, and after it its
/// return, as `drained-first` or `drained-last`, which comes only with
/// nothing queued nor running. The `last` drain marks its return under the
/// lock of its last look: a thread refused after it ends the program, as no
/// drain would run its job.
pub(crate) fn drain(last: bool) {
    let (drain, mut noted, mut refused_since) = (if last { "last" } else { "first" }, false, None);
    loop {
        let mut pool = locked_pool();
        if pool.rests() {
            if last {
                pool.last_drained = true;
            }
            drop(pool);
            if noted && super::tasks::stalls::noting() {
                super::tasks::stalls::note_now(&format!("drained-{drain}"));
            }
            return;
        }
        if !noted {
            noted = true;
            drop(pool);
            if super::tasks::stalls::noting() {
                super::tasks::stalls::note_now(&format!("draining-{drain}"));
            }
            continue;
        }
        if !pool.jobs.is_empty() && pool.idle + pool.starting == 0 {
            match start(pool) {
                Ok(()) => refused_since = None,
                Err(NotStarted { error, .. })
                    if super::tasks::refused_for_now(&error) && !super::tasks::waited_at_end(refused_since) =>
                {
                    refused_since.get_or_insert_with(super::tasks::end_clock);
                }
                Err(NotStarted { error, .. }) => {
                    refused_since = None;
                    in_line(&error);
                }
            }
        } else {
            // No job waits without a thread: a shortage after this one has
            // its own while.
            refused_since = None;
            drop(pool);
        }
        #[cfg(test)]
        DRAIN_TURNS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// For the tests: how many times the drain has looked at the pool and
/// decided, so that a test sees it decide before it changes the pool.
#[cfg(test)]
static DRAIN_TURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Runs the jobs queued on this thread, as the drain does when the system
/// gives it no thread, after saying how many there were and how many ran.
fn in_line(error: &std::io::Error) {
    let (queued, running) = {
        let pool = locked_pool();
        (pool.jobs.len(), pool.threads - pool.idle - pool.starting + pool.alone)
    };
    super::tasks::said_at_end(
        error,
        &format!(
            "jobs queued in its pool: {queued}, and running: {running}; those queued run on this thread, one after \
             the other: one that waits on a job behind it waits for good, and one that uses the runtime of HTTP may \
             keep the library loaded while this thread lives"
        ),
    );
    loop {
        // Short work first, as long work may wait for it, then the oldest.
        let job = {
            let jobs = &mut locked_pool().jobs;
            match jobs.iter().position(|(_, long)| !long) {
                Some(short) => jobs.remove(short),
                None => jobs.pop_back(),
            }
        };
        let Some((job, long)) = job else { return };
        job();
        locked_pool().long -= usize::from(long);
    }
}

/// Ends the pool's threads once their jobs are done, for a library's end.
pub(crate) fn stop() {
    let _pool = locked_pool();
    WORK.notify_all();
}

/// For the tests: while set, a thread of the pool that starts waits before
/// it takes the pool's lock.
#[cfg(test)]
static SERVE_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn serve() {
    #[cfg(test)]
    while SERVE_HELD.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    let mut pool = locked_pool();
    pool.starting -= 1;
    loop {
        if let Some((job, long)) = pool.jobs.pop_front() {
            drop(pool);
            job();
            pool = locked_pool();
            pool.long -= usize::from(long);
            continue;
        }
        if super::tasks::stopping() {
            pool.threads -= 1;
            return;
        }
        pool.idle += 1;
        pool = WORK.wait(pool).unwrap_or_else(|e| e.into_inner());
        pool.idle -= 1;
    }
}

// ---------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------

/// What a stream reads from or writes to.
pub(crate) trait Host: Send {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(ErrorKind::Unsupported.into())
    }
    fn write(&mut self, _data: &[u8]) -> std::io::Result<()> {
        Err(ErrorKind::Unsupported.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    /// Writes what ends its data, when the stream closes, after a flush.
    fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    /// Moves the host position back over bytes read ahead, before a write.
    fn back(&mut self, _count: usize) -> std::io::Result<()> {
        Ok(())
    }
    /// For a `Mode::Ready` host, which fails with `WouldBlock` instead of
    /// waiting: after it did, what to wait for before trying again.
    fn blocked(&mut self) -> Option<Ready> {
        None
    }
    /// For a `Mode::Console` host: writes `data`, and a line's end with
    /// `newline`, when that waits for nothing; otherwise writes nothing and
    /// gives false.
    fn gather(&mut self, _data: &[u8], _newline: bool) -> bool {
        false
    }
    /// Whether a read went past the bound of a host that bounds what it
    /// gives, as a response's body: what failed it.
    fn passed(&self) -> bool {
        false
    }
    /// Takes the file's lock, shared or not, waiting for it or not: whether
    /// it took it.
    fn lock(&mut self, _shared: bool, _wait: bool) -> std::io::Result<bool> {
        Err(ErrorKind::Unsupported.into())
    }
    /// For an end of a pipe: waits until either end is gone, and gives
    /// whether the other went first.
    fn other_end_gone(&mut self) -> Option<Gone> {
        None
    }
    /// How many bytes are left to read, when the host knows, as of a body
    /// of a known length.
    fn left(&self) -> Option<usize> {
        None
    }
    /// What it is over that the program reaches by other ways too, as the
    /// buffer it writes to, the pipe it is an end of or another stream, for
    /// the orders of a test (`things`).
    fn over(&self, _things: &mut Vec<usize>) {}
    /// Whether a `Mode::Ready` host polls futures of the runtime as it
    /// reads, as a body of HTTP does: what keeps thread-locals that drop,
    /// which a task of a call from C does off the thread of its host
    /// (`leave_host_thread`).
    fn in_runtime(&self) -> bool {
        false
    }
    /// Whether closing it may wait for as long as what it writes to takes,
    /// as the last bytes of a writer of gzip into a full pipe do, or what a
    /// file gathered into a full FIFO: such a close, of a stream a poll let go,
    /// runs on a thread of its own (`close_later`). A reader's never does.
    fn closing_may_wait(&self) -> bool {
        false
    }
    /// How many bytes it takes now with no wait for whoever reads them.
    fn room(&self) -> usize {
        usize::MAX
    }
    /// How many bytes whoever reads them has not taken yet, or 0 where that is
    /// not known.
    fn untaken(&self) -> usize {
        0
    }
    /// That of a file, or -1.
    fn descriptor(&self) -> i32 {
        -1
    }
    /// Whether it is over something that a replay does not have, as a file, a pipe of the
    /// system's or a connection: only what is in memory is not. Asked in the modes that
    /// may wait alone.
    fn outside(&self) -> bool {
        true
    }
}

/// What `Host::other_end_gone` waits for.
pub(crate) type Gone = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

/// What tells, for a stream that is an end of a pipe, whether its other
/// end goes first.
pub(crate) fn other_end_gone(stream: *mut StreamObject) -> Option<Gone> {
    let mut state = unsafe { (*stream).state.lock().unwrap_or_else(|e| e.into_inner()) };
    state.host.as_mut()?.other_end_gone()
}

/// What a `Mode::Ready` host waits for: a socket of the workers' poller,
/// which takes no allocation, or another future; a pipe of the program's, until
/// the first poll; or nothing at all, but that others have a turn before the
/// operation goes on, which false says that they have not had.
pub(crate) enum Ready {
    Socket(super::poll::Ready),
    Turn(bool),
    Pipe(Option<super::pipes::Until>),
    Other(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>),
}

impl std::future::Future for Ready {
    type Output = ();

    fn poll(self: std::pin::Pin<&mut Self>, context: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        match self.get_mut() {
            Ready::Socket(socket) => std::pin::Pin::new(socket).poll(context),
            Ready::Turn(had) if *had => std::task::Poll::Ready(()),
            Ready::Turn(had) => {
                *had = true;
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            }
            Ready::Other(future) => future.as_mut().poll(context),
            ready @ Ready::Pipe(_) => {
                let Ready::Pipe(until) = ready else { unreachable!() };
                *ready = until.take().expect("a pipe to wait for").wait(false);
                std::pin::Pin::new(ready).poll(context)
            }
        }
    }
}

/// What a `Mode::Ready` host reads that comes in pieces and keeps one
/// waker, as a body of HTTP; `Default` is what has no more.
pub(crate) trait Pieces: Default + Send + 'static {
    type Piece: Send + 'static;
    fn poll_piece(&mut self, context: &mut std::task::Context<'_>) -> std::task::Poll<Self::Piece>;
    /// The bytes a piece holds; none for a failure, after which what is
    /// left is not known.
    fn size(piece: &Self::Piece) -> Option<usize>;
    /// The bytes still to come, when known.
    fn rest(&self) -> Option<usize>;
}

/// Pieces that tasks wait for, held by their host alone until a read waits,
/// then shared with the waits. From then on they are polled with a waker
/// that wakes every task that waits: they keep one waker, and one task's
/// would leave the others parked when two tasks read one stream.
pub(crate) enum Arriving<P: Pieces> {
    Alone(P),
    Shared(Arc<Waited<P>>),
}

/// Pieces shared with the tasks that wait for them.
pub(crate) struct Waited<P: Pieces> {
    /// The pieces, and one that came as a task waited, for the next read.
    pieces: Mutex<(P, Option<P::Piece>)>,
    /// The tasks that wait, which the pieces' one waker wakes all of, each
    /// by the number of its wait (`Next`). Not held as the pieces are
    /// polled, which may wake that waker.
    tasks: Mutex<Vec<(u64, std::task::Waker)>>,
    /// The number of the next wait.
    waits: std::sync::atomic::AtomicU64,
}

impl<P: Pieces> Arriving<P> {
    /// The bytes still to come, when known: a piece that came as a task
    /// waited, which the next read takes, and the pieces' rest. Not known
    /// while that piece is a failure: the body has not ended well until the
    /// next read gives it.
    pub(crate) fn left(&self) -> Option<usize> {
        self.look(|pieces, came| Some(came.map_or(Some(0), P::size)? + pieces.rest()?))
    }

    /// The next piece, if one is there now.
    pub(crate) fn next(&mut self) -> Option<P::Piece> {
        let polled = match self {
            // No task waits for it.
            Arriving::Alone(pieces) => pieces.poll_piece(&mut std::task::Context::from_waker(std::task::Waker::noop())),
            Arriving::Shared(waited) => {
                let mut held = waited.pieces.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(piece) = held.1.take() {
                    return Some(piece);
                }
                let waker = std::task::Waker::from(waited.clone());
                held.0.poll_piece(&mut std::task::Context::from_waker(&waker))
            }
        };
        match polled {
            std::task::Poll::Ready(piece) => Some(piece),
            std::task::Poll::Pending => None,
        }
    }

    /// The next piece for a read of a host, or `WouldBlock` where it would
    /// wait, once `waiting` notes it.
    pub(crate) fn take(&mut self, waiting: &mut bool) -> std::io::Result<P::Piece> {
        self.next().ok_or_else(|| super::net::would_block(waiting))
    }

    /// What a read that found no piece waits for: a piece, or the end.
    pub(crate) fn ready(&mut self) -> Ready {
        if let Arriving::Alone(pieces) = self {
            let pieces = std::mem::take(pieces);
            let (tasks, waits) = (Mutex::new(Vec::new()), std::sync::atomic::AtomicU64::new(0));
            *self = Arriving::Shared(Arc::new(Waited { pieces: Mutex::new((pieces, None)), tasks, waits }));
        }
        let Arriving::Shared(waited) = self else { unreachable!("the pieces were shared") };
        let number = waited.waits.fetch_add(1, Ordering::Relaxed);
        Ready::Other(Box::pin(Next { waited: waited.clone(), number }))
    }

    /// What `look` says of the pieces and of a piece that came as a task
    /// waited.
    pub(crate) fn look<T>(&self, look: impl FnOnce(&P, Option<&P::Piece>) -> T) -> T {
        match self {
            Arriving::Alone(pieces) => look(pieces, None),
            Arriving::Shared(waited) => {
                let held = waited.pieces.lock().unwrap_or_else(|e| e.into_inner());
                look(&held.0, held.1.as_ref())
            }
        }
    }
}

/// The host lets its pieces go, as its stream closes: they go at once, as a
/// body of HTTP that tells its connection it is not wanted, and every read
/// that waits for them wakes, to fail as the stream is closed.
impl<P: Pieces> Drop for Arriving<P> {
    fn drop(&mut self) {
        let Arriving::Shared(waited) = self else { return };
        let let_go = {
            let mut held = waited.pieces.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut held.0), held.1.take())
        };
        // Dropped with no lock held, as dropping them may wake.
        drop(let_go);
        std::task::Wake::wake_by_ref(&*waited);
    }
}

impl<P: Pieces> Waited<P> {
    /// The wait numbered `number` for the next piece, with the waker of its
    /// context: the one it gave before, for a poll with another, goes.
    fn wait(self: &Arc<Self>, number: u64, context: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        let task = context.waker();
        // The task waits before the poll, so that a piece that comes
        // between the two wakes it.
        {
            let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            match tasks.iter_mut().find(|(waiting, _)| *waiting == number) {
                Some((_, given)) => given.clone_from(task),
                None => tasks.push((number, task.clone())),
            }
        }
        let mut held = self.pieces.lock().unwrap_or_else(|e| e.into_inner());
        // A piece another wait took is the next read's too.
        if held.1.is_none() {
            let waker = std::task::Waker::from(self.clone());
            match held.0.poll_piece(&mut std::task::Context::from_waker(&waker)) {
                std::task::Poll::Ready(piece) => held.1 = Some(piece),
                std::task::Poll::Pending => return std::task::Poll::Pending,
            }
        }
        drop(held);
        self.forget(number);
        std::task::Poll::Ready(())
    }

    /// Takes back the waker a wait gave: kept, it would hold the task's
    /// wait, which the task waits with again only when nothing else holds it
    /// (`tasks::Wait::new`), and a loop of waits given up would pile them up.
    fn forget(&self, number: u64) {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|(waiting, _)| *waiting != number);
    }
}

/// A read's wait for the next piece, by its number among the pieces' tasks.
/// One that ends before a piece came, as a cancel or a deadline ends it,
/// takes its task's waker back. It keeps no waker of its own: one woken
/// leaves the pieces' tasks, and nothing holds its task's wait then.
struct Next<P: Pieces> {
    waited: Arc<Waited<P>>,
    number: u64,
}

impl<P: Pieces> std::future::Future for Next<P> {
    type Output = ();

    fn poll(self: std::pin::Pin<&mut Self>, context: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        self.waited.wait(self.number, context)
    }
}

impl<P: Pieces> Drop for Next<P> {
    fn drop(&mut self) {
        self.waited.forget(self.number);
    }
}

impl<P: Pieces> std::task::Wake for Waited<P> {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // A waker queues its task and polls nothing, so none takes this
        // lock again.
        for (_, task) in self.tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            task.wake();
        }
    }
}

/// A file that the program opened, and whether it is one of a disk, which it stays
/// while it is open and so is asked once: a write to another, as a FIFO, may wait
/// for its reader or find it gone.
pub(crate) struct OpenFile {
    file: std::fs::File,
    on_disk: bool,
}

impl OpenFile {
    pub(crate) fn of(file: std::fs::File) -> OpenFile {
        let on_disk = file.metadata().is_ok_and(|about| about.is_file());
        OpenFile { file, on_disk }
    }

    fn is_fifo(&self) -> bool {
        !self.on_disk && self.file.metadata().is_ok_and(|about| about.file_type().is_fifo())
    }
}

impl Host for OpenFile {
    fn closing_may_wait(&self) -> bool {
        !self.on_disk
    }
    fn room(&self) -> usize {
        if self.on_disk {
            return usize::MAX;
        }
        let mut asked = libc::pollfd { fd: self.descriptor(), events: libc::POLLOUT, revents: 0 };
        // An error is the write's to give.
        if unsafe { libc::poll(&mut asked, 1, 0) } <= 0 {
            return 0;
        }
        // A pipe with room takes as many whole. A terminal says that it has
        // some, not how much.
        if self.is_fifo() { libc::PIPE_BUF } else { 1 }
    }
    /// A pipe has no room until a whole page of it is free, and a reader may take
    /// less. macOS counts what its writing end has to read, which is nothing.
    fn untaken(&self) -> usize {
        let mut count: libc::c_int = 0;
        match self.is_fifo() && unsafe { libc::ioctl(self.descriptor(), libc::FIONREAD, &mut count) } == 0 {
            true => count as usize,
            false => 0,
        }
    }
    fn descriptor(&self) -> i32 {
        self.file.as_raw_fd()
    }
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        read_through(self.descriptor(), || self.file.read(buffer))
    }
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self.on_disk {
            true => self.file.write_all(data),
            false => super::quiet::quietly(self.descriptor(), || self.file.write_all(data)),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
    fn back(&mut self, count: usize) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Current(-(count as i64))).map(|_| ())
    }
    fn lock(&mut self, shared: bool, wait: bool) -> std::io::Result<bool> {
        use std::fs::TryLockError;
        let tried = match (shared, wait) {
            (false, true) => return self.file.lock().map(|_| true),
            (true, true) => return self.file.lock_shared().map(|_| true),
            (false, false) => self.file.try_lock(),
            (true, false) => self.file.try_lock_shared(),
        };
        match tried {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

/// The console input, which a host thread reads when a task asks for more:
/// the task waiting for it holds no thread, and its wait can end (11.15).
#[derive(Default)]
struct Stdin {
    waiting: bool,
}

/// What the host thread read from the console input and no task took yet.
struct Input {
    bytes: Vec<u8>,
    end: bool,
    failure: Option<std::io::Error>,
    reading: bool,
}

static INPUT: Mutex<Input> = Mutex::new(Input { bytes: Vec::new(), end: false, failure: None, reading: false });
static INPUT_READ: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn console_input() -> MutexGuard<'static, Input> {
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
}

/// A read of `descriptor`, made again when a signal interrupted it: the failure
/// would be taken for the end of the input. On macOS a Ctrl-Z does it
/// whatever the signals' handlers ask for: it wakes the read of the terminal,
/// which fails so once the shell has the terminal, and the program finds it when
/// `fg` brings it back. Nothing of the runtime ends a read this way: a cancel, a
/// deadline and the program's end leave its thread there, and what comes stays
/// for the next read.
fn read_through(descriptor: i32, mut read: impl FnMut() -> std::io::Result<usize>) -> std::io::Result<usize> {
    loop {
        match read() {
            Err(error) if error.kind() == ErrorKind::Interrupted && !refused(descriptor) => {}
            read => return read,
        }
    }
}

/// One read of the console input.
fn read_input(chunk: &mut [u8]) -> std::io::Result<usize> {
    read_through(0, || std::io::stdin().read(chunk))
}

/// `terminal_refuses`, of which a recording keeps the answer: its replay may
/// have the terminal where the run had not.
pub(crate) fn refused(descriptor: i32) -> bool {
    super::replay::kept(|| vec![u8::from(terminal_refuses(descriptor))]) == [1]
}

/// Whether the terminal of `descriptor` would interrupt each read at once, for good: another
/// group has it, and C code of the program handles `SIGTTIN`, which otherwise
/// stops the program until it has the terminal back. The read fails then, as the
/// system has it do where that signal is ignored.
fn terminal_refuses(descriptor: i32) -> bool {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGTTIN, std::ptr::null(), &mut action);
        let has = libc::tcgetpgrp(descriptor);
        action.sa_sigaction != libc::SIG_DFL && has != -1 && has != libc::getpgrp()
    }
}

impl Host for Stdin {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut input = console_input();
        if !input.bytes.is_empty() {
            let count = buffer.len().min(input.bytes.len());
            buffer[..count].copy_from_slice(&input.bytes[..count]);
            input.bytes.drain(..count);
            return Ok(count);
        }
        if let Some(failure) = input.failure.take() {
            return Err(failure);
        }
        if std::mem::take(&mut input.end) {
            return Ok(0);
        }
        // A recorded run reads on its one thread, whose calls it records,
        // and the other tasks wait meanwhile.
        if super::replay::on() {
            drop(input);
            let mut chunk = vec![0; READ_CHUNK];
            let read = super::tasks::out_of_tondo(|| {
                super::flush_stdout();
                read_input(&mut chunk)
            });
            let mut input = console_input();
            match read {
                Ok(0) => input.end = true,
                Ok(count) => input.bytes.extend_from_slice(&chunk[..count]),
                Err(failure) => input.failure = Some(failure),
            }
            drop(input);
            return self.read(buffer);
        }
        if !input.reading {
            // Not once a library's end has begun: a thread that is neither
            // a task nor a turn, as a process's feeder, would give the
            // pool a read there that the end waits for while the input is
            // silent, or that no thread takes. The end stops it.
            let queued = submit_before_the_end(Box::new(|| {
                // Output written so far is delivered before waiting for
                // input, here, where nothing is held as it waits for its
                // reader.
                super::flush_stdout();
                let mut chunk = vec![0; READ_CHUNK];
                let read = read_input(&mut chunk);
                let mut input = console_input();
                match read {
                    Ok(0) => input.end = true,
                    Ok(count) => input.bytes.extend_from_slice(&chunk[..count]),
                    Err(failure) => input.failure = Some(failure),
                }
                input.reading = false;
                drop(input);
                INPUT_READ.notify_waiters();
            }));
            if !queued {
                return Err(STOPPED.into());
            }
            input.reading = true;
        }
        self.waiting = true;
        Err(ErrorKind::WouldBlock.into())
    }

    fn blocked(&mut self) -> Option<Ready> {
        std::mem::take(&mut self.waiting).then(|| {
            Ready::Other(Box::pin(async {
                loop {
                    let notified = INPUT_READ.notified();
                    let mut notified = std::pin::pin!(notified);
                    notified.as_mut().enable();
                    if !console_input().reading {
                        return;
                    }
                    notified.await;
                }
            }))
        })
    }
}

struct Stdout;

impl Host for Stdout {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        super::console_append(data);
        Ok(())
    }
    fn gather(&mut self, data: &[u8], newline: bool) -> bool {
        super::console_gather(data, newline)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        super::flush_stdout();
        Ok(())
    }
}

struct Stderr;

impl Host for Stderr {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        // Keeps the order of output and errors where they meet, and the live
        // region below them.
        if !super::console::flush_before_errors() {
            return super::console::write_error(data);
        }
        let mut written = Ok(());
        super::console::region_around(|| written = super::console::write_error(data));
        written
    }
}

struct Discard;

impl Host for Discard {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
    fn write(&mut self, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

impl Host for std::io::PipeReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        Read::read(self, buffer)
    }
}

impl Host for std::io::PipeWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        super::quiet::quietly(self.as_raw_fd(), || self.write_all(data))
    }
}

impl Host for std::io::Cursor<Vec<u8>> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        Read::read(self, buffer)
    }
}

/// Appends to a `Buffer`, which it keeps alive.
struct BufferSink(*mut BufferObject);

unsafe impl Send for BufferSink {}

impl Host for BufferSink {
    fn over(&self, things: &mut Vec<usize>) {
        // One in a region is its task's alone, with its writers.
        if unsafe { (*self.0).rc.load(Ordering::Relaxed) } & crate::text_layout::REGION == 0 {
            things.push(self.0 as usize);
        }
    }

    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        unsafe { (*self.0).data() }.extend_from_slice(data);
        Ok(())
    }
}

impl Drop for BufferSink {
    fn drop(&mut self) {
        unsafe { tondo_rt_io_buffer_release(self.0) }
    }
}

/// Where a stream's operations run.
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum Mode {
    /// On the calling thread: they never block for long.
    Inline,
    /// On the calling thread too, out of Tondo code, as they may wait for
    /// whoever reads the program's output or its errors; but for a write that
    /// only gathers (`gathered`).
    Console,
    /// On the host pool.
    Host,
    /// On the host pool, possibly waiting indefinitely.
    Long,
    /// On the calling task, with a host that never blocks: when it would,
    /// the task waits for it without holding the stream or a thread, and
    /// the operation runs again, so it must change nothing before then.
    Ready,
}

/// The task of a read that did not look which one it was (`StreamState::taker`).
const SOMEONE: u64 = u64::MAX;

/// A `File`, `Writer` or `Reader`: the host, the bytes read ahead of the
/// program and the bytes written but not yet passed to the host. It closes
/// when the last reference goes.
#[repr(C)]
pub struct StreamObject {
    rc: AtomicUsize,
    mode: Mode,
    /// Whether what is written to it may be for a file: a file's, or one over
    /// such a stream. Said as it is made, as a stream under another may be
    /// locked for as long as an operation of its own waits.
    file: bool,
    /// The nonblocking input of a child, set before the stream is shared.
    pub(super) child_input: bool,
    /// What one over other streams is over (`things`), in a build that explores orders
    /// or notes them; else empty. Said as it is made too: it does not change, and who
    /// asks may be the one thread that would end the wait of who holds the stream.
    over: Box<[usize]>,
    /// The pipes it is over, said as it is made for the same reason.
    pub(super) pipes: super::pipes::Pipes,
    /// Its place in `FILES`, changed with that lock held, or `NOT_LISTED` for
    /// good.
    place: AtomicUsize,
    /// That of a file, for who finds `state` held (`on_disk`), or -1.
    descriptor: AtomicI32,
    /// How many times it began to gather and wrote all that it had: odd while it
    /// has some, or is writing it. The end of the program reads it with no lock,
    /// as who writes has the state held. What the program was told that had been
    /// taken shows in it: that task changed it first, and each change is stored
    /// after what it tells.
    owed: AtomicUsize,
    state: Mutex<StreamState>,
}

pub(crate) struct StreamState {
    host: Option<Box<dyn Host>>,
    /// Bytes read ahead, `ahead[position..filled]`; the rest of `ahead` is
    /// room for the next read, zeroed once.
    ahead: Vec<u8>,
    position: usize,
    filled: usize,
    /// How many bytes the last read of a line or of some bytes took, while they may still
    /// be of an item that its task keeps: until that task reads again, or another takes
    /// bytes.
    last: usize,
    /// The task that took them, by its number, or `SOMEONE`.
    taker: u64,
    /// The task whose read is being made, by its number, or `SOMEONE`; or 0, of a read
    /// that keeps nothing.
    reader: u64,
    /// How many of those before `position` are of an item that is not whole yet, as a
    /// record of several lines (`keep`): they stay ahead until it is.
    kept: usize,
    /// The task whose item that is, by its number: another's reads leave it alone, but
    /// for one that takes bytes, after which nobody has the item whole.
    keeper: u64,
    /// How much the next read asks for: little at first, as most streams
    /// are, as a request's body; twice as much after a read that filled
    /// it, up to `READ_CHUNK`.
    chunk: usize,
    pending: Vec<u8>,
    /// The `owed` of the stream it is the state of, which gathers.
    owed: Option<&'static AtomicUsize>,
    /// Whether writes gather in `pending` before reaching the host.
    buffered: bool,
    /// The first failure of a console write nobody observed yet.
    failed: Option<std::io::ErrorKind>,
    /// Whether the host knows how much is left, which it says as the
    /// stream is made, so that others are not asked at each read.
    sized: bool,
    /// True for an in-memory reader whose bytes are already all in `ahead`
    /// with no underlying `Host`, cleared once `close()` runs, which keeps
    /// them ahead.
    memory: bool,
    /// True while `ahead[position..filled]` is guaranteed to be valid UTF-8
    /// (as for `io.reader(text)`), cleared if byte-level reads advance mid-scalar.
    utf8: bool,
}

/// The streams that gather their writes, files all of them, that are not let go
/// of yet. As `main` ends, one that is left is what a dead cycle may hold
/// (`tasks::join::write_files`); an end that leaves the tasks where they are
/// writes them all (`write_open_files`).
static FILES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The place of a stream that gathers nothing.
const NOT_LISTED: usize = usize::MAX;

fn files() -> MutexGuard<'static, Vec<usize>> {
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The list, held while the process is copied, which could not have it free
/// otherwise.
pub(crate) fn files_held() -> Option<impl Sized> {
    super::tasks::soon(&FILES)
}

/// Whether the program has a file yet.
pub(crate) fn files_left() -> bool {
    !files().is_empty()
}

impl Drop for StreamObject {
    fn drop(&mut self) {
        if self.place.load(Ordering::Relaxed) == NOT_LISTED {
            return;
        }
        let mut files = files();
        // The last one takes its place, which the lock says now.
        let place = self.place.load(Ordering::Relaxed);
        files.swap_remove(place);
        if let Some(&moved) = files.get(place) {
            unsafe { (*(moved as *const StreamObject)).place.store(place, Ordering::Relaxed) };
        }
        drop(files);
        // The end of the program may hold it yet, found in the list before.
        drop(self.state.lock());
    }
}

/// Writes what the open files have pending, for a program that ends and leaves
/// its tasks where they are, whoever holds the files. A file of a disk is
/// waited for as long as the disk takes, as at `main`'s end, also when its task
/// is writing it. The rest, as FIFOs, for as long as one of them takes something,
/// and one second more for all that take nothing (`tasks::ending::LEAST`).
pub(crate) fn write_open_files() {
    if files_left() {
        super::tasks::out_of_tondo(write_listed);
    }
}

/// A file that the end of the program writes, or whose task does.
struct Left {
    file: usize,
    /// Its `owed` as the end found it: once that changes, all that the file had
    /// then is written, and what tasks that go on write later is not waited for,
    /// or the end would not come.
    owed: usize,
    /// How much of what it has gathered is still to write, once it was seen.
    pending: Option<usize>,
    /// What its reader had not taken (`Host::untaken`).
    untaken: usize,
}

impl Left {
    fn of(file: usize) -> Option<Left> {
        let owed = unsafe { (*(file as *const StreamObject)).owed.load(Ordering::Acquire) };
        (owed % 2 == 1).then_some(Left { file, owed, pending: None, untaken: 0 })
    }
}

fn write_listed() {
    let mut left: Vec<Left> = files().iter().filter_map(|&file| Left::of(file)).collect();
    let mut since = std::time::Instant::now();
    while !left.is_empty() {
        // Taken with the list locked, as one freed is taken out of it first, and
        // held until written, which the one that frees it waits for (`Drop`):
        // the list is free meanwhile, for the tasks that open files.
        let (mut held, mut waits, mut goes, mut disk) = (Vec::new(), Vec::new(), false, false);
        let files = files();
        let open: BTreeSet<usize> = files.iter().copied().collect();
        for file in left {
            let stream = file.file as *const StreamObject;
            if !open.contains(&file.file) || unsafe { (*stream).owed.load(Ordering::Acquire) } != file.owed {
                continue;
            }
            let stream = unsafe { &*stream };
            match stream.state.try_lock() {
                Ok(state) => held.push((file, state)),
                Err(std::sync::TryLockError::Poisoned(_)) => {}
                // Its task writes it, or closes it.
                Err(std::sync::TryLockError::WouldBlock) => {
                    disk |= stream.on_disk();
                    waits.push(file);
                }
            }
        }
        drop(files);
        left = waits;
        for (mut file, mut state) in held {
            let (done, went) = state.written(&mut file);
            goes |= went;
            if !done {
                left.push(file);
            }
        }
        if goes || disk {
            since = std::time::Instant::now();
        } else if since.elapsed() >= super::tasks::LEAST {
            return;
        }
        if !goes {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

const WRITE_BUFFER: usize = 64 * 1024;
const READ_CHUNK: usize = 64 * 1024;
const FIRST_READ: usize = 4 * 1024;

fn closed() -> std::io::Error {
    ErrorKind::NotConnected.into()
}

/// Whether an operation was not made, rather than failed: it would have to
/// wait, or a cancel or a deadline cut its wait.
fn unmade(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

/// `file.lock()`, which may wait for another process for good: the end of the
/// program does not take it for a write to a disk meanwhile.
pub(crate) fn lock_file(stream: *mut StreamObject, shared: bool) -> std::io::Result<bool> {
    let object = stream as usize;
    run(stream, move |state| {
        let descriptor = unsafe { &(*(object as *const StreamObject)).descriptor };
        let was = descriptor.swap(-1, Ordering::SeqCst);
        let locked = state.lock(shared, true);
        descriptor.store(was, Ordering::SeqCst);
        locked
    })
}

impl StreamObject {
    /// Whether it is a file of a disk that its holder is at, and not at a lock
    /// that another process has (`lock_file`). A recording has the calls of one
    /// thread alone, and a copy of a process that replays one lost the others.
    fn on_disk(&self) -> bool {
        let mut found: libc::stat = unsafe { std::mem::zeroed() };
        !super::replay::on()
            && unsafe { libc::fstat(self.descriptor.load(Ordering::SeqCst), &mut found) } == 0
            && found.st_mode & libc::S_IFMT == libc::S_IFREG
    }
}

impl StreamState {
    fn host(&mut self) -> std::io::Result<&mut Box<dyn Host>> {
        self.host.as_mut().ok_or_else(closed)
    }

    /// Before `count` bytes go to `pending`: the stream has some to write. One
    /// test for each write that only gathers, and the rest apart.
    #[inline(always)]
    fn gathers(&self, count: usize) {
        if self.pending.is_empty() {
            self.begins(count);
        }
    }

    #[cold]
    #[inline(never)]
    fn begins(&self, count: usize) {
        if count > 0 {
            self.owes(1);
        }
    }

    /// The first change of `owed` to an even or an odd count, as `odd` says.
    fn owes(&self, odd: usize) {
        if let Some(owed) = self.owed {
            let count = owed.load(Ordering::Relaxed);
            owed.store(count + usize::from(count % 2 != odd), Ordering::Release);
        }
    }

    /// Writes as much as the host takes now of the bytes `left` to write of those
    /// pending, which are all of them at first. Says whether none of those is
    /// left, or can be written, and whether somebody took some.
    fn written(&mut self, left: &mut Left) -> (bool, bool) {
        let pending = left.pending.get_or_insert(self.pending.len());
        *pending = self.pending.len().min(*pending);
        let Some(host) = self.host.as_mut().filter(|_| *pending > 0) else { return (true, false) };
        let count = host.room().min(*pending);
        if count > 0 {
            if crate::indirect::write(&mut **host, &self.pending[..count]).is_err() {
                return (true, false);
            }
            self.pending.drain(..count);
            *pending -= count;
        }
        let untaken = host.untaken();
        let taken = untaken < std::mem::replace(&mut left.untaken, untaken);
        let done = *pending == 0;
        if self.pending.is_empty() {
            self.owes(0);
        }
        (done, count > 0 || taken)
    }

    /// Keeps the failure of a console write for the next `flush`. One that would
    /// have waited, as for a pipe that is full, is made again once the pipe takes
    /// more (`ready`): nothing failed. Nor did it where a cancel or a deadline
    /// cut that wait (`cut`): the task stops, and the output is as it was.
    fn fails(&mut self, done: std::io::Result<()>) {
        if let Err(error) = done
            && !unmade(&error)
        {
            self.failed.get_or_insert(error.kind());
        }
    }

    /// Delivers what a console stream holds, and gives the first failure since
    /// the last time, which stays for the flush that is made again after a wait,
    /// and for the next one where this one's wait was cut.
    fn delivered(&mut self) -> std::io::Result<()> {
        let flushed = self.flush();
        if flushed.as_ref().is_err_and(unmade) {
            return flushed;
        }
        self.failed.take().map_or(flushed, |kind| Err(kind.into()))
    }

    pub(crate) fn lock(&mut self, shared: bool, wait: bool) -> std::io::Result<bool> {
        self.host()?.lock(shared, wait)
    }

    pub(crate) fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            super::tasks::stalls::here(super::tasks::stalls::Point::Write);
            let written = self.host().and_then(|host| crate::indirect::write(&mut **host, &pending));
            self.owes(0);
            written?;
        }
        crate::indirect::flush(&mut **self.host()?)
    }

    /// Before writing: the host position goes back over unread bytes.
    fn unread(&mut self) -> std::io::Result<()> {
        let rest = self.filled - self.position;
        if rest > 0 {
            self.host()?.back(rest)?;
        }
        self.emptied();
        Ok(())
    }

    /// Nothing is ahead any more.
    fn emptied(&mut self) {
        (self.position, self.filled) = (0, 0);
        (self.last, self.kept) = (0, 0);
    }

    /// What `read` gives, which the task `me` makes.
    fn read_by<R>(&mut self, me: u64, read: impl FnOnce(&mut StreamState) -> R) -> R {
        let kept = self.kept;
        self.reader = me;
        let read = read(self);
        self.reader = 0;
        self.goes_on(kept, || me);
        read
    }

    /// A read took `count` bytes, which ends an item that is kept unless the read was of
    /// who keeps it (`goes_on`).
    #[inline(always)]
    fn took(&mut self, count: usize) {
        self.position += count;
        self.last = if self.reader == 0 { 0 } else { count };
        self.taker = self.reader;
        self.kept = 0;
    }

    /// How many of the bytes before `position` stay: those of the item that is kept, or
    /// those of another task's last read, which it may be about to keep.
    fn held(&mut self) -> usize {
        if self.kept > 0 {
            return self.kept;
        }
        if self.taker == self.reader {
            self.last = 0;
        }
        self.last
    }

    /// The task `me` read, where `kept` bytes of an item were kept: those that it took are
    /// of it too, if the item is its own.
    #[inline(always)]
    fn goes_on(&mut self, kept: usize, me: impl FnOnce() -> u64) {
        if kept > 0 && self.kept == 0 && self.keeper == me() {
            self.kept = kept + self.last;
        }
    }

    /// The item that the last read of the task `me` is of goes on in its next ones: its
    /// bytes stay until it is `given`, for who reads next if a cancel or a deadline cuts
    /// them.
    fn keep(&mut self, me: u64) {
        if self.kept == 0 && [SOMEONE, me].contains(&self.taker) {
            (self.kept, self.keeper) = (self.last, me);
        }
    }

    /// The item that the task `me` keeps, if one, is whole, or what is wrong with it is told.
    fn given(&mut self, me: u64) {
        if self.keeper == me {
            self.kept = 0;
        }
    }

    /// A read of the item that the task `me` keeps, if one, was cut: the next one, whoever
    /// makes it, begins the item again.
    #[cold]
    fn goes_back(&mut self, me: u64) {
        if self.kept > 0 && self.keeper == me {
            self.position -= std::mem::take(&mut self.kept);
            self.last = 0;
        }
    }

    /// Reads more bytes ahead; false at the end of the data.
    fn fill(&mut self) -> std::io::Result<bool> {
        if self.memory {
            return Ok(false);
        }
        if !self.pending.is_empty() {
            self.flush()?;
        }
        let held = self.held();
        let from = self.position - held;
        if from == self.filled {
            self.position = 0;
            self.filled = 0;
        }
        let chunk = self.chunk;
        // No more room than what is left, when the host knows, and a byte
        // to see the end: a small body takes a small buffer.
        let room = self.left().map_or(chunk, |left| chunk.min(left + 1));
        if from > 0 && from < self.filled && self.ahead.len() < self.filled + room {
            self.ahead.copy_within(from..self.filled, 0);
            self.filled -= from;
            self.position = held;
        }
        let start = self.filled;
        if self.ahead.len() < start + room {
            self.ahead.resize(start + room, 0);
        }
        let read = self
            .host
            .as_mut()
            .ok_or_else(closed)
            .and_then(|h| crate::indirect::read(&mut **h, &mut self.ahead[start..start + room]));
        let count = *read.as_ref().unwrap_or(&0);
        if count == chunk {
            self.chunk = (chunk * 2).min(READ_CHUNK);
        }
        self.filled += count;
        read.map(|n| n > 0)
    }

    /// What `make` makes of the next line without its `\n` or `\r\n`, or
    /// `None` at the end. A line of more than `most` bytes is `TooLarge`,
    /// and stays to be read: the same call with a larger bound gives it from
    /// its first byte (standard library 10.3).
    pub(crate) fn read_line<T>(&mut self, most: usize, make: impl FnOnce(&[u8]) -> T) -> std::io::Result<Option<T>> {
        loop {
            let ahead = &self.ahead[self.position..self.filled];
            if let Some(end) = find_newline(ahead) {
                let line = &ahead[..end];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if end > most && line.len() > most {
                    return Err(crate::too_large(most));
                }
                let line = make(line);
                self.took(end + 1);
                return Ok(Some(line));
            }
            // A `\r` may still end it; past that, no line that fits can come.
            // Written so that nothing of it is worked out ahead of the search,
            // which finds the line in the usual turn.
            if ahead.len().saturating_sub(1) > most {
                return Err(crate::too_large(most));
            }
            if !self.fill()? {
                if self.position == self.filled {
                    return Ok(None);
                }
                let rest = &self.ahead[self.position..self.filled];
                if rest.len() > most {
                    return Err(crate::too_large(most));
                }
                let (line, count) = (make(rest), rest.len());
                self.took(count);
                return Ok(Some(line));
            }
        }
    }

    pub(crate) fn read(&mut self, max: usize) -> std::io::Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        Ok(self.read_into(&mut bytes, max)?.then_some(bytes))
    }

    /// Whether nothing is left to read, as the host knows without reading.
    pub(crate) fn ended(&self) -> bool {
        self.position == self.filled && (self.memory || self.left() == Some(0))
    }

    fn left(&self) -> Option<usize> {
        self.host.as_ref().filter(|_| self.sized).and_then(|h| h.left())
    }

    /// As `read`, at the end of `out`; false at the end of the data.
    pub(crate) fn read_into(&mut self, out: &mut Vec<u8>, max: usize) -> std::io::Result<bool> {
        if self.position == self.filled && !self.fill()? {
            return Ok(false);
        }
        let end = (self.position + max).min(self.filled);
        out.extend_from_slice(&self.ahead[self.position..end]);
        self.took(end - self.position);
        self.utf8 = false;
        Ok(true)
    }

    pub(crate) fn read_rest(&mut self) -> std::io::Result<Vec<u8>> {
        // What is read stays ahead until the end, so a host that would
        // block loses nothing.
        while self.fill()? {}
        let bytes = self.ahead[self.position..self.filled].to_vec();
        self.emptied();
        Ok(bytes)
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.unread()?;
        if !self.buffered {
            return self.write_now(data);
        }
        self.host()?;
        self.gathers(data.len());
        self.pending.extend_from_slice(data);
        if self.pending.len() >= WRITE_BUFFER {
            self.flush()?;
        }
        Ok(())
    }

    /// A write with no buffer, apart, so that a buffered write's path, which
    /// only appends, keeps its arguments where they come.
    #[inline(never)]
    fn write_now(&mut self, data: &[u8]) -> std::io::Result<()> {
        crate::indirect::write(&mut **self.host()?, data)
    }

    pub(crate) fn close(&mut self) -> std::io::Result<()> {
        // An in-memory reader closes as every reader does: what it holds
        // ahead is still given, all of its text here, and then a read
        // answers `Closed`, as it has no host.
        if self.memory {
            self.memory = false;
            return Ok(());
        }
        if self.host.is_none() {
            return Ok(());
        }
        let flushed = self.flush();
        if flushed.as_ref().is_err_and(|error| error.kind() == ErrorKind::WouldBlock) {
            return flushed;
        }
        let finished = self.host.as_mut().map_or(Ok(()), |host| crate::indirect::finish(&mut **host));
        self.host = None;
        flushed.and(finished)
    }
}

/// A new stream over `host`, with one reference.
pub(crate) fn stream(host: Box<dyn Host>, mode: Mode, buffered: bool) -> *mut StreamObject {
    unsafe { stream_in(std::ptr::null_mut(), host, mode, buffered) }
}

/// A new stream over a `host` that holds `others` and lets go of them as it
/// closes. It may wait on them for as long as they take, as on a pipe: on a
/// thread, as long work, or as `Mode::Ready`, when all of them do and `host`
/// fails with `WouldBlock` where they would wait.
pub(crate) fn stream_over(host: Box<dyn Host>, others: &[*mut StreamObject], mode: Mode) -> *mut StreamObject {
    let file = others.iter().any(|&other| unsafe { (*other).file });
    let made = stream(host, mode, false);
    unsafe { (*made).file = file };
    is_over(made, super::pipes::Pipes::over(others.iter().map(|&other| unsafe { &(*other).pipes })));
    if crate::race::on() {
        unsafe { (*made).over = things(made).into() };
    }
    made
}

/// Says which pipes a stream is over, as it is made.
pub(crate) fn is_over(stream: *mut StreamObject, pipes: super::pipes::Pipes) {
    unsafe { (*stream).pipes = pipes };
}

/// The stream is given to something outside of the program's tasks.
pub(crate) fn given(stream: *mut StreamObject) -> super::pipes::Given {
    super::pipes::Given::new(unsafe { &(*stream).pipes })
}

/// A new stream over `host`, with one reference, in `region` when it is
/// given, or on the heap.
pub(crate) unsafe fn stream_in(
    region: *mut crate::regions::Region,
    host: Box<dyn Host>,
    mode: Mode,
    buffered: bool,
) -> *mut StreamObject {
    let sized = host.left().is_some();
    let descriptor = AtomicI32::new(host.descriptor());
    let state = StreamState {
        host: Some(host),
        ahead: Vec::new(),
        position: 0,
        filled: 0,
        last: 0,
        taker: 0,
        reader: 0,
        kept: 0,
        keeper: 0,
        chunk: FIRST_READ,
        pending: Vec::new(),
        owed: None,
        buffered,
        failed: None,
        sized,
        memory: false,
        utf8: false,
    };
    let place = AtomicUsize::new(NOT_LISTED);
    let rc = AtomicUsize::new(1);
    let object = StreamObject {
        rc,
        mode,
        file: buffered,
        child_input: false,
        over: Box::default(),
        pipes: Default::default(),
        place,
        descriptor,
        owed: AtomicUsize::new(0),
        state: Mutex::new(state),
    };
    let made = unsafe { crate::objects::make(region, object) };
    if buffered {
        // The state goes nowhere without its stream.
        let object = unsafe { &mut *made };
        let owed = &raw const object.owed;
        object.state.get_mut().unwrap_or_else(|e| e.into_inner()).owed = Some(unsafe { &*owed });
        let mut files = files();
        unsafe { (*made).place.store(files.len(), Ordering::Relaxed) };
        files.push(made as usize);
    }
    made
}

/// A stream shared with a host thread for one operation.
struct Shared(*mut StreamObject);

unsafe impl Send for Shared {}

impl Shared {
    fn state(&self) -> MutexGuard<'_, StreamState> {
        unsafe { (*self.0).state.lock().unwrap_or_else(|e| e.into_inner()) }
    }
}

/// What the orders of a test know a stream by (testing 8.10): what it is over,
/// when another stream or the program reaches that too, or itself; by nothing
/// when no other task can have it.
pub(crate) fn things(stream: *mut StreamObject) -> Vec<usize> {
    let mut things = unsafe { (*stream).over.to_vec() };
    if !things.is_empty() {
        return things;
    }
    if let Some(host) = &Shared(stream).state().host {
        host.over(&mut things);
    }
    if things.is_empty() && !unsafe { crate::objects::in_region(&(*stream).rc) } {
        things.push(stream as usize);
    }
    things
}

/// For the orders of a test, before the runtime itself uses the stream of an
/// object of the program's: a call of the program's says so on its own.
#[inline]
pub(crate) fn shares(stream: *mut StreamObject) {
    if crate::race::on() {
        super::tasks::shares_stream(stream);
    }
}

/// Whether a read of the stream went past the bound of its host.
pub(crate) fn passed(stream: *mut StreamObject) -> bool {
    run(stream, |s| s.host.as_ref().is_some_and(|host| host.passed()))
}

/// Runs an operation on a stream where its mode says.
pub(crate) fn run<R: Send + 'static>(stream: *mut StreamObject, op: impl FnMut(&mut StreamState) -> R + Send) -> R {
    run_until(stream, None, op)
}

/// A compressor or a multiWriter has already taken the bytes. On a pool
/// thread the write to a child runs to completion. When the task does the
/// work itself, keep that wait too, until the program ends (11.15).
pub(crate) fn through(
    stream: *mut StreamObject,
    op: impl FnMut(&mut StreamState) -> std::io::Result<()> + Send,
) -> std::io::Result<()> {
    use super::tasks::Block;
    if !unsafe { (*stream).child_input } {
        return run(stream, op);
    }
    let task = current();
    if task.is_null() {
        return run(stream, op);
    }
    // Only the running task changes its blocks. Keep no borrow across a wait.
    unsafe { (*task).blocks.enter(Block::ChildInput) };
    let result = run(stream, op);
    unsafe { (*task).blocks.leave(Block::ChildInput) };
    result
}

/// Like `run`; on a `Mode::Ready` stream the operation fails with
/// `TimedOut` if it would wait past `deadline`.
pub(crate) fn run_until<R: Send + 'static>(
    stream: *mut StreamObject,
    deadline: Option<std::time::Instant>,
    mut op: impl FnMut(&mut StreamState) -> R + Send,
) -> R {
    let shared = Shared(stream);
    match unsafe { (*stream).mode } {
        Mode::Inline => op(&mut shared.state()),
        _ if !ends_in_place() && not_alone(stream) => {
            let cut = self::stream(Box::new(Cut(ErrorKind::Interrupted)), Mode::Inline, false);
            let result = op(&mut Shared(cut).state());
            unsafe { tondo_rt_stream_release(cut) };
            result
        }
        Mode::Console => super::tasks::out_of_tondo(|| op(&mut shared.state())),
        Mode::Host => host(false, move || op(&mut shared.state())),
        // Such a stream may be over a pipe, which the task then waits for with
        // the stream held, on the one worker there is.
        Mode::Long if one_at_a_time(stream) && !current().is_null() => in_turn(stream, || op(&mut shared.state())),
        Mode::Long => {
            let number = if unsafe { &(*stream).pipes }.any() { super::clock::current_domain() } else { 0 };
            if number == 0 {
                return host(true, move || op(&mut shared.state()));
            }
            // Keep the mutex on one thread even if the task changes workers.
            // Another writer waits for its turn here, not on the host's mutex.
            in_turn(stream, || host(true, move || super::clock::on_pool(number, || op(&mut shared.state()))))
        }
        // A host that polls the runtime's futures reads off the thread of a
        // C host, where `wait_in` would poll them.
        Mode::Ready if crate::library() && shared.state().host.as_ref().is_some_and(|host| host.in_runtime()) => {
            super::tasks::leave_host_thread();
            off_host(stream, deadline, op)
        }
        Mode::Ready => ready(stream, deadline, op),
    }
}

/// Whether a breakpoint's condition uses the stream in a run that is recorded or
/// replayed, where it cannot: the replay has none of the program's descriptors open, and
/// their numbers may be others' there. A stream that is held is one that a task waits on.
#[cold]
#[inline(never)]
fn not_alone(stream: *mut StreamObject) -> bool {
    let what = match unsafe { (*stream).mode } {
        Mode::Console => "prints",
        _ => "uses an open file or connection",
    };
    super::tasks::runs_alone() && outside(stream) && super::panics::alone_cannot(what)
}

/// Whether the stream is over something that a replay does not have (`Host::outside`).
pub(crate) fn outside(stream: *mut StreamObject) -> bool {
    match unsafe { (*stream).mode } {
        Mode::Inline => false,
        Mode::Console => true,
        _ => unsafe { (*stream).state.try_lock() }
            .map_or(true, |state| state.host.as_ref().is_some_and(|host| host.outside())),
    }
}

/// What a stream may gather of its writes before they go to its host: `WRITE_BUFFER`, or
/// nothing while a breakpoint's condition runs in a run that is recorded or replayed, so
/// that no operation of the condition's ends in place, but in `run_until`, which refuses
/// what is not of the program's memory. A write asks this where it asked the constant, and
/// so does nothing more.
static ROOM: AtomicUsize = AtomicUsize::new(WRITE_BUFFER);

/// Whether the operations of streams may end in place (`ROOM`), set as such a condition
/// starts and ends.
pub(crate) fn in_place(now: bool) {
    ROOM.store(if now { WRITE_BUFFER } else { 0 }, Ordering::Relaxed);
}

#[inline(always)]
fn ends_in_place() -> bool {
    ROOM.load(Ordering::Relaxed) != 0
}

/// Whether a task runs what a `Mode::Long` stream does itself: in a recorded run, and
/// in an order of the tasks where the stream is over a pipe, whose other end is a
/// task's, so that the wait is the task's there too and not a thread's of the pool.
fn one_at_a_time(stream: *mut StreamObject) -> bool {
    super::replay::on() || super::tasks::deterministic() && unsafe { &(*stream).pipes }.any()
}

/// A stream operation can call another on its pool thread, as a
/// multiWriter over another writer. The thread waiting for that turn
/// lets the virtual clock move just as the task would.
#[derive(Clone)]
enum Turn {
    Task(Arc<Wait>),
    Pool(u32, Arc<std::sync::OnceLock<()>>),
}

impl Turn {
    fn new() -> Turn {
        if current().is_null() {
            Turn::Pool(super::clock::current_domain(), Arc::default())
        } else {
            Turn::Task(Wait::new())
        }
    }

    fn wait(self, stream: usize) {
        match self {
            Turn::Task(wait) => {
                blocked_in(TURN, stream, || wait.block_fully());
            }
            Turn::Pool(number, ready) => {
                super::clock::host_ended(number);
                ready.wait();
            }
        }
    }

    fn wake(self) {
        match self {
            Turn::Task(wait) => {
                Wait::fire(wait, 0);
            }
            Turn::Pool(number, ready) => {
                super::clock::host_begins_for(number);
                ready.set(()).unwrap();
            }
        }
    }
}

/// Who uses each `Mode::Long` stream that a task is at (`one_at_a_time`): the
/// waits of those that come after it, the first first.
#[allow(clippy::type_complexity)]
static TURNS: Mutex<Vec<(usize, VecDeque<Turn>)>> = Mutex::new(Vec::new());

/// Runs an operation of the current task on a stream once those before it are
/// done with it: the lock of its state, held through what the operation waits
/// for, would stop the worker, which has to find that ready. As on the host's
/// threads, a task cancelled meanwhile waits for its turn all the same. What
/// the operation waits for can still be cut, except as in `through`.
#[cold]
#[inline(never)]
fn in_turn<R>(stream: *mut StreamObject, op: impl FnOnce() -> R) -> R {
    crate::cycles::none_collecting("a stream's turn is waited for");
    let turns = || TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let mine = {
        let mut turns = turns();
        match turns.iter_mut().find(|(at, _)| *at == stream as usize) {
            Some((_, waiting)) => {
                let wait = Turn::new();
                waiting.push_back(wait.clone());
                Some(wait)
            }
            None => {
                turns.push((stream as usize, VecDeque::new()));
                None
            }
        }
    };
    if let Some(wait) = mine {
        wait.wait(stream as usize);
    }
    let result = op();
    let next = {
        let mut turns = turns();
        let place = turns.iter().position(|(at, _)| *at == stream as usize).expect("its turn");
        let next = turns[place].1.pop_front();
        if next.is_none() {
            turns.swap_remove(place);
        }
        next
    };
    if let Some(next) = next {
        next.wake();
    }
    result
}

/// `ready` once the task left the thread of its C host: never inlined, so
/// that the thread-locals the operation and its waits read are those of the
/// worker it is on now (`leave_host_thread`). It runs a `ready` of its own,
/// of the operation borrowed: one shared with the common path would give
/// the waits there a second caller, which they would be called from rather
/// than inlined.
#[inline(never)]
fn off_host<R: Send + 'static>(
    stream: *mut StreamObject,
    deadline: Option<std::time::Instant>,
    mut op: impl FnMut(&mut StreamState) -> R + Send,
) -> R {
    ready(stream, deadline, &mut op)
}

/// `run_until` on a `Mode::Ready` stream.
#[inline(always)]
fn ready<R: Send + 'static>(
    stream: *mut StreamObject,
    deadline: Option<std::time::Instant>,
    mut op: impl FnMut(&mut StreamState) -> R + Send,
) -> R {
    let shared = Shared(stream);
    loop {
        let (result, blocked) = {
            let mut state = shared.state();
            let result = op(&mut state);
            (result, state.host.as_mut().and_then(|host| host.blocked()))
        };
        let Some(blocked) = blocked else { return result };
        if matches!(blocked, Ready::Turn(_)) {
            if super::tasks::gives_a_turn() {
                super::panics::start_noted();
                return shared.state().cut(ErrorKind::Interrupted, op);
            }
            continue;
        }
        super::tasks::stalls::here(super::tasks::stalls::Point::Tried);
        // A pipe counts the tasks that wait for it alone. With a deadline the host's
        // clock ends the wait too, and outside of a task nobody asks what it waits for.
        let (outside, blocked) = match blocked {
            Ready::Pipe(Some(until)) if deadline.is_none() && !current().is_null() => (false, until.wait(true)),
            Ready::Pipe(Some(until)) if deadline.is_none() => (true, until.wait_on_pool()),
            blocked => (true, blocked),
        };
        // A socket's readiness, with no deadline, needs no runtime's context to wait
        // for, nor does a pipe: one would start the runtime, whose threads may call the
        // program as far as a look for a deadlock knows.
        let context = deadline.is_some() || outside && !matches!(blocked, Ready::Socket(_));
        let waited = wait_in(context, outside, || outside, async move {
            match deadline {
                Some(at) => tokio::time::timeout_at(at.into(), blocked).await.is_ok(),
                None => {
                    blocked.await;
                    true
                }
            }
        });
        let waited = match waited {
            // A wait that its first poll ended never slept, and so asked
            // nothing (`wait_in`). A cancel may have come by then, as while
            // that poll built the runtime of the host's futures, and what is
            // there is left to the next one all the same.
            Some(true) if super::tasks::stops() => {
                super::panics::start_noted();
                None
            }
            waited => waited,
        };
        if waited == Some(true) {
            continue;
        }
        // Cancelled or out of time: the operation fails (`StreamState::cut`).
        // Outside a task, only a library's end ends the wait, which stops
        // what it waited for.
        let kind = match waited {
            None if current().is_null() => STOPPED,
            None => ErrorKind::Interrupted,
            Some(_) => ErrorKind::TimedOut,
        };
        return shared.state().cut(kind, op);
    }
}

/// Whether a stream fails where it would wait, as a pipe's ends do, for
/// `attempt`.
pub(crate) fn waits_without_a_thread(stream: *mut StreamObject) -> bool {
    matches!(unsafe { (*stream).mode }, Mode::Ready)
}

/// Whether what a stream does may wait for as long as another end takes, and
/// blocks where it does.
pub(crate) fn blocks_for_long(stream: *mut StreamObject) -> bool {
    matches!(unsafe { (*stream).mode }, Mode::Long)
}

/// `Host::in_runtime` of a stream's host.
pub(crate) fn in_runtime(stream: *mut StreamObject) -> bool {
    Shared(stream).state().host.as_ref().is_some_and(|host| host.in_runtime())
}

/// One try of an operation on a `Mode::Ready` stream, from a future: its
/// result, and what to wait for before another when it would have waited.
/// Dropping the future that waits gives the operation up.
pub(crate) fn attempt<R>(stream: *mut StreamObject, op: impl FnOnce(&mut StreamState) -> R) -> (R, Option<Ready>) {
    let mut state = unsafe { (*stream).state.lock().unwrap_or_else(|e| e.into_inner()) };
    let result = op(&mut state);
    let blocked = state.host.as_mut().and_then(|host| host.blocked());
    (result, blocked)
}

/// The stream a writer of a format passes its output to as it grows, a piece
/// at a time and each whole before the next: a task with a piece waits for
/// its turn as a task does, where a lock of the writer held while the stream
/// is full would block the thread of another that writes to it.
pub(crate) struct Sink {
    stream: *mut StreamObject,
    turn: TaskLock,
}

unsafe impl Send for Sink {}
unsafe impl Sync for Sink {}

impl Sink {
    /// Holds a reference to the stream.
    pub(crate) fn new(stream: *mut StreamObject) -> Sink {
        Sink { stream: retain(stream), turn: TaskLock::new() }
    }

    /// Passes on the piece that `take` gives, if any, in its turn, and tells
    /// `failed` why it could not, before the next has its own: a piece that
    /// followed one that did not go out whole would hide the hole. A task
    /// cancelled before its turn takes no piece, which the next one finds.
    pub(crate) fn pass(&self, take: impl FnOnce() -> Option<Vec<u8>>, failed: impl FnOnce(String)) {
        let Some(_turn) = self.turn.lock() else { return };
        let Some(piece) = take() else { return };
        shares(self.stream);
        if let Err(error) = run(self.stream, move |s| s.write(&piece)) {
            failed(unwritten(error));
        }
    }

    pub(crate) fn flush(&self) -> Result<(), String> {
        shares(self.stream);
        run(self.stream, |s| s.flush()).map_err(unwritten)
    }
}

fn unwritten(error: std::io::Error) -> String {
    format!("cannot write the stream: {error}")
}

impl Drop for Sink {
    fn drop(&mut self) {
        if crate::race::on() {
            super::tasks::stream_goes(self.stream);
        }
        unsafe { tondo_rt_stream_release(self.stream) }
    }
}

/// Runs an operation in place when `ready` says the bytes already read
/// ahead, or the room left to gather writes, are enough; otherwise where
/// the stream's mode says.
pub(crate) fn run_ready<R: Send + 'static>(
    stream: *mut StreamObject,
    ready: impl FnOnce(&StreamState) -> bool,
    mut op: impl FnMut(&mut StreamState) -> R + Send,
) -> R {
    if unsafe { (*stream).mode } == Mode::Inline {
        return op(&mut Shared(stream).state());
    }
    if ends_in_place()
        && let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && ready(&state)
    {
        return op(&mut state);
    }
    run(stream, op)
}

/// A write to the console's output that only adds to its buffer, in place:
/// false when it would do more, with nothing written.
fn gathered(stream: *mut StreamObject, data: &[u8], newline: bool) -> bool {
    let StreamObject { mode: Mode::Console, state, .. } = (unsafe { &*stream }) else { return false };
    ends_in_place()
        && state.try_lock().is_ok_and(|mut state| state.host.as_mut().is_some_and(|host| host.gather(data, newline)))
}

/// `run_ready` for a write of `data`, in place when it fits among
/// the gathered writes. Where it waits is a function apart, cold, so that
/// the code that waits takes none of the registers of a write that only
/// gathers: inlined, it cost each such write two instructions more. A
/// read keeps `run_ready`, whose path in place is the shorter with `run`
/// inlined. This one is inlined in each of its callers, as the call alone
/// costs a line written to a file seventeen instructions.
#[inline(always)]
pub(crate) fn write_ready(stream: *mut StreamObject, data: &[u8]) -> std::io::Result<()> {
    if unsafe { (*stream).mode } == Mode::Inline {
        return Shared(stream).state().write(data);
    }
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && state.has_room(data.len())
    {
        return state.write(data);
    }
    write_apart(stream, data)
}

/// `write_ready` when the write does not gather in the stream.
#[cold]
#[inline(never)]
fn write_apart(stream: *mut StreamObject, data: &[u8]) -> std::io::Result<()> {
    if gathered(stream, data, false) {
        return Ok(());
    }
    run(stream, |s| s.write(data))
}

/// The host of an operation whose wait a deadline or a cancel ended, in the
/// place of the stream's own: it fails, and takes and gives nothing.
struct Cut(ErrorKind);

impl Host for Cut {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }
    fn write(&mut self, _data: &[u8]) -> std::io::Result<()> {
        Err(self.0.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(self.0.into())
    }
}

impl StreamState {
    /// The failure of an operation whose wait was ended with `kind`, as the
    /// operation gives it. What comes as the wait ends stays for the next
    /// one, in the host and among the bytes another task read ahead: the
    /// code after this one does not run (language 11.15), so nobody would
    /// have what it read, or know that it wrote.
    #[cold]
    fn cut<R>(&mut self, kind: ErrorKind, op: impl FnOnce(&mut StreamState) -> R) -> R {
        let ahead = (self.position, self.filled, self.last, self.kept);
        self.emptied();
        let host = self.host.take();
        self.host = host.is_some().then(|| Box::new(Cut(kind)) as Box<dyn Host>);
        let result = op(self);
        // One that closes the stream let go of its host.
        if self.host.is_some() {
            self.host = host;
        }
        (self.position, self.filled, self.last, self.kept) = ahead;
        result
    }

    /// Whether a whole line was read ahead. A line longer than its bound is
    /// not, and `read_line` refuses it where it waits.
    pub(crate) fn has_line(&self) -> bool {
        find_newline(&self.ahead[self.position..self.filled]).is_some()
    }
}

/// Finds the first `\n` in `bytes`: an inline SWAR scan of the first 16 bytes
/// so short lines (even inside a larger read-ahead buffer) avoid `memchr`'s
/// indirect dispatch, falling back to `memchr` for longer lines.
#[inline]
fn find_newline(bytes: &[u8]) -> Option<usize> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const NL: u64 = 0x0a0a_0a0a_0a0a_0a0a;
    if bytes.len() >= 8 {
        let word = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let x = word ^ NL;
        let m = x.wrapping_sub(LO) & !x & HI;
        if m != 0 {
            return Some((m.trailing_zeros() >> 3) as usize);
        }
        if bytes.len() >= 16 {
            let word = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
            let x = word ^ NL;
            let m = x.wrapping_sub(LO) & !x & HI;
            if m != 0 {
                return Some(8 + (m.trailing_zeros() >> 3) as usize);
            }
            return memchr::memchr(b'\n', &bytes[16..]).map(|i| i + 16);
        }
        return bytes[8..].iter().position(|&b| b == b'\n').map(|i| i + 8);
    }
    bytes.iter().position(|&b| b == b'\n')
}

impl StreamState {
    /// Whether bytes were read ahead.
    pub(crate) fn has_bytes(&self) -> bool {
        self.position < self.filled
    }

    /// Whether `count` bytes fit among the gathered writes.
    pub(crate) fn has_room(&self, count: usize) -> bool {
        self.buffered
            && self.host.is_some()
            && self.position == self.filled
            && self.pending.len() + count < ROOM.load(Ordering::Relaxed)
    }
}

/// Releases a stream; the last reference writes what is pending and
/// closes it, ignoring errors.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_stream_release(stream: *mut StreamObject) {
    if stream.is_null() {
        return;
    }
    unsafe {
        if crate::objects::dropped(&(*stream).rc).is_none() {
            return;
        }
        // Inside a poll `wait_for` makes, closing may wait, which would move
        // the task to another thread in the middle of the poll: it waits
        // until the poll returns.
        let held = held_list();
        if !held.is_null() {
            (*held).push(stream as usize);
            return;
        }
        free(stream);
    }
}

/// Closes a stream no one holds any more, and frees it: one of a region,
/// whose count stays its last reference's, is dropped where it is.
unsafe fn free(stream: *mut StreamObject) {
    unsafe {
        // A `Ready` host delivers what it holds on its own, so letting it
        // go never waits on the other side of a connection.
        if (*stream).mode != Mode::Ready {
            run(stream, |state| {
                let _ = state.close();
            });
        }
        match (*stream).rc.load(Ordering::Relaxed) == crate::regions::LAST_IN_REGION {
            true => std::ptr::drop_in_place(stream),
            false => {
                LIVE_OBJECTS.gone_at(stream as usize, std::mem::size_of::<StreamObject>());
                drop(Box::from_raw(stream));
            }
        }
    }
}

thread_local! {
    /// While `holding` runs a poll on this thread, the list of the streams
    /// it let go, which that call owns. A pointer, which needs no drop: a
    /// thread-local that does would keep a library loaded while the thread
    /// of its C host that let a stream go lives.
    static HELD: std::cell::Cell<*mut Vec<usize>> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// The list of the poll this thread runs, if any. Never inlined, as every
/// use of `HELD` but `holding`'s: a stream let go after a wait, as when a
/// process's start fails, may be on another thread, and an address of it
/// taken before would be the old thread's. A poll switches its task only in
/// a recorded run or while exploring orders, on one worker, so `holding`
/// sets and restores it directly, which the thread-local check allows.
#[inline(never)]
fn held_list() -> *mut Vec<usize> {
    HELD.get()
}

/// One poll of a future in the runtime's context, which it has only while
/// polling: the task may resume on another thread. Not inlined, so that
/// the addresses of the thread's own variables are this thread's, not
/// those of the thread it ran on before.
#[inline(never)]
fn poll_once<F: std::future::Future>(
    future: std::pin::Pin<&mut F>,
    waker: &std::task::Waker,
    context: bool,
) -> (std::task::Poll<F::Output>, Vec<usize>) {
    if context {
        super::tasks::leave_host_thread();
    }
    polled(future, waker, context)
}

/// The poll of `poll_once`, on the thread the task is on now: never
/// inlined, so that the thread-locals it reads are this thread's.
#[inline(never)]
fn polled<F: std::future::Future>(
    future: std::pin::Pin<&mut F>,
    waker: &std::task::Waker,
    context: bool,
) -> (std::task::Poll<F::Output>, Vec<usize>) {
    let _context = context.then(|| super::http::runtime().enter());
    holding(|| future.poll(&mut std::task::Context::from_waker(waker)))
}

/// Runs the poll of a future of the host, at a worker's turn or in place
/// on a task: the streams it let go are closed after it, on a thread of the
/// pool, as closing may wait, and the task must not wait in the middle of
/// the poll.
pub(crate) fn held(poll: impl FnOnce()) {
    let ((), let_go) = holding(poll);
    close_later(let_go);
}

/// Closes the streams a poll let go off its thread, as closing may wait:
/// those that may wait for as long as what they write to takes, as a
/// writer of gzip over a full pipe or a full FIFO, each on a thread that runs
/// that close alone, as what it waits for may be another close; the others in one
/// job of the pool, queued first. A thread the system refuses for them
/// ends the program, as for any job (`submit`), but at a library's end,
/// whose drain runs them. A recorded run, which calls the system from its
/// worker alone, closes them there, where closing does its work in place
/// and never waits.
pub(crate) fn close_later(let_go: Vec<usize>) {
    if !let_go.is_empty() {
        closing(let_go);
    }
}

/// The closes given to others and not over of what may write to a file, and the
/// end of `main` when it waits for them. The others are not counted: one of a
/// writer of gzip over a pipe that nobody reads never ends.
static CLOSES: Mutex<(usize, Option<Arc<Wait>>)> = Mutex::new((0, None));

/// One of those, over as it is dropped; and one over pipes, whose close writes to
/// them or ends them, for the tasks that wait there.
pub(crate) struct Closing {
    file: bool,
    _given: Vec<super::pipes::Given>,
}

impl Closing {
    /// The close of `streams`, when one of them may write to a file or is over a pipe.
    pub(crate) fn begins(streams: &[usize]) -> Option<Closing> {
        let file = streams.iter().any(|&stream| unsafe { (*(stream as *const StreamObject)).file });
        let given = streams.iter().map(|&stream| given(stream as *mut StreamObject));
        let given: Vec<_> = given.filter(|given| !given.is_empty()).collect();
        (file || !given.is_empty()).then(|| {
            CLOSES.lock().unwrap_or_else(|e| e.into_inner()).0 += usize::from(file);
            Closing { file, _given: given }
        })
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        if !self.file {
            return;
        }
        let mut closes = CLOSES.lock().unwrap_or_else(|e| e.into_inner());
        closes.0 -= 1;
        let waits = if closes.0 == 0 { closes.1.take() } else { None };
        drop(closes);
        if let Some(wait) = waits {
            Wait::fire(wait, 0);
        }
    }
}

/// Waits until none of those closes is left, also in a cancelled task.
pub(crate) fn wait_for_closes() {
    let wait = Wait::new();
    {
        let mut closes = CLOSES.lock().unwrap_or_else(|e| e.into_inner());
        if closes.0 == 0 {
            return;
        }
        closes.1 = Some(wait.clone());
    }
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    // A virtual clock does not move while its tasks wait on the host.
    let virtual_clock = super::clock::host_begins();
    let _held = super::tasks::holds_clock(|| true);
    wait.block_fully();
    super::clock::host_ended(virtual_clock);
    super::tasks::host_work_ended();
}

/// `close_later` of what a poll let go, out of the line of the polls, most
/// of which let nothing go.
#[inline(never)]
fn closing(let_go: Vec<usize>) {
    if super::replay::on() {
        for stream in let_go {
            unsafe { free(stream as *mut StreamObject) };
        }
        return;
    }
    // Until each has its own: one that no thread was to be had for has none for
    // a moment.
    let _all = Closing::begins(&let_go);
    // Whether a file may wait is asked of the system, so by the job and not here,
    // on the thread of a poll or of a collection that others wait for.
    let mut short = let_go;
    let over = |stream: usize| unsafe { (*(stream as *const StreamObject)).mode == Mode::Long };
    let waiting: Vec<usize> = short.extract_if(.., |&mut stream| over(stream) && closing_may_wait(stream)).collect();
    if !short.is_empty() {
        let closing = Closing::begins(&short);
        let close = move || {
            let _closing = closing;
            close_here(short, false);
        };
        submit(Box::new(close), false);
    }
    for stream in waiting {
        alone(stream);
    }
}

/// The streams `release` lets go of, as a collection does, which never
/// waits, or the end of the program, on a thread with no task: to close once it
/// is over. Never inlined, so that the thread-local check's entry for its use of
/// `HELD` names it alone.
#[inline(never)]
pub(crate) fn letting_go(release: impl FnOnce()) -> Vec<usize> {
    holding(release).1
}

/// Closes a stream `letting_go` gave, where closing may wait.
pub(crate) fn close_let_go(stream: usize) {
    unsafe { free(stream as *mut StreamObject) };
}

/// Closes the streams on this thread, one after the other, and then those
/// their closes let go of, as the stream a reader of gzip reads: each that may
/// wait on a thread of its own, but the one that has this thread alone, so that
/// the close of a reader, which never waits itself, never waits on what it read
/// either, nor a file on a full FIFO. It runs as a job of the pool or on a
/// thread of its own, or by a drain on the thread that ends the library, none
/// of which has a task: never inlined, so that the thread-local check's entry
/// for its use of `HELD` across the closes names it alone.
#[inline(never)]
fn close_here(mut let_go: Vec<usize>, mut is_alone: bool) {
    while !let_go.is_empty() {
        if !std::mem::take(&mut is_alone) {
            for stream in let_go.extract_if(.., |&mut stream| closing_may_wait(stream)) {
                alone(stream);
            }
        }
        let ((), inner) = holding(|| {
            for stream in let_go.drain(..) {
                unsafe { free(stream as *mut StreamObject) };
            }
        });
        let_go = inner;
    }
}

/// Whether closing the stream may wait for as long as what it writes to
/// takes (`Host::closing_may_wait`). A file with nothing gathered writes
/// nothing as it closes, and the system is not asked what it is.
pub(crate) fn closing_may_wait(stream: usize) -> bool {
    let stream = unsafe { &*(stream as *const StreamObject) };
    if !matches!(stream.mode, Mode::Long | Mode::Host) {
        return false;
    }
    let state = stream.state.lock().unwrap_or_else(|e| e.into_inner());
    (!state.buffered || !state.pending.is_empty()) && state.host.as_ref().is_some_and(|host| host.closing_may_wait())
}

/// Closes a stream that may wait as it closes on a thread that runs that
/// close alone, counted for the drain while it runs: it takes no thread of
/// the pool from a close it may wait on, and ends with it. When the system
/// gives no thread, it goes to the pool as long work (`submit`), behind the
/// others, which asks for a thread past the bound of short work when none
/// is idle: as short work, behind 64 threads busy, perhaps on what it
/// would close, it would have none and wait for good. Its count goes as it
/// is queued, under one lock, so that a drain never sees it neither
/// counted nor queued.
fn alone(stream: usize) {
    /// The count of a close running alone, given back as it ends, by a
    /// panic too, which would otherwise keep a drain waiting for good.
    struct Alone;
    impl Drop for Alone {
        fn drop(&mut self) {
            locked_pool().alone -= 1;
        }
    }
    locked_pool().alone += 1;
    let closing = Closing::begins(&[stream]);
    let closed = move || {
        let (_closing, _counted) = (closing, Alone);
        close_here(vec![stream], true);
    };
    if super::tasks::try_spawn_thread(Some(256 * 1024), closed).is_err() {
        let mut pool = locked_pool();
        pool.alone -= 1;
        let closing = Closing::begins(&[stream]);
        let close = move || {
            let _closing = closing;
            close_here(vec![stream], true);
        };
        // Behind the short work queued, which it may wait for, as the close of
        // the other end of its pipe that the same poll let go.
        pool.jobs.push_back((Box::new(close), true));
        pool.long += 1;
        queued(thread_for(pool, true));
    }
}

/// Runs a poll, during which the task must not wait: the streams let go
/// meanwhile are given back, to close once it returned.
fn holding<T>(poll: impl FnOnce() -> T) -> (T, Vec<usize>) {
    /// The list of a poll this one runs inside, back once it ends.
    struct Outer(*mut Vec<usize>);
    impl Drop for Outer {
        fn drop(&mut self) {
            HELD.set(self.0);
        }
    }
    let mut let_go = Vec::new();
    let outer = Outer(HELD.replace(&mut let_go));
    let value = poll();
    drop(outer);
    (value, let_go)
}

pub(crate) fn retain(stream: *mut StreamObject) -> *mut StreamObject {
    unsafe { (*stream).rc.fetch_add(1, Ordering::Relaxed) };
    stream
}

// ---------------------------------------------------------------------------
// std.io
// ---------------------------------------------------------------------------

/// The status of an `IoError`: 1 plus its variant, `Closed`, `InvalidData`
/// or `Host`.
fn io_status(error: &std::io::Error) -> i64 {
    if let Some(limit) = crate::limit_passed(error) {
        crate::note_error_number(limit as i64);
        return 4;
    }
    match error.kind() {
        ErrorKind::NotConnected | ErrorKind::BrokenPipe | ErrorKind::WriteZero | ErrorKind::Unsupported => 1,
        ErrorKind::InvalidData => 2,
        _ => 3,
    }
}

fn status<T>(result: std::io::Result<T>, store: impl FnOnce(T)) -> i64 {
    crate::status(result, |error| io_status(&error), store)
}

pub(crate) fn utf8(bytes: Vec<u8>) -> std::io::Result<String> {
    if simdutf8::basic::from_utf8(&bytes).is_ok() {
        Ok(unsafe { String::from_utf8_unchecked(bytes) })
    } else {
        Err(ErrorKind::InvalidData.into())
    }
}

/// A string of the program's, which an operation may make on a thread of
/// the pool for the task that waits on it.
pub(crate) struct Made(pub(crate) *mut Str);

unsafe impl Send for Made {}

/// The region of a task that waits on an operation, which a thread of the
/// pool may make its text in: the task touches it meanwhile no more than
/// it does its frame.
#[derive(Clone, Copy)]
pub(crate) struct WaitingRegion(pub(crate) *mut crate::regions::Region);

unsafe impl Send for WaitingRegion {}

impl WaitingRegion {
    /// `bytes` as a string of the program's in the region, or on the heap
    /// when it is null, if they are UTF-8.
    pub(crate) fn made_text(self, bytes: &[u8]) -> Option<Made> {
        simdutf8::basic::from_utf8(bytes).is_ok().then(|| self.made(bytes))
    }

    /// `bytes`, UTF-8 already, as a string of the program's in the region.
    pub(crate) fn made(self, bytes: &[u8]) -> Made {
        Made(crate::strings::str_in(self.0, bytes))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_write(stream: *mut StreamObject, text: *const Str) -> i64 {
    status(write_ready(stream, unsafe { str_bytes(&text) }), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_write_line(stream: *mut StreamObject, text: *const Str) -> i64 {
    let bytes = unsafe { str_bytes(&text) };
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && state.has_room(bytes.len() + 1)
    {
        state.gathers(bytes.len() + 1);
        state.pending.reserve(bytes.len() + 1);
        state.pending.extend_from_slice(bytes);
        state.pending.push(b'\n');
        return 0;
    }
    if gathered(stream, bytes, true) {
        return 0;
    }
    let mut data = Vec::with_capacity(bytes.len() + 1);
    data.extend_from_slice(bytes);
    data.push(b'\n');
    status(run(stream, move |s| s.write(&data)), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_write_bytes(stream: *mut StreamObject, data: *mut ArrayHeader) -> i64 {
    status(write_ready(stream, unsafe { array_items::<u8>(data) }), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_flush(stream: *mut StreamObject) -> i64 {
    status(run(stream, |s| s.flush()), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_close(stream: *mut StreamObject) -> i64 {
    status(run(stream, |s| s.close()), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read_line(
    stream: *mut StreamObject,
    most: i64,
    out: *mut *mut Str,
    region: *mut crate::regions::Region,
) -> i64 {
    if super::tasks::refused_if_told() {
        return refused_read(stream);
    }
    let (region, most) = (WaitingRegion(region), most.max(0) as usize);
    // Fast path: scan the read-ahead buffer once under `try_lock` instead of
    // scanning once in `has_line` and a second time in `read_line`.
    if ends_in_place()
        && let Ok(mut state) = unsafe { (*stream).state.try_lock() }
    {
        let ahead = &state.ahead[state.position..state.filled];
        if let Some(end) = find_newline(ahead) {
            let line = &ahead[..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if end > most && line.len() > most {
                return status::<Option<Made>>(Err(crate::too_large(most)), |_| {});
            }
            let made = if state.utf8 { Some(region.made(line)) } else { region.made_text(line) };
            let kept = state.kept;
            state.reader = SOMEONE;
            state.took(end + 1);
            state.reader = 0;
            state.goes_on(kept, super::tasks::current_id);
            let result = made.ok_or_else(|| ErrorKind::InvalidData.into()).map(Some);
            return status(result, |line| unsafe { *out = line.map_or(std::ptr::null_mut(), |l| l.0) });
        }
    }
    let me = super::tasks::current_id();
    let line = run(stream, move |s| {
        let trusted = s.utf8;
        let make = move |bytes: &[u8]| if trusted { Some(region.made(bytes)) } else { region.made_text(bytes) };
        let line = s.read_by(me, |s| s.read_line(most, make));
        line?.map(|line| line.ok_or_else(|| ErrorKind::InvalidData.into())).transpose()
    });
    cut_read(stream, &line);
    status(line, |line| unsafe { *out = line.map_or(std::ptr::null_mut(), |l| l.0) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read(
    stream: *mut StreamObject,
    max: i64,
    out: *mut *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> i64 {
    if super::tasks::refused_if_told() {
        return refused_read(stream);
    }
    let (max, me) = (max.max(0) as usize, super::tasks::current_id());
    let read = run_ready(stream, StreamState::has_bytes, move |s| s.read_by(me, |s| s.read(max)));
    cut_read(stream, &read);
    status(read, |bytes| unsafe {
        *out = bytes.map_or(std::ptr::null_mut(), |b| crate::arrays::byte_array_in(region, &b))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read_text(
    stream: *mut StreamObject,
    out: *mut *mut Str,
    region: *mut crate::regions::Region,
) -> i64 {
    if super::tasks::refused_if_told() {
        return REFUSED;
    }
    let region = WaitingRegion(region);
    let read = run(stream, move |s| {
        while s.fill()? {}
        let bytes = &s.ahead[s.position..s.filled];
        let made = if s.utf8 {
            Ok(region.made(bytes))
        } else {
            region.made_text(bytes).ok_or_else(|| ErrorKind::InvalidData.into())
        };
        s.emptied();
        made
    });
    status(read, |text| unsafe { *out = text.0 })
}

/// A read of a line or of some bytes that is not made: an item of the task's that it
/// would go on with goes back to its stream (`StreamState::keep`).
#[cold]
fn refused_read(stream: *mut StreamObject) -> i64 {
    unless_read(stream, StreamState::goes_back);
    REFUSED
}

/// The same after one whose wait was cut, here or in the stream that this one reads; but
/// not by a live build's reload, after which the statement of that read starts again and
/// goes on with the item.
#[inline]
fn cut_read<T>(stream: *mut StreamObject, read: &std::io::Result<T>) {
    if read.as_ref().is_err_and(|error| error.kind() == ErrorKind::Interrupted) && !super::tasks::will_start_again() {
        unless_read(stream, StreamState::goes_back);
    }
}

/// `change` by the running task, but not while another's read holds the stream as it waits,
/// which may be for long, as for a line typed. In `Mode::Ready` none does.
fn unless_read(stream: *mut StreamObject, change: impl FnOnce(&mut StreamState, u64)) {
    let state = match unsafe { (*stream).mode } {
        Mode::Ready => Some(unsafe { (*stream).state.lock() }.unwrap_or_else(|e| e.into_inner())),
        _ => unsafe { (*stream).state.try_lock() }.ok(),
    };
    if let Some(mut state) = state {
        change(&mut state, super::tasks::current_id());
    }
}

/// What the standard library calls after a read of an item that goes on, as a record of
/// several lines: where a cancel or a deadline cuts the ones that follow, all of it is
/// there for who reads the stream next.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_keep(stream: *mut StreamObject) {
    unless_read(stream, StreamState::keep);
}

/// That item is whole, or what is wrong with it is told: its bytes go.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_given(stream: *mut StreamObject) {
    unless_read(stream, StreamState::given);
}

/// `Reader.readBytes()`: the rest, as bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read_bytes(
    stream: *mut StreamObject,
    out: *mut *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> i64 {
    if super::tasks::refused_if_told() {
        return REFUSED;
    }
    let read = run(stream, |s| s.read_rest());
    status(read, |bytes| unsafe { *out = crate::arrays::byte_array_in(region, &bytes) })
}

/// `io.reader(text)`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_reader(
    text: *const Str,
    region: *mut crate::regions::Region,
) -> *mut StreamObject {
    let bytes = unsafe { str_bytes(&text).to_vec() };
    let filled = bytes.len();
    let state = StreamState {
        host: None,
        ahead: bytes,
        position: 0,
        filled,
        last: 0,
        taker: 0,
        reader: 0,
        kept: 0,
        keeper: 0,
        chunk: FIRST_READ,
        pending: Vec::new(),
        owed: None,
        buffered: false,
        failed: None,
        sized: false,
        memory: true,
        utf8: true,
    };
    unsafe {
        crate::objects::make(
            region,
            StreamObject {
                rc: AtomicUsize::new(1),
                mode: Mode::Inline,
                file: false,
                child_input: false,
                over: Box::default(),
                pipes: Default::default(),
                place: AtomicUsize::new(NOT_LISTED),
                descriptor: AtomicI32::new(-1),
                owed: AtomicUsize::new(0),
                state: Mutex::new(state),
            },
        )
    }
}

/// `io.discard()`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_discard(region: *mut crate::regions::Region) -> *mut StreamObject {
    unsafe { stream_in(region, Box::new(Discard), Mode::Inline, false) }
}

/// A stream that is closed from the start. Not by `run`, whose code waits for
/// the host in other modes: who asks for one waits for nothing.
pub(crate) fn closed_stream() -> *mut StreamObject {
    let made = stream(Box::new(Discard), Mode::Inline, false);
    Shared(made).state().host = None;
    made
}

/// `Buffer`: bytes in memory that writers append to.
#[repr(C)]
pub struct BufferObject {
    rc: AtomicUsize,
    data: Mutex<Vec<u8>>,
}

impl BufferObject {
    fn data(&self) -> MutexGuard<'_, Vec<u8>> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `io.Buffer()`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_new(region: *mut crate::regions::Region) -> *mut BufferObject {
    unsafe { crate::objects::make(region, BufferObject { rc: AtomicUsize::new(1), data: Mutex::new(Vec::new()) }) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_writer(buffer: *mut BufferObject) -> *mut StreamObject {
    unsafe { (*buffer).rc.fetch_add(1, Ordering::Relaxed) };
    stream(Box::new(BufferSink(buffer)), Mode::Inline, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_reader(
    buffer: *mut BufferObject,
    region: *mut crate::regions::Region,
) -> *mut StreamObject {
    let bytes = unsafe { (*buffer).data().clone() };
    unsafe { stream_in(region, Box::new(std::io::Cursor::new(bytes)), Mode::Inline, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_text(
    buffer: *mut BufferObject,
    out: *mut *mut Str,
    region: *mut crate::regions::Region,
) -> i64 {
    let bytes = unsafe { (*buffer).data().clone() };
    status(utf8(bytes), |text| unsafe { *out = crate::strings::str_in(region, text.as_bytes()) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_bytes(
    buffer: *mut BufferObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, &unsafe { (*buffer).data() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_length(buffer: *mut BufferObject) -> i64 {
    unsafe { (*buffer).data().len() as i64 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_clear(buffer: *mut BufferObject) {
    unsafe { (*buffer).data().clear() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_buffer_release(buffer: *mut BufferObject) {
    if buffer.is_null() {
        return;
    }
    unsafe {
        match crate::objects::dropped(&(*buffer).rc) {
            Some(true) => {
                LIVE_OBJECTS.gone_at(buffer as usize, std::mem::size_of::<BufferObject>());
                drop(Box::from_raw(buffer));
            }
            Some(false) => std::ptr::drop_in_place(buffer),
            None => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Console
// ---------------------------------------------------------------------------

/// The streams the console uses now: output, error and input, which of them
/// the program replaced, and whether the program is ending (`finish`).
struct Console([*mut StreamObject; 3], [bool; 3], bool);

unsafe impl Send for Console {}

impl Console {
    /// Whether the stream at `index` is one of the program's. One that it put
    /// back, as it was given by `console.stdout()`, is the console's own.
    fn has_the_programs(&self, index: usize) -> bool {
        self.1[index] && unsafe { (*self.0[index]).mode } != Mode::Console
    }
}

static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);

fn console() -> MutexGuard<'static, Option<Console>> {
    let mut console = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    console.get_or_insert_with(|| {
        Console(
            [
                stream(Box::new(Stdout), Mode::Console, false),
                stream(Box::new(Stderr), Mode::Console, false),
                stream(Box::<Stdin>::default(), Mode::Ready, false),
            ],
            [false; 3],
            false,
        )
    });
    console
}

/// What the orders of a test know the console by, and what its stream at
/// `index` is over, when the program put it there: what goes to the process's
/// own output, no task reads.
pub(crate) fn console_things(index: usize) -> (usize, Option<Vec<usize>>) {
    (
        &raw const CONSOLE as usize,
        replaced_console(index).map(|stream| {
            let things = things(stream);
            unsafe { tondo_rt_stream_release(stream) };
            things
        }),
    )
}

/// One more reference to the console stream at `index`.
fn console_stream(index: usize) -> *mut StreamObject {
    retain(console().as_ref().unwrap().0[index])
}

/// Writes to the console output or error: failures wait for `flush`.
fn console_write(index: usize, text: *const Str, newline: bool) {
    let stream = console_stream(index);
    let text = unsafe { str_bytes(&text) };
    if !gathered(stream, text, newline) {
        let mut data = text.to_vec();
        if newline {
            data.push(b'\n');
        }
        run(stream, move |s| {
            let written = s.write(&data);
            s.fails(written);
        });
    }
    unsafe { tondo_rt_stream_release(stream) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_console_print(text: *const Str) {
    console_write(0, text, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_console_println(text: *const Str) {
    console_write(0, text, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_console_eprint(text: *const Str) {
    console_write(1, text, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_console_eprintln(text: *const Str) {
    console_write(1, text, true)
}

/// `console.flush()`: delivers the output and returns the first failure
/// since the last `flush` as an `IoError` status.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_flush() -> i64 {
    let stream = console_stream(0);
    let result = run(stream, |s| s.delivered().and_then(|()| super::stdout_failure()));
    unsafe { tondo_rt_stream_release(stream) };
    status(result, |_| ())
}

/// `console.flush()` of the runtime's own, whose failure waits for the
/// program's.
pub(crate) fn deliver_output() {
    let stream = console_stream(0);
    run(stream, |s| {
        let flushed = s.flush();
        s.fails(flushed);
    });
    unsafe { tondo_rt_stream_release(stream) };
}

/// `console.readLine()`: invalid UTF-8 becomes U+FFFD and a failure ends
/// the input.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_read_line(region: *mut crate::regions::Region) -> *mut Str {
    if super::tasks::refused_if_told() {
        return std::ptr::null_mut();
    }
    let stream = console_stream(2);
    let region = WaitingRegion(region);
    // The program's own input, as a file read whole is: no bound.
    let line = run_ready(stream, StreamState::has_line, move |s| {
        s.read_line(usize::MAX, move |line| region.made(String::from_utf8_lossy(line).as_bytes())).ok().flatten()
    });
    unsafe { tondo_rt_stream_release(stream) };
    // The line typed ended the prompt's: the live region comes back.
    super::console::region_read();
    line.map_or(std::ptr::null_mut(), |l| l.0)
}

/// `console.stdout()`, `stderr()` and `stdin()` (0, 1 and 2).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_stream(index: i64) -> *mut StreamObject {
    console_stream(index as usize)
}

/// `setOutput`, `setError` and `setInput` (0, 1 and 2): keeps a reference
/// to the stream; what the previous one holds reaches it first.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_set(index: i64, stream: *mut StreamObject) {
    let previous = {
        let mut console = console();
        let console = console.as_mut().unwrap();
        console.1[index as usize] = true;
        std::mem::replace(&mut console.0[index as usize], retain(stream))
    };
    run(previous, |s| {
        let _ = s.flush();
    });
    unsafe { tondo_rt_stream_release(previous) };
}

/// Whether the console stream at `index`, 0 the output and 2 the input, is
/// still the process's own and a terminal.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_terminal(index: i64) -> u8 {
    let index = index.clamp(0, 2) as usize;
    let replaced = console().as_ref().unwrap().1[index];
    // The streams go output, error and input; their descriptors 1, 2 and 0.
    (!replaced && unsafe { libc::isatty([1, 2, 0][index]) } == 1) as u8
}

/// The console stream at `index` when the program replaced it, with one
/// more reference: a child process that inherits it writes there.
pub(crate) fn replaced_console(index: usize) -> Option<*mut StreamObject> {
    let console = console();
    let console = console.as_ref().unwrap();
    console.1[index].then(|| retain(console.0[index]))
}

/// Whether the console's output is now a stream of the program's, and not the
/// console's own, which it may have put back.
pub(crate) fn output_replaced() -> bool {
    let console = console();
    unsafe { (*console.as_ref().unwrap().0[0]).mode != Mode::Console }
}

/// Whether any of the console's streams is one of the program's.
pub(crate) fn any_replaced() -> bool {
    let console = console();
    let console = console.as_ref().unwrap();
    (0..3).any(|index| console.has_the_programs(index))
}

/// Before another program takes the process: delivers what the console's
/// output and error hold, and gives the output's failure that nobody observed.
/// They stay, as this one goes on if the other cannot start.
pub(crate) fn flushed() -> Option<std::io::ErrorKind> {
    let flushed = |index| {
        let stream = console_stream(index);
        let failed = run(stream, StreamState::delivered).err().map(|e| e.kind());
        unsafe { tondo_rt_stream_release(stream) };
        failed
    };
    flushed(1);
    flushed(0)
}

/// When the program ends: delivers what the console's output holds, and lets
/// go of the streams that the program put, closing its output and its errors,
/// as a compressor writes the end of its data then. A failure of the output
/// nobody observed is the exit status. What other tasks print meanwhile goes
/// where the program said, and once that stream is let go of, nowhere: never to
/// the process's own output. The console's own streams stay (`end`). An end
/// that comes while another delivers has nothing to do.
pub(crate) fn finish() -> Option<std::io::ErrorKind> {
    let output = {
        let mut console = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
        let console = console.as_mut().filter(|console| !console.2)?;
        console.2 = true;
        retain(console.0[0])
    };
    // With the lock let go: it may wait for who reads that output.
    let failed = run(output, StreamState::delivered).err().map(|e| e.kind());
    unsafe { tondo_rt_stream_release(output) };
    // One at a time, each in its place until then: the close may wait too.
    for index in 0..3 {
        let theirs = {
            let mut console = console();
            let console = console.as_mut().unwrap();
            if !console.has_the_programs(index) {
                continue;
            }
            std::mem::replace(&mut console.0[index], stream(Box::new(Discard), Mode::Inline, false))
        };
        // Closed here: a task that prints may have it too, and the process
        // ends before that task lets go of it. Not the input, which a read may
        // hold for good, nor a connection, which delivers what it holds on its
        // own (`free`).
        if index != 2 && unsafe { (*theirs).mode } != Mode::Ready {
            run(theirs, |s| drop(s.close()));
        }
        unsafe { tondo_rt_stream_release(theirs) };
    }
    failed
}

/// Lets go of the console's streams, when a program that counts what it
/// leaves has ended.
pub(crate) fn end() {
    let console = CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    for stream in console.into_iter().flat_map(|console| console.0) {
        unsafe { tondo_rt_stream_release(stream) };
    }
}

#[cfg(test)]
mod tests {
    use super::find_newline;

    /// The search of a line's end, eight bytes at a time and then by
    /// memchr, finds what a search byte by byte finds: at every place of
    /// every length up to 40, among bytes that differ from `\n` by one bit
    /// or by the borrow a word's test can carry, and with none.
    #[test]
    fn a_lines_end_is_found_where_it_is() {
        for fill in [b'a', 0x0b, 0x09, 0x8a, 0x0e, 0x00, 0xff] {
            for length in 0..40 {
                let mut bytes = vec![fill; length];
                assert_eq!(find_newline(&bytes), None, "{fill:#x} {length}");
                for at in 0..length {
                    bytes[at] = b'\n';
                    for later in at + 1..length {
                        bytes[later] = b'\n';
                        assert_eq!(find_newline(&bytes), Some(at), "{fill:#x} {length} {at} {later}");
                        bytes[later] = fill;
                    }
                    assert_eq!(find_newline(&bytes), Some(at), "{fill:#x} {length} {at}");
                    bytes[at] = fill;
                }
            }
        }
    }

    /// Pieces that keep one waker, as hyper's body does.
    #[derive(Default)]
    struct Line(std::sync::Arc<std::sync::Mutex<(Option<u8>, Option<std::task::Waker>)>>);

    impl super::Pieces for Line {
        type Piece = u8;

        fn poll_piece(&mut self, context: &mut std::task::Context<'_>) -> std::task::Poll<u8> {
            let mut line = self.0.lock().unwrap();
            match line.0.take() {
                Some(piece) => std::task::Poll::Ready(piece),
                None => {
                    line.1 = Some(context.waker().clone());
                    std::task::Poll::Pending
                }
            }
        }

        fn size(_: &u8) -> Option<usize> {
            Some(1)
        }

        fn rest(&self) -> Option<usize> {
            None
        }
    }

    #[derive(Default)]
    struct Woken(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for Woken {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Two tasks wait on one stream's pieces: a piece wakes both, when it
    /// comes after their waits and when a read that gave up polled the
    /// pieces between; the wait that polls first keeps the piece for the
    /// next read, and a wait that ends keeps no task's waker.
    #[test]
    fn a_piece_wakes_every_wait() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::task::{Context, Waker};
        let line = Line::default();
        let sent = line.0.clone();
        let send = |piece| {
            let waker = {
                let mut line = sent.lock().unwrap();
                line.0 = Some(piece);
                line.1.take().unwrap()
            };
            waker.wake();
        };
        let mut arriving = super::Arriving::Alone(line);
        let (one, two, three) = (Arc::new(Woken::default()), Arc::new(Woken::default()), Arc::new(Woken::default()));
        let wakers = [Waker::from(one.clone()), Waker::from(two.clone()), Waker::from(three.clone())];
        let woken = || (one.0.load(Ordering::SeqCst), two.0.load(Ordering::SeqCst));
        let wait = |arriving: &mut super::Arriving<Line>, task: usize| {
            let mut ready = arriving.ready();
            let polled = Pin::new(&mut ready).poll(&mut Context::from_waker(&wakers[task]));
            (ready, polled.is_ready())
        };
        assert!(arriving.next().is_none());
        let (mut first, ended) = wait(&mut arriving, 0);
        assert!(!ended);
        let (mut second, ended) = wait(&mut arriving, 1);
        assert!(!ended);
        send(7);
        assert_eq!(woken(), (1, 1));
        assert!(Pin::new(&mut first).poll(&mut Context::from_waker(&wakers[0])).is_ready());
        assert!(Pin::new(&mut second).poll(&mut Context::from_waker(&wakers[1])).is_ready());
        assert_eq!(arriving.next(), Some(7));
        let (_first, ended) = wait(&mut arriving, 0);
        assert!(!ended);
        let (_second, ended) = wait(&mut arriving, 1);
        assert!(!ended);
        assert!(arriving.next().is_none());
        send(8);
        assert_eq!(woken(), (2, 2));
        let (_third, ended) = wait(&mut arriving, 2);
        assert!(ended);
        assert_eq!(Arc::strong_count(&three), 2);
        assert_eq!(arriving.next(), Some(8));
        assert!(arriving.next().is_none());
    }

    /// An operation whose wait ended before it was done fails, and leaves
    /// what came meanwhile: a read, the bytes of the host and those another
    /// task read ahead; a write writes nothing; a close lets the host go.
    #[test]
    fn a_cut_operation_takes_and_gives_nothing() {
        use std::io::ErrorKind;
        let ends = crate::pipes::tondo_rt_pipe(1);
        let (writer, reader) = (crate::pipes::tondo_rt_pipe_writer(ends), crate::pipes::tondo_rt_pipe_reader(ends));
        let (output, input) = (super::Shared(writer), super::Shared(reader));
        let line = |s: &mut super::StreamState| s.read_line(100, |line| line.to_vec());
        let cut = [ErrorKind::Interrupted, ErrorKind::TimedOut];
        output.state().write(b"one\ntwo\n").unwrap();
        for next in [b"one", b"two"] {
            for kind in cut {
                assert_eq!(input.state().cut(kind, line).unwrap_err().kind(), kind);
                assert_eq!(input.state().cut(kind, |s| s.read_rest()).unwrap_err().kind(), kind);
            }
            assert_eq!(line(&mut input.state()).unwrap().unwrap(), next);
        }
        for kind in cut {
            assert_eq!(output.state().cut(kind, |s| s.write(b"never\n")).unwrap_err().kind(), kind);
        }
        output.state().write(b"three\n").unwrap();
        assert_eq!(line(&mut input.state()).unwrap().unwrap(), b"three");
        assert_eq!(output.state().cut(cut[0], |s| s.close()).unwrap_err().kind(), cut[0]);
        assert_eq!(line(&mut input.state()).unwrap(), None);
        for stream in [writer, reader] {
            unsafe { super::tondo_rt_stream_release(stream) };
        }
        unsafe { crate::native::tondo_rt_native_release(ends) };
    }

    /// What a task's last read took stays while another waits for more, as its task may be
    /// about to keep it: a cut of that task leaves it for who reads next. It goes once
    /// another takes bytes, and a read never moves the stream before what is there.
    #[test]
    fn a_line_stays_for_who_is_about_to_keep_it() {
        use super::{SOMEONE, StreamState};
        use std::io::ErrorKind::WouldBlock;
        let ends = crate::pipes::tondo_rt_pipe(1);
        let (writer, reader) = (crate::pipes::tondo_rt_pipe_writer(ends), crate::pipes::tondo_rt_pipe_reader(ends));
        let (output, input) = (super::Shared(writer), super::Shared(reader));
        let send = |bytes: &[u8]| {
            output.state().write(bytes).unwrap();
            output.state().flush().unwrap();
        };
        let line = |s: &mut StreamState| s.read_line(10_000, |line| line.to_vec());
        let read = |task| input.state().read_by(task, line).unwrap().unwrap();
        let bytes = |s: &mut StreamState| s.read(4);
        let long = [b'x'; 5000];
        for taker in [1, SOMEONE] {
            for whole in [true, false] {
                // The other's wait finds nothing, or a part that moves what is ahead.
                for part in [&b""[..], &long] {
                    send(b"one\n");
                    if whole {
                        assert_eq!(read(taker), b"one");
                    } else {
                        assert_eq!(input.state().read_by(taker, bytes).unwrap().unwrap(), b"one\n");
                    }
                    if !part.is_empty() {
                        send(part);
                    }
                    assert_eq!(input.state().read_by(2, line).unwrap_err().kind(), WouldBlock);
                    input.state().keep(1);
                    input.state().goes_back(1);
                    assert_eq!(read(2), b"one");
                    send(b"\n");
                    assert_eq!(read(2), part);
                }
            }
        }
        // Another took bytes: what the first had is of no item any more.
        send(b"one\ntwo\n");
        assert_eq!((read(1), read(2)), (b"one".to_vec(), b"two".to_vec()));
        input.state().keep(1);
        input.state().goes_back(1);
        // Nor does a cut of who keeps nothing let go of what another is about to keep.
        send(b"three\n");
        assert_eq!(read(2), b"three");
        input.state().goes_back(1);
        assert_eq!(input.state().read_by(1, line).unwrap_err().kind(), WouldBlock);
        input.state().keep(2);
        input.state().goes_back(2);
        assert_eq!(read(1), b"three");
        for stream in [writer, reader] {
            unsafe { super::tondo_rt_stream_release(stream) };
        }
        unsafe { crate::native::tondo_rt_native_release(ends) };
    }

    /// A file of a disk of its own, for a test alone in its process, and the
    /// stream over it.
    fn on_a_disk(name: &str) -> (std::path::PathBuf, &'static super::StreamObject) {
        let path = std::env::temp_dir().join(format!("tondo-{name}-{}", std::process::id()));
        let stream = super::stream(
            Box::new(super::OpenFile::of(std::fs::File::create(&path).unwrap())),
            super::Mode::Host,
            true,
        );
        (path, unsafe { &*stream })
    }

    /// Whether the end of the program is over with the open files; the cap only
    /// bounds a hang.
    fn ends(end: std::thread::JoinHandle<()>) {
        let since = std::time::Instant::now();
        while !end.is_finished() {
            assert!(since.elapsed() < std::time::Duration::from_secs(20), "the end waits for the file");
            std::thread::yield_now();
        }
        end.join().unwrap();
    }

    /// A file held by a task that has nothing of it to write, as one that reads
    /// it, does not hold the end of the program.
    #[test]
    fn the_end_does_not_wait_for_who_reads_a_file() {
        let path = "io::tests::the_end_does_not_wait_for_who_reads_a_file";
        if !crate::alone_in_process(path, |status, _, err| assert!(status.success(), "{err}")) {
            return;
        }
        let (path, stream) = on_a_disk("reads");
        let mut state = stream.state.lock().unwrap();
        ends(std::thread::spawn(super::write_listed));
        // Nor once it wrote what it had, or wrote nothing.
        state.write(b"some").unwrap();
        state.flush().unwrap();
        state.write(b"").unwrap();
        ends(std::thread::spawn(super::write_listed));
        std::fs::remove_file(path).unwrap();
    }

    /// The end waits for the write that it found, and not for those that the task
    /// goes on with after it.
    #[test]
    fn the_end_waits_for_no_later_write() {
        let path = "io::tests::the_end_waits_for_no_later_write";
        if !crate::alone_in_process(path, |status, _, err| assert!(status.success(), "{err}")) {
            return;
        }
        let ((path, stream), (seen, other)) = (on_a_disk("writes"), on_a_disk("seen"));
        let mut state = stream.state.lock().unwrap();
        state.write(b"first").unwrap();
        other.state.lock().unwrap().write(b"whole").unwrap();
        let end = std::thread::spawn(super::write_listed);
        // It has looked at both files once it wrote the one that nobody holds.
        let since = std::time::Instant::now();
        while std::fs::read(&seen).unwrap() != b"whole" {
            assert!(since.elapsed() < std::time::Duration::from_secs(20), "the other file was not written");
            std::thread::yield_now();
        }
        assert!(!end.is_finished(), "it left a file that is not written yet");
        state.flush().unwrap();
        state.write(b", and more").unwrap();
        ends(end);
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        drop(state);
        for path in [path, seen] {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// Who reads a pipe one byte at a time is taking what it holds, long before a
    /// page of it is free, where the system tells of it: macOS does not. On both,
    /// what makes room for more is seen.
    #[test]
    fn a_reader_of_a_few_bytes_is_taking() {
        use std::io::Read;
        use std::os::fd::OwnedFd;
        let (mut read, write) = std::io::pipe().unwrap();
        let mut full = super::OpenFile::of(std::fs::File::from(OwnedFd::from(write)));
        // As much as a pipe holds, which has no room then.
        while super::Host::room(&full) > 0 {
            super::Host::write(&mut full, &[b'.'; 512]).unwrap();
        }
        let stream = super::stream(Box::new(full), super::Mode::Host, true);
        let mut state = unsafe { (*stream).state.lock().unwrap() };
        state.write(b"text").unwrap();
        let mut left = super::Left::of(stream as usize).unwrap();
        assert_eq!(state.written(&mut left), (false, false));
        read.read_exact(&mut [0]).unwrap();
        assert_eq!(state.written(&mut left), (false, cfg!(target_os = "linux")), "one byte was taken");
        assert_eq!(state.written(&mut left), (false, false), "nothing more was");
        read.read_exact(&mut [0; 4096]).unwrap();
        assert_eq!(state.written(&mut left), (true, true));
        assert!(super::Left::of(stream as usize).is_none(), "all of it is written");
        drop(state);
        unsafe { super::tondo_rt_stream_release(stream) };
    }

    /// Pieces whose first poll wakes their waker as it gives nothing, as a
    /// piece that comes as the poll looks does.
    #[derive(Default)]
    struct Racing(bool);

    impl super::Pieces for Racing {
        type Piece = u8;

        fn poll_piece(&mut self, context: &mut std::task::Context<'_>) -> std::task::Poll<u8> {
            if std::mem::replace(&mut self.0, true) {
                return std::task::Poll::Ready(1);
            }
            context.waker().wake_by_ref();
            std::task::Poll::Pending
        }

        fn size(_: &u8) -> Option<usize> {
            Some(1)
        }

        fn rest(&self) -> Option<usize> {
            None
        }
    }

    /// A wait gives its task's waker before it polls the pieces, so that a
    /// piece that comes as it polls them wakes it.
    #[test]
    fn a_piece_that_comes_as_a_wait_polls_wakes_it() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::task::{Context, Waker};
        let mut arriving = super::Arriving::Alone(Racing::default());
        let woken = Arc::new(Woken::default());
        let mut ready = arriving.ready();
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(&Waker::from(woken.clone()))).is_pending());
        assert_eq!(woken.0.load(Ordering::SeqCst), 1);
    }

    /// A wait that ends before a piece came, as a cancel ends it, keeps no
    /// waker of its task: those of the waits given up, each a new one,
    /// would pile up while no piece comes.
    #[test]
    fn a_wait_given_up_keeps_no_waker() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::task::{Context, Waker};
        let mut arriving = super::Arriving::Alone(Line::default());
        let tasks: Vec<Arc<Woken>> = (0..3).map(|_| Arc::default()).collect();
        for task in &tasks {
            let mut ready = arriving.ready();
            assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(&Waker::from(task.clone()))).is_pending());
        }
        assert!(tasks.iter().all(|task| Arc::strong_count(task) == 1));
    }

    /// A wait polled again with another waker, as a deadline's timeout
    /// polls it with the next wait of its task, gives the pieces' tasks that
    /// one in place of the one before.
    #[test]
    fn a_wait_polled_with_another_waker_keeps_the_last() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::task::{Context, Waker};
        let mut arriving = super::Arriving::Alone(Line::default());
        let (before, last): (Arc<Woken>, Arc<Woken>) = (Arc::default(), Arc::default());
        let mut ready = arriving.ready();
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(&Waker::from(before.clone()))).is_pending());
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(&Waker::from(last.clone()))).is_pending());
        assert_eq!(Arc::strong_count(&before), 1, "the wait kept the waker of its poll before");
        drop(ready);
        assert_eq!(Arc::strong_count(&last), 1);
    }

    /// A wait woken by its piece holds its task's waker no more, while it
    /// is still to be polled: the task's next wait can be the one it waited
    /// with (`tasks::Wait::new`).
    #[test]
    fn a_wait_woken_holds_no_waker() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::task::{Context, Waker};
        let line = Line::default();
        let pieces = line.0.clone();
        let mut arriving = super::Arriving::Alone(line);
        let task: Arc<Woken> = Arc::default();
        let mut ready = arriving.ready();
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(&Waker::from(task.clone()))).is_pending());
        let waker = pieces.lock().unwrap().1.take().expect("the pieces' waker");
        waker.wake();
        assert_eq!(task.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(Arc::strong_count(&task), 1, "the woken wait held its task's waker");
        drop(ready);
    }

    /// A piece of 4 bytes there at once, then 3 bytes to come.
    #[derive(Default)]
    struct Counted(bool);

    impl super::Pieces for Counted {
        type Piece = usize;

        fn poll_piece(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<usize> {
            if std::mem::replace(&mut self.0, true) { std::task::Poll::Pending } else { std::task::Poll::Ready(4) }
        }

        fn size(piece: &usize) -> Option<usize> {
            Some(*piece)
        }

        fn rest(&self) -> Option<usize> {
            Some(3)
        }
    }

    /// A piece that came as a task waited is still to be read, by the next
    /// read: what is left counts it, so that a read of a body of a known
    /// length does not take its end for there.
    #[test]
    fn a_piece_that_came_as_a_task_waited_is_left() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Waker};
        let mut arriving = super::Arriving::Alone(Counted::default());
        assert_eq!(arriving.left(), Some(3));
        let mut ready = arriving.ready();
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(Waker::noop())).is_ready());
        assert_eq!(arriving.left(), Some(7));
        assert_eq!(arriving.next(), Some(4));
        assert_eq!(arriving.left(), Some(3));
    }

    /// A body's last piece that failed, as one past its limit, there at
    /// once with nothing left to come.
    #[derive(Default)]
    struct Failed;

    impl super::Pieces for Failed {
        type Piece = Result<usize, ()>;

        fn poll_piece(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<usize, ()>> {
            std::task::Poll::Ready(Err(()))
        }

        fn size(piece: &Result<usize, ()>) -> Option<usize> {
            piece.ok()
        }

        fn rest(&self) -> Option<usize> {
            Some(0)
        }
    }

    /// A failure that came as a task waited leaves what is left unknown, so
    /// that a read that asks whether the body ended reads it, and fails,
    /// rather than end well on the bytes before it.
    #[test]
    fn a_failure_that_came_as_a_task_waited_leaves_the_end_unknown() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Waker};
        let mut arriving = super::Arriving::Alone(Failed);
        assert_eq!(arriving.left(), Some(0));
        let mut ready = arriving.ready();
        assert!(Pin::new(&mut ready).poll(&mut Context::from_waker(Waker::noop())).is_ready());
        assert_eq!(arriving.left(), None);
        assert_eq!(arriving.next(), Some(Err(())));
    }

    /// Runs the pool's test `name` alone in a process of its own, as the
    /// pool is the process's: true in that process, where the test goes
    /// on. Out of it, checks that the test passed there and, with `said`,
    /// that its standard error says that.
    fn in_own_process(name: &str, said: Option<&str>) -> bool {
        crate::passes_alone(&format!("io::tests::{name}"), said)
    }

    type Latch = std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>;

    fn latch() -> Latch {
        Default::default()
    }

    fn set(latch: &Latch) {
        *latch.0.lock().unwrap() = true;
        latch.1.notify_all();
    }

    /// Whether the latch is set within `bound`.
    fn set_within(latch: &Latch, bound: std::time::Duration) -> bool {
        let set = latch.0.lock().unwrap();
        *latch.1.wait_timeout_while(set, bound, |set| !*set).unwrap().0
    }

    const BOUND: std::time::Duration = std::time::Duration::from_secs(10);

    /// Gives the pool `count` jobs that wait for `until`, and waits until
    /// each has a thread: what counts the jobs that ended.
    fn busy(count: usize, until: &Latch) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let (began, ended) = (std::sync::Arc::new(AtomicUsize::new(0)), std::sync::Arc::new(AtomicUsize::new(0)));
        for _ in 0..count {
            super::submit(waits(until, &began, &ended), false);
        }
        let since = std::time::Instant::now();
        while began.load(SeqCst) < count {
            assert!(since.elapsed() < BOUND, "the pool's threads did not all take a job within 10 s");
            std::thread::yield_now();
        }
        ended
    }

    /// A job that counts itself begun, waits for `until` and counts itself
    /// ended.
    fn waits(
        until: &Latch,
        began: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        ended: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> super::Job {
        use std::sync::atomic::Ordering::SeqCst;
        let (until, began, ended) = (until.clone(), began.clone(), ended.clone());
        Box::new(move || {
            began.fetch_add(1, SeqCst);
            assert!(set_within(&until, 2 * BOUND), "a job's wait did not end within 20 s");
            ended.fetch_add(1, SeqCst);
        })
    }

    /// A drain on a thread of its own: what says it returned.
    fn draining() -> std::sync::mpsc::Receiver<()> {
        let (drained, returned) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            super::drain(false);
            let _ = drained.send(());
        });
        returned
    }

    /// The host of a stream for the tests: its close waits for `after`,
    /// when given, then sets `closed`; with `may_wait`, it says its close
    /// may wait (`Host::closing_may_wait`); it holds `inner`, as a reader
    /// of gzip holds the stream it reads, and lets go of it as it drops.
    struct Closes {
        after: Option<Latch>,
        closed: Latch,
        may_wait: bool,
        inner: Option<usize>,
    }

    impl super::Host for Closes {
        fn finish(&mut self) -> std::io::Result<()> {
            if let Some(after) = &self.after {
                assert!(set_within(after, 2 * BOUND), "a close's wait did not end within 20 s");
            }
            set(&self.closed);
            Ok(())
        }

        fn closing_may_wait(&self) -> bool {
            self.may_wait
        }
    }

    impl Drop for Closes {
        fn drop(&mut self) {
            if let Some(inner) = self.inner.take() {
                unsafe { super::tondo_rt_stream_release(inner as *mut super::StreamObject) };
            }
        }
    }

    fn closes(after: Option<&Latch>, closed: &Latch, may_wait: bool, inner: Option<usize>, mode: super::Mode) -> usize {
        let host = Closes { after: after.cloned(), closed: closed.clone(), may_wait, inner };
        super::stream(Box::new(host), mode, false) as usize
    }

    /// A library's end drains the pool. With no job and every thread of it
    /// idle, it asks for no thread. When every thread of short work waits
    /// for the last job queued, and the first queued waits for it too, the
    /// drain starts threads, after the system refused one, until all have
    /// ended: run one after the other, the first would wait for the last
    /// for ever. Then the last job has run, every one that waited has
    /// ended, and no job is queued or running.
    #[test]
    fn a_drain_starts_threads_for_jobs_that_wait_on_one_another() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_drain_starts_threads_for_jobs_that_wait_on_one_another", None) {
            return;
        }
        let (refused, refusals) = (&crate::tasks::THREADS_REFUSED, &crate::tasks::THREADS_REFUSALS);
        refused.store(true, SeqCst);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain of an idle pool did not return within 10 s");
        assert_eq!(refusals.load(SeqCst), 0, "the drain of an idle pool asked for a thread");
        refused.store(false, SeqCst);
        let last_ran = latch();
        let ended = busy(super::MOST_THREADS, &last_ran);
        let began = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        super::submit(waits(&last_ran, &began, &ended), false);
        let setting = last_ran.clone();
        super::submit(Box::new(move || set(&setting)), false);
        crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert_eq!(refusals.load(SeqCst), 1, "the drain was not refused once, as the test asked");
        assert!(set_within(&last_ran, std::time::Duration::ZERO), "the last job did not run");
        assert_eq!(ended.load(SeqCst), super::MOST_THREADS + 1, "not every job that waited ended");
        let pool = super::locked_pool();
        assert!(pool.jobs.is_empty(), "jobs were left queued");
        assert_eq!((pool.threads - pool.idle, pool.starting, pool.alone), (0, 0, 0), "jobs were left running");
    }

    /// Long work takes none of the threads of short work: with as many long
    /// jobs that wait as short work has threads, and one that waits for a
    /// short job, that job runs. Short work keeps its bound beside them: with
    /// all its threads busy the next job waits in the queue, and runs once a
    /// thread is free, be it one of a long job that ended.
    #[test]
    fn long_work_that_waits_takes_no_thread_of_short_work() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("long_work_that_waits_takes_no_thread_of_short_work", None) {
            return;
        }
        let (began, ended) = Default::default();
        let (short_ran, long_until, short_until) = (latch(), latch(), latch());
        for _ in 0..super::MOST_THREADS {
            super::submit(waits(&long_until, &began, &ended), true);
        }
        super::submit(waits(&short_ran, &began, &ended), true);
        let setting = short_ran.clone();
        super::submit(Box::new(move || set(&setting)), false);
        assert!(set_within(&short_ran, BOUND), "a short job waited for the long ones");
        // Both their threads are idle before short work fills its own.
        let since = std::time::Instant::now();
        while super::locked_pool().idle < 2 {
            assert!(since.elapsed() < BOUND, "the two jobs that ended left no thread idle within 10 s");
            std::thread::yield_now();
        }
        let short_ended = busy(super::MOST_THREADS, &short_until);
        let last_ran = latch();
        let setting = last_ran.clone();
        super::submit(Box::new(move || set(&setting)), false);
        {
            let pool = super::locked_pool();
            assert_eq!((pool.long, pool.threads), (super::MOST_THREADS, 2 * super::MOST_THREADS));
            assert_eq!(pool.jobs.len(), 1, "short work passed its bound");
        }
        set(&long_until);
        assert!(set_within(&last_ran, BOUND), "the thread of a long job that ended took no short one");
        set(&short_until);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert_eq!((ended.load(SeqCst), short_ended.load(SeqCst)), (super::MOST_THREADS + 1, super::MOST_THREADS));
        assert_eq!(super::locked_pool().long, 0, "long jobs were left counted");
    }

    /// Long work takes the thread that is started for it: with every thread
    /// of short work busy, and a short job queued that waits for the long one
    /// that comes after it, the long one runs. That thread took the short job
    /// first, as the oldest, and the long one had none.
    #[test]
    fn long_work_never_waits_behind_short_work() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("long_work_never_waits_behind_short_work", None) {
            return;
        }
        let (began, last_ended) = Default::default();
        let (until, long_ran) = (latch(), latch());
        let ended = busy(super::MOST_THREADS, &until);
        super::submit(waits(&long_ran, &began, &last_ended), false);
        assert_eq!(super::locked_pool().jobs.len(), 1, "short work passed its bound");
        let setting = long_ran.clone();
        super::submit(Box::new(move || set(&setting)), true);
        assert!(set_within(&long_ran, BOUND), "a long job waited behind a short one");
        set(&until);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert_eq!((ended.load(SeqCst), last_ended.load(SeqCst)), (super::MOST_THREADS, 1));
    }

    /// A drain that the system gives no thread, which runs the jobs one after
    /// the other, runs the short ones first: a long one that waits for a
    /// short one queued after it ends.
    #[test]
    fn a_drain_with_no_thread_runs_short_work_first() {
        use std::sync::atomic::Ordering::SeqCst;
        let said = "jobs queued in its pool: 2, and running: 0; those queued run on this thread";
        if !in_own_process("a_drain_with_no_thread_runs_short_work_first", Some(said)) {
            return;
        }
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        // A refusal that would come again, so that the drain asks once.
        crate::tasks::THREADS_REFUSED_WITH.store(libc::EPERM, SeqCst);
        let ((began, ended), short_ran) = (Default::default(), latch());
        assert!(super::queue_in(super::locked_pool(), waits(&short_ran, &began, &ended), true).is_err());
        let setting = short_ran.clone();
        assert!(super::queue_in(super::locked_pool(), Box::new(move || set(&setting)), false).is_err());
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert_eq!(ended.load(SeqCst), 1, "the long job did not end");
        assert_eq!(super::locked_pool().long, 0, "long jobs were left counted");
    }

    /// A drain starts a thread for the jobs queued only when none of the
    /// pool is idle or starting: started each millisecond until the first
    /// took a job, they were as many as the milliseconds the system took
    /// to start it. Here the thread started takes the pool's lock only once
    /// the drain has decided twice (`SERVE_HELD`, `DRAIN_TURNS`).
    #[test]
    fn a_drain_starts_no_thread_while_one_starts() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_drain_starts_no_thread_while_one_starts", None) {
            return;
        }
        super::SERVE_HELD.store(true, SeqCst);
        let ran = latch();
        let setting = ran.clone();
        super::queue_in(super::locked_pool(), Box::new(move || set(&setting)), false).unwrap();
        let turns = super::DRAIN_TURNS.load(SeqCst);
        let drained = draining();
        let since = std::time::Instant::now();
        while super::DRAIN_TURNS.load(SeqCst) < turns + 2 {
            assert!(since.elapsed() < BOUND, "the drain did not decide within 10 s");
            std::thread::yield_now();
        }
        super::SERVE_HELD.store(false, SeqCst);
        assert!(drained.recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert!(set_within(&ran, std::time::Duration::ZERO), "the job did not run");
        assert_eq!(super::locked_pool().threads, 1, "the drain started threads while one was starting");
    }

    /// A drain the system gives no thread for a second (`END_WAIT`), on the
    /// end's clock, which the test holds and moves, runs the jobs queued on
    /// its own thread, after saying so, rather than ask for ever; a job that
    /// the system gives no thread is left queued. Another refusal, which
    /// would come again, it does not ask again for.
    #[test]
    fn a_drain_the_system_gives_no_thread_runs_the_jobs_itself() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process(
            "a_drain_the_system_gives_no_thread_runs_the_jobs_itself",
            Some("jobs queued in its pool: 1, and running: 0; those queued run on this thread"),
        ) {
            return;
        }
        let refusals = &crate::tasks::THREADS_REFUSALS;
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let ran = latch();
        let setting = ran.clone();
        assert!(
            super::queue_in(super::locked_pool(), Box::new(move || set(&setting)), false).is_err(),
            "a refused thread was started"
        );
        assert_eq!(super::locked_pool().jobs.len(), 1, "the job refused a thread was not left queued");
        let drained = crate::tasks::asks_again_until_the_end_waited(|| draining().recv_timeout(BOUND).is_ok());
        assert!(drained, "the drain did not return within 10 s");
        assert!(set_within(&ran, std::time::Duration::ZERO), "the job did not run");
        crate::tasks::THREADS_REFUSED_WITH.store(libc::EPERM, SeqCst);
        let before = refusals.load(SeqCst);
        let ran = latch();
        let setting = ran.clone();
        assert!(
            super::queue_in(super::locked_pool(), Box::new(move || set(&setting)), false).is_err(),
            "a refused thread was started"
        );
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert!(set_within(&ran, std::time::Duration::ZERO), "the job did not run");
        assert_eq!(refusals.load(SeqCst) - before, 2, "the drain asked again after a refusal that would come again");
    }

    /// A drain gives each shortage of threads its own while: one that a
    /// thread of the pool ended, by taking the job, leaves no while spent
    /// for the next. Here the system refuses the drain a thread for a job
    /// until the pool's thread takes it, the end's clock moves past two
    /// whiles, and then a job that waits for the one behind it comes: the
    /// system refuses its first thread and gives the next, and both run on
    /// the pool's threads rather than one after the other on the drain's.
    #[test]
    fn a_drain_gives_each_shortage_of_threads_its_own_while() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_drain_gives_each_shortage_of_threads_its_own_while", None) {
            return;
        }
        let (refusals, clock) = (&crate::tasks::THREADS_REFUSALS, &crate::tasks::END_CLOCK);
        let (hold, holds) = (latch(), latch());
        busy(1, &hold);
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let held = holds.clone();
        assert!(
            super::queue_in(super::locked_pool(), Box::new(move || assert!(set_within(&held, BOUND))), false).is_err(),
            "a refused thread was started"
        );
        clock.store(0, SeqCst);
        let before = refusals.load(SeqCst);
        let drained = draining();
        let since = std::time::Instant::now();
        while refusals.load(SeqCst) < before + 2 {
            assert!(since.elapsed() < BOUND, "the drain did not ask twice within 10 s");
            std::thread::yield_now();
        }
        set(&hold);
        while !super::locked_pool().jobs.is_empty() {
            assert!(since.elapsed() < BOUND, "the pool's thread did not take the job within 10 s");
            std::thread::yield_now();
        }
        let turns = super::DRAIN_TURNS.load(SeqCst);
        while super::DRAIN_TURNS.load(SeqCst) < turns + 2 {
            assert!(since.elapsed() < BOUND, "the drain did not decide within 10 s");
            std::thread::yield_now();
        }
        crate::tasks::THREADS_REFUSED.store(false, SeqCst);
        crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
        clock.store(2 * crate::tasks::END_WAIT.as_millis() as u64, SeqCst);
        let (release, (released, waited)) = (latch(), std::sync::mpsc::channel());
        let releasing = release.clone();
        {
            let mut pool = super::locked_pool();
            pool.jobs.push_back((Box::new(move || released.send(set_within(&release, BOUND)).unwrap()), false));
            pool.jobs.push_back((Box::new(move || set(&releasing)), false));
        }
        let waiter = waited.recv_timeout(2 * BOUND);
        assert_eq!(waiter, Ok(true), "the job that waits ran on the drain's thread, before the job that releases it");
        set(&holds);
        assert!(drained.recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        clock.store(u64::MAX, SeqCst);
    }

    /// Outside a library's end, a thread the system refuses for the closes
    /// of what a poll let go ends the program, as for any job of the pool:
    /// left queued, they would wait with no thread for good, and what waits
    /// for them with them. So does one refused for a close that may wait,
    /// whose own thread the system refused too, with the pool's 64 threads
    /// of short work busy too, as it asks for one past them.
    #[test]
    fn a_close_the_system_gives_no_thread_ends_the_program() {
        ends_the_program("a_close_the_system_gives_no_thread_ends_the_program", false, false);
    }

    #[test]
    fn a_close_that_may_wait_the_system_gives_no_thread_ends_the_program() {
        ends_the_program("a_close_that_may_wait_the_system_gives_no_thread_ends_the_program", true, false);
    }

    #[test]
    fn a_close_that_may_wait_the_system_gives_no_thread_at_the_bound_ends_the_program() {
        ends_the_program("a_close_that_may_wait_the_system_gives_no_thread_at_the_bound_ends_the_program", true, true);
    }

    /// A close that may wait whose own thread the system refuses, with the
    /// pool's 64 threads of short work busy, has a thread of the pool past
    /// them, as long work, when the system gives the next: queued as short
    /// work, it would wait behind them for good. That thread runs first the
    /// poll's other closes, queued before it, as that of a pipe's reader it
    /// waits on: given it first, it would wait for good on that close,
    /// queued as short work with no thread.
    #[test]
    fn a_close_that_may_wait_refused_its_thread_at_the_bound_has_one_past_it() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_close_that_may_wait_refused_its_thread_at_the_bound_has_one_past_it", None) {
            return;
        }
        let until = latch();
        busy(super::MOST_THREADS, &until);
        let before = crate::tasks::THREADS_REFUSALS.load(SeqCst);
        crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
        let (reader_closed, closed) = (latch(), latch());
        let writer = closes(Some(&reader_closed), &closed, true, None, super::Mode::Long);
        let reader = closes(None, &reader_closed, false, None, super::Mode::Host);
        super::close_later(vec![writer, reader]);
        assert!(set_within(&closed, BOUND), "the close refused its own thread did not run within 10 s");
        assert_eq!(crate::tasks::THREADS_REFUSALS.load(SeqCst) - before, 1, "the close's own thread was not refused");
        assert_eq!(super::locked_pool().threads, super::MOST_THREADS + 1, "the close ran on no thread past the bound");
        set(&until);
    }

    fn ends_the_program(name: &str, may_wait: bool, at_the_bound: bool) {
        use std::sync::atomic::Ordering::SeqCst;
        let path = format!("io::tests::{name}");
        if !crate::alone_in_process(&path, |status, out, err| {
            assert!(crate::aborted(status), "the close refused a thread did not end the program:\n{out}\n{err}");
            assert!(err.contains("cannot start a thread"), "the program did not say why it ended:\n{err}");
        }) {
            return;
        }
        if at_the_bound {
            busy(super::MOST_THREADS, &latch());
        }
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let closed = latch();
        let stream = closes(None, &closed, may_wait, None, super::Mode::Long);
        super::close_later(vec![stream]);
        println!("the close refused a thread was left queued");
    }

    /// At a library's end, the closes the system gives no thread wait in the
    /// pool's queue, a close that may wait too, which would have a thread of
    /// its own, for the drain, which runs them: the end must not end its
    /// host.
    #[test]
    fn a_close_the_system_gives_no_thread_at_a_librarys_end_waits_for_the_drain() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_close_the_system_gives_no_thread_at_a_librarys_end_waits_for_the_drain", None) {
            return;
        }
        crate::server::end_host_futures();
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let (short_closed, long_closed) = (latch(), latch());
        let short = closes(None, &short_closed, false, None, super::Mode::Host);
        let long = closes(None, &long_closed, true, None, super::Mode::Long);
        super::close_later(vec![short, long]);
        assert_eq!(super::locked_pool().jobs.len(), 2, "the closes were not left queued");
        crate::tasks::THREADS_REFUSED.store(false, SeqCst);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert!(set_within(&short_closed, std::time::Duration::ZERO), "the short close did not run");
        assert!(set_within(&long_closed, std::time::Duration::ZERO), "the close that may wait did not run");
        crate::server::allow_host_futures();
    }

    /// A close given the pool after a library's end drained it, before the
    /// runtime of HTTP closes, as what a process's feeder let go of, with no
    /// thread from the system for it, waits in the queue: the end drains
    /// the pool again after that close, which runs it before the end goes
    /// on to stop the pool's threads.
    #[test]
    fn a_close_queued_after_the_drain_runs_before_the_end_goes_on() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_close_queued_after_the_drain_runs_before_the_end_goes_on", None) {
            return;
        }
        // In the library's first life, and in the next, whose end's drains
        // own the queue as the first's did.
        for life in ["first", "second"] {
            let closed = latch();
            let stream = closes(None, &closed, false, None, super::Mode::Long);
            let queued = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let queueing = queued.clone();
            *crate::tasks::BETWEEN_DRAINS.lock().unwrap() = Some(Box::new(move || {
                crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
                super::close_later(vec![stream]);
                queueing.store(super::locked_pool().jobs.len() == 1, SeqCst);
            }));
            crate::tasks::stop_runtime();
            assert!(queued.load(SeqCst), "the close was not left queued after the drain in the {life} life");
            assert!(
                set_within(&closed, std::time::Duration::ZERO),
                "the close queued after the drain did not run in the {life} life"
            );
        }
    }

    /// A close given after the last drain of a library's end, as by a
    /// thread that is neither a task nor a turn, whose thread the system
    /// refuses, ends the program, as on main: no drain would run it.
    #[test]
    fn a_close_refused_a_thread_after_the_last_drain_ends_the_program() {
        use std::sync::atomic::Ordering::SeqCst;
        let path = "io::tests::a_close_refused_a_thread_after_the_last_drain_ends_the_program";
        if !crate::alone_in_process(path, |status, out, err| {
            assert!(crate::aborted(status), "the close refused a thread did not end the program:\n{out}\n{err}");
            assert!(err.contains("cannot start a thread"), "the program did not say why it ended:\n{err}");
        }) {
            return;
        }
        let closed = latch();
        let stream = closes(None, &closed, false, None, super::Mode::Long);
        *crate::tasks::AFTER_DRAINS.lock().unwrap() = Some(Box::new(move || {
            crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
            super::close_later(vec![stream]);
        }));
        crate::tasks::stop_runtime();
        println!("the close refused a thread after the last drain was left queued");
    }

    /// A thread of the runtime that reads a stream once `go` is set, as a
    /// process's feeder does (`process::feed`), and gives what the read
    /// gave: the stream `stream` makes there.
    fn feeder(stream: impl FnOnce() -> usize + Send + 'static) -> Feeder {
        let (go, (gave, given)) = (latch(), std::sync::mpsc::channel());
        let going = go.clone();
        drop(crate::tasks::spawn_thread(None, move || {
            if set_within(&going, 2 * BOUND) {
                let read = super::run(stream() as *mut super::StreamObject, |s| s.read(64 * 1024));
                let _ = gave.send(read.map(|read| read.map(|bytes| bytes.len())));
            }
        }));
        (go, given)
    }

    /// The console's input, for `feeder`.
    fn console() -> usize {
        super::console_stream(2) as usize
    }

    /// A feeder, its latch and what its read gave.
    type Feeder = (Latch, std::sync::mpsc::Receiver<std::io::Result<Option<usize>>>);

    /// Lets a feeder read where a library's end is, and checks that the
    /// read the end stopped returned, with a failure no reader asks again
    /// on, and left no read of the console begun nor work in the pool.
    fn reads_nothing_at_the_end((go, given): Feeder, at: &str) {
        set(&go);
        let read =
            given.recv_timeout(BOUND).unwrap_or_else(|_| panic!("the feeder's read {at} did not return within 10 s"));
        assert_eq!(read.map_err(|error| error.kind()), Err(super::STOPPED), "the feeder's read {at} did not stop");
        assert!(!super::console_input().reading, "the feeder {at} left a read of the console begun");
        let pool = super::locked_pool();
        assert_eq!((pool.jobs.len(), pool.threads - pool.idle), (0, 0), "the feeder {at} gave the pool a job");
    }

    /// The feeder of a library's process that reads the console once the
    /// end has drained the pool, with the system refusing a thread once,
    /// starts no read that no thread takes: the read gives up, and the
    /// library started again reads the console's input to its end.
    #[test]
    fn a_librarys_end_starts_no_read_of_the_console_after_its_drains() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_librarys_end_starts_no_read_of_the_console_after_its_drains", None) {
            return;
        }
        crate::LIBRARY.store(true, SeqCst);
        let fed = feeder(console);
        *crate::tasks::AFTER_DRAINS.lock().unwrap() = Some(Box::new(move || {
            crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
            reads_nothing_at_the_end(fed, "after the drains");
        }));
        crate::tasks::stop_runtime();
        crate::tasks::THREADS_REFUSE_NEXT.store(0, SeqCst);
        let (go, given) = feeder(console);
        set(&go);
        let read = given.recv_timeout(BOUND).expect("a read after the end did not return within 10 s");
        assert_eq!(read.ok(), Some(None), "a read after the end did not read the input to its end");
        crate::LIBRARY.store(false, SeqCst);
    }

    /// A thread let into the runtime of HTTP before a library's end closes
    /// it, as a job of the pool or a process's forwarder, may give the pool
    /// a close while the end waits for it to leave, after the first drain:
    /// the last drain comes after the runtime of HTTP has closed, and runs
    /// it, so that the close, refused a thread by the system, waits in the
    /// queue for that drain rather than end the program, as it would after
    /// the last drain.
    #[test]
    fn a_close_given_as_the_runtime_of_http_closes_runs_in_the_last_drain() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_close_given_as_the_runtime_of_http_closes_runs_in_the_last_drain", None) {
            return;
        }
        crate::LIBRARY.store(true, SeqCst);
        let (admitted, closed) = (latch(), latch());
        let (admitting, closing) = (admitted.clone(), closed.clone());
        let user = std::thread::spawn(move || {
            let using = crate::http::using().expect("the runtime of HTTP was closed before the end");
            set(&admitting);
            let since = std::time::Instant::now();
            while !crate::http::shut() {
                assert!(since.elapsed() < BOUND, "the end did not close the runtime of HTTP within 10 s");
                std::thread::yield_now();
            }
            crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
            super::close_later(vec![closes(None, &closing, false, None, super::Mode::Long)]);
            drop(using);
        });
        assert!(set_within(&admitted, BOUND), "the user was not let into the runtime of HTTP within 10 s");
        let before = crate::tasks::THREADS_REFUSALS.load(SeqCst);
        crate::tasks::stop_runtime();
        user.join().unwrap();
        assert_eq!(crate::tasks::THREADS_REFUSALS.load(SeqCst) - before, 1, "the close's thread was not refused");
        assert!(set_within(&closed, std::time::Duration::ZERO), "the close did not run before the end returned");
        crate::LIBRARY.store(false, SeqCst);
    }

    /// Nor between its drains, with a thread refused once, nor after them
    /// with the thread given, where a read of a silent input would keep
    /// the end waiting for its thread.
    #[test]
    fn a_librarys_end_starts_no_read_of_a_silent_console() {
        use std::sync::atomic::Ordering::SeqCst;
        let path = "io::tests::a_librarys_end_starts_no_read_of_a_silent_console";
        if !crate::alone_with_silent_input(path, |status, out, err| {
            assert!(
                status.success() && out.contains("1 passed"),
                "the test {path} in its own process failed:\n{out}\n{err}"
            );
        }) {
            return;
        }
        crate::LIBRARY.store(true, SeqCst);
        let fed = feeder(console);
        *crate::tasks::BETWEEN_DRAINS.lock().unwrap() = Some(Box::new(move || {
            crate::tasks::THREADS_REFUSE_NEXT.store(1, SeqCst);
            reads_nothing_at_the_end(fed, "between the drains");
        }));
        crate::tasks::stop_runtime();
        crate::tasks::THREADS_REFUSE_NEXT.store(0, SeqCst);
        let fed = feeder(console);
        *crate::tasks::AFTER_DRAINS.lock().unwrap() =
            Some(Box::new(move || reads_nothing_at_the_end(fed, "after the drains")));
        crate::tasks::stop_runtime();
        crate::LIBRARY.store(false, SeqCst);
    }

    /// `alone_in_process` of a test that passes there with a standard input
    /// that gives `input` and then its end.
    fn in_own_process_reading(name: &str, input: &[u8]) -> bool {
        let path = format!("io::tests::{name}");
        crate::alone_with_input(&path, input, |status, out, err| {
            assert!(
                status.success() && out.contains("1 passed"),
                "the test {path} in its own process failed:\n{out}\n{err}"
            );
        })
    }

    /// zstd's frame of `hello`, then the first bytes of another.
    fn zstd_frame_begun() -> Vec<u8> {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let mut bytes = compress_to_vec(&b"hello"[..], CompressionLevel::Fastest);
        bytes.extend_from_slice(&compress_to_vec(&b"world"[..], CompressionLevel::Fastest)[..3]);
        bytes
    }

    /// A reader through zstd (`1`) or gzip (`0`) of `from` that reads
    /// `hello` before a library's end, in a library.
    fn hello_through(from: *mut super::StreamObject, zstd: u8) -> usize {
        crate::LIBRARY.store(true, std::sync::atomic::Ordering::SeqCst);
        let reader = unsafe { crate::compress::tondo_rt_unpack_reader(from, zstd) };
        let read = super::run(reader, |s| s.read(64 * 1024)).expect("the read before the end failed");
        assert_eq!(read.as_deref(), Some(&b"hello"[..]), "the read before the end did not give the frame");
        reader as usize
    }

    /// Lets each feeder read after a library's end drained the pool, and
    /// checks that the stop returns, as the reads do.
    fn the_end_stops(feeders: Vec<Feeder>) {
        use std::sync::atomic::Ordering::SeqCst;
        *crate::tasks::AFTER_DRAINS.lock().unwrap() = Some(Box::new(move || {
            for feeder in feeders {
                reads_nothing_at_the_end(feeder, "after the drains");
            }
        }));
        crate::tasks::stop_runtime();
        crate::LIBRARY.store(false, SeqCst);
    }

    /// A feeder of zstd over the console, a frame begun and the input at
    /// its end, reads at a library's end what the end stopped, in a frame's
    /// header too: the failure is the console's, not one of the format.
    #[test]
    fn a_librarys_end_stops_a_read_through_zstd_of_the_console() {
        if !in_own_process_reading("a_librarys_end_stops_a_read_through_zstd_of_the_console", &zstd_frame_begun()) {
            return;
        }
        let reader = hello_through(super::console_stream(2), 1);
        the_end_stops(vec![feeder(move || reader)]);
    }

    /// The same of gzip, whose reader asks again on it as it reads a
    /// header, which it does as it is made, and a trailer: over the
    /// console with a member begun, and one made at the end.
    #[test]
    fn a_librarys_end_stops_a_read_through_gzip_of_the_console() {
        use std::io::Write;
        let mut member = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        member.write_all(b"hello").unwrap();
        let member = member.finish().unwrap();
        if !in_own_process_reading(
            "a_librarys_end_stops_a_read_through_gzip_of_the_console",
            &member[..member.len() - 4],
        ) {
            return;
        }
        let reader = hello_through(super::console_stream(2), 0);
        let made_at_the_end =
            || unsafe { crate::compress::tondo_rt_unpack_reader(super::console_stream(2), 0) } as usize;
        the_end_stops(vec![feeder(move || reader), feeder(made_at_the_end)]);
    }

    /// The same of zstd over a pipe whose writer stays open and silent,
    /// whose wait the end ends.
    #[test]
    fn a_librarys_end_stops_a_read_through_zstd_of_a_silent_pipe() {
        if !in_own_process("a_librarys_end_stops_a_read_through_zstd_of_a_silent_pipe", None) {
            return;
        }
        let ends = crate::pipes::tondo_rt_pipe(1 << 16);
        let (writer, pipe) = (crate::pipes::tondo_rt_pipe_writer(ends), crate::pipes::tondo_rt_pipe_reader(ends));
        let bytes = zstd_frame_begun();
        super::run(writer, move |s| s.write(&bytes)).expect("the pipe was not written");
        let reader = hello_through(pipe, 1);
        the_end_stops(vec![feeder(move || reader)]);
    }

    /// A read of the console that the end begins under after it delivered
    /// the output queues no job: it reads whether the end began under the
    /// pool's lock, which the first drain takes after the end began. The
    /// end begins here under that lock, just before the read looks, so a
    /// read that looked outside the lock, before the flush or after it,
    /// would queue the job.
    #[test]
    fn a_read_of_the_console_the_end_begins_under_queues_no_job() {
        if !in_own_process("a_read_of_the_console_the_end_begins_under_queues_no_job", None) {
            return;
        }
        *super::BEFORE_THE_END_IS_READ.lock().unwrap() = Some(Box::new(crate::server::end_host_futures));
        let read = super::run(super::console_stream(2), |s| s.read(64 * 1024));
        assert_eq!(read.map_err(|error| error.kind()), Err(super::STOPPED), "the read the end began under went on");
        assert!(!super::console_input().reading, "the read left a read of the console begun");
        assert_eq!(super::locked_pool().jobs.len(), 0, "the read gave the pool a job");
        crate::server::allow_host_futures();
    }

    /// A job queued while a thread of the pool starts counts on that thread
    /// for it. When the system refuses that thread, outside a library's end
    /// the program ends, as the job would wait with no thread for good; at
    /// a library's end, the drain starts one for it. Here the pool's one
    /// thread is busy with long work, the start is held until the job is
    /// queued, then refused.
    #[test]
    fn a_job_behind_a_start_the_system_refuses_ends_the_program() {
        behind_a_refused_start("a_job_behind_a_start_the_system_refuses_ends_the_program", false);
    }

    #[test]
    fn a_job_behind_a_start_the_system_refuses_at_a_librarys_end_waits_for_the_drain() {
        behind_a_refused_start("a_job_behind_a_start_the_system_refuses_at_a_librarys_end_waits_for_the_drain", true);
    }

    fn behind_a_refused_start(name: &str, at_end: bool) {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let path = format!("io::tests::{name}");
        if !crate::alone_in_process(&path, |status, out, err| match at_end {
            true => assert!(status.success() && out.contains("1 passed"), "the test failed:\n{out}\n{err}"),
            false => {
                assert!(crate::aborted(status), "the refused start did not end the program:\n{out}\n{err}");
                assert!(err.contains("cannot start a thread"), "the program did not say why it ended:\n{err}");
                assert!(out.contains("the job was queued"), "the program ended before the job was queued:\n{out}");
            }
        }) {
            return;
        }
        if at_end {
            crate::server::end_host_futures();
        }
        let (first_until, began, ended) =
            (latch(), std::sync::Arc::new(AtomicUsize::new(0)), std::sync::Arc::new(AtomicUsize::new(0)));
        super::submit(waits(&first_until, &began, &ended), true);
        let since = std::time::Instant::now();
        while began.load(SeqCst) < 1 {
            assert!(since.elapsed() < BOUND, "the first job did not begin within 10 s");
            std::thread::yield_now();
        }
        // A start held, then refused, for a job the busy thread takes.
        crate::tasks::THREADS_HELD.store(true, SeqCst);
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let taken = latch();
        let setting = taken.clone();
        let submitting = std::thread::spawn(move || super::submit(Box::new(move || set(&setting)), false));
        while crate::tasks::THREADS_HOLDING.load(SeqCst) == 0 {
            assert!(since.elapsed() < BOUND, "the start was not asked for within 10 s");
            std::thread::yield_now();
        }
        set(&first_until);
        assert!(set_within(&taken, BOUND), "the busy thread did not take the job within 10 s");
        while super::locked_pool().idle == 0 {
            assert!(since.elapsed() < BOUND, "the pool's thread was not idle within 10 s");
            std::thread::yield_now();
        }
        // The pool's thread takes long work again, and a job comes, which
        // counts on the start held.
        let second_until = latch();
        super::submit(waits(&second_until, &began, &ended), true);
        while began.load(SeqCst) < 2 {
            assert!(since.elapsed() < BOUND, "the second job did not begin within 10 s");
            std::thread::yield_now();
        }
        let ran = latch();
        let setting = ran.clone();
        super::submit(Box::new(move || set(&setting)), false);
        {
            let pool = super::locked_pool();
            assert_eq!((pool.jobs.len(), pool.starting), (1, 1), "the job did not count on the start held");
        }
        println!("the job was queued");
        crate::tasks::THREADS_HELD.store(false, SeqCst);
        submitting.join().unwrap();
        crate::tasks::THREADS_REFUSED.store(false, SeqCst);
        {
            // The pool's one thread is busy and none starts: nothing runs
            // the job until the drain.
            let pool = super::locked_pool();
            assert_eq!(
                (pool.jobs.len(), pool.threads, pool.idle, pool.starting),
                (1, 1, 0, 0),
                "the job queued had a thread"
            );
        }
        assert!(!*ran.0.lock().unwrap(), "the job ran with no thread");
        let drained = draining();
        assert!(set_within(&ran, BOUND), "the drain did not run the job within 10 s");
        set(&second_until);
        assert!(drained.recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        crate::server::allow_host_futures();
    }

    /// Once a library's end has begun to end its host's futures, a job the
    /// system gives no thread for waits in the queue, for the drain's,
    /// wherever it comes from, as a read of a reply's body that a thread of
    /// the runtime of HTTP gives the pool: the end must not end its host.
    #[test]
    fn a_job_the_system_gives_no_thread_at_a_librarys_end_waits_for_the_drain() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("a_job_the_system_gives_no_thread_at_a_librarys_end_waits_for_the_drain", None) {
            return;
        }
        crate::server::end_host_futures();
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        let ran = latch();
        let setting = ran.clone();
        super::submit(Box::new(move || set(&setting)), true);
        assert_eq!(super::locked_pool().jobs.len(), 1, "the job refused a thread was not left queued");
        crate::tasks::THREADS_REFUSED.store(false, SeqCst);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert!(set_within(&ran, std::time::Duration::ZERO), "the job did not run");
        crate::server::allow_host_futures();
    }

    /// Of the streams a poll let go, a close that may wait, as a writer of
    /// gzip's over a full pipe, never keeps from running a close it waits
    /// on, as that of the pipe's reader: with every thread of short work
    /// but one busy, the reader's close takes that one, and the writer's a
    /// thread of its own. Given that last thread first, the writer's would
    /// wait for good for the reader's, queued with none.
    #[test]
    fn a_close_that_may_wait_never_keeps_one_it_waits_on_from_running() {
        if !in_own_process("a_close_that_may_wait_never_keeps_one_it_waits_on_from_running", None) {
            return;
        }
        let until = latch();
        busy(super::MOST_THREADS - 1, &until);
        let (reader_closed, writer_closed) = (latch(), latch());
        let writer = closes(Some(&reader_closed), &writer_closed, true, None, super::Mode::Long);
        let reader = closes(None, &reader_closed, false, None, super::Mode::Host);
        super::close_later(vec![writer, reader]);
        assert!(set_within(&writer_closed, BOUND), "the writer did not close within 10 s");
        set(&until);
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
    }

    /// Closes that may wait each run on a thread of their own, so one never
    /// holds another it waits on: two, the first waiting on the second, as
    /// a writer of gzip over a pipe whose reader the second holds, close
    /// with every thread of short work busy, where one thread for both
    /// would wait for good. And a drain waits for a close that runs alone:
    /// with the pool idle and such a close held, it decides, twice, and
    /// returns only once that close ended.
    #[test]
    fn closes_that_may_wait_each_run_alone_and_the_drain_waits_for_them() {
        use std::sync::atomic::Ordering::SeqCst;
        if !in_own_process("closes_that_may_wait_each_run_alone_and_the_drain_waits_for_them", None) {
            return;
        }
        let until = latch();
        let ended = busy(super::MOST_THREADS, &until);
        let (first_closed, second_closed) = (latch(), latch());
        let first = closes(Some(&second_closed), &first_closed, true, None, super::Mode::Long);
        let second = closes(None, &second_closed, true, None, super::Mode::Long);
        super::close_later(vec![first, second]);
        assert!(set_within(&first_closed, BOUND), "the first close did not close within 10 s");
        let (released, held_closed) = (latch(), latch());
        let held = closes(Some(&released), &held_closed, true, None, super::Mode::Long);
        super::close_later(vec![held]);
        set(&until);
        let since = std::time::Instant::now();
        loop {
            let pool = super::locked_pool();
            if ended.load(SeqCst) == super::MOST_THREADS && pool.idle == pool.threads && pool.alone == 1 {
                break;
            }
            drop(pool);
            assert!(since.elapsed() < BOUND, "the pool was not idle with the close held within 10 s");
            std::thread::yield_now();
        }
        let turns = super::DRAIN_TURNS.load(SeqCst);
        let drained = draining();
        while super::DRAIN_TURNS.load(SeqCst) < turns + 2 {
            assert!(drained.try_recv().is_err(), "the drain returned while a close ran alone");
            assert!(since.elapsed() < 2 * BOUND, "the drain did not decide twice within 20 s of the test's start");
            std::thread::yield_now();
        }
        assert!(drained.try_recv().is_err(), "the drain returned while a close ran alone");
        set(&released);
        assert!(drained.recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert!(set_within(&held_closed, std::time::Duration::ZERO), "the close held did not end");
        assert_eq!(super::locked_pool().alone, 0, "a close alone was still counted");
    }

    /// The close of a reader a poll let go, as one of gzip over a stream,
    /// takes no thread of its own: it never waits itself. The stream it
    /// read, let go as it closes, closes after the poll's other streams,
    /// on a thread of its own as it may wait, as a writer over a full pipe
    /// does: so the reader's close never waits on it, nor through it on a
    /// close behind it.
    #[test]
    fn a_readers_close_takes_no_thread_and_never_waits_on_what_it_read() {
        if !in_own_process("a_readers_close_takes_no_thread_and_never_waits_on_what_it_read", None) {
            return;
        }
        let warm = latch();
        let setting = warm.clone();
        super::submit(Box::new(move || set(&setting)), false);
        assert!(set_within(&warm, BOUND), "the pool's first job did not run within 10 s");
        let since = std::time::Instant::now();
        while super::locked_pool().idle < 1 {
            assert!(since.elapsed() < BOUND, "the pool's thread was not idle within 10 s");
            std::thread::yield_now();
        }
        let (other_closed, read_closed, reader_closed) = (latch(), latch(), latch());
        let read = closes(Some(&other_closed), &read_closed, true, None, super::Mode::Long);
        let reader = closes(None, &reader_closed, false, Some(read), super::Mode::Long);
        let other = closes(None, &other_closed, false, None, super::Mode::Host);
        let started = &crate::tasks::THREADS_STARTED;
        let before = started.load(std::sync::atomic::Ordering::SeqCst);
        super::close_later(vec![reader, other]);
        assert!(set_within(&read_closed, BOUND), "what the reader read did not close within 10 s");
        assert!(set_within(&reader_closed, std::time::Duration::ZERO), "the reader did not close");
        assert!(draining().recv_timeout(BOUND).is_ok(), "the drain did not return within 10 s");
        assert_eq!(super::locked_pool().threads, 1, "the reader's close took a thread of the pool");
        let took = started.load(std::sync::atomic::Ordering::SeqCst) - before;
        assert_eq!(took, 1, "the closes took threads other than the one of what the reader read");
    }
}
