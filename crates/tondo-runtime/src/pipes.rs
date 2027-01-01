//! `io.pipe` and the writer of `io.multiWriter` (standard library 10.3),
//! which `std/streams.to` is written on. The ends of a pipe never block a
//! thread: a task that would wait gives the stream back and waits for the
//! other end to change, as the network's streams do.

use super::clock;
use super::io::{Host, Mode, Ready, StreamObject, retain, stream, stream_over, through, tondo_rt_stream_release};
use super::native::{self, NativeObject};
use super::tasks::{ClockHeld, HOST_WORK, holds_clock};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

/// What both ends of a pipe share: the bytes written and not read yet, and
/// whether each end is gone.
pub(crate) struct Pipe {
    flow: Mutex<Flow>,
    changed: Notify,
    capacity: usize,
    /// The pipes that this one stands for, where a stream is over several (`Pipes`),
    /// and is none itself; else empty.
    several: Box<[Arc<Pipe>]>,
}

#[derive(Default)]
struct Flow {
    bytes: VecDeque<u8>,
    writer_gone: bool,
    reader_gone: bool,
    /// How many outside of the program's tasks have an end of it (`Given`).
    given: usize,
    /// How many tasks wait for it: for the host while it is given, and otherwise
    /// for another task, as at a channel.
    tasks: usize,
    /// The waits of the one live virtual clock. Together they hold it once
    /// while an end is outside. A wait can outlive its clock.
    clock: u32,
    on_clock: usize,
    /// The clock of an order, held for each of those that waits, or began to, while it
    /// is given. A wait goes on holding it once the last end is given back, which a
    /// thread of the host's does: whether time passes is a choice of the order.
    held: Vec<ClockHeld>,
    /// How many times the last outside end came back. A newer wait
    /// shares the pipe but did not see that end outside.
    returns: u64,
}

impl Flow {
    /// While something outside has an end, the tasks that wait hold the clock from now on.
    fn holds(&mut self) {
        if self.given > 0 {
            self.held.resize_with(self.tasks, || holds_clock(|| true));
        }
    }
}

impl Pipe {
    fn new(capacity: usize, several: Box<[Arc<Pipe>]>) -> Pipe {
        Pipe { flow: Mutex::default(), changed: Notify::new(), capacity, several }
    }

    fn flow(&self) -> MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, change: impl FnOnce(&mut Flow)) {
        change(&mut self.flow());
        self.changed.notify_waiters();
    }

    /// Waits until `ready` holds.
    async fn until(self: Arc<Self>, ready: Holds, of_a_task: bool) {
        let mut waits = None;
        loop {
            let notified = self.changed.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            {
                let mut flow = self.flow();
                if ready(&flow, self.capacity) {
                    // Drop the wait after the lock, as on cancellation.
                    return;
                }
                if of_a_task && waits.is_none() {
                    waits = Some(Waits::begins(&self, &mut flow));
                }
            }
            notified.await;
        }
    }

    fn is_given(&self) {
        let mut flow = self.flow();
        flow.given += 1;
        flow.holds();
        if flow.given == 1 {
            HOST_WORK.fetch_add(flow.tasks, Ordering::SeqCst);
            if flow.on_clock != 0 {
                clock::host_begins_for(flow.clock);
            }
        }
    }

    fn is_given_back(&self) {
        let (left, number) = {
            let mut flow = self.flow();
            flow.given -= 1;
            if flow.given != 0 {
                return;
            }
            flow.returns = flow.returns.wrapping_add(1);
            (flow.tasks, if flow.on_clock != 0 { flow.clock } else { 0 })
        };
        // Moving the clock may wake tasks. Do it outside the lock and
        // before a worker can declare a deadlock of the whole program.
        clock::host_ended(number);
        // Nobody outside ends their waits any more: a deadlock, if no task does.
        (0..left).for_each(|_| super::tasks::host_work_ended());
    }
}

