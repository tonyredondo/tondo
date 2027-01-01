//! What `std.http` does in the runtime (standard library 14.24): requests
//! over HTTP/1.1 and HTTP/2, with TLS, on a tokio runtime of its own. A task
//! waits for a request without holding a worker; a response's body reads
//! as a stream of `std.io`.

use super::native::{self, NativeObject};
use super::tasks::{CANCELLED, Gate, HOST_WORK, Inside, Wait, current};
use super::{ArrayHeader, Str, element};
use crate::array_items;
use crate::io::{Host, Mode, StreamObject};
use bytes::{Buf, Bytes};
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// The runtime, once a call needs it, until a library's end.
static RUNTIME: std::sync::atomic::AtomicPtr<tokio::runtime::Runtime> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// What `SIGPIPE` did before the runtime ignored it.
static PIPE_BEFORE: Mutex<Option<usize>> = Mutex::new(None);

unsafe extern "C" {
    fn signal(signal: i32, handler: usize) -> usize;
}
const SIGPIPE: i32 = 13;
const SIG_IGN: usize = 1;

/// The runtime, for a task or a turn of the host's futures, which a
/// library's end has ended before it closes the runtime (`close`); any
/// other thread asks through `using`.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    debug_assert!(
        !crate::library() || !USERS.is_closed(),
        "the runtime of HTTP was asked for after a library's end closed it"
    );
    built()
}

/// The runtime, built if it is not.
fn built() -> &'static tokio::runtime::Runtime {
    if let Some(runtime) = unsafe { RUNTIME.load(Ordering::Acquire).as_ref() } {
        return runtime;
    }
    super::tasks::stalls::here(super::tasks::stalls::Point::Build);
    static STARTING: Mutex<()> = Mutex::new(());
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(runtime) = unsafe { RUNTIME.load(Ordering::Acquire).as_ref() } {
        return runtime;
    }
    // A write to a connection the other side closed, which `writev`
    // makes without `MSG_NOSIGNAL`, fails instead of ending the program,
    // as in Rust programs; console programs keep the default.
    *PIPE_BEFORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(unsafe { signal(SIGPIPE, SIG_IGN) });
    // A recorded run, and its replay, call the system from one thread:
    // its worker drives this runtime between tasks, and waits in it,
    // with the workers' poller among what it waits for.
    let mut builder = match super::replay::on() {
        true => {
            super::poll::started();
            tokio::runtime::Builder::new_current_thread()
        }
        // Half the cores, two at least: with 64 clients at once on 32
        // threads, two took 160 ms for 6,400 requests, half 90 and all
        // of them 89, the same as half, which leaves the rest to the
        // program's workers; one client is as quick with any.
        false => {
            // With `TONDO_WORKERS`, half of those, one at least: a program
            // asked to run on one core keeps to it.
            let workers = match crate::config::workers_asked() {
                true => (crate::config::workers() / 2).max(1),
                false => std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(2)),
            };
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            // What its threads allocate is sampled with their stacks, if
            // the sampling began before they started.
            builder.worker_threads(workers).thread_name("tondo-http").on_thread_start(crate::tasks::find_thread_stack);
            builder
        }
    };
    builder.enable_all();
    // In a library, built on a thread of the runtime: tokio starts its
    // threads with std's `spawn`, which would keep the library loaded while
    // the thread of its host that asked first lives. A recorded run, and
    // its replay, which call the system from one thread, build it there.
    let runtime = match crate::library() && !super::replay::on() {
        true => {
            let built = Arc::new(Mutex::new(None));
            let given = built.clone();
            super::tasks::spawn_thread(None, move || {
                *given.lock().unwrap_or_else(|e| e.into_inner()) = Some(builder.build());
            })
            .join();
            built.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the HTTP runtime's thread ended")
        }
        false => builder.build(),
    };
    let runtime = runtime.expect("the HTTP runtime starts");
    let runtime = Box::into_raw(Box::new(runtime));
    RUNTIME.store(runtime, Ordering::Release);
    unsafe { &*runtime }
}

/// The runtime, while one runs: never started here.
pub(crate) fn running() -> Option<&'static tokio::runtime::Runtime> {
    unsafe { RUNTIME.load(Ordering::Acquire).as_ref() }
}

/// The runtime the worker of a recorded run or of its replay drives, once
/// the program has one. Only a program records (`tondo_rt_main`), whose
/// runtime is never freed: a library's worker gets none without reading
/// the pointer, so it makes no reference to a runtime its end frees.
pub(crate) fn driven() -> Option<&'static tokio::runtime::Runtime> {
    if !super::replay::on() {
        return None;
    }
    running()
}

/// Whether the worker of a recorded run or of its replay drives a runtime
/// with futures that have not ended, any of which may wake a task: not each
/// is counted as the host's work, as a server's grace is not. In any other
/// run they are on threads of the runtime's, which a look for a deadlock
/// takes for ones that may call the program.
pub(crate) fn drives() -> bool {
    driven().is_some_and(|runtime| runtime.metrics().num_alive_tasks() > 0)
}

/// The users of the runtime that are neither tasks nor turns of the host's
/// futures, in a library, which its end shuts out and waits out (`close`).
static USERS: Gate = Gate::new();
/// What tells those of them that wait in the runtime that the end closed it.
static CLOSING: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// A use of the runtime by a thread that runs no task and no turn of the
/// host's futures, until it drops.
pub(crate) struct Using {
    _inside: Option<Inside<'static>>,
}

impl Using {
    pub(crate) fn runtime(&self) -> &'static tokio::runtime::Runtime {
        built()
    }
}

/// The runtime, for a thread that runs no task and no turn of the host's
/// futures: a process's feeder and forwarder, a job of the I/O pool, the
/// collector. None once a library's end closed it (`close`). The end closes
/// it only after the library's tasks have ended and its turns are closed:
/// no code of the program runs then, so none sees a refusal, but only the
/// runtime's own threads, which give up what they did, as at a cancelled
/// wait. A program never closes it: there it counts nothing, and costs a
/// load and a branch.
pub(crate) fn using() -> Option<Using> {
    using_in(crate::library())
}

/// `using`, in a library or in a program.
fn using_in(library: bool) -> Option<Using> {
    if !library {
        return Some(Using { _inside: None });
    }
    USERS.enter().map(|inside| Using { _inside: Some(inside) })
}

