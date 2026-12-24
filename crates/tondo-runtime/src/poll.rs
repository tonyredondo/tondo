//! The sockets of `std.net`, polled by the workers themselves, as Go's
//! scheduler polls its network: a worker with nothing to run waits for
//! their events, and an event's task runs on that worker's thread, with no
//! other thread to wake on the way.

use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll as Polled, Waker};
use std::time::{Duration, Instant};

/// The token of the waker, which no socket has.
const WAKE: mio::Token = mio::Token(usize::MAX);

pub(crate) struct Poller {
    fd: std::os::fd::RawFd,
    poll: Mutex<Polling>,
    registry: mio::Registry,
    waker: mio::Waker,
    sources: Mutex<Slots>,
}

/// The wait for events, which one worker at a time has.
pub(crate) struct Polling {
    poll: mio::Poll,
    events: mio::Events,
}

#[derive(Default)]
struct Slots {
    sources: Vec<Option<Arc<Source>>>,
    free: Vec<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

static POLLER: OnceLock<Option<Poller>> = OnceLock::new();

/// The poller, once a socket needs it.
pub(crate) fn poller() -> Option<&'static Poller> {
    POLLER.get()?.as_ref()
}

/// The poller, started now if it was not.
pub(crate) fn started() -> Option<&'static Poller> {
    start()
}

fn start() -> Option<&'static Poller> {
    POLLER
        .get_or_init(|| {
            let poll = mio::Poll::new().ok()?;
            let fd = std::os::fd::AsRawFd::as_raw_fd(&poll);
            let registry = poll.registry().try_clone().ok()?;
            let waker = mio::Waker::new(poll.registry(), WAKE).ok()?;
            let sources = Mutex::new(Slots::default());
            let polling = Polling { poll, events: mio::Events::with_capacity(256) };
            Some(Poller { fd, poll: Mutex::new(polling), registry, waker, sources })
        })
        .as_ref()
}

impl Poller {
    /// What waits for its events, which another poll may wait for too.
    pub(crate) fn fd(&self) -> std::os::fd::RawFd {
        self.fd
    }

    /// Whether events wait to be taken, which it leaves there.
    pub(crate) fn has_events(&self) -> bool {
        let mut ready = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut ready, 1, 0) > 0 && ready.revents & libc::POLLIN != 0 }
    }

    /// Ends the wait of the worker in `poll`, if any. The runtime's own
    /// write, never the program's, so a recorded run neither records it nor
    /// lets its baton go there, as a thread may make it with claims of waits
    /// it has yet to deliver, or with the queue's lock (decision 392); what
    /// the poll then returns is recorded where the poll is.
    pub(crate) fn wake(&self) {
        let _outside = crate::replay::Outside::enter();
        let _ = self.waker.wake();
    }

    /// Takes the poll, unless another worker has it.
    pub(crate) fn claim(&self) -> Option<MutexGuard<'_, Polling>> {
        self.poll.try_lock().ok()
    }

    /// Waits for events until `deadline`: what they make ready goes in
    /// `ready`.
    pub(crate) fn wait(&self, mut polling: MutexGuard<'_, Polling>, deadline: Option<Instant>, ready: &mut Events) {
        let timeout = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        let Polling { poll, events } = &mut *polling;
        if poll.poll(events, timeout).is_err() {
            // An interrupted wait: the worker looks again.
            drop(polling);
            std::thread::sleep(Duration::from_micros(50));
            return;
        }
        let slots = lock(&self.sources);
        for event in polling.events.iter() {
            if let Some(Some(source)) = slots.sources.get(event.token().0) {
                let read = event.is_readable() || event.is_read_closed() || event.is_error();
                let write = event.is_writable() || event.is_write_closed() || event.is_error();
                ready.0.push((source.clone(), read, write));
            }
        }
    }

    fn add(&self, source: Arc<Source>) -> usize {
        let mut slots = lock(&self.sources);
        match slots.free.pop() {
            Some(token) => {
                slots.sources[token] = Some(source);
                token
            }
            None => {
                slots.sources.push(Some(source));
                slots.sources.len() - 1
            }
        }
    }

    fn remove(&self, token: usize) {
        let mut slots = lock(&self.sources);
        slots.sources[token] = None;
        slots.free.push(token);
    }
}

/// The sockets a wait found ready, and for what.
#[derive(Default)]
pub(crate) struct Events(Vec<(Arc<Source>, bool, bool)>);

impl Events {
    /// Wakes what waits for them, keeping the room for the next wait.
    pub(crate) fn wake(&mut self) {
        for (source, read, write) in self.0.drain(..) {
            source.ready(read, write);
        }
    }
}

/// What a socket's events wake: the tasks waiting to read or to write,
/// and what sends the output it holds when it can take more.
pub(crate) struct Source {
    state: Mutex<Readiness>,
}

#[derive(Default)]
struct Readiness {
    readable: bool,
    writable: bool,
    /// Counts the events, so that an operation that would block forgets a
    /// readiness only if no event came since it started.
    ticks: u64,
    readers: Vec<Waker>,
    writers: Vec<Waker>,
    on_writable: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Copy, Clone, PartialEq)]