/// What a wait of a pipe waits for.
type Holds = fn(&Flow, usize) -> bool;

/// A task's wait for a pipe, counted in it.
struct Waits<'a> {
    pipe: &'a Pipe,
    clock: u32,
    returns: u64,
}

impl<'a> Waits<'a> {
    fn begins(pipe: &'a Pipe, flow: &mut Flow) -> Waits<'a> {
        flow.tasks += 1;
        flow.holds();
        if flow.given > 0 {
            HOST_WORK.fetch_add(1, Ordering::SeqCst);
        }
        let clock = clock::current_domain();
        if clock != 0 {
            if clock != flow.clock {
                flow.clock = clock;
                flow.on_clock = 0;
            }
            flow.on_clock += 1;
            if flow.given > 0 && flow.on_clock == 1 {
                clock::host_begins_for(clock);
            }
        }
        Waits { pipe, clock, returns: flow.returns }
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        let mut flow = self.pipe.flow();
        flow.tasks -= 1;
        // This wait saw an outside end if one is out now or the last
        // one came back during the wait. Only then did it take a hold.
        if flow.given > 0 || flow.returns != self.returns {
            flow.held.pop();
        }
        if flow.given > 0 {
            HOST_WORK.fetch_sub(1, Ordering::SeqCst);
        }
        if self.clock != 0 && self.clock == flow.clock {
            flow.on_clock -= 1;
            if flow.given > 0 && flow.on_clock == 0 {
                drop(flow);
                clock::host_ended(self.clock);
            }
        }
    }
}

/// What an end of a pipe that would block waits for.
pub(crate) struct Until {
    pipe: Arc<Pipe>,
    ready: Holds,
}

impl Until {
    /// The wait, of a task's operation or of somebody's outside, who was given
    /// the end.
    pub(crate) fn wait(self, of_a_task: bool) -> Ready {
        Ready::Other(Box::pin(self.pipe.until(self.ready, of_a_task)))
    }
}

/// Restore a pool job's hold before the task that made room can go back
/// to sleep. Waiting for the pool thread to run could let the clock skip
/// the next timer or report a deadlock in between.
struct Resume {
    clock: u32,
    waker: std::task::Waker,
    once: std::sync::Once,
}

impl Resume {
    fn restore(&self) {
        self.once.call_once(|| clock::host_begins_for(self.clock));
    }
}

impl std::task::Wake for Resume {
    fn wake(self: Arc<Self>) {
        self.restore();
        self.waker.wake_by_ref();
    }
}

struct Asleep(Arc<Resume>);

impl Drop for Asleep {
    fn drop(&mut self) {
        // A poll without a wake, or a cancelled wait. A late wake of this
        // poll then has no effect on a later one's hold.
        self.0.restore();
    }
}

impl Until {
    /// A writer over a pipe can reach it on a thread of the I/O pool.
    /// Transfer its hold to the pipe only for a poll that actually waits.
    pub(crate) fn wait_on_pool(self) -> Ready {
        let clock = clock::current_domain();
        if clock == 0 {
            return self.wait(false);
        }
        let mut wait = Box::pin(self.wait(true));
        let mut asleep = None;
        Ready::Other(Box::pin(std::future::poll_fn(move |cx| {
            drop(asleep.take());
            let resume = Arc::new(Resume { clock, waker: cx.waker().clone(), once: std::sync::Once::new() });
            let waker = std::task::Waker::from(resume.clone());
            let result = wait.as_mut().poll(&mut std::task::Context::from_waker(&waker));
            if result.is_pending() {
                asleep = Some(Asleep(resume));
            } else {
                resume.restore();
            }
            clock::host_ended(clock);
            result
        })))
    }
}

/// The pipes a stream is over: its own, where it is an end of one, and those of
/// the streams under it. One word, as every stream has it.
#[derive(Clone, Default)]
pub(crate) struct Pipes(Option<Arc<Pipe>>);

const _: () = assert!(size_of::<Pipes>() == size_of::<usize>());

impl Pipes {
    /// Whether it is over any.
    pub(crate) fn any(&self) -> bool {
        self.0.is_some()
    }