/// What `future` gives, waited for in the runtime by a thread that runs no
/// task; none once a library's end closed the runtime, which ends the wait
/// as it closes.
pub(crate) fn outside<T>(future: impl Future<Output = T>) -> Option<T> {
    outside_in(crate::library(), future)
}

/// `outside`, in a library or in a program.
fn outside_in<T>(library: bool, future: impl Future<Output = T>) -> Option<T> {
    use std::task::Poll;
    let using = using_in(library)?;
    if !library {
        return Some(block_outside(using.runtime(), future));
    }
    let mut closing = std::pin::pin!(CLOSING.notified());
    // Told before it looks: a close after the look tells it, and one before
    // told the others under the lock that this takes, which the look sees.
    closing.as_mut().enable();
    if USERS.is_closed() {
        return None;
    }
    let mut future = std::pin::pin!(future);
    block_outside(
        using.runtime(),
        std::future::poll_fn(|context| {
            if let Poll::Ready(value) = future.as_mut().poll(context) {
                return Poll::Ready(Some(value));
            }
            closing.as_mut().poll(context).map(|()| None)
        }),
    )
}

/// At a library's end, once its tasks have ended and its turns are closed,
/// while the runtime and the workers' poll still run: no other user is let
/// in, those that wait in the runtime stop, and the end waits for every
/// user to leave. Nothing asks for the runtime after it, which `stop` then
/// frees once.
pub(crate) fn close() {
    USERS.shut();
    CLOSING.notify_waiters();
    USERS.wait_out();
}

/// For the tests: whether a library's end has shut the runtime to its users.
#[cfg(test)]
pub(crate) fn shut() -> bool {
    USERS.is_closed()
}

/// The library starts again: its runtime is there for its users, as at its
/// first start.
pub(crate) fn open() {
    USERS.open();
}

/// At a library's end, once nothing uses the runtime (`close`): it ends, its
/// threads with it, and `SIGPIPE` does what it did before.
pub(crate) fn stop() {
    let runtime = RUNTIME.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if runtime.is_null() {
        return;
    }
    // Dropping it waits for every thread of it to end; on a thread of the
    // runtime, as it keeps thread-locals that drop where it waits. When the
    // system gives no thread, here, which may keep the library loaded while
    // this thread lives.
    let runtime = unsafe { Box::from_raw(runtime) };
    match super::tasks::start_at_end(None, Box::new(move || drop(runtime))) {
        Ok(thread) => thread.join(),
        Err((error, drop_it)) => {
            super::tasks::said_at_end(
                &error,
                "its runtime of HTTP ends on the thread that ends it, which may keep it loaded while that thread lives",
            );
            drop_it();
        }
    }
    if let Some(before) = PIPE_BEFORE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let current = unsafe { signal(SIGPIPE, before) };
        if current != SIG_IGN {
            unsafe { signal(SIGPIPE, current) };
        }
    }
}

/// Runs what the driven runtime has to do now, on this thread; with
/// `wait`, until the workers' poller has events, as when a task of the
/// program is woken, or `until`.
pub(crate) fn drive(runtime: &'static tokio::runtime::Runtime, wait: bool, until: Option<std::time::Instant>) {
    struct Raw(std::os::fd::RawFd);
    impl std::os::fd::AsRawFd for Raw {
        fn as_raw_fd(&self) -> std::os::fd::RawFd {
            self.0
        }
    }
    static POLLER: OnceLock<Option<tokio::io::unix::AsyncFd<Raw>>> = OnceLock::new();
    if !wait {
        runtime.block_on(tokio::task::yield_now());
        return;
    }
    runtime.block_on(async {
        let poller = POLLER.get_or_init(|| {
            let fd = super::poll::poller()?.fd();
            // The poller's, open for as long as the program runs.
            unsafe { tokio::io::unix::AsyncFd::register_with_interest(Raw(fd), tokio::io::Interest::READABLE) }.ok()
        });
        let ready = async {
            match poller {
                Some(poller) => {
                    if let Ok(mut ready) = poller.readable().await {
                        ready.clear_ready();
                    }
                }
                None => std::future::pending().await,
            }
        };
        match until {
            Some(at) => {
                tokio::select! {
                    _ = ready => {}
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {}
                }
            }
            None => ready.await,
        }
    });
}

/// Work that blocks, the runtime's own, done where it holds no worker: on a
/// thread of the runtime's pool, `long` when it may wait indefinitely, as
/// reading a pipe does, or by the worker of a recorded run, whose calls the
/// recording has, between its tasks.
pub(crate) async fn blocking<T: Send + 'static>(
    long: bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<T> {
    let (done, result) = tokio::sync::oneshot::channel();
    let job = Box::new(move || {
        let _ = done.send(work());
    });
    match driven() {
        None => super::io::submit(job, long),
        Some(_) => {
            DEFERRED.lock().unwrap_or_else(|e| e.into_inner()).push_back(job);
            // The worker may wait in the runtime.
            if let Some(poller) = super::poll::poller() {
                poller.wake();
            }
        }
    }
    result.await.map_err(std::io::Error::other)
}

#[allow(clippy::type_complexity)]
static DEFERRED: Mutex<std::collections::VecDeque<Box<dyn FnOnce() + Send>>> =
    Mutex::new(std::collections::VecDeque::new());

/// The work that blocks the runtime gave the worker of a recorded run,
/// done now.
pub(crate) fn deferred() {
    loop {
        let Some(work) = DEFERRED.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else { return };
        work();
    }
}

/// The program ends, for the check of leaks: the work the worker of a
/// recorded run would have done between its tasks, which it does no more,
/// lets go of what it holds, as the program's stream that a read of a
/// request's body holds.
pub(crate) fn end() {
    let left = std::mem::take(&mut *DEFERRED.lock().unwrap_or_else(|e| e.into_inner()));
    if !left.is_empty() {
        super::io::close_later(super::io::letting_go(|| drop(left)));
    }
}

/// What a future gives on `runtime`, the HTTP runtime, to a thread that
/// runs no task. Never inlined: `block_on` sets the runtime's
/// thread-locals, and in a function whose task may wait and go on on
/// another thread their addresses would be taken once, for both.
#[inline(never)]
fn block_outside<T>(runtime: &'static tokio::runtime::Runtime, future: impl Future<Output = T>) -> T {
    runtime.block_on(future)
}

