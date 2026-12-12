//! `std.io` and the console streams (standard library 10.3, 19.1). A stream
//! is one object behind `fs.File`, `io.Writer` and `io.Reader`; work that
//! may block runs on host threads while the task waits, so it never holds a
//! worker.

use super::tasks::{HOST_WORK, Wait, current};
use super::{ArrayHeader, LIVE_OBJECTS, Str, str_bytes};
use crate::array_items;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

// ---------------------------------------------------------------------------
// Host threads
// ---------------------------------------------------------------------------

type Job = Box<dyn FnOnce() + Send>;

struct Pool {
    jobs: VecDeque<Job>,
    idle: usize,
    threads: usize,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { jobs: VecDeque::new(), idle: 0, threads: 0 });
static WORK: Condvar = Condvar::new();
/// Threads for short host work; work that may wait indefinitely, such as
/// reading a terminal or a pipe, may always start another.
const MOST_THREADS: usize = 64;

/// Runs a host operation on a thread of the pool while the current task
/// waits; directly outside a task, and in a recorded run, whose calls are
/// those of its one thread (toolchain 7.6), where a wait holds the other
/// tasks; and in an order of the tasks, which the time of a thread would
/// change, unless it is `long` work, which may wait indefinitely. The task
/// waits until the work has run, so the work may borrow, as a scoped
/// thread's does.
pub(crate) fn host<R: Send + 'static>(long: bool, job: impl FnOnce() -> R + Send) -> R {
    if current().is_null() || super::replay::on() || (!long && super::tasks::deterministic()) {
        return job();
    }
    let result = Arc::new(Mutex::new(None));
    let wait = Wait::new();
    let (slot, waiting) = (result.clone(), wait.clone());
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    // A virtual clock does not move while its tasks wait on the host.
    let virtual_clock = super::clock::in_domain();
    super::clock::external(true);
    let work: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
        // Calling `job` drops what it borrows, before the task goes on.
        let value = job();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        // The task is runnable before the work ends, so no worker can
        // see a moment with neither and report a deadlock.
        Wait::fire(waiting, 0);
        if virtual_clock {
            super::clock::external(false);
        }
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
    if current().is_null() || super::replay::on() {
        return Some(job());
    }
    let result = Arc::new(Mutex::new(None));
    let wait = Wait::new();
    let (slot, waiting) = (result.clone(), wait.clone());
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let virtual_clock = super::clock::in_domain();
    super::clock::external(true);
    submit(
        Box::new(move || {
            let value = job();
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
            super::tasks::stalls::here(super::tasks::stalls::Point::Give);
            if !Wait::fire(waiting, 0) {
                drop(slot.lock().unwrap_or_else(|e| e.into_inner()).take());
            }
            if virtual_clock {
                super::clock::external(false);
            }
            super::tasks::host_work_ended();
        }),
        true,
    );
    // Giving up, the task claims its wait itself, or, when the work claimed
    // it first, waits for its delivery, as any wait does.
    let cancelled =
        if give_up && wait.claim_own(super::tasks::CANCELLED) { true } else { wait.block() == super::tasks::CANCELLED };
    if cancelled {
        on_cancel();
        return None;
    }
    Some(result.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the host operation finished"))
}

/// What `future` gives, polled on the current task, which parks between
/// polls without holding its worker until the future's waker notifies it;
/// `None` when the task is cancelled first, which drops the future.
pub(crate) fn wait_for<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
    wait_in(true, future)
}

/// `wait_for`, polling in the runtime's context or, where the future needs
/// none, as our sockets' readiness, without entering it each time.
fn wait_in<T>(context: bool, future: impl std::future::Future<Output = T>) -> Option<T> {
    use std::task::{Poll, Waker};
    if current().is_null() {
        return super::http::outside(future);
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
        HOST_WORK.fetch_add(1, Ordering::SeqCst);
        // A virtual clock does not move while its tasks wait on the host.
        let virtual_clock = super::clock::in_domain();
        super::clock::external(true);
        let woken = wait.block();
        if virtual_clock {
            super::clock::external(false);
        }
        HOST_WORK.fetch_sub(1, Ordering::SeqCst);
        if woken == super::tasks::CANCELLED {
            // What called gives back nothing, and the check after it stops
            // the code, whatever the call gives (11.15).
            super::panics::start_noted();
            return None;
        }
    }
}