    fn all(&self) -> &[Arc<Pipe>] {
        match &self.0 {
            None => &[],
            Some(pipe) if pipe.several.is_empty() => std::slice::from_ref(pipe),
            Some(pipe) => &pipe.several,
        }
    }

    /// Those of a stream over streams with `under`.
    pub(crate) fn over<'a>(under: impl Iterator<Item = &'a Pipes>) -> Pipes {
        let mut all: Vec<_> = under.flat_map(Pipes::all).cloned().collect();
        Pipes(match all.len() {
            0 | 1 => all.pop(),
            _ => Some(Arc::new(Pipe::new(0, all.into()))),
        })
    }
}

/// A stream over pipes that something outside of the program's tasks has, as the
/// body of a request or the input of a child, from when it is given and not from when
/// it is first used: until it lets go of the stream, and then of this, a task that
/// waits for one of them waits for the host.
pub(crate) struct Given(Pipes);

impl Given {
    pub(crate) fn new(pipes: &Pipes) -> Given {
        pipes.all().iter().for_each(|pipe| pipe.is_given());
        Given(pipes.clone())
    }

    /// Whether it is over none, and so counts nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.all().is_empty()
    }
}

impl Drop for Given {
    fn drop(&mut self) {
        self.0.all().iter().for_each(|pipe| pipe.is_given_back());
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if crate::race::on() {
            super::tasks::address_gone(self as *const Pipe as usize, size_of::<Pipe>());
        }
    }
}

/// An end of a pipe, and whether its last operation would have waited.
struct End {
    pipe: Arc<Pipe>,
    waiting: bool,
}

impl End {
    fn until(&self, ready: Holds) -> Ready {
        Ready::Pipe(Some(Until { pipe: self.pipe.clone(), ready }))
    }
}

/// The writing end: a write waits while `capacity` bytes are unread, and
/// then takes all its bytes at once.
struct Sink(End);

impl Host for Sink {
    fn outside(&self) -> bool {
        false
    }

    fn over(&self, things: &mut Vec<usize>) {
        things.push(Arc::as_ptr(&self.0.pipe) as usize);
    }

    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        let mut flow = self.0.pipe.flow();
        if flow.reader_gone {
            return Err(ErrorKind::BrokenPipe.into());
        }
        if !flow.bytes.is_empty() && flow.bytes.len() >= self.0.pipe.capacity {
            drop(flow);
            return Err(super::net::would_block(&mut self.0.waiting));
        }
        flow.bytes.extend(data);
        drop(flow);
        self.0.pipe.changed.notify_waiters();
        Ok(())
    }

    fn blocked(&mut self) -> Option<Ready> {
        std::mem::take(&mut self.0.waiting)
            .then(|| self.0.until(|flow, capacity| flow.bytes.len() < capacity || flow.reader_gone))
    }

    fn other_end_gone(&mut self) -> Option<super::io::Gone> {
        let pipe = self.0.pipe.clone();
        Some(Box::pin(async move {
            loop {
                let notified = pipe.changed.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                {
                    let flow = pipe.flow();
                    if flow.writer_gone || flow.reader_gone {
                        return !flow.writer_gone;
                    }
                }
                notified.await;
            }
        }))
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.0.pipe.change(|flow| flow.writer_gone = true);
    }
}

/// The reading end: a read waits for bytes, and ends once the writer is
/// gone and they are read.
struct Source(End);

impl Host for Source {
    fn outside(&self) -> bool {
        false
    }