/// `wait`, for a call that brings something, as `io::bring`.
pub(crate) fn bring<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    if super::tasks::refused() { None } else { wait(future) }
}

/// What a future gives when the current task waits for it on the HTTP
/// runtime; `None` when the task is cancelled, which drops the future, or,
/// on a thread that runs no task, once a library's end closed the runtime.
pub(crate) fn wait<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    if current().is_null() {
        return outside(future);
    }
    // In a library, a task on the thread of its C host goes on on a worker
    // first: the spawn keeps tokio's context on the thread it runs on, a
    // thread-local that drops, which would keep the library loaded while
    // that thread lives.
    if crate::library() {
        super::tasks::leave_host_thread();
        return off_host(future);
    }
    on_task(future)
}

/// `on_task` once the task left the thread of its C host: never inlined,
/// so that the thread-locals its wait reads are those of the worker it is
/// on now (`leave_host_thread`).
#[inline(never)]
fn off_host<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    on_task(future)
}

/// `wait` on a task.
fn on_task<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    // Wakes the task when the future ends or is dropped.
    struct Done {
        wait: Option<Arc<Wait>>,
        ended: Arc<(Mutex<bool>, Condvar)>,
        virtual_clock: u32,
    }
    impl Drop for Done {
        fn drop(&mut self) {
            // The wait is let go before the task can go on (`Wait::fire`): a
            // thread of the runtime that held it on, as one that the wake
            // gives way to on a few cores does, made that wait a new one.
            if let Some(wait) = self.wait.take() {
                Wait::fire(wait, 0);
            }
            *self.ended.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            self.ended.1.notify_all();
            super::clock::host_ended(self.virtual_clock);
            super::tasks::host_work_ended();
        }
    }
    let slot = Arc::new(Mutex::new(None));
    let (waiting, ended) = (Wait::new(), Arc::new((Mutex::new(false), Condvar::new())));
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    // A virtual clock does not move while its tasks wait on the host.
    let virtual_clock = super::clock::host_begins();
    let _held = super::tasks::holds_clock(|| true);
    let done = Done { wait: Some(waiting.clone()), ended: ended.clone(), virtual_clock };
    let out = slot.clone();
    let handle = runtime().spawn(async move {
        let _done = done;
        let value = future.await;
        *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
    });
    let cancelled = waiting.block() == CANCELLED;
    if cancelled {
        handle.abort();
    }
    let mut over = ended.0.lock().unwrap_or_else(|e| e.into_inner());
    while !*over {
        // A driven runtime drops the future when this thread drives it.
        if let Some(runtime) = driven() {
            drop(over);
            drive(runtime, false, None);
            over = ended.0.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        over = ended.1.wait(over).unwrap_or_else(|e| e.into_inner());
    }
    drop(over);
    if cancelled {
        // As `io::wait_in`: what called gives back nothing (11.15).
        super::panics::start_noted();
        return None;
    }
    slot.lock().unwrap_or_else(|e| e.into_inner()).take()
}

pub(crate) fn text(s: *const Str) -> String {
    unsafe { crate::str_text(&s) }.to_owned()
}

pub(crate) fn strings(array: *mut ArrayHeader) -> Vec<String> {
    texts(array).map(str::to_owned).collect()
}

/// The texts of an array of the program's where they are, for as long as
/// the call that was given the array, which holds it.
pub(crate) fn texts<'a>(array: *mut ArrayHeader) -> impl Iterator<Item = &'a str> {
    let count = if array.is_null() { 0 } else { unsafe { (*array).len } };
    (0..count).map(move |i| unsafe { crate::str_text(&*(element(array, 8, i) as *const *const Str)) })
}

/// The roots TLS trusts: the system's, or Mozilla's when the system has
/// none, as in a minimal container.
fn roots() -> rustls::RootCertStore {
    static ROOTS: OnceLock<rustls::RootCertStore> = OnceLock::new();
    // Read once: the program would not read them again, where its recording did.
    if ROOTS.get().is_none() && super::panics::alone_cannot("reads the system's certificates") {
        return rustls::RootCertStore::empty();
    }
    ROOTS
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            if roots.is_empty() {
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            }
            roots
        })
        .clone()
}