pub(crate) fn submit(job: Job, long: bool) {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    pool.jobs.push_back(job);
    if pool.idle >= pool.jobs.len() {
        drop(pool);
        WORK.notify_one();
        return;
    }
    if long || pool.threads < MOST_THREADS {
        pool.threads += 1;
        drop(pool);
        super::tasks::spawn_thread(Some(256 * 1024), serve);
    }
}

/// Waits until the pool has no job queued and none running, for a
/// library's end, while the runtime of HTTP and the workers' poll that a
/// job may wait in still run. When jobs wait and no thread of the pool is
/// free, it starts another, past the bound of short work: they may all
/// wait on what a job behind them would close, as the ends of 64
/// processes whose output a reply read through a pipe, which only the
/// close of that pipe lets go on, and a job run after the other in one
/// thread could wait on the next. A thread the system will not start now
/// is asked for again: the host's call to end the library does not end it.
/// Its first wait is noted (`tasks::stalls::note_now`), for a test to end what
/// a job waits on only then.
pub(crate) fn drain() {
    let mut noted = false;
    loop {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.jobs.is_empty() && pool.idle == pool.threads {
            return;
        }
        if !noted {
            noted = true;
            super::tasks::stalls::note_now("draining");
        }
        if pool.idle == 0 && !pool.jobs.is_empty() {
            pool.threads += 1;
            drop(pool);
            if super::tasks::try_spawn_thread(Some(256 * 1024), serve).is_err() {
                POOL.lock().unwrap_or_else(|e| e.into_inner()).threads -= 1;
            }
        } else {
            drop(pool);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Ends the pool's threads once their jobs are done, for a library's end.
pub(crate) fn stop() {
    let _pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    WORK.notify_all();
}

fn serve() {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(job) = pool.jobs.pop_front() {
            drop(pool);
            job();
            pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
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
    /// From now on a `Mode::Ready` host fails with `kind` where it would
    /// block; `None` lets it block again.
    fn give_up(&mut self, _kind: Option<ErrorKind>) {}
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
    /// Whether a `Mode::Ready` host polls futures of the runtime as it
    /// reads, as a body of HTTP does: what keeps thread-locals that drop,
    /// which a task of a call from C does off the thread of its host
    /// (`leave_host_thread`).
    fn in_runtime(&self) -> bool {
        false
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
/// which takes no allocation, or another future.
pub(crate) enum Ready {
    Socket(super::poll::Ready),
    Other(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>),
}

impl std::future::Future for Ready {
    type Output = ();

    fn poll(self: std::pin::Pin<&mut Self>, context: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        match self.get_mut() {
            Ready::Socket(socket) => std::pin::Pin::new(socket).poll(context),
            Ready::Other(future) => future.as_mut().poll(context),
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

    /// The next piece for a read of a host, or its failure where it would
    /// wait: `WouldBlock`, once `waiting` notes it, or what it gave up
    /// with. One that gave up takes no piece: a piece that came as it gave
    /// up is the next read's, which a cancelled task would lose.
    pub(crate) fn take(&mut self, waiting: &mut bool, gave_up: Option<ErrorKind>) -> std::io::Result<P::Piece> {
        if let Some(kind) = gave_up {
            return Err(kind.into());
        }
        self.next().ok_or_else(|| super::net::would_block(waiting, None))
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

impl Host for std::fs::File {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        Read::read(self, buffer)
    }
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.write_all(data)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Write::flush(self)
    }
    fn back(&mut self, count: usize) -> std::io::Result<()> {
        self.seek(SeekFrom::Current(-(count as i64))).map(|_| ())
    }
    fn lock(&mut self, shared: bool, wait: bool) -> std::io::Result<bool> {
        use std::fs::TryLockError;
        let tried = match (shared, wait) {
            (false, true) => return std::fs::File::lock(self).map(|_| true),
            (true, true) => return self.lock_shared().map(|_| true),
            (false, false) => self.try_lock(),
            (true, false) => self.try_lock_shared(),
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
    gave_up: Option<ErrorKind>,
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
        if let Some(kind) = self.gave_up {
            return Err(kind.into());
        }
        // A recorded run reads on its one thread, whose calls it records,
        // and the other tasks wait meanwhile.
        if super::replay::on() {
            drop(input);
            super::flush_stdout();
            let mut chunk = vec![0; READ_CHUNK];
            let read = std::io::stdin().read(&mut chunk);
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
            input.reading = true;
            // Output written so far is delivered before waiting for input.
            super::flush_stdout();
            submit(
                Box::new(|| {
                    let mut chunk = vec![0; READ_CHUNK];
                    let read = std::io::stdin().read(&mut chunk);
                    let mut input = console_input();
                    match read {
                        Ok(0) => input.end = true,
                        Ok(count) => input.bytes.extend_from_slice(&chunk[..count]),
                        Err(failure) => input.failure = Some(failure),
                    }
                    input.reading = false;
                    drop(input);
                    INPUT_READ.notify_waiters();
                }),
                true,
            );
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

    fn give_up(&mut self, kind: Option<ErrorKind>) {
        self.gave_up = kind;
    }
}

struct Stdout;

impl Host for Stdout {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        super::console_append(data, false);
        Ok(())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        super::flush_stdout();
        Ok(())
    }
}

struct Stderr;

impl Host for Stderr {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        // Keeps the order of output and errors on a terminal, and the live
        // region below them.
        super::flush_stdout();
        let mut written = Ok(());
        super::console::region_around(|| written = std::io::stderr().write_all(data));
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
        self.write_all(data)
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
    /// On the host pool.
    Host,
    /// On the host pool, possibly waiting indefinitely.
    Long,
    /// On the calling task, with a host that never blocks: when it would,
    /// the task waits for it without holding the stream or a thread, and
    /// the operation runs again, so it must change nothing before then.
    Ready,
}

/// A `File`, `Writer` or `Reader`: the host, the bytes read ahead of the
/// program and the bytes written but not yet passed to the host. It closes
/// when the last reference goes.
#[repr(C)]
pub struct StreamObject {
    rc: AtomicUsize,
    mode: Mode,
    state: Mutex<StreamState>,
}

pub(crate) struct StreamState {
    host: Option<Box<dyn Host>>,
    /// Bytes read ahead, `ahead[position..filled]`; the rest of `ahead` is
    /// room for the next read, zeroed once.
    ahead: Vec<u8>,
    position: usize,
    filled: usize,
    /// How much the next read asks for: little at first, as most streams
    /// are, as a request's body; twice as much after a read that filled
    /// it, up to `READ_CHUNK`.
    chunk: usize,
    pending: Vec<u8>,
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

const WRITE_BUFFER: usize = 64 * 1024;
const READ_CHUNK: usize = 64 * 1024;
const FIRST_READ: usize = 4 * 1024;

fn closed() -> std::io::Error {
    ErrorKind::NotConnected.into()
}

impl StreamState {
    fn host(&mut self) -> std::io::Result<&mut Box<dyn Host>> {
        self.host.as_mut().ok_or_else(closed)
    }

    pub(crate) fn lock(&mut self, shared: bool, wait: bool) -> std::io::Result<bool> {
        self.host()?.lock(shared, wait)
    }

    pub(crate) fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            crate::indirect::write(&mut **self.host()?, &pending)?;
        }
        crate::indirect::flush(&mut **self.host()?)
    }

    /// Before writing: the host position goes back over unread bytes.
    fn unread(&mut self) -> std::io::Result<()> {
        let rest = self.filled - self.position;
        if rest > 0 {
            self.host()?.back(rest)?;
        }
        self.position = 0;
        self.filled = 0;
        Ok(())
    }

    /// Reads more bytes ahead; false at the end of the data.
    fn fill(&mut self) -> std::io::Result<bool> {
        if self.memory {
            return Ok(false);
        }
        if !self.pending.is_empty() {
            self.flush()?;
        }
        if self.position == self.filled {
            self.position = 0;
            self.filled = 0;
        }
        let chunk = self.chunk;
        // No more room than what is left, when the host knows, and a byte
        // to see the end: a small body takes a small buffer.
        let room = self.left().map_or(chunk, |left| chunk.min(left + 1));
        if self.position > 0 && self.ahead.len() < self.filled + room {
            self.ahead.copy_within(self.position..self.filled, 0);
            self.filled -= self.position;
            self.position = 0;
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
                self.position += end + 1;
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
                let line = make(rest);
                self.position = self.filled;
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
        self.position = end;
        self.utf8 = false;
        Ok(true)
    }

    pub(crate) fn read_rest(&mut self) -> std::io::Result<Vec<u8>> {
        // What is read stays ahead until the end, so a host that would
        // block loses nothing.
        while self.fill()? {}
        let bytes = self.ahead[self.position..self.filled].to_vec();
        self.position = 0;
        self.filled = 0;
        Ok(bytes)
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.unread()?;
        if !self.buffered {
            return self.write_now(data);
        }
        self.host()?;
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

/// A new stream over `host`, with one reference, in `region` when it is
/// given, or on the heap.
pub(crate) unsafe fn stream_in(
    region: *mut crate::regions::Region,
    host: Box<dyn Host>,
    mode: Mode,
    buffered: bool,
) -> *mut StreamObject {
    let sized = host.left().is_some();
    let state = StreamState {
        host: Some(host),
        ahead: Vec::new(),
        position: 0,
        filled: 0,
        chunk: FIRST_READ,
        pending: Vec::new(),
        buffered,
        failed: None,
        sized,
        memory: false,
        utf8: false,
    };
    unsafe { crate::objects::make(region, StreamObject { rc: AtomicUsize::new(1), mode, state: Mutex::new(state) }) }
}

/// A stream shared with a host thread for one operation.
struct Shared(*mut StreamObject);

unsafe impl Send for Shared {}

impl Shared {
    fn state(&self) -> MutexGuard<'_, StreamState> {
        unsafe { (*self.0).state.lock().unwrap_or_else(|e| e.into_inner()) }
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
        Mode::Host => host(false, move || op(&mut shared.state())),
        Mode::Long => host(true, move || op(&mut shared.state())),
        // A host that polls the runtime's futures reads off the thread of a
        // C host, where `wait_in` would poll them.
        Mode::Ready if crate::library() && shared.state().host.as_ref().is_some_and(|host| host.in_runtime()) => {
            super::tasks::leave_host_thread();
            off_host(stream, deadline, op)
        }
        Mode::Ready => ready(stream, deadline, op),
    }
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
        // A socket's readiness, with no deadline, needs no runtime's
        // context to wait for.
        let context = deadline.is_some() || !matches!(blocked, Ready::Socket(_));
        let waited = wait_in(context, async move {
            match deadline {
                Some(at) => tokio::time::timeout_at(at.into(), blocked).await.is_ok(),
                None => {
                    blocked.await;
                    true
                }
            }
        });
        if waited == Some(true) {
            continue;
        }
        // Cancelled or out of time: the operation fails where it would wait.
        let kind = if waited.is_none() { ErrorKind::Interrupted } else { ErrorKind::TimedOut };
        let mut state = shared.state();
        state.give_up(Some(kind));
        let result = op(&mut state);
        state.give_up(None);
        return result;
    }
}

/// Whether a stream fails where it would wait, as a pipe's ends do, for
/// `attempt`.
pub(crate) fn waits_without_a_thread(stream: *mut StreamObject) -> bool {
    matches!(unsafe { (*stream).mode }, Mode::Ready)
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
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && ready(&state)
    {
        return op(&mut state);
    }
    run(stream, op)
}

/// `run_ready` for a write of `count` bytes, in place when they fit among
/// the gathered writes. Where it waits is a function apart, cold, so that
/// the code that waits takes none of the registers of a write that only
/// gathers: inlined, it cost each such write two instructions more. A
/// read keeps `run_ready`, whose path in place is the shorter with `run`
/// inlined.
pub(crate) fn write_ready<R: Send + 'static>(
    stream: *mut StreamObject,
    count: usize,
    mut op: impl FnMut(&mut StreamState) -> R + Send,
) -> R {
    if unsafe { (*stream).mode } == Mode::Inline {
        return op(&mut Shared(stream).state());
    }
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && state.has_room(count)
    {
        return op(&mut state);
    }
    run_apart(stream, op)
}

/// `run`, for `write_ready` when the write cannot gather.
#[cold]
#[inline(never)]
fn run_apart<R: Send + 'static>(stream: *mut StreamObject, op: impl FnMut(&mut StreamState) -> R + Send) -> R {
    run(stream, op)
}

impl StreamState {
    fn give_up(&mut self, kind: Option<ErrorKind>) {
        if let Some(host) = self.host.as_mut() {
            host.give_up(kind);
        }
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
            && self.pending.len() + count < WRITE_BUFFER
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
                drop(Box::from_raw(stream));
                LIVE_OBJECTS.gone();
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

/// Closes the streams a poll let go on a thread of the pool, as closing
/// may wait: each that may wait indefinitely, as a writer of gzip over a
/// full pipe, on one of its own, as long work, since what it waits for may
/// be the close of one behind it. A recorded run, which calls the system
/// from its worker alone, closes them there, where closing does its work
/// in place and never waits.
fn close_later(let_go: Vec<usize>) {
    if !let_go.is_empty() {
        closing(let_go);
    }
}

/// `close_later` of what a poll let go, out of the line of the polls, most
/// of which let nothing go.
#[inline(never)]
fn closing(let_go: Vec<usize>) {
    fn close(let_go: Vec<usize>) {
        for stream in let_go {
            unsafe { free(stream as *mut StreamObject) };
        }
    }
    if super::replay::on() {
        return close(let_go);
    }
    let mut short = let_go;
    for stream in short.extract_if(.., |&mut stream| unsafe { (*(stream as *mut StreamObject)).mode } == Mode::Long) {
        submit(Box::new(move || close(vec![stream])), true);
    }
    if !short.is_empty() {
        submit(Box::new(move || close(short)), false);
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
    let data = unsafe { str_bytes(&text) };
    status(write_ready(stream, data.len(), |s| s.write(data)), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_write_line(stream: *mut StreamObject, text: *const Str) -> i64 {
    let bytes = unsafe { str_bytes(&text) };
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() }
        && state.has_room(bytes.len() + 1)
    {
        state.pending.reserve(bytes.len() + 1);
        state.pending.extend_from_slice(bytes);
        state.pending.push(b'\n');
        return 0;
    }
    let mut data = Vec::with_capacity(bytes.len() + 1);
    data.extend_from_slice(bytes);
    data.push(b'\n');
    status(run(stream, move |s| s.write(&data)), |_| ())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_write_bytes(stream: *mut StreamObject, data: *mut ArrayHeader) -> i64 {
    let data = unsafe { array_items::<u8>(data) };
    status(write_ready(stream, data.len(), |s| s.write(data)), |_| ())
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
    let (region, most) = (WaitingRegion(region), most.max(0) as usize);
    // Fast path: scan the read-ahead buffer once under `try_lock` instead of
    // scanning once in `has_line` and a second time in `read_line`.
    if let Ok(mut state) = unsafe { (*stream).state.try_lock() } {
        let ahead = &state.ahead[state.position..state.filled];
        if let Some(end) = find_newline(ahead) {
            let line = &ahead[..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if end > most && line.len() > most {
                return status::<Option<Made>>(Err(crate::too_large(most)), |_| {});
            }
            let made = if state.utf8 { Some(region.made(line)) } else { region.made_text(line) };
            state.position += end + 1;
            let result = made.ok_or_else(|| ErrorKind::InvalidData.into()).map(Some);
            return status(result, |line| unsafe { *out = line.map_or(std::ptr::null_mut(), |l| l.0) });
        }
    }
    let line = run(stream, move |s| {
        let trusted = s.utf8;
        s.read_line(most, move |bytes| if trusted { Some(region.made(bytes)) } else { region.made_text(bytes) })?
            .map(|line| line.ok_or_else(|| ErrorKind::InvalidData.into()))
            .transpose()
    });
    status(line, |line| unsafe { *out = line.map_or(std::ptr::null_mut(), |l| l.0) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read(
    stream: *mut StreamObject,
    max: i64,
    out: *mut *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> i64 {
    let max = max.max(0) as usize;
    let read = run_ready(stream, StreamState::has_bytes, move |s| s.read(max));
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
    let region = WaitingRegion(region);
    let read = run(stream, move |s| {
        while s.fill()? {}
        let bytes = &s.ahead[s.position..s.filled];
        let made = if s.utf8 {
            Ok(region.made(bytes))
        } else {
            region.made_text(bytes).ok_or_else(|| ErrorKind::InvalidData.into())
        };
        s.position = 0;
        s.filled = 0;
        made
    });
    status(read, |text| unsafe { *out = text.0 })
}

/// `Reader.readBytes()`: the rest, as bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_read_bytes(
    stream: *mut StreamObject,
    out: *mut *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> i64 {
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
        chunk: FIRST_READ,
        pending: Vec::new(),
        buffered: false,
        failed: None,
        sized: false,
        memory: true,
        utf8: true,
    };
    unsafe {
        crate::objects::make(
            region,
            StreamObject { rc: AtomicUsize::new(1), mode: Mode::Inline, state: Mutex::new(state) },
        )
    }
}

/// `io.discard()`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_io_discard(region: *mut crate::regions::Region) -> *mut StreamObject {
    unsafe { stream_in(region, Box::new(Discard), Mode::Inline, false) }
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
                drop(Box::from_raw(buffer));
                LIVE_OBJECTS.gone();
            }
            Some(false) => std::ptr::drop_in_place(buffer),
            None => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Console
// ---------------------------------------------------------------------------

/// The streams the console uses now: output, error and input, and which
/// the program replaced.
struct Console([*mut StreamObject; 3], [bool; 3]);

unsafe impl Send for Console {}

static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);

fn console() -> MutexGuard<'static, Option<Console>> {
    let mut console = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    console.get_or_insert_with(|| {
        Console(
            [
                stream(Box::new(Stdout), Mode::Inline, false),
                stream(Box::new(Stderr), Mode::Inline, false),
                stream(Box::<Stdin>::default(), Mode::Ready, false),
            ],
            [false; 3],
        )
    });
    console
}

/// One more reference to the console stream at `index`.
fn console_stream(index: usize) -> *mut StreamObject {
    retain(console().as_ref().unwrap().0[index])
}

/// Writes to the console output or error: failures wait for `flush`.
fn console_write(index: usize, text: *const Str, newline: bool) {
    let stream = console_stream(index);
    let mut data = unsafe { str_bytes(&text).to_vec() };
    if newline {
        data.push(b'\n');
    }
    run(stream, move |s| {
        if let Err(error) = s.write(&data) {
            s.failed.get_or_insert(error.kind());
        }
    });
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
    let result = run(stream, |s| {
        let flushed = s.flush();
        match s.failed.take() {
            Some(kind) => Err(kind.into()),
            None => flushed.and(super::stdout_failure()),
        }
    });
    unsafe { tondo_rt_stream_release(stream) };
    status(result, |_| ())
}

/// `console.readLine()`: invalid UTF-8 becomes U+FFFD and a failure ends
/// the input.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_console_read_line(region: *mut crate::regions::Region) -> *mut Str {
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

/// When the program ends: delivers what the console streams hold and lets
/// them go. A failure of the output nobody observed is the exit status.
pub(crate) fn finish() -> Option<std::io::ErrorKind> {
    let streams = CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let failed = run(streams.0[0], |s| {
        let flushed = s.flush();
        s.failed.take().or(flushed.err().map(|e| e.kind()))
    });
    for stream in streams.0 {
        unsafe { tondo_rt_stream_release(stream) };
    }
    failed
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

    /// A read that gives up takes no piece and notes no wait, so that the
    /// operation after it, which a stream's host waits for when it was
    /// noted, keeps what it read; the piece that came as it gave up is the
    /// next read's.
    #[test]
    fn a_read_that_gave_up_takes_nothing() {
        use std::io::ErrorKind;
        let line = Line::default();
        let sent = line.0.clone();
        let mut arriving = super::Arriving::Alone(line);
        let mut waiting = false;
        assert_eq!(arriving.take(&mut waiting, None).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(std::mem::take(&mut waiting));
        let _ready = arriving.ready();
        sent.lock().unwrap().0 = Some(7);
        for kind in [ErrorKind::Interrupted, ErrorKind::TimedOut] {
            assert_eq!(arriving.take(&mut waiting, Some(kind)).unwrap_err().kind(), kind);
            assert!(!waiting);
        }
        assert_eq!(arriving.take(&mut waiting, None).unwrap(), 7);
        assert!(!waiting);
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

    /// A library's end drains the pool. With no job and every thread of it
    /// idle, it needs no thread, and a system that gives none does not end
    /// the host there. When every thread of short work waits for the last
    /// job queued, and the first queued waits for it too, the drain starts
    /// threads, past a while when the system gives none, until all have
    /// ended: run one after the other, the first would wait for the last
    /// for ever. The pool is the process's, so it runs alone in a process
    /// of its own.
    #[test]
    fn a_drain_starts_threads_for_jobs_that_wait_on_one_another() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};
        if std::env::var_os("TONDO_POOL_ALONE").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "io::tests::a_drain_starts_threads_for_jobs_that_wait_on_one_another"])
                .args(["--test-threads", "1", "--nocapture"])
                .env("TONDO_POOL_ALONE", "1")
                .status()
                .unwrap();
            assert!(status.success(), "the test in its own process failed");
            return;
        }
        let (refused, refusals) = (&crate::tasks::THREADS_REFUSED, &crate::tasks::THREADS_REFUSALS);
        let bound = Duration::from_secs(10);
        let draining = || {
            let (drained, ended) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                super::drain();
                let _ = drained.send(());
            });
            ended
        };
        refused.store(true, SeqCst);
        assert!(draining().recv_timeout(bound).is_ok(), "the drain of an idle pool did not return within 10 s");
        refused.store(false, SeqCst);
        let last_ran = Arc::new((Mutex::new(false), Condvar::new()));
        let waits_for_last = |last_ran: Arc<(Mutex<bool>, Condvar)>| {
            move || {
                let (ran, came) = &*last_ran;
                let mut ran = ran.lock().unwrap();
                while !*ran {
                    ran = came.wait(ran).unwrap();
                }
            }
        };
        let waiting = Arc::new(AtomicUsize::new(0));
        for _ in 0..super::MOST_THREADS {
            let (waits, waiting) = (waits_for_last(last_ran.clone()), waiting.clone());
            super::submit(
                Box::new(move || {
                    waiting.fetch_add(1, SeqCst);
                    waits();
                }),
                false,
            );
        }
        let since = Instant::now();
        while waiting.load(SeqCst) < super::MOST_THREADS {
            assert!(since.elapsed() < bound, "the pool's threads did not all take a job within 10 s");
            std::thread::yield_now();
        }
        super::submit(Box::new(waits_for_last(last_ran.clone())), false);
        super::submit(
            Box::new(move || {
                *last_ran.0.lock().unwrap() = true;
                last_ran.1.notify_all();
            }),
            false,
        );
        refused.store(true, SeqCst);
        let drained = draining();
        let since = Instant::now();
        while refusals.load(SeqCst) == 0 {
            assert!(since.elapsed() < bound, "the drain asked for no thread within 10 s");
            std::thread::yield_now();
        }
        refused.store(false, SeqCst);
        assert!(drained.recv_timeout(bound).is_ok(), "the drain did not return within 10 s");
    }

    /// A stream that may wait for good as it closes, as a writer of gzip
    /// over a full pipe, closes on a thread of its own, as long work, even
    /// when every thread of short work waits: what it waits for may be the
    /// close of one behind it, or, here, what those threads wait for. The
    /// pool is the process's, so it runs alone in a process of its own.
    #[test]
    fn a_close_that_may_wait_for_good_has_a_thread_of_its_own() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};
        if std::env::var_os("TONDO_POOL_ALONE").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "io::tests::a_close_that_may_wait_for_good_has_a_thread_of_its_own"])
                .args(["--test-threads", "1", "--nocapture"])
                .env("TONDO_POOL_ALONE", "1")
                .status()
                .unwrap();
            assert!(status.success(), "the test in its own process failed");
            return;
        }
        type Closed = Arc<(Mutex<bool>, Condvar)>;
        struct Long(Closed);
        impl super::Host for Long {
            fn finish(&mut self) -> std::io::Result<()> {
                *self.0.0.lock().unwrap() = true;
                self.0.1.notify_all();
                Ok(())
            }
        }
        let bound = Duration::from_secs(10);
        let closed: Closed = Arc::new((Mutex::new(false), Condvar::new()));
        let waiting = Arc::new(AtomicUsize::new(0));
        for _ in 0..super::MOST_THREADS {
            let (closed, waiting) = (closed.clone(), waiting.clone());
            super::submit(
                Box::new(move || {
                    waiting.fetch_add(1, SeqCst);
                    let mut done = closed.0.lock().unwrap();
                    while !*done {
                        done = closed.1.wait(done).unwrap();
                    }
                }),
                false,
            );
        }
        let since = Instant::now();
        while waiting.load(SeqCst) < super::MOST_THREADS {
            assert!(since.elapsed() < bound, "the pool's threads did not all take a job within 10 s");
            std::thread::yield_now();
        }
        let stream = super::stream(Box::new(Long(closed.clone())), super::Mode::Long, false);
        super::close_later(vec![stream as usize]);
        let done = closed.0.lock().unwrap();
        let (done, _) = closed.1.wait_timeout_while(done, bound, |done| !*done).unwrap();
        assert!(*done, "the stream did not close within 10 s");
    }
}