    fn over(&self, things: &mut Vec<usize>) {
        things.push(Arc::as_ptr(&self.0.pipe) as usize);
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        // Under a deadline, checking for cancellation can split the read
        // from the step that named the pipe. The step that sees the bytes
        // must then count against the write, even if it never has to wait.
        if crate::race::on() && super::tasks::in_time() {
            super::tasks::touch(Arc::as_ptr(&self.0.pipe) as usize);
        }
        let mut flow = self.0.pipe.flow();
        if flow.bytes.is_empty() {
            if flow.writer_gone {
                return Ok(0);
            }
            drop(flow);
            return Err(super::net::would_block(&mut self.0.waiting));
        }
        let count = buffer.len().min(flow.bytes.len());
        for (slot, byte) in buffer.iter_mut().zip(flow.bytes.drain(..count)) {
            *slot = byte;
        }
        drop(flow);
        self.0.pipe.changed.notify_waiters();
        Ok(count)
    }

    fn blocked(&mut self) -> Option<Ready> {
        std::mem::take(&mut self.0.waiting).then(|| self.0.until(|flow, _| !flow.bytes.is_empty() || flow.writer_gone))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // What nobody read goes now: who keeps a stream that was closed keeps the pipe.
        let mut unread = VecDeque::new();
        self.0.pipe.change(|flow| {
            flow.reader_gone = true;
            std::mem::swap(&mut unread, &mut flow.bytes);
        });
    }
}

/// The two ends of a new pipe, until `std/streams.to` takes them.
struct Ends(Mutex<(usize, usize)>);

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_pipe(capacity: i64) -> *mut NativeObject {
    let pipe = Arc::new(Pipe::new(capacity.max(1) as usize, Box::default()));
    let end = || End { pipe: pipe.clone(), waiting: false };
    let writer = stream(Box::new(Sink(end())), Mode::Ready, false);
    let reader = stream(Box::new(Source(end())), Mode::Ready, false);
    for end in [writer, reader] {
        super::io::is_over(end, Pipes(Some(pipe.clone())));
    }
    native::new(Ends(Mutex::new((writer as usize, reader as usize))))
}

/// The writing end of a pipe, taken once.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_pipe_writer(ends: *mut NativeObject) -> *mut StreamObject {
    native::get::<Ends>(ends).map_or(std::ptr::null_mut(), |e| {
        std::mem::take(&mut e.0.lock().unwrap_or_else(|e| e.into_inner()).0) as *mut StreamObject
    })
}

/// The reading end of a pipe, taken once.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_pipe_reader(ends: *mut NativeObject) -> *mut StreamObject {
    native::get::<Ends>(ends).map_or(std::ptr::null_mut(), |e| {
        std::mem::take(&mut e.0.lock().unwrap_or_else(|e| e.into_inner()).1) as *mut StreamObject
    })
}

/// A stream another one writes to, which it lets go when it closes.
struct Inner(*mut StreamObject);

unsafe impl Send for Inner {}

impl Drop for Inner {
    fn drop(&mut self) {
        unsafe { tondo_rt_stream_release(self.0) }
    }
}

/// A writer that writes to two others in their order: what
/// `io.multiWriter` folds its writers into.
struct Tee(Inner, Inner);

impl Host for Tee {
    fn outside(&self) -> bool {
        super::io::outside(self.0.0) || super::io::outside(self.1.0)
    }

    fn over(&self, things: &mut Vec<usize>) {
        [&self.0, &self.1].iter().for_each(|inner| things.extend(super::io::things(inner.0)));
    }

    /// The flush of both, as it closes.
    fn closing_may_wait(&self) -> bool {
        true
    }

    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        for inner in [&self.0, &self.1] {
            let data = data.to_vec();
            through(inner.0, move |s| s.write(&data))?;
        }
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        through(self.0.0, |s| s.flush())?;
        through(self.1.0, |s| s.flush())
    }
}