/// A client's TLS: the roots and the authorities of `trust`, the
/// certificate and key it shows when `cert` is not empty, each a PEM's text
/// or file, and the lowest version it accepts; ALPN offers HTTP/2 first.
pub(crate) fn tls(trust: &str, cert: &str, key: &str, minimum: i64) -> Result<rustls::ClientConfig, String> {
    use super::server::{certificates, private_key, versions};
    let mut roots = roots();
    if !trust.is_empty() {
        for cert in certificates(trust, "the trusted certificates")? {
            roots.add(cert).map_err(|error| format!("the trusted certificates: {error}"))?;
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions(minimum))
        .map_err(|error| error.to_string())?
        .with_root_certificates(roots);
    let mut config = match cert.is_empty() {
        true => builder.with_no_client_auth(),
        false => builder
            .with_client_auth_cert(certificates(cert, "the certificate")?, private_key(key)?)
            .map_err(|error| error.to_string())?,
    };
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

/// A client: its connections, reused by its requests, or why it has none.
/// `redirects` is how many it follows; a connection waits `connect_ms`, or
/// forever with 0; `trust`, `cert`, `key` and `minimum` are its TLS's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_client(
    connect_ms: i64,
    redirects: i64,
    trust: *const Str,
    socket: *const Str,
    cookies: u8,
    cert: *const Str,
    key: *const Str,
    minimum: i64,
) -> *mut NativeObject {
    let made = tls(&text(trust), &text(cert), &text(key), minimum).map(|config| {
        let socket = Some(text(socket)).filter(|socket| !socket.is_empty()).map(std::path::PathBuf::from);
        let connect = (connect_ms > 0).then(|| Duration::from_millis(connect_ms as u64));
        Arc::new(super::client::Client::new(config, connect, redirects.max(0) as usize, socket, cookies != 0))
    });
    native::new(made)
}

// ---------------------------------------------------------------------------
// Request bodies
// ---------------------------------------------------------------------------

/// A stream of `std.io` that a body is read from; it holds a reference, and is given
/// to the host from here on.
pub(crate) struct Source(pub(crate) *mut StreamObject, #[allow(dead_code)] crate::pipes::Given);

unsafe impl Send for Source {}
unsafe impl Sync for Source {}

impl Source {
    /// Takes over a reference to `stream`.
    pub(crate) fn new(stream: *mut StreamObject) -> Source {
        Source(stream, crate::io::given(stream))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe { crate::io::tondo_rt_stream_release(self.0) }
    }
}

enum Body {
    Empty,
    Bytes(Bytes, String),
    Stream(Mutex<Option<Source>>, i64, String),
    Form(Mutex<Option<Form>>),
}

/// A multipart form under construction, or the first problem of a part.
type Form = Result<super::client::Form, String>;

/// An operation on a stream of `std.io`, from a future of the runtime. A pipe is tried
/// here, without a thread, and waits as the future does: one let go of while it waits, as
/// when its client goes, lets the pipe go too, and the worker of a recorded run, which does
/// what blocks, would wait for good for a pipe that only its own poll finds ready. Another
/// stream goes where what blocks does; but there, one that may wait for long, as a writer
/// of gzip over such a pipe, has a task of its own, which waits as any does.
pub(crate) async fn on_stream<T: Send + 'static>(
    source: Arc<Source>,
    mut op: impl FnMut(&mut crate::io::StreamState) -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    if !crate::io::waits_without_a_thread(source.0) {
        if driven().is_none() || !crate::io::blocks_for_long(source.0) {
            return blocking(true, move || crate::io::run(source.0, op)).await?;
        }
        let (done, result) = tokio::sync::oneshot::channel();
        super::tasks::start_apart(Box::new(move || {
            let _ = done.send(crate::io::run(source.0, op));
        }));
        return result.await.map_err(std::io::Error::other)?;
    }
    loop {
        let (result, blocked) = crate::io::attempt(source.0, &mut op);
        match blocked {
            Some(blocked) => blocked.await,
            None => return result,
        }
    }
}

/// The chunks a stream of `std.io` gives.
pub(crate) fn stream_of(
    source: Source,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(Arc::new(source), |source| async move {
        match on_stream(source.clone(), |s| s.read(64 * 1024)).await {
            Ok(Some(bytes)) => Some((Ok(Bytes::from(bytes)), source)),
            Ok(None) => None,
            Err(error) => Some((Err(error), source)),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_body_empty() -> *mut NativeObject {
    native::new(Body::Empty)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_body_bytes(
    data: *mut ArrayHeader,
    content_type: *const Str,
) -> *mut NativeObject {
    native::new(Body::Bytes(Bytes::copy_from_slice(unsafe { array_items::<u8>(data) }), text(content_type)))
}

/// A body read from a stream as it is sent; `length` is its size when
/// known, or negative.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_body_stream(
    input: *mut StreamObject,
    length: i64,
    content_type: *const Str,
) -> *mut NativeObject {
    unsafe { super::tasks::tondo_rt_handle_retain(input as *mut u8) };
    native::new(Body::Stream(Mutex::new(Some(Source::new(input))), length, text(content_type)))
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_form() -> *mut NativeObject {
    native::new(Mutex::new(Some(Ok::<_, String>(super::client::Form::default()))))
}

/// Adds a part to a form under construction, with its file name and
/// content type when given; a content type that does not parse is the
/// form's problem.
fn add_part(form: *mut NativeObject, part: super::client::Part) {
    let Some(slot) = native::get::<Mutex<Option<Form>>>(form) else { return };
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let kind = &part.content_type;
    let wrong = !kind.is_empty() && kind.parse::<mime_guess::mime::Mime>().is_err();
    if let Some(Ok(current)) = slot.as_mut() {
        match wrong {
            true => *slot = Some(Err(format!("`{kind}` is not a content type"))),
            false => current.add(part),
        }
    }
}

fn part(name: String, file_name: String, content_type: String, content: super::client::Content) -> super::client::Part {
    super::client::Part { name, file_name, content_type, content }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_form_text(form: *mut NativeObject, name: *const Str, value: *const Str) {
    let value = super::client::Content::Bytes(Bytes::from(text(value)));
    add_part(form, part(text(name), String::new(), String::new(), value));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_form_bytes(
    form: *mut NativeObject,
    name: *const Str,
    data: *mut ArrayHeader,
    file_name: *const Str,
    content_type: *const Str,
) {
    let data = super::client::Content::Bytes(Bytes::copy_from_slice(unsafe { array_items::<u8>(data) }));
    add_part(form, part(text(name), text(file_name), text(content_type), data));
}

/// Adds a file's part, read from disk as it is sent; the error when the
/// file cannot be opened, or an empty string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_form_file(
    form: *mut NativeObject,
    name: *const Str,
    path: *const Str,
    content_type: *const Str,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let path = std::path::PathBuf::from(text(path));
    let opening = path.clone();
    let opened = super::io::bring(async move {
        blocking(false, move || {
            let file = std::fs::File::open(&opening)?;
            let length = file.metadata()?.len();
            Ok::<_, std::io::Error>((file, length))
        })
        .await?
    });
    match opened {
        Some(Ok((file, length))) => {
            // Its name, and the content type of its extension, unless given.
            let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let kind = match text(content_type) {
                given if given.is_empty() => mime_guess::from_path(&path).first_or_octet_stream().to_string(),
                given => given,
            };
            let content = super::client::Content::Stream(Box::pin(read_file(file)), Some(length));
            add_part(form, part(text(name), file_name, kind, content));
            crate::strings::str_in(region, b"")
        }
        Some(Err(error)) => crate::strings::str_in(region, error.to_string().as_bytes()),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => crate::strings::str_in(region, b"the task was cancelled"),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_form_stream(
    form: *mut NativeObject,
    name: *const Str,
    input: *mut StreamObject,
    file_name: *const Str,
    content_type: *const Str,
    length: i64,
) {
    unsafe { super::tasks::tondo_rt_handle_retain(input as *mut u8) };
    let content = super::client::Content::Stream(Box::pin(stream_of(Source::new(input))), u64::try_from(length).ok());
    add_part(form, part(text(name), text(file_name), text(content_type), content));
}

/// A file's chunks, read on the runtime's pool as they are sent.
fn read_file(file: std::fs::File) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let read = blocking(false, move || {
            let mut buffer = vec![0; 64 * 1024];
            let count = std::io::Read::read(&mut file, &mut buffer)?;
            buffer.truncate(count);
            Ok::<_, std::io::Error>((file, buffer))
        })
        .await
        .and_then(|read| read);
        match read {
            Ok((_, buffer)) if buffer.is_empty() => None,
            Ok((file, buffer)) => Some((Ok(Bytes::from(buffer)), Some(file))),
            Err(error) => Some((Err(error), None)),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_body_form(form: *mut NativeObject) -> *mut NativeObject {
    let taken =
        native::get::<Mutex<Option<Form>>>(form).and_then(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).take());
    native::new(Body::Form(Mutex::new(taken)))
}

// ---------------------------------------------------------------------------
// Requests and responses
// ---------------------------------------------------------------------------

/// A response, or why there is none: its head, and its body until a
/// reader takes it.
struct Response {
    failure: Failure,
    status: u16,
    url: String,
    version: hyper::Version,
    /// As they came, until the program asks for one.
    headers: hyper::HeaderMap,
    body: Mutex<Option<super::client::Received>>,
}

impl Response {
    fn failed(kind: &'static str, message: String) -> Response {
        Response {
            failure: Mutex::new(Some((kind, message))),
            status: 0,
            url: String::new(),
            version: hyper::Version::default(),
            headers: hyper::HeaderMap::new(),
            body: Mutex::new(None),
        }
    }
}

/// Sends a request and waits for the head of its response. `headers` are
/// names and values in turn; `timeout_ms` bounds the whole exchange, or
/// nothing with 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_send(
    client: *mut NativeObject,
    method: *const Str,
    url: *const Str,
    headers: *mut ArrayHeader,
    body: *mut NativeObject,
    timeout_ms: i64,
) -> *mut NativeObject {
    if super::tasks::refused() {
        return native::new(Response::failed("protocol", "the task was cancelled".into()));
    }
    super::diagnostics::HTTP_CLIENT_REQUESTS.add(1);
    let client = match native::get::<Result<Arc<super::client::Client>, String>>(client) {
        Some(Ok(client)) => client.clone(),
        Some(Err(problem)) => return native::new(Response::failed("connect", problem.clone())),
        None => return native::new(Response::failed("protocol", "not an HTTP client".into())),
    };
    let method_text = unsafe { crate::str_text(&method) };
    let Ok(method) = hyper::Method::from_bytes(method_text.as_bytes()) else {
        return native::new(Response::failed("protocol", format!("`{method_text}` is not an HTTP method")));
    };
    // Before the body is taken: a URL that does not parse leaves a stream
    // or a form to send with another.
    let url_text = unsafe { crate::str_text(&url) };
    let url = match super::client::parse_url(url_text) {
        Ok(url) => url,
        Err(error) => return native::new(Response::failed("url", format!("{url_text}: {error}"))),
    };
    // Where they are: the program holds them until this call returns, and
    // the request ends before it does.
    let mut texts = texts(headers);
    let mut headers = Vec::with_capacity(texts.size_hint().0 / 2);
    while let (Some(name), Some(value)) = (texts.next(), texts.next()) {
        headers.push((name, value));
    }
    use super::client::Body as Sent;
    let body = match native::get::<Body>(body) {
        None | Some(Body::Empty) => Sent::Empty,
        Some(Body::Bytes(data, content_type)) => Sent::Bytes(data.clone(), content_type.clone()),
        Some(Body::Stream(source, length, content_type)) => {
            let Some(source) = source.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return native::new(Response::failed("body", "a stream body is sent once".into()));
            };
            let chunks = super::client::streamed(stream_of(source));
            Sent::Stream(chunks, u64::try_from(*length).ok(), content_type.clone())
        }
        Some(Body::Form(form)) => match form.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Ok(form)) => Sent::Form(form),
            Some(Err(problem)) => return native::new(Response::failed("body", problem)),
            None => return native::new(Response::failed("body", "a multipart body is sent once".into())),
        },
    };
    let timeout = (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms as u64));
    let request = super::client::Request { method, url, headers, body, timeout };
    // Polled by the task in place, as the server's futures are; only the
    // futures of the connections run at the workers' turns.
    let response = match super::io::wait_for(async move { client.send(request).await }) {
        None if super::panics::unwinds() => return std::ptr::null_mut(),
        None => Response::failed("protocol", "the task was cancelled".into()),
        Some(Err((kind, message))) => Response::failed(kind, message),
        Some(Ok(answer)) => Response {
            failure: Mutex::new(None),
            status: answer.status.as_u16(),
            url: answer.url,
            version: answer.version,
            headers: answer.headers,
            body: Mutex::new(Some(answer.body)),
        },
    };
    native::new(response)
}

fn response<'a>(object: *mut NativeObject) -> &'a Response {
    native::get::<Response>(object).expect("an HTTP response")
}

/// Why a request or a read of its body failed, as `kind\tmessage`, or an
/// empty string.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_failure(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let Some(slot) = failure_of(object) else { return crate::strings::str_in(region, b"") };
    let failure = slot.lock().unwrap_or_else(|e| e.into_inner());
    match failure.as_ref() {
        Some((kind, message)) => crate::strings::str_in(region, format!("{kind}\t{message}").as_bytes()),
        None => crate::strings::str_in(region, b""),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_status(object: *mut NativeObject) -> i64 {
    i64::from(response(object).status)
}

/// The status's reason phrase: `OK`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_reason(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let reason = hyper::StatusCode::from_u16(response(object).status).ok().and_then(|s| s.canonical_reason());
    crate::strings::str_in(region, reason.unwrap_or_default().as_bytes())
}

/// The URL that answered, after redirects.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_final_url(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    crate::strings::str_in(region, response(object).url.as_bytes())
}

/// The protocol's version: `HTTP/1.1`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_version(object: *mut NativeObject) -> *mut Str {
    super::server::version_text(response(object).version)
}

/// The values of a header, by its name in any case.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_header(
    object: *mut NativeObject,
    name: *const Str,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let values = response(object).headers.get_all(text(name).as_str());
    crate::arrays::texts_array_in(region, || values.iter().map(|value| value.as_bytes()))
}

/// The headers' names, lowercase, and values in turn.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_headers(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let headers = &response(object).headers;
    let pairs = || headers.iter().flat_map(|(name, value)| [name.as_str().as_bytes(), value.as_bytes()]);
    crate::arrays::texts_array_in(region, pairs)
}