pub(crate) enum Direction {
    Read,
    Write,
}

impl Source {
    fn ready(&self, read: bool, write: bool) {
        // The few that wait, most often one, go on the stack, and the lists
        // keep their room: an event allocates nothing.
        let mut first: [Option<Waker>; 4] = Default::default();
        let mut rest = Vec::new();
        let flush = {
            let mut guard = lock(&self.state);
            let state = &mut *guard;
            state.ticks += 1;
            state.readable |= read;
            state.writable |= write;
            let mut slots = first.iter_mut();
            for waiting in
                [read.then_some(&mut state.readers), write.then_some(&mut state.writers)].into_iter().flatten()
            {
                for waker in waiting.drain(..) {
                    match slots.next() {
                        Some(slot) => *slot = Some(waker),
                        None => rest.push(waker),
                    }
                }
            }
            if write { state.on_writable.clone() } else { None }
        };
        if let Some(flush) = flush {
            flush();
        }
        first.into_iter().flatten().chain(rest).for_each(Waker::wake);
    }
}

/// A socket of mio registered with the workers' poller, until it goes.
pub(crate) struct Registered<S: mio::event::Source> {
    io: S,
    source: Arc<Source>,
    token: usize,
}

impl<S: mio::event::Source> Registered<S> {
    pub(crate) fn new(io: S) -> std::io::Result<Registered<S>> {
        Registered::with(io, mio::Interest::READABLE | mio::Interest::WRITABLE)
    }

    /// Registered for one direction, as an end of a pipe is.
    pub(crate) fn with(mut io: S, interest: mio::Interest) -> std::io::Result<Registered<S>> {
        let poller = start().ok_or_else(|| std::io::Error::other("the network cannot be polled"))?;
        let source = Arc::new(Source { state: Mutex::new(Readiness::default()) });
        let token = poller.add(source.clone());
        if let Err(error) = poller.registry.register(&mut io, mio::Token(token), interest) {
            poller.remove(token);
            return Err(error);
        }
        crate::tasks::watch_network();
        Ok(Registered { io, source, token })
    }

    pub(crate) fn io(&self) -> &S {
        &self.io
    }

    /// Runs a non-blocking operation; when it would block, the readiness it
    /// waited on is forgotten unless an event came meanwhile.
    pub(crate) fn attempt<R>(
        &self,
        direction: Direction,
        mut operation: impl FnMut(&S) -> std::io::Result<R>,
    ) -> std::io::Result<R> {
        loop {
            let tick = lock(&self.source.state).ticks;
            let result = operation(&self.io);
            match &result {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let mut state = lock(&self.source.state);
                    if state.ticks == tick {
                        match direction {
                            Direction::Read => state.readable = false,
                            Direction::Write => state.writable = false,
                        }
                    }
                }
                _ => {}
            }
            return result;
        }
    }

    /// Runs a non-blocking operation for a future: when it would block, the
    /// task's waker waits for the socket's next event of that direction.
    pub(crate) fn poll_attempt<R>(
        &self,
        context: &mut Context<'_>,
        direction: Direction,
        mut operation: impl FnMut(&S) -> std::io::Result<R>,
    ) -> Polled<std::io::Result<R>> {
        loop {
            match self.attempt(direction, &mut operation) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if Pin::new(&mut self.ready(direction)).poll(context).is_pending() {
                        return Polled::Pending;
                    }
                }
                done => return Polled::Ready(done),
            }
        }
    }

    /// Becomes ready when the socket may be read or written again.
    pub(crate) fn ready(&self, direction: Direction) -> Ready {
        Ready { source: self.source.clone(), direction }
    }

    /// What sends held output when the socket can take more.
    pub(crate) fn on_writable(&self, flush: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.source.state).on_writable = Some(flush);
    }
}

impl<S: mio::event::Source> Drop for Registered<S> {
    fn drop(&mut self) {
        if let Some(poller) = poller() {
            let _ = poller.registry.deregister(&mut self.io);
            poller.remove(self.token);
        }
        let mut state = lock(&self.source.state);
        state.on_writable = None;
        // Whoever waits finds the socket gone when it tries again.
        let mut wakers = std::mem::take(&mut state.readers);
        wakers.append(&mut state.writers);
        drop(state);
        wakers.into_iter().for_each(Waker::wake);
    }
}

/// The readiness of a socket for a direction, as a future.
pub(crate) struct Ready {
    source: Arc<Source>,
    direction: Direction,
}

impl Future for Ready {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Polled<()> {
        let mut state = lock(&self.source.state);
        let (ready, waiting) = match self.direction {
            Direction::Read => (state.readable, &mut state.readers),
            Direction::Write => (state.writable, &mut state.writers),
        };
        if ready {
            return Polled::Ready(());
        }
        if !waiting.iter().any(|w| w.will_wake(context.waker())) {
            waiting.push(context.waker().clone());
        }
        Polled::Pending
    }
}