/// A writer to both streams, which may wait on either for as long as they
/// take, as a pipe's reader does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_tee(first: *mut StreamObject, second: *mut StreamObject) -> *mut StreamObject {
    stream_over(Box::new(Tee(Inner(retain(first)), Inner(retain(second)))), &[first, second], Mode::Long)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::run;
    use std::future::Future;

    /// The ends of a new pipe that holds a byte, and the pipe.
    fn made() -> (*mut StreamObject, *mut StreamObject, Arc<Pipe>) {
        let ends = tondo_rt_pipe(1);
        let (writer, reader) = (tondo_rt_pipe_writer(ends), tondo_rt_pipe_reader(ends));
        unsafe { native::tondo_rt_native_release(ends) };
        let pipe = unsafe { &(*reader).pipes }.all()[0].clone();
        (writer, reader, pipe)
    }

    fn lets_go(streams: &[*mut StreamObject]) {
        streams.iter().for_each(|&stream| unsafe { tondo_rt_stream_release(stream) });
    }

    /// The host can take and return an end while a task waits. A wait
    /// that is cancelled while the host still has an end leaves no hold.
    unsafe extern "C" fn waits_on_the_clock() -> i32 {
        let clock = clock::tondo_rt_clock_begin(std::ptr::null());
        let pipe = Arc::new(Pipe::new(1, Box::default()));
        let waits = || {
            let mut wait = Box::pin(pipe.clone().until(|_, _| false, true));
            assert!(wait.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())).is_pending());
            wait
        };
        let first = waits();
        assert!(!clock::held());
        pipe.is_given();
        assert!(clock::held());
        pipe.is_given();
        let second = waits();
        drop(first);
        pipe.is_given_back();
        assert!(clock::held());
        pipe.is_given_back();
        assert!(!clock::held());
        pipe.is_given();
        assert!(clock::held());
        drop(second);
        assert!(!clock::held());
        pipe.is_given_back();

        // A pool thread starts with one hold. A wait for the pipe
        // trades it for the pipe's, until the wake, even before the
        // thread runs. A second poll or a dropped wait restores it once.
        let number = clock::host_begins();
        let poll = |mut wait: Ready| {
            std::thread::spawn(move || {
                clock::on_pool(number, || {
                    let cx = &mut std::task::Context::from_waker(std::task::Waker::noop());
                    assert!(std::pin::Pin::new(&mut wait).poll(cx).is_pending());
                });
                assert_eq!(clock::current_domain(), 0);
                wait
            })
            .join()
            .unwrap()
        };
        let pool = {
            let pipe = pipe.clone();
            std::thread::spawn(move || clock::on_pool(number, || Until { pipe, ready: |_, _| false }.wait_on_pool()))
                .join()
                .unwrap()
        };
        let pool = poll(pool);
        assert!(!clock::held());
        pipe.is_given();
        assert!(clock::held());
        pipe.is_given_back();
        assert!(!clock::held());
        let pool = poll(pool);
        assert!(!clock::held());
        pipe.changed.notify_waiters();
        assert!(clock::held());
        let pool = poll(pool);
        assert!(!clock::held());
        drop(pool);
        assert!(clock::held());
        clock::host_ended(number);
        assert!(!clock::held());

        // A detached task can leave a wait behind when its clock ends.
        let old = waits();
        clock::tondo_rt_clock_end();
        unsafe { clock::tondo_rt_clock_release(clock) };
        let next = clock::tondo_rt_clock_begin(std::ptr::null());
        pipe.is_given();
        assert!(!clock::held());
        let new = waits();
        assert!(clock::held());
        drop(old);
        assert!(clock::held());
        drop(new);
        assert!(!clock::held());
        pipe.is_given_back();
        clock::tondo_rt_clock_end();
        unsafe { clock::tondo_rt_clock_release(next) };
        0
    }

    #[test]
    fn only_a_wait_on_a_pipe_given_outside_holds_the_virtual_clock() {
        if crate::passes_alone("pipes::tests::only_a_wait_on_a_pipe_given_outside_holds_the_virtual_clock", None) {
            assert_eq!(crate::tasks::run_main(waits_on_the_clock), 0);
        }
    }

    /// An older wait held the clock of the order. A wait that began
    /// after the end came back must neither keep that hold nor lift it.
    #[test]
    fn only_the_wait_that_saw_an_end_given_holds_the_order() {
        let pipe = Pipe::new(1, Box::default());
        let waits = || Waits::begins(&pipe, &mut pipe.flow());
        for older_first in [true, false] {
            let older = waits();
            pipe.is_given();
            pipe.is_given_back();
            let newer = waits();
            assert_eq!(pipe.flow().held.len(), 1);
            let (first, last) = if older_first { (older, newer) } else { (newer, older) };
            drop(first);
            assert_eq!(pipe.flow().held.len(), usize::from(!older_first));
            drop(last);
            assert_eq!(pipe.flow().held.len(), 0);
        }
    }

    /// A pipe knows who outside of the program's tasks has an end of it, also given or
    /// let go of as a task waits, and also through what is over it, and which tasks wait:
    /// each of these for the host while there is one outside, and for no longer.
    #[test]
    fn a_pipe_knows_who_outside_has_an_end_and_which_tasks_wait() {
        if !crate::passes_alone("pipes::tests::a_pipe_knows_who_outside_has_an_end_and_which_tasks_wait", None) {
            return;
        }
        let (writer, reader, pipe) = made();
        let nobody = &mut std::task::Context::from_waker(std::task::Waker::noop());
        let counts = || {
            let flow = pipe.flow();
            assert_eq!(HOST_WORK.load(Ordering::SeqCst), if flow.given > 0 { flow.tasks } else { 0 });
            (flow.given, flow.tasks)
        };
        // Those that hold the clock of an order: from when it is given, until they end.
        let held = || pipe.flow().held.len();
        let waits = |of_a_task| {
            let mut wait = Box::pin(pipe.clone().until(|flow, _| !flow.bytes.is_empty(), of_a_task));
            assert!(wait.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())).is_pending());
            wait
        };
        let mut first = waits(true);
        assert_eq!(counts(), (0, 1));
        // One of somebody outside, who was given an end, is no task's.
        let outside = waits(false);
        assert_eq!((counts(), held()), ((0, 1), 0));
        let body = super::super::http::Source::new(retain(writer));
        assert_eq!((counts(), held()), ((1, 1), 1));
        let second = waits(true);
        assert_eq!((counts(), held()), ((1, 2), 2));
        let unpacks = unsafe { super::super::compress::tondo_rt_unpack_reader(reader, 0) };
        let packs = unsafe { super::super::compress::tondo_rt_pack_writer(writer, 0, 6) };
        // Over the pipe twice, and it is given and given back as many times.
        let both = unsafe { tondo_rt_tee(packs, writer) };
        let given = [unpacks, packs, both].map(super::super::io::given);
        assert_eq!(counts(), (5, 2));
        drop((body, second, outside));
        assert_eq!(counts(), (4, 1));
        drop(given);
        assert_eq!((counts(), held()), ((0, 1), 1));
        // A close that others make, as of what a poll let go, and none over no pipe.
        let closing = super::super::io::Closing::begins(&[packs as usize]);
        let discards = unsafe { super::super::io::tondo_rt_io_discard(std::ptr::null_mut()) };
        assert!(super::super::io::Closing::begins(&[discards as usize]).is_none());
        assert_eq!(counts(), (1, 1));
        assert!(run(writer, |s| s.write(b"a")).is_ok());
        assert!(first.as_mut().poll(nobody).is_ready());
        assert_eq!(counts(), (1, 0));
        drop((closing, first));
        assert_eq!((counts(), held()), ((0, 0), 0));
        // The reader that closes leaves no bytes to those who still hold a stream over
        // the pipe, nor does a writer after it.
        assert_eq!(pipe.flow().bytes.len(), 1);
        assert!(run(reader, |s| s.close()).is_ok());
        assert!(run(writer, |s| s.write(b"b")).is_err());
        assert_eq!(pipe.flow().bytes.capacity(), 0);
        lets_go(&[both, unpacks, reader, packs, writer, discards]);
    }
}