/// Why a second read of a response's body has nothing.
const ALREADY_READ: &str = "it was already read, and a response's body is read once: keep what the first \
    read gave, as `let text = response.text()?`, and read that again, as `text.lines()`";

/// The whole body; on a failure, what was read and the failure recorded.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_read_all(
    object: *mut NativeObject,
    most: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    if super::tasks::refused() {
        return crate::arrays::byte_array_in(region, &[]);
    }
    let response = response(object);
    let taken = response.body.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(body) = taken.map(|body| body.bounded(most.max(0) as u64)) else {
        *response.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(("body", ALREADY_READ.into()));
        return crate::arrays::byte_array_in(region, &[]);
    };
    match super::io::wait_for(async move { body.all().await }) {
        Some(Ok(bytes)) => crate::arrays::byte_array_in(region, &bytes),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        outcome => {
            let failure = match outcome {
                Some(Err(("too large", _))) => ("too large", most.max(0).to_string()),
                Some(Err(failure)) => failure,
                _ => ("protocol", "the task was cancelled".into()),
            };
            *response.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(failure);
            crate::arrays::byte_array_in(region, &[])
        }
    }
}

/// A response's body as the host of a stream: chunks as they arrive, read
/// on the task that reads the stream, which waits for them with the task,
/// not a thread.
struct Chunks {
    body: crate::io::Arriving<Option<super::client::Received>>,
    chunk: Bytes,
    /// Whether another read took the body before this one.
    taken: bool,
    /// Whether to give the body's Windows-1252 as UTF-8.
    windows_1252: bool,
    waiting: bool,
}

/// The body's chunks, until its end, when the body is let go.
impl crate::io::Pieces for Option<super::client::Received> {
    type Piece = Result<Option<Bytes>, super::client::Failure>;

    fn poll_piece(&mut self, context: &mut std::task::Context<'_>) -> std::task::Poll<Self::Piece> {
        let Some(body) = self.as_mut() else { return std::task::Poll::Ready(Ok(None)) };
        let chunk = std::task::ready!(body.poll_chunk(context));
        if matches!(chunk, Ok(None)) {
            *self = None;
        }
        std::task::Poll::Ready(chunk)
    }

    fn size(piece: &Self::Piece) -> Option<usize> {
        match piece {
            Ok(Some(chunk)) => Some(chunk.len()),
            Ok(None) => Some(0),
            Err(_) => None,
        }
    }

    fn rest(&self) -> Option<usize> {
        self.as_ref().map_or(Some(0), super::client::Received::left)
    }
}

impl Host for Chunks {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.taken {
            return Err(std::io::Error::other(ALREADY_READ));
        }
        while self.chunk.is_empty() {
            match self.body.take(&mut self.waiting)? {
                Ok(Some(chunk)) if self.windows_1252 => self.chunk = windows_1252(&chunk).into_bytes().into(),
                Ok(Some(chunk)) => self.chunk = chunk,
                Ok(None) => return Ok(0),
                // `json()`, which gave the bound, asks `passed` and says it.
                Err(failure) if failure.0 == "too large" => {
                    return Err(std::io::Error::other("the body is larger than its bound"));
                }
                Err((_, message)) => return Err(std::io::Error::other(message)),
            }
        }
        let count = buffer.len().min(self.chunk.len());
        buffer[..count].copy_from_slice(&self.chunk[..count]);
        self.chunk.advance(count);
        Ok(count)
    }

    fn passed(&self) -> bool {
        self.body.look(|body, _| body.as_ref().is_some_and(super::client::Received::passed))
    }

    fn left(&self) -> Option<usize> {
        if self.windows_1252 || self.taken {
            return None;
        }
        Some(self.chunk.len() + self.body.left()?)
    }

    fn blocked(&mut self) -> Option<crate::io::Ready> {
        std::mem::take(&mut self.waiting).then(|| self.body.ready())
    }

    fn in_runtime(&self) -> bool {
        true
    }
}

/// Whether a stream of a response's body went past its bound, as `json()`
/// asks after a decoding that failed.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_body_passed(stream: *mut StreamObject) -> u8 {
    u8::from(crate::io::passed(stream))
}

/// The body as a stream of `std.io`, read as the program asks, in UTF-8
/// when it is Windows-1252; one that fails when another read already took
/// it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_body(object: *mut NativeObject, windows_1252: u8, most: i64) -> *mut StreamObject {
    if super::panics::alone_cannot("uses an open file or connection") {
        return crate::io::closed_stream();
    }
    let response = response(object);
    let taken = response.body.lock().unwrap_or_else(|e| e.into_inner()).take();
    let body = taken.map(|body| body.bounded(most.max(0) as u64));
    let taken = body.is_none();
    if taken {
        *response.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(("body", ALREADY_READ.into()));
    }
    let chunks = Chunks {
        body: crate::io::Arriving::Alone(body),
        chunk: Bytes::new(),
        taken,
        windows_1252: windows_1252 != 0,
        waiting: false,
    };
    crate::io::stream(Box::new(chunks), Mode::Ready, false)
}

/// Windows-1252 as text, as browsers read the labels of Latin-1 and ASCII
/// too: Latin-1 but for its own characters from 0x80 to 0x9F.
fn windows_1252(bytes: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘',
        '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    bytes.iter().map(|&b| if (0x80..0xa0).contains(&b) { HIGH[usize::from(b - 0x80)] } else { char::from(b) }).collect()
}

/// Bytes of Windows-1252 as text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_windows_1252(
    data: *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> *mut Str {
    crate::strings::str_in(region, windows_1252(unsafe { array_items::<u8>(data) }).as_bytes())
}

// ---------------------------------------------------------------------------
// WebSockets
// ---------------------------------------------------------------------------

type Frame = tokio_tungstenite::tungstenite::Message;
type FrameSink =
    std::pin::Pin<Box<dyn futures_util::Sink<Frame, Error = tokio_tungstenite::tungstenite::Error> + Send>>;
type FrameStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Frame, tokio_tungstenite::tungstenite::Error>> + Send>>;
pub(crate) type Failure = Mutex<Option<(&'static str, String)>>;

/// A WebSocket's halves, each behind its own lock: one task can send while
/// another receives.
pub(crate) struct Socket {
    pub(crate) failure: Failure,
    sink: Option<Arc<tokio::sync::Mutex<FrameSink>>>,
    stream: Option<Arc<tokio::sync::Mutex<FrameStream>>>,
    /// For one a server accepted, that the server counts it, until its
    /// handler ends.
    pub(crate) served: Mutex<Option<super::server::Counted>>,
}

/// Where a socket keeps that its server counts it.
pub(crate) fn served<'a>(socket: *mut NativeObject) -> Option<&'a Mutex<Option<super::server::Counted>>> {
    native::get::<Socket>(socket).map(|socket| &socket.served)
}

impl Socket {
    pub(crate) fn failed(kind: &'static str, message: String) -> Socket {
        Socket { failure: Mutex::new(Some((kind, message))), sink: None, stream: None, served: Mutex::default() }
    }
}

/// The socket of a connection a client opened or a server accepted.
pub(crate) fn socket<S>(connection: tokio_tungstenite::WebSocketStream<S>) -> Socket
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use futures_util::StreamExt;
    let (sink, stream) = connection.split();
    Socket {
        failure: Mutex::new(None),
        sink: Some(Arc::new(tokio::sync::Mutex::new(Box::pin(sink)))),
        stream: Some(Arc::new(tokio::sync::Mutex::new(Box::pin(stream)))),
        served: Mutex::default(),
    }
}

/// A message received: text (0), binary (1) or the end (2), or a failure.
struct Received {
    failure: Failure,
    kind: i64,
    text: String,
    data: Vec<u8>,
}

/// Where an object of this module keeps its failure.
fn failure_of<'a>(object: *mut NativeObject) -> Option<&'a Failure> {
    native::get::<Response>(object)
        .map(|r| &r.failure)
        .or_else(|| native::get::<Socket>(object).map(|s| &s.failure))
        .or_else(|| native::get::<Received>(object).map(|r| &r.failure))
        .or_else(|| super::server::failure_of(object))
}

fn ws_failure(error: tokio_tungstenite::tungstenite::Error) -> (&'static str, String) {
    use tokio_tungstenite::tungstenite::Error;
    let kind = match &error {
        Error::Url(_) => "url",
        Error::Io(_) | Error::Tls(_) => "connect",
        _ => "protocol",
    };
    (kind, error.to_string())
}

/// Opens a WebSocket (RFC 6455) with the headers, names and values in
/// turn; the handshake waits `timeout_ms`, or forever with 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_ws_connect(
    url: *const Str,
    headers: *mut ArrayHeader,
    timeout_ms: i64,
) -> *mut NativeObject {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
    let failed = |kind: &'static str, message: String| native::new(Socket::failed(kind, message));
    let url = unsafe { crate::str_text(&url) };
    let parsed = match super::client::parse_url(url) {
        Ok(parsed) => parsed,
        Err(error) => return failed("url", error),
    };
    // Keep an ASCII request target as written. The handshake needs
    // the ASCII spelling of an international host.
    let target = if url.is_ascii() { url } else { parsed.as_str() };
    let mut request = match target.into_client_request() {
        Ok(request) => request,
        Err(error) => return failed("url", error.to_string()),
    };
    for pair in strings(headers).chunks(2) {
        if let [name, value] = pair {
            match (HeaderName::try_from(name.as_str()), HeaderValue::try_from(value.as_str())) {
                (Ok(name), Ok(value)) => {
                    request.headers_mut().insert(name, value);
                }
                _ => return failed("protocol", format!("`{name}: {value}` is not a header")),
            }
        }
    }
    // The WebSocket handshake is HTTP/1.1.
    let mut config = match tls("", "", "", 12) {
        Ok(config) => config,
        Err(problem) => return failed("connect", problem),
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let connector = tokio_tungstenite::Connector::Rustls(Arc::new(config));
    // Connected as `std.net` connects, which looks the host up on the
    // worker of a recorded run.
    let connecting = async move {
        use tokio_tungstenite::tungstenite::Error;
        let uri = request.uri();
        let host = uri.host().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_string();
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("wss") { 443 } else { 80 });
        let mut last = std::io::Error::other(format!("{host} has no address"));
        let mut connected = None;
        for address in crate::net::addresses(&host, port).await.map_err(Error::Io)? {
            match tokio::net::TcpStream::connect(address).await {
                Ok(socket) => {
                    // Each message goes at once, not once the one before was
                    // acknowledged, as every other connection's does.
                    let _ = socket.set_nodelay(true);
                    connected = Some(socket);
                    break;
                }
                Err(error) => last = error,
            }
        }
        let socket = connected.ok_or(Error::Io(last))?;
        tokio_tungstenite::client_async_tls_with_config(request, socket, None, Some(connector)).await
    };
    let outcome = bring(async move {
        match timeout_ms {
            0 => connecting.await.map_err(ws_failure),
            limit => match tokio::time::timeout(Duration::from_millis(limit.max(0) as u64), connecting).await {
                Ok(connected) => connected.map_err(ws_failure),
                Err(_) => Err(("timeout", "the handshake timed out".into())),
            },
        }
    });
    match outcome {
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => failed("protocol", "the task was cancelled".into()),
        Some(Err((kind, message))) => failed(kind, message),
        Some(Ok((connection, _))) => native::new(socket(connection)),
    }
}

/// Sends a text or, with `binary`, a binary message; the error, or an
/// empty string. Tried where the task is, so that a cancelled one sends what
/// there is room for, as the write of a connection does (11.15).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_ws_send(
    socket: *mut NativeObject,
    binary: u8,
    message: *const Str,
    data: *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> *mut Str {
    use futures_util::SinkExt;
    let Some(sink) = native::get::<Socket>(socket).and_then(|s| s.sink.clone()) else {
        return crate::strings::str_in(region, b"not an open WebSocket");
    };
    let frame = if binary != 0 {
        Frame::Binary(unsafe { array_items::<u8>(data) }.to_vec().into())
    } else {
        Frame::Text(text(message).into())
    };
    match super::io::wait_for(async move { sink.lock().await.send(frame).await }) {
        Some(Ok(())) => crate::strings::str_in(region, b""),
        Some(Err(error)) => crate::strings::str_in(region, error.to_string().as_bytes()),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => crate::strings::str_in(region, b"the task was cancelled"),
    }
}

/// The next text or binary message; pings are answered and skipped, and a
/// close is the end. So is the stop of the server that accepted the socket,
/// once what had come is given: the messages are asked for first.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_ws_receive(socket: *mut NativeObject) -> *mut NativeObject {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Error;
    let received =
        |kind: i64, text: String, data: Vec<u8>| native::new(Received { failure: Mutex::new(None), kind, text, data });
    let Some(stream) = native::get::<Socket>(socket).and_then(|s| s.stream.clone()) else {
        return received(2, String::new(), Vec::new());
    };
    let stops = super::server::stops(socket);
    let outcome = bring(async move {
        let mut stream = stream.lock().await;
        let mut stops = std::pin::pin!(stops);
        loop {
            let next = tokio::select! {
                biased;
                next = stream.next() => next,
                _ = &mut stops => None,
            };
            match next {
                Some(Ok(Frame::Text(text))) => return Ok((0, text.to_string(), Vec::new())),
                Some(Ok(Frame::Binary(data))) => return Ok((1, String::new(), data.to_vec())),
                Some(Ok(Frame::Close(_))) | None => return Ok((2, String::new(), Vec::new())),
                Some(Err(Error::ConnectionClosed | Error::AlreadyClosed)) => return Ok((2, String::new(), Vec::new())),
                Some(Err(error)) => return Err(ws_failure(error)),
                Some(Ok(_)) => {}
            }
        }
    });
    if outcome.is_none() && super::panics::unwinds() {
        return std::ptr::null_mut();
    }
    match outcome {
        Some(Ok((kind, text, data))) => received(kind, text, data),
        failed => {
            let failure = match failed {
                Some(Err(failure)) => failure,
                _ => ("protocol", "the task was cancelled".into()),
            };
            native::new(Received { failure: Mutex::new(Some(failure)), kind: 2, text: String::new(), data: Vec::new() })
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_ws_kind(received: *mut NativeObject) -> i64 {
    native::get::<Received>(received).map_or(2, |r| r.kind)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_ws_text(received: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    crate::strings::str_in(region, native::get::<Received>(received).map_or("", |r| r.text.as_str()).as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_ws_data(
    received: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, native::get::<Received>(received).map_or(&[][..], |r| r.data.as_slice()))
}

/// Closes a WebSocket, telling the other side, with the code 1001, `going
/// away`, from a server that stops; the error, or an empty string.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_ws_close(socket: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    use futures_util::SinkExt;
    let Some(sink) = native::get::<Socket>(socket).and_then(|s| s.sink.clone()) else {
        return crate::strings::str_in(region, b"");
    };
    let stopping = super::server::stopping(socket);
    let closed = super::io::wait_for(async move {
        let mut sink = sink.lock().await;
        if stopping {
            use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
            // Refused where a Close went or came already: `close` ends that.
            let away = CloseFrame { code: CloseCode::Away, reason: "".into() };
            let _ = sink.send(Frame::Close(Some(away))).await;
        }
        sink.close().await
    });
    match closed {
        Some(Ok(())) | Some(Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed)) => {
            crate::strings::str_in(region, b"")
        }
        Some(Err(error)) => crate::strings::str_in(region, error.to_string().as_bytes()),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => crate::strings::str_in(region, b"the task was cancelled"),
    }
}

#[cfg(test)]
mod tests {
    /// A chunk of a response's body counts its bytes in what is left of the
    /// body; its end and a failure count none.
    #[test]
    fn a_chunk_counts_its_bytes() {
        use crate::io::Pieces;
        type Body = Option<crate::client::Received>;
        assert_eq!(Body::size(&Ok(Some(bytes::Bytes::from_static(b"hello")))), Some(5));
        assert_eq!(Body::size(&Ok(None)), Some(0));
        assert_eq!(Body::size(&Err(("body", String::new()))), None);
    }

    /// A library's end frees the runtime of HTTP on a thread of its own, as
    /// tokio keeps thread-locals that drop where it waits; when the system
    /// gives none for a second, on its own thread, after saying so, rather
    /// than end the host: the runtime drops there, with what its tasks
    /// hold. Freed once, a second stop asks for nothing. The
    /// runtime and the system's threads are the process's, so it runs alone
    /// in a process of its own.
    #[test]
    fn a_stop_the_system_gives_no_thread_frees_the_runtime_itself() {
        use std::sync::atomic::Ordering::SeqCst;
        if !crate::passes_alone(
            "http::tests::a_stop_the_system_gives_no_thread_frees_the_runtime_itself",
            Some("its runtime of HTTP ends on the thread that ends it"),
        ) {
            return;
        }
        let refusals = &crate::tasks::THREADS_REFUSALS;
        // What a task of the runtime holds, let go of as the runtime drops.
        struct Held(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.store(true, SeqCst);
            }
        }
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let held = Held(dropped.clone());
        super::runtime().spawn(async move {
            let _held = held;
            std::future::pending::<()>().await
        });
        crate::tasks::THREADS_REFUSED.store(true, SeqCst);
        crate::tasks::asks_again_until_the_end_waited(super::stop);
        assert!(super::RUNTIME.load(SeqCst).is_null(), "the runtime was not freed");
        assert!(dropped.load(SeqCst), "the runtime was not dropped");
        let after = refusals.load(SeqCst);
        super::stop();
        assert_eq!(refusals.load(SeqCst), after, "a second stop asked for a thread");
        crate::tasks::THREADS_REFUSED.store(false, SeqCst);
    }

    /// At a library's end the runtime of HTTP closes to the threads that
    /// run no task: one that waits in it stops, the close waits for it to
    /// leave, and none is let in after, until the library starts again. A
    /// program's use is never refused.
    #[test]
    fn a_closed_runtime_ends_its_waits_and_lets_none_in() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let bound = Duration::from_secs(10);
        let (began, beginning) = channel();
        let (gave, given) = channel();
        let waiter = std::thread::spawn(move || {
            let value = super::outside_in(true, async {
                let _ = began.send(());
                std::future::pending::<i32>().await
            });
            let _ = gave.send(value);
        });
        beginning.recv_timeout(bound).expect("the wait did not begin within 10 s");
        let (closed, closing) = channel();
        std::thread::spawn(move || {
            super::close();
            let _ = closed.send(());
        });
        closing.recv_timeout(bound).expect("the close did not return within 10 s");
        assert_eq!(given.recv_timeout(bound), Ok(None), "the wait did not end with the close");
        waiter.join().unwrap();
        assert!(super::using_in(true).is_none(), "a user was let in after the close");
        assert_eq!(super::outside_in(true, async { 1 }), None, "a wait began after the close");
        assert!(super::using_in(false).is_some(), "a program's use was refused");
        super::open();
        assert_eq!(super::outside_in(true, async { 1 }), Some(1), "the runtime did not open again");
    }
}
