//! The server of `std.http` (standard library 14.24): its sockets are the
//! workers' poller's, and hyper runs on each connection, over TLS with a
//! certificate, polled by the workers at their turns, with no hop to
//! tokio's threads (docs/speed.md, H2). A task of the program accepts the
//! connections, and one for each connection takes its requests: it answers
//! one of HTTP/1 itself, and gives one of HTTP/2 a task of its own. Files go
//! out with ranges, so a download can resume, and uploads go to disk as they
//! arrive.

use super::confined::{self, Beside, Root};
use super::http::{Failure, Source, blocking, bring, runtime, socket, stream_of, strings, text, texts, wait};
use super::native::{self, NativeObject};
use super::net::{Polled, Wire};
use super::poll::{Direction, Registered};
use super::{ArrayHeader, Kept, Str, str_new};
use crate::array_items;
use crate::io::{Host, Mode, StreamObject};
use bytes::{Buf, Bytes};
use cap_std::fs::Dir;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::sync::{oneshot, watch};

/// A reply's body as hyper sends it, as the client sends a request's.
type Body = super::client::Outgoing;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct Server {
    failure: Failure,
    address: String,
    /// Until it stops: then the port is free for another.
    listening: Mutex<Option<Listening>>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    limits: Limits,
    life: Option<Arc<Life>>,
    /// The file of a server on a Unix socket, which goes when it stops: once,
    /// as another server may take the path from then on.
    socket: Mutex<Option<String>>,
}

/// Where a server is in its life, and how many connections it has open, a
/// WebSocket counting until its handler ends.
struct Life {
    phase: watch::Sender<Phase>,
    open: watch::Sender<usize>,
    /// The tasks that run the handlers of its WebSockets, by their numbers.
    talking: Mutex<Vec<u64>>,
}

impl Life {
    /// The grace passed: what is left closes as it is, and as a connection
    /// that closes cancels the task that answers its request, so does this
    /// the handlers of WebSockets, whose connections are theirs.
    fn close(&self) {
        self.phase.send_replace(Phase::Closed);
        let talking = std::mem::take(&mut *lock(&self.talking));
        for task in talking {
            super::tasks::cancel_by_id(task);
        }
    }
}

/// Serving; after `stop`, draining, as its connections end the requests
/// they have and close; and closed, once they all did or its grace passed.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Serving,
    Draining,
    Closed,
}

/// A connection the server counts while it is open.
pub(crate) struct Counted(Arc<Life>);

impl Counted {
    fn new(life: Arc<Life>) -> Counted {
        life.open.send_modify(|open| *open += 1);
        Counted(life)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.open.send_modify(|open| *open -= 1);
    }
}

impl Server {
    fn remove_socket(&self) {
        if let Some(path) = lock(&self.socket).take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.remove_socket();
    }
}

/// What a server accepts connections on, polled by the workers: a TCP
/// port or a Unix socket.
enum Listening {
    Tcp(Registered<mio::net::TcpListener>),
    Unix(Registered<mio::net::UnixListener>),
}

/// A connection a server accepted, its descriptor, and who it is from.
struct Accepted {
    stream: Box<dyn Connected>,
    socket: std::os::fd::RawFd,
    remote: String,
}

/// A connection a server accepted, of either kind.
trait Connected: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static> Connected for T {}

impl Listening {
    /// The next connection, and who it is from.
    fn poll_accept(&self, context: &mut Context<'_>) -> Poll<std::io::Result<Accepted>> {
        match self {
            Listening::Tcp(listener) => {
                listener.poll_attempt(context, Direction::Read, super::net::accept_tcp).map(|accepted| {
                    let (stream, remote) = accepted?;
                    // A reply goes out as it is written, as Go's server
                    // sends it: Nagle's wait, with the client's delayed
                    // acknowledgment, held small writes for tens of ms.
                    let _ = stream.set_nodelay(true);
                    on_poller(stream, remote.to_string())
                })
            }
            Listening::Unix(listener) => listener
                .poll_attempt(context, Direction::Read, |listener| listener.accept())
                .map(|accepted| on_poller(accepted?.0, String::new())),
        }
    }
}

/// A connection accepted, on the workers' poller.
fn on_poller<S: Wire + Unpin + std::os::fd::AsRawFd>(stream: S, remote: String) -> std::io::Result<Accepted> {
    let socket = stream.as_raw_fd();
    Ok(Accepted { stream: Box::new(Polled::new(stream)?), socket, remote })
}

/// How many bytes written to a socket the other side's machine does not have yet,
/// or 0 where the system does not say. Of a Unix socket Linux counts the memory
/// they take.
fn undelivered(socket: std::os::fd::RawFd) -> u64 {
    let mut count: libc::c_int = 0;
    #[cfg(target_os = "linux")]
    let asked = unsafe { libc::ioctl(socket, libc::TIOCOUTQ, &mut count) };
    #[cfg(target_os = "macos")]
    let asked = unsafe {
        let mut size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        libc::getsockopt(socket, libc::SOL_SOCKET, libc::SO_NWRITE, (&raw mut count).cast(), &mut size)
    };
    if asked == 0 { count.max(0) as u64 } else { 0 }
}

/// What a server allows each client (`http.ServerLimits`): the bytes of a
/// request's body and of its head, the time to send a head, which also
/// ends a connection kept open without a request, and the longest a body
/// may stop arriving, and a client stop taking a reply.
#[derive(Clone, Copy)]
struct Limits {
    body: usize,
    head: usize,
    head_timeout: std::time::Duration,
    body_timeout: std::time::Duration,
    reply_timeout: std::time::Duration,
}

impl Limits {
    fn of(body: i64, head: i64, timeouts: [i64; 3]) -> Limits {
        let millis = |ms: i64| std::time::Duration::from_millis(ms.max(1) as u64);
        Limits {
            body: body.max(0) as usize,
            // hyper reads a head in a buffer of at least 8 KiB.
            head: head.max(8192) as usize,
            head_timeout: millis(timeouts[0]),
            body_timeout: millis(timeouts[1]),
            reply_timeout: millis(timeouts[2]),
        }
    }
}

/// A request's body that fails when none of it arrives for `idle`
/// (`http.ServerLimits.bodyTimeout`), and marks its request `stalled`, or
/// `exceeded` when more than `left` arrives. One that goes past that is read
/// on as it is dropped (`read_on`).
struct Idle {
    /// None once dropped.
    inner: Option<Incoming>,
    left: usize,
    idle: std::time::Duration,
    sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    answering: Arc<Answering>,
}

impl hyper::body::Body for Idle {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        use std::future::Future;
        use std::task::Poll;
        let this = &mut *self;
        let idle = this.idle;
        let stalled = || {
            format!(
                "the body stopped arriving for {idle:?}, longer than this server waits (`ServerLimits.bodyTimeout`)"
            )
            .into()
        };
        // A body that stalled stays so: a read after the one that failed,
        // as another task's, fails at once rather than wait as long again.
        if this.answering.stalled.load(std::sync::atomic::Ordering::Acquire) {
            return Poll::Ready(Some(Err(stalled())));
        }
        let Some(inner) = &mut this.inner else { return Poll::Ready(None) };
        match std::pin::Pin::new(inner).poll_frame(cx) {
            Poll::Ready(frame) => {
                this.sleep = None;
                if let Some(Ok(frame)) = &frame {
                    match this.left.checked_sub(frame.data_ref().map_or(0, Bytes::len)) {
                        Some(left) => this.left = left,
                        // `Limited` refuses the frame.
                        None => this.answering.exceeded.store(true, std::sync::atomic::Ordering::Release),
                    }
                }
                Poll::Ready(frame.map(|frame| frame.map_err(Into::into)))
            }
            Poll::Pending => {
                let sleep = this.sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
                match sleep.as_mut().poll(cx) {
                    Poll::Ready(()) => {
                        this.sleep = None;
                        this.answering.stalled.store(true, std::sync::atomic::Ordering::Release);
                        Poll::Ready(Some(Err(stalled())))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(hyper::body::Body::is_end_stream)
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.as_ref().map(hyper::body::Body::size_hint).unwrap_or_default()
    }
}

impl Drop for Idle {
    fn drop(&mut self) {
        if self.answering.exceeded.load(std::sync::atomic::Ordering::Acquire)
            && let Some(body) = self.inner.take()
        {
            read_on(body, &self.answering, self.idle);
        }
    }
}

/// What of the replies of a connection of HTTP/2 is still in its server's hands:
/// each body, and each piece that hyper took of one, holds it until the socket
/// has it all.
struct Going(Arc<Rested>);

/// When a connection last had nothing more to send, in milliseconds from when it
/// began.
struct Rested {
    began: tokio::time::Instant,
    at: std::sync::atomic::AtomicU64,
}

impl Rested {
    fn now(&self) {
        self.at.fetch_max(self.began.elapsed().as_millis() as u64, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        // The last, beside the connection's own: the clock is read once a reply,
        // and not for each message of a stream.
        if Arc::strong_count(&self.0) == 2 {
            self.0.now();
        }
    }
}

/// The body of a reply as hyper sends it, which is in progress, over HTTP/2, until
/// its last piece left.
struct Sent {
    body: Body,
    going: Option<Going>,
}

impl hyper::body::Body for Sent {
    type Data = Piece;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Piece>, std::io::Error>>> {
        let frame = std::task::ready!(Pin::new(&mut self.body).poll_frame(context));
        let piece = |bytes| Piece { bytes, _going: self.going.as_ref().map(|going| Going(going.0.clone())) };
        Poll::Ready(frame.map(|frame| frame.map(|frame| frame.map_data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}

/// Bytes of a reply, which h2 drops once the socket has them all.
struct Piece {
    bytes: Bytes,
    _going: Option<Going>,
}

impl bytes::Buf for Piece {
    fn remaining(&self) -> usize {
        self.bytes.len()
    }

    fn chunk(&self) -> &[u8] {
        &self.bytes
    }

    fn advance(&mut self, count: usize) {
        bytes::Buf::advance(&mut self.bytes, count);
    }
}

/// A connection whose writes fail when the client takes none of the reply
/// for `idle` (`http.ServerLimits.replyTimeout`): hyper then closes it, and the
/// handler's task is cancelled as for a client gone.
///
/// One of HTTP/2 told to close shuts its side, and then waits until its client closes
/// its own: what the client says as it reads its last reply, were the socket closed by
/// then, would have the system drop the end of it, and a client whose writes fail may
/// leave what it had yet to read. `unanswered` says for how long. A server that stops
/// waits only for one that replied since: any other's client has all that was sent, as
/// it answered the PING.
struct Unhurried<S> {
    inner: S,
    idle: std::time::Duration,
    sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    exchange: std::sync::Weak<Exchange>,
    /// Whether its side is shut, and it waits for its client's.
    shut: bool,
    stopping: watch::Receiver<Phase>,
}

impl<S> Unhurried<S> {
    fn waited<T>(
        &mut self,
        cx: &mut std::task::Context<'_>,
        polled: std::task::Poll<std::io::Result<T>>,
    ) -> std::task::Poll<std::io::Result<T>> {
        use std::future::Future;
        use std::task::Poll;
        match polled {
            Poll::Ready(done) => {
                self.sleep = None;
                Poll::Ready(done)
            }
            Poll::Pending => {
                let idle = self.idle;
                let sleep = self.sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
                match sleep.as_mut().poll(cx) {
                    Poll::Ready(()) => {
                        self.sleep = None;
                        Poll::Ready(Err(std::io::ErrorKind::TimedOut.into()))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Unhurried<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Unhurried<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let polled = std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        self.waited(cx, polled)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let polled = std::pin::Pin::new(&mut self.inner).poll_flush(cx);
        self.waited(cx, polled)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if !self.shut {
            std::task::ready!(std::pin::Pin::new(&mut self.inner).poll_shutdown(cx))?;
            self.shut = true;
        }
        // Asked at each turn, as `serving` takes one when the server stops.
        let stops = *self.stopping.borrow() != Phase::Serving;
        if !self.exchange.upgrade().is_some_and(|exchange| exchange.lingers(stops)) {
            return Poll::Ready(Ok(()));
        }
        // What it still says is for nobody. A client that never stops leaves its
        // turn to the others.
        for _ in 0..16 {
            let mut some = [0; 1024];
            let mut said = tokio::io::ReadBuf::new(&mut some);
            let read = std::task::ready!(std::pin::Pin::new(&mut self.inner).poll_read(cx, &mut said));
            if read.is_err() || said.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    fn poll_write_vectored(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let polled = std::pin::Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.waited(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// Who answers a request: the task, which goes on only while its client
/// waits, the status of the response once it went out, and whether the
/// client is gone; and of its body, which the reading of it shares, whether
/// it went past its limit or stopped arriving for longer than the server
/// allows.
#[derive(Default)]
struct Answering {
    /// The server's phase, for a request of HTTP/1, whose body `read_on` may
    /// read.
    phase: Option<watch::Receiver<Phase>>,
    task: std::sync::atomic::AtomicU64,
    /// 0 until the response went out. The status, rather than a flag, is
    /// the same one store, and what an access log reads (`App.accessLog`).
    sent: std::sync::atomic::AtomicU16,
    gone: std::sync::atomic::AtomicBool,
    exceeded: std::sync::atomic::AtomicBool,
    stalled: std::sync::atomic::AtomicBool,
}

impl Answering {
    /// Cancels the task when its client went away before the response.
    /// Both the task, when it starts, and the request's future, when it
    /// ends, call it, so the second does it even if the client left while
    /// the request waited for a task.
    fn cancel_if_gone(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let task = self.task.load(SeqCst);
        if task != 0 && self.gone.load(SeqCst) && self.sent.load(SeqCst) == 0 {
            super::tasks::cancel_by_id(task);
        }
    }
}

/// Marks the client of a request gone when hyper drops the request's
/// future: after the response, or when the client went away first.
struct Abandoned(Arc<Answering>);

impl Drop for Abandoned {
    fn drop(&mut self) {
        self.0.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.cancel_if_gone();
    }
}

/// A request waiting for its response; `open` is false for the mark that
/// the server stopped.
struct Request {
    failure: Failure,
    open: bool,
    /// While a dump would show it.
    flight: Option<super::diagnostics::Flown>,
    /// Its head as hyper read it, which the program reads a part at a time,
    /// made into its texts only when it asks (docs/speed.md, H1).
    method: hyper::Method,
    uri: hyper::Uri,
    version: hyper::Version,
    headers: hyper::HeaderMap,
    /// Its connection's, one for all its requests.
    remote: Arc<str>,
    /// Whether it came over TLS.
    secure: bool,
    /// The DER of the certificate the client showed, if it showed one.
    client: Arc<Vec<u8>>,
    body: Mutex<Option<Incoming>>,
    /// Whether the body was taken to be read, which happens once.
    taken: std::sync::atomic::AtomicBool,
    /// The bytes its body may have, which the program may change before
    /// it reads it; whether a reading went past them is `answering`'s.
    limit: std::sync::atomic::AtomicUsize,
    /// The longest its body may stop arriving; whether it did is
    /// `answering`'s.
    body_timeout: std::time::Duration,
    reply: Mutex<Option<oneshot::Sender<hyper::Response<Body>>>>,
    /// The connection to be, of a request for a WebSocket, which the server
    /// counts from here until another answer: the one that brought it ends at
    /// the upgrade.
    upgrade: Mutex<Option<(hyper::upgrade::OnUpgrade, Counted)>>,
    answering: Arc<Answering>,
    /// Whether the task that took it answers it itself.
    in_turn: bool,
}

impl Request {
    fn closed() -> Request {
        Request {
            flight: None,
            failure: Mutex::new(None),
            open: false,
            method: hyper::Method::GET,
            uri: hyper::Uri::default(),
            version: hyper::Version::default(),
            headers: hyper::HeaderMap::new(),
            remote: Arc::from(""),
            secure: false,
            client: Arc::default(),
            body: Mutex::new(None),
            taken: Default::default(),
            limit: Default::default(),
            body_timeout: std::time::Duration::MAX,
            reply: Mutex::new(None),
            upgrade: Mutex::new(None),
            answering: Arc::default(),
            in_turn: false,
        }
    }

    /// The body, once, held to its limit and its time.
    fn take_body(&self) -> Option<http_body_util::Limited<Idle>> {
        let limit = self.limit.load(std::sync::atomic::Ordering::Acquire);
        self.taken.store(true, std::sync::atomic::Ordering::Release);
        lock(&self.body).take().map(|body| {
            let idle = Idle {
                inner: Some(body),
                left: limit,
                idle: self.body_timeout,
                sleep: None,
                answering: self.answering.clone(),
            };
            http_body_util::Limited::new(idle, limit)
        })
    }

    /// Whether the length the client gave the body is past its limit.
    fn past_limit(&self) -> bool {
        let limit = self.limit.load(std::sync::atomic::Ordering::Acquire) as u64;
        lock(&self.body).as_ref().is_some_and(|body| hyper::body::Body::size_hint(body).lower() > limit)
    }

    /// The first value of a header, by its lowercase name.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
    }

    fn send(&self, response: hyper::Response<Body>) {
        if crate::panics::alone_cannot("answers a request") {
            return;
        }
        // Answered otherwise than by `accept_websocket`, which took this, it
        // opens no WebSocket for the server to wait for, whoever keeps it.
        drop(lock(&self.upgrade).take());
        self.answering.sent.store(response.status().as_u16(), std::sync::atomic::Ordering::SeqCst);
        if let Some(reply) = lock(&self.reply).take() {
            let _ = reply.send(response);
        }
    }
}

/// How much of a body that the program did not read the server reads
/// after it, as Go's does.
const UNREAD_BODY: usize = 256 * 1024;

/// How much it reads of one past its limit, and for how long at
/// the most, whose client may send it whole before it reads the answer: a
/// bound for what a client can make the server read for nothing. nginx and
/// Apache bound only the time, at 30 seconds too.
const REFUSED_BODY: (usize, std::time::Duration) = (64 * 1024 * 1024, std::time::Duration::from_secs(30));

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(body) = self.body.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            read_on(body, &self.answering, self.body_timeout);
        }
    }
}

/// Reads on a body of HTTP/1 that the program did not read, or that went
/// past its limit: hyper reads what came with the head and closes the
/// connection on the rest, which a client still sending it meets as a
/// reset, often before it has read the response. The server reads up to
/// 256 KiB of it, within the body's time, `idle`, so that the connection
/// stays open; past that it closes. One past its limit it reads for longer,
/// `REFUSED_BODY`, but not once the server stops, which waits for no body
/// nobody wants.
fn read_on(mut body: Incoming, answering: &Answering, idle: std::time::Duration) {
    if hyper::body::Body::is_end_stream(&body) {
        return;
    }
    let Some(phase) = &answering.phase else { return };
    // Unread at a library's end, once its runtime closed, it closes with
    // its connection.
    let Some(using) = super::http::using() else { return };
    let refused = answering.exceeded.load(std::sync::atomic::Ordering::Acquire);
    let (most, within) = match refused {
        true => (REFUSED_BODY.0, REFUSED_BODY.1.min(idle)),
        false => (UNREAD_BODY, idle),
    };
    let phase = refused.then(|| phase.clone());
    using.runtime().spawn(async move {
        let stops = async {
            match phase {
                Some(mut phase) => _ = phase.wait_for(|phase| *phase != Phase::Serving).await,
                None => std::future::pending().await,
            }
        };
        let drained = async {
            let mut read = 0;
            while read <= most {
                match body.frame().await {
                    Some(Ok(frame)) => read += frame.data_ref().map_or(0, Bytes::len),
                    _ => break,
                }
            }
        };
        tokio::select! {
            _ = tokio::time::timeout(within, drained) => {}
            _ = stops => {}
        }
    });
}

/// Where an object of the server keeps its failure.
pub(crate) fn failure_of<'a>(object: *mut NativeObject) -> Option<&'a Failure> {
    native::get::<Server>(object)
        .map(|s| &s.failure)
        .or_else(|| native::get::<Request>(object).map(|r| &r.failure))
        .or_else(|| native::get::<Form>(object).map(|f| &f.failure))
        .or_else(|| native::get::<Upload>(object).map(|u| &u.failure))
}

fn request<'a>(object: *mut NativeObject) -> &'a Request {
    native::get::<Request>(object).expect("an HTTP request")
}

fn full(bytes: impl Into<Bytes>) -> Body {
    super::client::full(bytes.into())
}

fn plain(status: u16, message: &str) -> hyper::Response<Body> {
    let mut response = hyper::Response::new(full(message.to_string()));
    *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR);
    response
}

/// A program's response, whose status is a final one, or a `500` that says
/// it is not. hyper would put a `500` of its own in the place of an interim
/// one, `1xx`, over HTTP/1.1, after what was sent is known, and over HTTP/2
/// send it and break the stream. `101` is `accept_websocket`'s alone.
fn response<'a>(status: i64, headers: impl IntoIterator<Item = &'a str>, body: Body) -> hyper::Response<Body> {
    match u16::try_from(status) {
        Ok(code @ 200..=999) => built(code, headers, body),
        _ => plain(500, &format!("a response's status is from 200 to 999, not {status}")),
    }
}

/// A response with the status and headers, names and values in turn, read
/// where they are: a handler's come from the array of its reply.
fn built<'a>(status: u16, headers: impl IntoIterator<Item = &'a str>, body: Body) -> hyper::Response<Body> {
    let mut builder = hyper::Response::builder().status(status);
    let mut headers = headers.into_iter();
    while let (Some(name), Some(value)) = (headers.next(), headers.next()) {
        builder = match (hyper::header::HeaderName::try_from(name), super::client::header_value(value)) {
            (Ok(name), Ok(value)) => builder.header(name, value),
            // The builder keeps what is wrong with them, which the reply says.
            _ => builder.header(name, value),
        };
    }
    builder.body(body).unwrap_or_else(|error| plain(500, &format!("a header is not valid: {error}")))
}

/// The bytes of a PEM given as its text, which starts with `-----BEGIN`,
/// or as the path of its file (standard library 14.4.6).
pub(crate) fn pem(given: &str, what: &str) -> Result<Vec<u8>, String> {
    if given.trim_start().starts_with("-----BEGIN") {
        return Ok(given.as_bytes().to_vec());
    }
    std::fs::read(given).map_err(|error| format!("{what} `{given}`: {error}"))
}

/// What a PEM was given as, for an error: its path, but never its text.
fn shown(given: &str) -> String {
    match given.trim_start().starts_with("-----BEGIN") {
        true => String::new(),
        false => format!(" `{given}`"),
    }
}

/// The versions of TLS from the lowest one allowed, 1.2 (12) or 1.3 (13).
pub(crate) fn versions(minimum: i64) -> &'static [&'static rustls::SupportedProtocolVersion] {
    static ONLY_13: [&rustls::SupportedProtocolVersion; 1] = [&rustls::version::TLS13];
    match minimum {
        13 => &ONLY_13,
        _ => rustls::DEFAULT_VERSIONS,
    }
}

/// The certificates of a PEM, given as its text or its file.
pub(crate) fn certificates(given: &str, what: &str) -> Result<Vec<rustls_pki_types::CertificateDer<'static>>, String> {
    use rustls_pki_types::CertificateDer;
    use rustls_pki_types::pem::PemObject;
    let certs = CertificateDer::pem_slice_iter(&pem(given, what)?)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("{what}{}: {error}", shown(given)))?;
    match certs.is_empty() {
        true => Err(format!("{what}{} holds no `CERTIFICATE`", shown(given))),
        false => Ok(certs),
    }
}

/// The private key of a PEM, given as its text or its file.
pub(crate) fn private_key(given: &str) -> Result<rustls_pki_types::PrivateKeyDer<'static>, String> {
    use rustls_pki_types::PrivateKeyDer;
    use rustls_pki_types::pem::PemObject;
    let bytes = pem(given, "the private key")?;
    PrivateKeyDer::from_pem_slice(&bytes).map_err(|error| format!("the private key{}: {error}", shown(given)))
}

/// The TLS of a server: its certificate chain and private key, the
/// authorities whose client certificates it requires when `clients` is not
/// empty, each a PEM's text or file, and the lowest version it accepts;
/// ALPN offers HTTP/2 first when `http`.
pub(crate) fn acceptor(
    cert: &str,
    key: &str,
    clients: &str,
    minimum: i64,
    http: bool,
) -> Result<tokio_rustls::TlsAcceptor, String> {
    let changing = store(cert);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions(minimum))
        .map_err(|error| error.to_string())?;
    let builder = match clients.is_empty() {
        true => builder.with_no_client_auth(),
        false => {
            let mut roots = rustls::RootCertStore::empty();
            for authority in certificates(clients, "the authorities of the clients")? {
                roots.add(authority).map_err(|error| format!("the authorities of the clients: {error}"))?;
            }
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|error| format!("the authorities of the clients: {error}"))?;
            builder.with_client_cert_verifier(verifier)
        }
    };
    let mut config = match &changing {
        Some(store) => {
            store.serving.store(true, std::sync::atomic::Ordering::Release);
            builder.with_cert_resolver(Arc::new(Resolver(store.clone())))
        }
        None => builder
            .with_single_cert(certificates(cert, "the certificate")?, private_key(key)?)
            .map_err(|error| error.to_string())?,
    };
    if http {
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    }
    // The protocols certificates are kept for, as `acme-tls/1`, last.
    if let Some(store) = &changing {
        for protocol in &store.offered {
            if !config.alpn_protocols.contains(protocol) {
                config.alpn_protocols.push(protocol.clone());
            }
        }
    }
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

/// The certificates of `net.Certificates`, which change while a server
/// shows them: the one it shows, and those kept for a protocol a client
/// asks for and a name, as an ACME validation asks for `acme-tls/1`, which
/// the server offers.
pub(crate) struct Certificates {
    current: Mutex<Option<Certified>>,
    /// By protocol and server name.
    protocols: Mutex<HashMap<(Vec<u8>, String), Certified>>,
    offered: Vec<Vec<u8>>,
    serving: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Certificates {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Certificates")
    }
}

type Certified = Arc<rustls::sign::CertifiedKey>;

#[derive(Debug)]
struct Resolver(Arc<Certificates>);

impl rustls::server::ResolvesServerCert for Resolver {
    fn resolve(&self, hello: rustls::server::ClientHello) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let name = hello.server_name().unwrap_or_default().to_ascii_lowercase();
        if let Some(asked) = hello.alpn() {
            let kept = lock(&self.0.protocols);
            for protocol in asked {
                if let Some(found) = kept.get(&(protocol.to_vec(), name.clone())) {
                    return Some(found.clone());
                }
            }
        }
        lock(&self.0.current).clone()
    }
}

fn certified(cert: &str, key: &str) -> Result<Arc<rustls::sign::CertifiedKey>, String> {
    let chain = certificates(cert, "the certificate")?;
    let signing = rustls::crypto::ring::sign::any_supported_type(&private_key(key)?)
        .map_err(|error| format!("the private key: {error}"))?;
    Ok(Arc::new(rustls::sign::CertifiedKey::new(chain, signing)))
}

/// Every store of certificates, which a `Tls` names in its certificate as
/// `tondo:certificates:` and its number; they live as long as the program.
static STORES: Mutex<Vec<Arc<Certificates>>> = Mutex::new(Vec::new());
const STORE: &str = "tondo:certificates:";

/// The store a certificate names, if it names one.
fn store(name: &str) -> Option<Arc<Certificates>> {
    let index: usize = name.strip_prefix(STORE)?.parse().ok()?;
    lock(&STORES).get(index).cloned()
}

/// `net.Certificates(protocols)`: a new store, and its name.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tls_certificates(
    protocols: *mut ArrayHeader,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let offered = strings(protocols).into_iter().map(String::into_bytes).collect();
    let mut stores = lock(&STORES);
    stores.push(Arc::new(Certificates {
        current: Mutex::new(None),
        protocols: Mutex::new(HashMap::new()),
        offered,
        serving: Default::default(),
    }));
    crate::strings::str_in(region, format!("{STORE}{}", stores.len() - 1).as_bytes())
}

/// The certificate a store shows from now on, or, with a `protocol`, the
/// one it shows to a client that asks for it and for `name`; an empty
/// certificate forgets that one. Gives why it could not, or nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_tls_certificates_set(
    named: *const Str,
    protocol: *const Str,
    name: *const Str,
    cert: *const Str,
    key: *const Str,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(store) = store(&text(named)) else { return crate::strings::str_in(region, b"") };
    let (protocol, name, cert) = (text(protocol).into_bytes(), text(name).to_ascii_lowercase(), text(cert));
    if protocol.is_empty() {
        return match certified(&cert, &text(key)) {
            Ok(found) => {
                *lock(&store.current) = Some(found);
                crate::strings::str_in(region, b"")
            }
            Err(why) => crate::strings::str_in(region, why.as_bytes()),
        };
    }
    if cert.is_empty() {
        lock(&store.protocols).remove(&(protocol, name));
        return crate::strings::str_in(region, b"");
    }
    if !store.offered.contains(&protocol) {
        let protocol = String::from_utf8_lossy(&protocol);
        let why = format!(
            "these certificates offer no `{protocol}`: make them with `Certificates(protocols: [\"{protocol}\"])`"
        );
        return crate::strings::str_in(region, why.as_bytes());
    }
    match certified(&cert, &text(key)) {
        Ok(found) => {
            lock(&store.protocols).insert((protocol, name), found);
            crate::strings::str_in(region, b"")
        }
        Err(why) => crate::strings::str_in(region, why.as_bytes()),
    }
}

/// Whether a server shows the store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_tls_certificates_serving(named: *const Str) -> u8 {
    store(&text(named)).is_some_and(|store| store.serving.load(std::sync::atomic::Ordering::Acquire)) as u8
}

/// Starts a server on `host:port`, `0` for any free port, over TLS when it
/// has a certificate and a key, as `acceptor` takes them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn tondo_rt_http_listen(
    host: *const Str,
    port: i64,
    cert: *const Str,
    key: *const Str,
    clients: *const Str,
    minimum: i64,
    body: i64,
    head: i64,
    head_timeout_ms: i64,
    body_timeout_ms: i64,
    reply_timeout_ms: i64,
) -> *mut NativeObject {
    let limits = Limits::of(body, head, [head_timeout_ms, body_timeout_ms, reply_timeout_ms]);
    let (cert, key, clients) = (text(cert), text(key), text(clients));
    let tls = match cert.is_empty() {
        true => None,
        false => match acceptor(&cert, &key, &clients, minimum, true) {
            Ok(acceptor) => Some(acceptor),
            Err(problem) => return failed(problem),
        },
    };
    let address = format!("{}:{port}", text(host));
    let listener = match bring(async move { blocking(false, move || bind(&address)).await }) {
        Some(Ok(Ok(listener))) => listener,
        Some(Ok(Err(error)) | Err(error)) => return failed(error.to_string()),
        None if super::panics::unwinds() => return std::ptr::null_mut(),
        None => return failed("the task was cancelled".into()),
    };
    let address = listener.local_addr().map(|a| a.to_string()).unwrap_or_default();
    match Registered::new(listener) {
        Ok(listener) => started(Listening::Tcp(listener), tls, address, None, limits),
        Err(error) => failed(error.to_string()),
    }
}

/// A listener on the first address of `address` that takes it, as tokio's
/// binding did.
fn bind(address: &str) -> std::io::Result<mio::net::TcpListener> {
    let mut last = None;
    for at in std::net::ToSocketAddrs::to_socket_addrs(address)? {
        match super::net::tcp_listener(at, 1024) {
            Ok(listener) => return Ok(listener),
            Err(error) => last = Some(error),
        }
    }
    Err(last
        .unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "could not resolve to any address")))
}

/// Whether HTTP can carry a header of this name and value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_header_fits(name: *const Str, value: *const Str) -> u8 {
    let (name, value) = unsafe { (crate::str_text(&name), crate::str_text(&value)) };
    (hyper::header::HeaderName::try_from(name).is_ok() && super::client::header_value(value).is_ok()) as u8
}

/// The media type a file's name says, or `application/octet-stream`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_media_type(path: *const Str, region: *mut crate::regions::Region) -> *mut Str {
    crate::strings::str_in(region, mime_guess::from_path(text(path)).first_or_octet_stream().as_ref().as_bytes())
}

/// Starts a server on the Unix socket at `path`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_listen_unix(
    path: *const Str,
    body: i64,
    head: i64,
    head_timeout_ms: i64,
    body_timeout_ms: i64,
    reply_timeout_ms: i64,
) -> *mut NativeObject {
    let (path, limits) = (text(path), Limits::of(body, head, [head_timeout_ms, body_timeout_ms, reply_timeout_ms]));
    match super::net::unix_listener(&path) {
        Ok(listener) => started(Listening::Unix(listener), None, path.clone(), Some(path), limits),
        Err(error) => failed(error.to_string()),
    }
}

/// A server that could not start, and why.
fn failed(message: String) -> *mut NativeObject {
    native::new(Server {
        failure: Mutex::new(Some(("listen", message))),
        address: String::new(),
        listening: Mutex::new(None),
        tls: None,
        limits: Limits::of(0, 0, [0; 3]),
        life: None,
        socket: Mutex::new(None),
    })
}

/// A server listening on `listening`, whose connections a task of the
/// program accepts (`tondo_rt_http_accept`).
fn started(
    listening: Listening,
    tls: Option<tokio_rustls::TlsAcceptor>,
    address: String,
    socket: Option<String>,
    limits: Limits,
) -> *mut NativeObject {
    let life = Arc::new(Life {
        phase: watch::channel(Phase::Serving).0,
        open: watch::channel(0).0,
        talking: Mutex::default(),
    });
    native::new(Server {
        failure: Mutex::new(None),
        address,
        listening: Mutex::new(Some(listening)),
        tls,
        limits,
        life: Some(life),
        socket: Mutex::new(socket),
    })
}

impl Server {
    /// The next connection, while the server listens.
    fn poll_accept(&self, context: &mut Context<'_>) -> Poll<std::io::Result<Accepted>> {
        match lock(&self.listening).as_ref() {
            Some(listening) => listening.poll_accept(context),
            // Stopped, which its phase says.
            None => Poll::Pending,
        }
    }
}

/// A future of the host that the workers poll at their turns, as a task of
/// tokio's would be polled without the hop to tokio's threads: a waker only
/// puts it in their list (`tasks::poll_soon`), as the code that wakes it may
/// hold a lock its poll takes, and whoever needs it polled now polls it in
/// place (`run`).
pub(crate) struct Turning {
    future: Mutex<Option<Pin<Box<dyn std::future::Future<Output = ()> + Send>>>>,
    /// Whether a thread polls it now, and whether it was woken meanwhile,
    /// which that thread polls it again for.
    polling: std::sync::atomic::AtomicU8,
    /// Among what the workers poll at their next turns.
    queued: std::sync::atomic::AtomicBool,
    done: std::sync::atomic::AtomicBool,
    /// Its one waker, which what it waits on knows from a waker it has
    /// already; it does not keep it.
    waker: std::task::Waker,
    /// Itself, for one that nothing else keeps until it ends (`detach`).
    held: Mutex<Option<Arc<Turning>>>,
    /// Tells who waits for its end (`ended`).
    over: tokio::sync::Notify,
    /// Whether a turn of it entered the runtime of HTTP, for the tests.
    #[cfg(test)]
    entered: std::sync::atomic::AtomicBool,
}

impl Turning {
    fn new() -> Arc<Turning> {
        let turning = Arc::new_cyclic(|turning| Turning {
            future: Mutex::new(None),
            polling: std::sync::atomic::AtomicU8::new(IDLE),
            queued: std::sync::atomic::AtomicBool::new(false),
            done: std::sync::atomic::AtomicBool::new(false),
            waker: std::task::Waker::from(Arc::new(Woken(turning.clone()))),
            held: Mutex::new(None),
            over: tokio::sync::Notify::new(),
            #[cfg(test)]
            entered: std::sync::atomic::AtomicBool::new(false),
        });
        if crate::library() {
            keep(&IN_LIBRARY, &turning);
        }
        turning
    }

    /// One with its future, which only its callers poll.
    #[cfg(test)]
    pub(crate) fn of(future: impl std::future::Future<Output = ()> + Send + 'static) -> Arc<Turning> {
        let turning = Turning::new();
        turning.start(future);
        turning
    }

    /// Gives it its future, and says whether it took it: one given it
    /// while a library ends its host's futures, or once that end ended it,
    /// ends at once (`end_host_futures`). Both are read under the lock that
    /// `abandon` takes, so that an end and a start on two threads see each
    /// other. What the future holds closes on this thread, which is no
    /// task's once the end began: through the pool, it would come after
    /// the pool's drain.
    fn start(&self, future: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
        let mut slot = lock(&self.future);
        if ENDING.load(std::sync::atomic::Ordering::SeqCst) || self.done.load(std::sync::atomic::Ordering::SeqCst) {
            drop(slot);
            drop(future);
            self.abandon();
            return false;
        }
        *slot = Some(Box::pin(future));
        true
    }

    /// Polls it, unless another thread polls it now, which polls it again
    /// once it is done. One atomic says both, as a flag beside a lock let a
    /// wake fall between the poller's last look and its letting go.
    pub(crate) fn run(self: &Arc<Self>) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let mut seen = IDLE;
        loop {
            let next = if seen == IDLE { POLLING } else { AGAIN };
            match self.polling.compare_exchange(seen, next, AcqRel, Acquire) {
                Ok(IDLE) => break,
                Ok(_) | Err(AGAIN) => return,
                Err(now) => seen = now,
            }
        }
        // The task must not wait in the middle of the poll, wherever it is
        // polled: a stream let go there, as the body of a request the
        // connection no longer sends, closes after it, as closing may wait.
        super::io::held(|| {
            loop {
                let mut future = lock(&self.future);
                if let Some(polled) = future.as_mut()
                    && polled.as_mut().poll(&mut Context::from_waker(&self.waker)).is_ready()
                {
                    *future = None;
                    self.done.store(true, SeqCst);
                    self.over.notify_waiters();
                    lock(&self.held).take();
                }
                drop(future);
                if self.polling.compare_exchange(POLLING, IDLE, AcqRel, Acquire).is_ok() {
                    return;
                }
                self.polling.store(POLLING, SeqCst);
            }
        });
    }

    /// Ends it without polling it again: its future dropped, and itself no
    /// longer kept.
    fn abandon(&self) {
        let future = {
            let mut slot = lock(&self.future);
            self.done.store(true, std::sync::atomic::Ordering::SeqCst);
            slot.take()
        };
        drop(future);
        self.over.notify_waiters();
        lock(&self.held).take();
    }

    /// Waits until it has ended: its future dropped with what that held, or,
    /// where it is abandoned, about to be.
    pub(crate) async fn ended(&self) {
        let mut over = std::pin::pin!(self.over.notified());
        // Among those told before it looks, so that no end falls between.
        over.as_mut().enable();
        if !self.done.load(std::sync::atomic::Ordering::SeqCst) {
            over.await;
        }
    }

    /// Polls it at a worker's next turn, unless it ended: a wake as a
    /// library's end ends it would leave it among those the workers turn.
    fn soon(self: &Arc<Self>) {
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if !self.queued.swap(true, std::sync::atomic::Ordering::SeqCst) {
            super::tasks::poll_soon(self.clone());
        }
    }
}

const IDLE: u8 = 0;
const POLLING: u8 = 1;
const AGAIN: u8 = 2;

/// Runs a future of the host at the workers' turns until it ends, which
/// keeps itself meanwhile: the future of a connection of the client, which
/// a task that waits on it may poll in place too (`Turning::run`).
pub(crate) fn detach(future: impl std::future::Future<Output = ()> + Send + 'static) -> Arc<Turning> {
    let turning = Turning::new();
    // Kept before it starts, so that an end that passes between the two,
    // or a start that ends it at once, lets go of it.
    *lock(&turning.held) = Some(turning.clone());
    if !turning.start(future) {
        return turning;
    }
    if crate::config::config().check_leaks.is_some() {
        keep(&DETACHED, &turning);
    }
    turning.soon();
    turning
}

/// Futures the workers poll at their turns, which an end lets go of.
type Turnings = Mutex<Vec<std::sync::Weak<Turning>>>;

/// The futures `detach` runs, kept while the leaks are checked, for `end`.
static DETACHED: Turnings = Mutex::new(Vec::new());
/// Every one of a library, for its end (`end_host_futures`).
static IN_LIBRARY: Turnings = Mutex::new(Vec::new());
/// Set while a library ends its host's futures, until it starts again.
static ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn keep(kept: &Turnings, turning: &Arc<Turning>) {
    let mut kept = lock(kept);
    if kept.len() == kept.capacity() {
        kept.retain(|kept| kept.strong_count() > 0);
    }
    kept.push(Arc::downgrade(turning));
}

/// Those of `kept` still turning, which it lets go of.
fn still_turning(kept: &Turnings) -> Vec<Arc<Turning>> {
    let kept = std::mem::take(&mut *lock(kept));
    let turning = kept.iter().filter_map(std::sync::Weak::upgrade);
    turning.filter(|t| !t.done.load(std::sync::atomic::Ordering::SeqCst)).collect()
}

/// The program ends, for the check of leaks: the futures `detach` runs that
/// are still turning end too, and let go of what they hold, as a connection
/// of the client that still sends a request's body when `main` returns
/// holds the program's stream. Nothing would poll them again: the main
/// thread leaves the workers' loop when `main` returns, and with it, alone
/// or the one that waited for the network, the turns they had.
pub(crate) fn end() {
    let pending = still_turning(&DETACHED);
    if pending.is_empty() {
        return;
    }
    // In the runtime's context, which their drop may need, and as a poll
    // does, without waiting in the middle: the streams they let go of
    // close on the threads of the pool.
    let _context = runtime().enter();
    let let_go = super::io::letting_go(|| pending.into_iter().for_each(|turning| turning.abandon()));
    super::io::close_later(let_go);
}

/// A library ends, its tasks ended, while its runtime of HTTP and the
/// workers' poll still run: every future of the host ends and lets go of
/// what it holds, as a connection whose TLS handshake waits for its client
/// holds its socket and keeps itself. Left, it would hold them past the
/// end, and the next start would poll it with the timers of a runtime
/// gone, which panics. Until `allow_host_futures`, one started ends at
/// once.
pub(crate) fn end_host_futures() {
    ENDING.store(true, std::sync::atomic::Ordering::SeqCst);
    // The list keeps those that ended until it fills (`keep`): only one
    // still turning needs a thread.
    let pending = still_turning(&IN_LIBRARY);
    if pending.is_empty() {
        return;
    }
    // On a thread of the runtime: tokio's context keeps a thread-local
    // that drops, which on the thread of the host that ends the library
    // would keep it loaded while that thread lives. The streams they let
    // go of close on the pool, whose drain comes next. When the system
    // gives no thread, they end here, and the library may stay loaded
    // while this thread lives. In the context of the runtime of HTTP only
    // when one runs: with none, as for a TLS connection accepted without
    // `std.http`, no future holds what needs it, and building one here
    // would ask the system for threads that it may refuse, and end the
    // host.
    let end = move || {
        super::io::held(|| {
            let _context = super::http::running().map(|runtime| runtime.enter());
            pending.iter().for_each(|turning| turning.abandon());
        })
    };
    match super::tasks::start_at_end(None, Box::new(end)) {
        Ok(thread) => thread.join(),
        Err((error, end)) => {
            super::tasks::said_at_end(
                &error,
                "its host's futures end on the thread that ends it, which may keep it loaded while that thread lives",
            );
            end();
        }
    }
}

/// Whether a library's end has begun to end its host's futures, until the
/// library starts again.
pub(crate) fn ending() -> bool {
    ENDING.load(std::sync::atomic::Ordering::SeqCst)
}

/// The library starts again: its host's futures run, as at its first start,
/// and those of its last life, which ended, are forgotten.
pub(crate) fn allow_host_futures() {
    lock(&IN_LIBRARY).clear();
    ENDING.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// What wakes a future the workers poll at their turns.
struct Woken(std::sync::Weak<Turning>);

impl std::task::Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Some(turning) = self.0.upgrade() {
            turning.soon();
        }
    }
}

impl super::tasks::Turned for Turning {
    fn turn(self: Arc<Self>) {
        self.queued.store(false, std::sync::atomic::Ordering::SeqCst);
        // One that ended, as what a library's end woke after it ended its
        // host's futures, turns to nothing: it would enter the runtime of
        // HTTP of the library's next life to poll nothing.
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // A library's stop ends the HTTP runtime while a worker that has not
        // left yet may still take a turn: that turn builds no other runtime,
        // which nothing would end and whose threads would keep the library
        // loaded, and the future, which waited in the one that ended, ends
        // too. A program never ends its runtime.
        let runtime = match crate::library() {
            true => match super::http::running() {
                Some(runtime) => runtime,
                None => return self.abandon(),
            },
            false => super::http::runtime(),
        };
        #[cfg(test)]
        self.entered.store(true, std::sync::atomic::Ordering::SeqCst);
        let _context = runtime.enter();
        self.run();
    }
}

/// A connection of a server: what it does until it ends (`serving`), the
/// requests it read for the program's tasks to take, and the futures
/// HTTP/2 starts for its streams, which live as long as it does.
struct Exchange {
    connection: Arc<Turning>,
    ended: std::sync::atomic::AtomicBool,
    /// The requests hyper read that no task took yet, and the task that
    /// waits for the next.
    read: Mutex<VecDeque<Request>>,
    waiting: Mutex<Option<std::task::Waker>>,
    streams: Mutex<Vec<Arc<Turning>>>,
    /// Whether it read a request of HTTP/1: from then on hyper times the wait
    /// for each head.
    timed: std::sync::atomic::AtomicBool,
    rested: Arc<Rested>,
    /// When it was told to close, as it had no request in progress or as the server
    /// stops.
    told: std::sync::OnceLock<tokio::time::Instant>,
}

impl Exchange {
    /// One that has ended, until `start` gives it what it does.
    fn new() -> Arc<Exchange> {
        Arc::new(Exchange {
            connection: Turning::new(),
            ended: std::sync::atomic::AtomicBool::new(true),
            read: Mutex::default(),
            waiting: Mutex::new(None),
            streams: Mutex::default(),
            timed: Default::default(),
            rested: Arc::new(Rested { began: tokio::time::Instant::now(), at: Default::default() }),
            told: Default::default(),
        })
    }

    /// For how long it has had no request in progress: `None` while a stream of
    /// HTTP/2 goes on, however long nothing is said on it, or some of a reply is
    /// still to go to the socket, and for HTTP/1, which hyper times.
    fn resting(&self) -> Option<std::time::Duration> {
        use std::sync::atomic::Ordering::{Relaxed, SeqCst};
        // The streams first: one that ends says when before it is done, and its
        // reply is held by then.
        let busy = self.timed.load(Relaxed)
            || lock(&self.streams).iter().any(|stream| !stream.done.load(SeqCst))
            || Arc::strong_count(&self.rested) > 1;
        // The count is read with no order, and what went last wrote when before.
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        let since = std::time::Duration::from_millis(self.rested.at.load(SeqCst));
        (!busy).then(|| self.rested.began.elapsed().saturating_sub(since))
    }

    /// Whether it waits for its client to close: it was told to, over HTTP/2, and if
    /// its server stops, a request was in progress by then or came later. It does not
    /// over HTTP/1.1, whose client says nothing as it reads.
    fn lingers(&self, stops: bool) -> bool {
        let Some(told) = self.told.get() else { return false };
        // When it went to rest is known by the millisecond.
        let since = |rested| rested <= told.elapsed() + std::time::Duration::from_millis(1);
        !self.timed.load(std::sync::atomic::Ordering::Relaxed) && (!stops || self.resting().is_none_or(since))
    }

    fn start(self: &Arc<Self>, serving: impl std::future::Future<Output = ()> + Send + 'static) {
        let exchange = Arc::downgrade(self);
        self.ended.store(false, std::sync::atomic::Ordering::SeqCst);
        self.connection.start(async move {
            serving.await;
            if let Some(exchange) = exchange.upgrade() {
                exchange.ended.store(true, std::sync::atomic::Ordering::SeqCst);
                exchange.tell();
            }
        });
    }

    /// Hands a request hyper read to the task that takes it.
    fn push(&self, request: Request) {
        lock(&self.read).push_back(request);
        self.tell();
    }

    /// Wakes the task that waits for the next request.
    fn tell(&self) {
        if let Some(waker) = lock(&self.waiting).take() {
            waker.wake();
        }
    }

    /// The next request; none once it ended and gave all it read.
    fn poll_next(self: &Arc<Self>, context: &mut Context<'_>) -> Poll<Option<Request>> {
        *lock(&self.waiting) = Some(context.waker().clone());
        if let Some(request) = lock(&self.read).pop_front() {
            return Poll::Ready(Some(request));
        }
        self.connection.run();
        if let Some(request) = lock(&self.read).pop_front() {
            return Poll::Ready(Some(request));
        }
        match self.ended.load(std::sync::atomic::Ordering::SeqCst) {
            true => Poll::Ready(None),
            false => Poll::Pending,
        }
    }
}

/// What runs the futures hyper's HTTP/2 starts in the background, one for
/// each stream: futures the workers poll at their turns, which the
/// connection keeps.
#[derive(Clone)]
struct Streams(std::sync::Weak<Exchange>);

impl<F: std::future::Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for Streams {
    fn execute(&self, future: F) {
        let Some(exchange) = self.0.upgrade() else { return };
        let stream = Turning::new();
        // Mapped, as an `async` block would hold the future twice.
        let rested = exchange.rested.clone();
        let whole = futures_util::FutureExt::map(future, move |()| rested.now());
        if !stream.start(whole) {
            return;
        }
        let mut streams = lock(&exchange.streams);
        streams.retain(|stream| !stream.done.load(std::sync::atomic::Ordering::SeqCst));
        streams.push(stream.clone());
        drop(streams);
        stream.soon();
    }
}

/// Ends once the connection has had no request in progress for `limit`: one that
/// says nothing, or never ends its first head, or its preface of HTTP/2, none of
/// which hyper times. It sleeps once for as long as the limit, however many
/// requests come meanwhile, and only then looks, so a request starts no timer.
async fn unasked(exchange: std::sync::Weak<Exchange>, limit: std::time::Duration) {
    let mut left = limit;
    loop {
        tokio::time::sleep(left).await;
        let Some(exchange) = exchange.upgrade() else { return };
        left = match exchange.resting() {
            Some(rested) => match limit.checked_sub(rested) {
                None | Some(std::time::Duration::ZERO) => return,
                Some(left) => left,
            },
            None => limit,
        };
    }
}

/// The slowest that a client may take what the kernel holds for it as its
/// connection closes, in bytes a second.
const SLOWEST: u64 = 16 * 1024;

/// Ends once a connection told to close had its time to: hyper closes it as its
/// client answers the PING that goes with the GOAWAY, which it reads after all
/// that was sent before, so this is for one that does not. That is `limit`, or
/// longer when the kernel holds much for a slow client. A request that the client
/// sent before it read the GOAWAY ends that time, and it begins again, with what
/// the kernel holds then, once its reply left.
async fn unanswered(exchange: std::sync::Weak<Exchange>, socket: std::os::fd::RawFd, limit: std::time::Duration) {
    let taking = || {
        let time = std::time::Duration::from_secs(undelivered(socket) / SLOWEST);
        time.min(limit.saturating_mul(10))
    };
    let mut left = taking().max(limit);
    // How long the rest it is in will have lasted then: none does while a request
    // goes on.
    let mut whole = left;
    loop {
        tokio::time::sleep(left).await;
        let Some(exchange) = exchange.upgrade() else { return };
        left = match exchange.resting() {
            Some(rested) if rested >= whole => return,
            Some(rested) => {
                let left = taking().max(limit.saturating_sub(rested));
                whole = rested + left;
                left
            }
            None => {
                whole = std::time::Duration::MAX;
                limit
            }
        };
    }
}

/// The next connection of a server, or the mark that it stopped: after
/// `stop`, once its connections ended the requests they had, or its grace
/// passed.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_accept(server: *mut NativeObject) -> *mut NativeObject {
    let closed = || native::new(Connection(Exchange::new()));
    let Some(server) = native::get::<Server>(server) else { return closed() };
    let Some(life) = server.life.clone() else { return closed() };
    // Cancelled while it started the last one's task, it takes no other, as a
    // busy server always has a client at the door, and would never end.
    // Waiting for who comes, it holds no order's clock: who asks waits for the answer,
    // and that does. One that stops ends what it has, and who stops it waits for that.
    let stops = || *life.phase.borrow() != Phase::Serving;
    let accepted = super::io::bring_held(stops, async {
        let (mut phase, mut open) = (life.phase.subscribe(), life.open.subscribe());
        loop {
            let now = *phase.borrow_and_update();
            match now {
                Phase::Closed => return None,
                Phase::Draining => {
                    tokio::select! {
                        _ = open.wait_for(|open| *open == 0) => return None,
                        changed = phase.changed() => if changed.is_err() { return None },
                    }
                    continue;
                }
                Phase::Serving => {}
            }
            let accepted = tokio::select! {
                accepted = std::future::poll_fn(|context| server.poll_accept(context)) => match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        super::net::after_no_accept(&error).await;
                        continue;
                    }
                },
                changed = phase.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    continue;
                }
            };
            // Counted first: either the drain sees it, or this sees that the
            // server stops, as a connection nobody would answer waits out the
            // whole grace.
            let counted = Counted::new(life.clone());
            if *life.phase.borrow() != Phase::Serving {
                continue;
            }
            // The exchange hands it the requests it reads, so it comes first.
            let exchange = Exchange::new();
            let stopping = life.phase.subscribe();
            exchange.start(serving(
                accepted,
                counted,
                server.tls.clone(),
                server.limits,
                stopping,
                // Weak: the exchange holds this future, which would keep it
                // alive, and the connection open, though no task polls it.
                Arc::downgrade(&exchange),
            ));
            return Some(exchange);
        }
    });
    if accepted.is_none() && super::panics::unwinds() {
        return std::ptr::null_mut();
    }
    native::new(Connection(accepted.flatten().unwrap_or_else(Exchange::new)))
}

/// A connection of a server, as the program holds it.
struct Connection(Arc<Exchange>);

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_connection_open(connection: *mut NativeObject) -> u8 {
    native::get::<Connection>(connection).is_some_and(|c| !c.0.ended.load(std::sync::atomic::Ordering::SeqCst)) as u8
}

/// The next request of a connection, or the mark that it ended. One of
/// HTTP/1, which the client sends after the response to the one before,
/// is answered by the task that took it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_connection_next(connection: *mut NativeObject) -> *mut NativeObject {
    let Some(Connection(exchange)) = native::get::<Connection>(connection) else {
        return native::new(Request::closed());
    };
    // As `tondo_rt_http_accept`: the client may ask no more.
    let next = super::io::bring_held(|| false, std::future::poll_fn(|context| exchange.poll_next(context)));
    if next.is_none() && super::panics::unwinds() {
        return std::ptr::null_mut();
    }
    let Some(mut request) = next.flatten() else { return native::new(Request::closed()) };
    request.in_turn = request.version < hyper::Version::HTTP_2;
    if let Some(flight) = &request.flight {
        flight.taken();
    }
    native::new(request)
}

/// Whether the task that took the request answers it itself: one of HTTP/1.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_in_turn(object: *mut NativeObject) -> u8 {
    native::get::<Request>(object).is_some_and(|r| r.in_turn) as u8
}

/// What a connection does until it ends: its TLS handshake, the requests
/// hyper reads, each of which `exchange` hands to a task of the program,
/// and, when the server stops, ending those it has.
async fn serving(
    accepted: Accepted,
    counted: Counted,
    tls: Option<tokio_rustls::TlsAcceptor>,
    limits: Limits,
    mut stopping: watch::Receiver<Phase>,
    exchange: std::sync::Weak<Exchange>,
) {
    use hyper_util::rt::{TokioIo, TokioTimer};
    let life = counted.0.clone();
    let _counted = counted;
    let secure = tls.is_some();
    let Accepted { stream, socket, remote } = accepted;
    let (stream, client): (Box<dyn Connected>, _) = match tls {
        Some(acceptor) => {
            // A client that does not finish its handshake in time is let go.
            let shaken = tokio::time::timeout(limits.head_timeout, acceptor.accept(stream)).await;
            let Ok(Ok(stream)) = shaken else { return };
            let shown = stream.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| c.to_vec());
            (Box::new(stream), shown.unwrap_or_default())
        }
        None => (stream, Vec::new()),
    };
    let client = Arc::new(client);
    let remote: Arc<str> = Arc::from(remote);
    let streams = Streams(exchange.clone());
    let kept = exchange.clone();
    let serve = hyper::service::service_fn(move |mut request| {
        // Here, not in `handle`: hyper reads again before it polls that.
        detach_head(&mut request);
        let going = (request.version() >= hyper::Version::HTTP_2)
            .then(|| exchange.upgrade())
            .flatten()
            .map(|exchange| Going(exchange.rested.clone()));
        let reply = handle(request, exchange.clone(), remote.clone(), secure, client.clone(), limits, life.clone());
        // Mapped, as an `async` block would hold the future twice.
        futures_util::FutureExt::map(reply, |reply| reply.map(|reply| reply.map(|body| Sent { body, going })))
    });
    let mut builder = hyper_util::server::conn::auto::Builder::new(streams);
    builder.http1().timer(TokioTimer::new()).header_read_timeout(limits.head_timeout).max_buf_size(limits.head);
    builder.http2().max_header_list_size(limits.head.min(u32::MAX as usize) as u32);
    let stream = Unhurried {
        inner: stream,
        idle: limits.reply_timeout,
        sleep: None,
        exchange: kept.clone(),
        shut: false,
        stopping: stopping.clone(),
    };
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(stream), serve);
    tokio::pin!(connection);
    // When the server stops, a connection kept open takes no more
    // requests: it ends those it has and closes, with a GOAWAY on
    // HTTP/2, so that its client connects again; once the server's
    // grace passes, it closes as it is. So does one with no request in
    // progress for as long as a head may take.
    tokio::select! {
        // First, as what came while this machine stood still came in time.
        biased;
        _ = connection.as_mut() => return,
        _ = async { _ = stopping.wait_for(|phase| *phase != Phase::Serving).await } => {}
        _ = unasked(kept.clone(), limits.head_timeout) => {}
    }
    if let Some(exchange) = kept.upgrade() {
        _ = exchange.told.set(tokio::time::Instant::now());
    }
    connection.as_mut().graceful_shutdown();
    tokio::select! {
        biased;
        _ = connection.as_mut() => {}
        _ = unanswered(kept, socket, limits.reply_timeout) => {}
        _ = async {
            if stopping.wait_for(|phase| *phase == Phase::Closed).await.is_err() {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}

/// Copies the head of an HTTP/1 request that has no body, its target and
/// the values of its headers, out of the buffer hyper read it into. hyper
/// reads the next request into that buffer, in place when nothing else
/// holds it; while the handler held the head, it made a new one of 8 KiB
/// for each request. A body comes into that buffer too, so a request with
/// one keeps its head there, as does a target that is a whole URL, which
/// only a proxy is sent. A common value is the static one.
fn detach_head<B: hyper::body::Body>(request: &mut hyper::Request<B>) {
    let uri = request.uri();
    if request.version() >= hyper::Version::HTTP_2
        || !hyper::body::Body::is_end_stream(request.body())
        || uri.scheme().is_some()
    {
        return;
    }
    // A target of only an authority, as `CONNECT`'s, has no path either.
    let Some(target) = uri.path_and_query().map(|target| target.as_str()) else { return };
    let uncommon = |value: &&hyper::header::HeaderValue| super::client::common_header_value(value.as_bytes()).is_none();
    let values: usize = request.headers().values().filter(uncommon).map(hyper::header::HeaderValue::len).sum();
    let mut copy = Vec::with_capacity(target.len() + values);
    copy.extend_from_slice(target.as_bytes());
    for value in request.headers().values().filter(uncommon) {
        copy.extend_from_slice(value.as_bytes());
    }
    let (target, copy) = (target.len(), Bytes::from(copy));
    // What fails to parse again keeps the buffer, as before.
    if let Ok(uri) = hyper::Uri::from_maybe_shared(copy.slice(..target)) {
        *request.uri_mut() = uri;
    }
    let mut at = target;
    for value in request.headers_mut().values_mut() {
        let detached = match super::client::common_header_value(value.as_bytes()) {
            Some(common) => common,
            None => {
                let end = at + value.len();
                let copied = hyper::header::HeaderValue::from_maybe_shared(copy.slice(at..end));
                at = end;
                let Ok(copied) = copied else { continue };
                copied
            }
        };
        let sensitive = value.is_sensitive();
        *value = detached;
        value.set_sensitive(sensitive);
    }
}

async fn handle(
    mut request: hyper::Request<Incoming>,
    exchange: std::sync::Weak<Exchange>,
    remote: Arc<str>,
    secure: bool,
    client: Arc<Vec<u8>>,
    limits: Limits,
    life: Arc<Life>,
) -> Result<hyper::Response<Body>, Infallible> {
    if *life.phase.borrow() == Phase::Closed {
        return Ok(plain(503, "the server is stopping"));
    }
    super::diagnostics::HTTP_SERVER_REQUESTS.add(1);
    let _active = super::diagnostics::Open::new(&super::diagnostics::HTTP_SERVER_ACTIVE);
    let websocket = request
        .headers()
        .get(hyper::header::UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let phase = (request.version() < hyper::Version::HTTP_2).then(|| life.phase.subscribe());
    let upgrade = websocket.then(|| (hyper::upgrade::on(&mut request), Counted::new(life)));
    let (parts, body) = request.into_parts();
    let (reply, answer) = oneshot::channel();
    let incoming = Request {
        failure: Mutex::new(None),
        open: true,
        flight: super::diagnostics::Flown::new(parts.method.as_str(), parts.uri.path()),
        method: parts.method,
        uri: parts.uri,
        version: parts.version,
        headers: parts.headers,
        remote,
        secure,
        client,
        body: Mutex::new(Some(body)),
        taken: Default::default(),
        limit: std::sync::atomic::AtomicUsize::new(limits.body),
        body_timeout: limits.body_timeout,
        reply: Mutex::new(Some(reply)),
        upgrade: Mutex::new(upgrade),
        answering: Arc::new(Answering { phase, ..Default::default() }),
        in_turn: false,
    };
    // Dropped with this future when the client goes away first.
    let _abandoned = Abandoned(incoming.answering.clone());
    match exchange.upgrade() {
        Some(exchange) => {
            exchange.timed.store(incoming.version < hyper::Version::HTTP_2, std::sync::atomic::Ordering::Relaxed);
            exchange.push(incoming)
        }
        None => return Ok(plain(503, "the server is stopping")),
    }
    Ok(answer.await.unwrap_or_else(|_| plain(500, "the handler ended without a response")))
}

/// The server's address, with the port it took.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_server_address(
    server: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    crate::strings::str_in(region, native::get::<Server>(server).map_or("", |s| s.address.as_str()).as_bytes())
}

/// Stops accepting connections and drains those open: each ends the
/// requests it has and closes, and after `grace` milliseconds those left
/// close as they are. Asked again as it drains, the shorter of what is left
/// of each `grace` holds.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_server_stop(server: *mut NativeObject, grace: i64) {
    let Some(server) = native::get::<Server>(server).filter(|_| !crate::panics::alone_cannot("closes a socket")) else {
        return;
    };
    // Before its listener, whose end lets another server take the path.
    server.remove_socket();
    if let Some(life) = server.life.clone() {
        let mut closed = false;
        let draining = life.phase.send_if_modified(|phase| {
            closed = *phase == Phase::Closed;
            let serving = *phase == Phase::Serving;
            if serving {
                *phase = Phase::Draining;
            }
            serving
        });
        if draining {
            // The port is free once `stop` returns, for a server that takes
            // it again or a client that must find it closed.
            drop(lock(&server.listening).take());
        }
        if !closed {
            runtime().spawn(async move {
                let grace = std::time::Duration::from_millis(grace.max(0) as u64);
                let mut open = life.open.subscribe();
                let _ = tokio::time::timeout(grace, open.wait_for(|open| *open == 0)).await;
                life.close();
            });
        }
    }
}

/// Closes the server's port, as the task that accepts ends, however it does:
/// a client is refused from there on, rather than left in the queue of a port
/// that the server still holds. Its connections go on. The file of a Unix socket
/// goes first, as in a stop: who takes the path from here on keeps it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_server_close_port(server: *mut NativeObject) {
    if let Some(server) = native::get::<Server>(server).filter(|_| !crate::panics::alone_cannot("closes a socket")) {
        server.remove_socket();
        drop(lock(&server.listening).take());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_open(object: *mut NativeObject) -> u8 {
    native::get::<Request>(object).is_some_and(|r| r.open) as u8
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_method(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    static METHODS: (Kept<3>, Kept<4>, Kept<3>, Kept<6>, Kept<4>, Kept<5>, Kept<7>) = (
        Kept::new(b"GET"),
        Kept::new(b"POST"),
        Kept::new(b"PUT"),
        Kept::new(b"DELETE"),
        Kept::new(b"HEAD"),
        Kept::new(b"PATCH"),
        Kept::new(b"OPTIONS"),
    );
    let method = &request(object).method;
    match *method {
        hyper::Method::GET => METHODS.0.get(),
        hyper::Method::POST => METHODS.1.get(),
        hyper::Method::PUT => METHODS.2.get(),
        hyper::Method::DELETE => METHODS.3.get(),
        hyper::Method::HEAD => METHODS.4.get(),
        hyper::Method::PATCH => METHODS.5.get(),
        hyper::Method::OPTIONS => METHODS.6.get(),
        _ => crate::strings::str_in(region, method.as_str().as_bytes()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_path(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    crate::strings::str_in(region, request(object).uri.path().as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_query(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    crate::strings::str_in(region, request(object).uri.query().unwrap_or_default().as_bytes())
}

/// `HTTP/1.1`, as `Response.version` says it too.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_version(object: *mut NativeObject) -> *mut Str {
    version_text(request(object).version)
}

/// `HTTP/1.1`, kept for good as each version is.
pub(crate) fn version_text(version: hyper::Version) -> *mut Str {
    static VERSIONS: [Kept<8>; 5] = [
        Kept::new(b"HTTP/0.9"),
        Kept::new(b"HTTP/1.0"),
        Kept::new(b"HTTP/1.1"),
        Kept::new(b"HTTP/2.0"),
        Kept::new(b"HTTP/3.0"),
    ];
    match version {
        hyper::Version::HTTP_09 => VERSIONS[0].get(),
        hyper::Version::HTTP_10 => VERSIONS[1].get(),
        hyper::Version::HTTP_11 => VERSIONS[2].get(),
        hyper::Version::HTTP_2 => VERSIONS[3].get(),
        hyper::Version::HTTP_3 => VERSIONS[4].get(),
        other => str_new(format!("{other:?}").as_bytes()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_remote(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    crate::strings::str_in(region, request(object).remote.as_bytes())
}

/// The host the request was for: `:authority`, or `Host`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_authority(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let r = request(object);
    match r.uri.authority() {
        Some(authority) => crate::strings::str_in(region, authority.as_str().as_bytes()),
        None => crate::strings::str_in(
            region,
            String::from_utf8_lossy(r.headers.get(hyper::header::HOST).map_or(&[][..], |h| h.as_bytes())).as_bytes(),
        ),
    }
}

/// Whether it came over TLS.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_secure(object: *mut NativeObject) -> u8 {
    request(object).secure as u8
}

/// Every value of the header `name`, lowercase, in order.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_header(
    object: *mut NativeObject,
    name: *mut Str,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let values = request(object).headers.get_all(unsafe { crate::str_text(&name) });
    crate::arrays::texts_array_in(region, || values.iter().map(|value| value.as_bytes()))
}

/// The DER of the certificate the client showed, empty without one.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_certificate(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, &request(object).client)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_headers(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let headers = &request(object).headers;
    crate::arrays::texts_array_in(region, || {
        headers.iter().flat_map(|(name, value)| [name.as_str().as_bytes(), value.as_bytes()])
    })
}

/// A frame of a request's body, or its end.
type BodyFrame = Option<Result<Frame<Bytes>, Box<dyn std::error::Error + Send + Sync>>>;

/// A request's body as the host of a stream, which waits for the body with
/// its task, not its thread: the connection that brings it is polled by
/// the workers, which a thread that waited could be.
struct RequestBody {
    body: crate::io::Arriving<Option<http_body_util::Limited<Idle>>>,
    chunk: Bytes,
    waiting: bool,
}

/// The body's frames, until its end, when the body is let go.
impl crate::io::Pieces for Option<http_body_util::Limited<Idle>> {
    type Piece = BodyFrame;

    fn poll_piece(&mut self, context: &mut Context<'_>) -> Poll<BodyFrame> {
        let Some(body) = self.as_mut() else { return Poll::Ready(None) };
        // Its timer is the runtime's; once a library's end closed it, the
        // body fails.
        let Some(using) = super::http::using() else {
            return Poll::Ready(Some(Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into())));
        };
        let _context = using.runtime().enter();
        let frame = std::task::ready!(hyper::body::Body::poll_frame(Pin::new(body), context));
        if frame.is_none() {
            *self = None;
        }
        Poll::Ready(frame)
    }

    fn size(piece: &BodyFrame) -> Option<usize> {
        match piece {
            Some(Ok(frame)) => Some(frame.data_ref().map_or(0, Bytes::len)),
            Some(Err(_)) => None,
            None => Some(0),
        }
    }

    // Past its limit, the body says it has as much left as the limit lets
    // in, and none once read: known only at its end.
    fn rest(&self) -> Option<usize> {
        match self {
            Some(body) if hyper::body::Body::is_end_stream(body) => Some(0),
            Some(body) => usize::try_from(hyper::body::Body::size_hint(body).exact().filter(|&rest| rest > 0)?).ok(),
            None => Some(0),
        }
    }
}

impl Host for RequestBody {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.chunk.is_empty() {
            match self.body.take(&mut self.waiting)? {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.chunk = data;
                    }
                }
                Some(Err(error)) => return Err(std::io::Error::other(error)),
                None => return Ok(0),
            }
        }
        let count = buffer.len().min(self.chunk.len());
        buffer[..count].copy_from_slice(&self.chunk[..count]);
        self.chunk.advance(count);
        Ok(count)
    }

    fn left(&self) -> Option<usize> {
        Some(self.chunk.len() + self.body.left()?)
    }

    fn blocked(&mut self) -> Option<crate::io::Ready> {
        std::mem::take(&mut self.waiting).then(|| self.body.ready())
    }

    fn in_runtime(&self) -> bool {
        true
    }
}

/// The task that answers the request, which a client that goes away before
/// the response cancels.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_answering(object: *mut NativeObject) {
    let request = request(object);
    let answering = &request.answering;
    answering.task.store(super::tasks::current_id(), std::sync::atomic::Ordering::SeqCst);
    if let Some(flight) = &request.flight {
        flight.answered_by(super::tasks::current_id());
    }
    super::debugger::serving(request.method.as_str(), request.uri.path());
    answering.cancel_if_gone();
}

/// The bytes the body may have, until it is read.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_limit(object: *mut NativeObject, bytes: i64) {
    request(object).limit.store(bytes.max(0) as usize, std::sync::atomic::Ordering::Release);
}

/// The most bytes the body may have: the server's, or the route's.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_limit_of(object: *mut NativeObject) -> i64 {
    request(object).limit.load(std::sync::atomic::Ordering::Acquire).min(i64::MAX as usize) as i64
}

/// Whether a reading of the body went past its limit.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_exceeded(object: *mut NativeObject) -> u8 {
    request(object).answering.exceeded.load(std::sync::atomic::Ordering::Acquire) as u8
}

/// Whether the body stopped arriving for longer than the server allows.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_stalled(object: *mut NativeObject) -> u8 {
    request(object).answering.stalled.load(std::sync::atomic::Ordering::Acquire) as u8
}

/// The status of the response that went out, or 0 before one did, as when
/// the client went away first.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_status(object: *mut NativeObject) -> i64 {
    i64::from(request(object).answering.sent.load(std::sync::atomic::Ordering::SeqCst))
}

/// The body as a stream of `std.io`; an empty one once taken.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_body(object: *mut NativeObject) -> *mut StreamObject {
    if crate::panics::alone_cannot("uses an open file or connection") {
        return crate::io::closed_stream();
    }
    let r = request(object);
    let body = RequestBody { body: crate::io::Arriving::Alone(r.take_body()), chunk: Bytes::new(), waiting: false };
    crate::io::stream(Box::new(body), Mode::Ready, false)
}

/// The whole body; on a failure, what was read and the failure recorded.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_read(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let r = request(object);
    if crate::tasks::refused() {
        return crate::arrays::byte_array_in(region, &[]);
    }
    let Some(body) = r.take_body() else { return crate::arrays::byte_array_in(region, &[]) };
    match wait(async move { body.collect().await }) {
        Some(Ok(collected)) => crate::arrays::byte_array_in(region, &collected.to_bytes()),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        outcome => {
            let message = match outcome {
                Some(Err(error)) => error.to_string(),
                _ => "the task was cancelled".into(),
            };
            *lock(&r.failure) = Some(("body", message));
            crate::arrays::byte_array_in(region, &[])
        }
    }
}

/// Responds with bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_respond(
    object: *mut NativeObject,
    status: i64,
    headers: *mut ArrayHeader,
    data: *mut ArrayHeader,
) {
    let body = full(Bytes::copy_from_slice(unsafe { array_items::<u8>(data) }));
    request(object).send(response(status, texts(headers), body));
}

/// Responds with a text, which the body reads where it is, without a copy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_text(
    object: *mut NativeObject,
    status: i64,
    headers: *mut ArrayHeader,
    text: *mut Str,
) {
    // A short text is in its word, and a copy of it costs less than holding it.
    let body = match unsafe { super::strings::str_bytes(&text) } {
        [] => Body::Empty,
        bytes if super::strings::short(text) => full(Bytes::copy_from_slice(bytes)),
        _ => {
            unsafe { super::strings::tondo_rt_str_retain(text) };
            full(Bytes::from_owner(Held(text)))
        }
    };
    request(object).send(response(status, texts(headers), body));
}

/// A text of the program that a reply's body reads where it is, held until
/// hyper lets go of it: the program changes a copy of a text two hold.
struct Held(*mut Str);

// A text's count is atomic, and nothing changes the bytes of one held.
unsafe impl Send for Held {}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        unsafe { super::strings::str_bytes(&self.0) }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe { super::strings::tondo_rt_str_release(self.0) };
    }
}

/// Responds with what a stream gives, as it gives it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_stream(
    object: *mut NativeObject,
    status: i64,
    headers: *mut ArrayHeader,
    input: *mut StreamObject,
) {
    use futures_util::StreamExt;
    unsafe { super::tasks::tondo_rt_handle_retain(input as *mut u8) };
    let frames = stream_of(Source::new(input)).map(|chunk| chunk.map(Frame::data));
    request(object).send(response(
        status,
        texts(headers),
        Body::Stream(BodyExt::boxed_unsync(StreamBody::new(frames))),
    ));
}

/// The trailers of a reply, which its handler gives before the reply's
/// stream ends and which follow its last bytes, as gRPC's status does.
#[derive(Default)]
struct Trailers(Mutex<Vec<(String, String)>>);

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_trailers() -> *mut NativeObject {
    native::new(Arc::new(Trailers::default()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_trailers_set(object: *mut NativeObject, name: *const Str, value: *const Str) {
    if let Some(trailers) = native::get::<Arc<Trailers>>(object) {
        let mut list = lock(&trailers.0);
        let name = text(name).to_ascii_lowercase();
        list.retain(|(n, _)| *n != name);
        list.push((name, text(value).to_string()));
    }
}

/// The names and values set, in order.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_trailers_list(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let list = native::get::<Arc<Trailers>>(object)
        .map_or(Vec::new(), |t| lock(&t.0).iter().flat_map(|(name, value)| [name.clone(), value.clone()]).collect());
    crate::arrays::string_array_in(region, &list)
}

/// Responds with what a stream gives, as it gives it, and then the
/// trailers the handler set by the time the stream ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_trailed(
    object: *mut NativeObject,
    status: i64,
    headers: *mut ArrayHeader,
    input: *mut StreamObject,
    trailers: *mut NativeObject,
) {
    use futures_util::StreamExt;
    let Some(trailers) = native::get::<Arc<Trailers>>(trailers).cloned() else {
        return unsafe { tondo_rt_http_respond_stream(object, status, headers, input) };
    };
    unsafe { super::tasks::tondo_rt_handle_retain(input as *mut u8) };
    let frames = stream_of(Source::new(input)).map(|chunk| chunk.map(Frame::data));
    let last = futures_util::stream::once(async move {
        let mut map = hyper::HeaderMap::new();
        for (name, value) in lock(&trailers.0).iter() {
            if let (Ok(name), Ok(value)) = (
                hyper::header::HeaderName::try_from(name.as_str()),
                hyper::header::HeaderValue::try_from(value.as_str()),
            ) {
                map.append(name, value);
            }
        }
        Ok(Frame::trailers(map))
    });
    request(object).send(response(
        status,
        texts(headers),
        Body::Stream(BodyExt::boxed_unsync(StreamBody::new(frames.chain(last)))),
    ));
}

/// `bytes=start-end`, `bytes=start-` or `bytes=-suffix` against a length:
/// the first and last byte, `None` for what is not one range, or `Err`
/// when it starts past the end.
fn range(value: &str, length: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = value.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((start, end)) = spec.split_once('-') else { return Ok(None) };
    let (start, end) = (start.trim(), end.trim());
    let parsed = |text: &str| text.parse::<u64>().ok();
    let (first, last) = match (start.is_empty(), end.is_empty()) {
        (true, false) => {
            let Some(suffix) = parsed(end).filter(|&n| n > 0) else { return Err(()) };
            (length.saturating_sub(suffix), length.saturating_sub(1))
        }
        (false, _) => {
            let Some(first) = parsed(start) else { return Ok(None) };
            let last = if end.is_empty() { length.saturating_sub(1) } else { parsed(end).unwrap_or(u64::MAX) };
            (first, last.min(length.saturating_sub(1)))
        }
        _ => return Ok(None),
    };
    if length == 0 || first >= length || first > last {
        return Err(());
    }
    Ok(Some((first, last)))
}

/// Responds with a file: with a `Range`, the part asked for (206), so a
/// download can resume; with `If-None-Match` or `If-Modified-Since` that
/// still hold, 304; with `download`, as an attachment of that name. The
/// problem when there is no file, or an empty string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_file(
    object: *mut NativeObject,
    headers: *mut ArrayHeader,
    path: *const Str,
    download: *const Str,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let path = text(path);
    let named = path.clone();
    // The path the program gave, as it gave it.
    let open = move || -> std::io::Result<std::fs::File> {
        let file = std::fs::File::open(&named)?;
        if file.metadata()?.is_dir() {
            return Err(std::io::Error::other("it is a directory"));
        }
        Ok(file)
    };
    respond_opened(request(object), strings(headers), &path, &text(download), region, open)
}

/// Responds with the regular file at `path` of the tree of the disk at
/// `place` (`files::tree`), as `App.files` does, opened now: the path stays
/// inside the tree (`confined.rs`), and one that would leave it is a
/// problem, as one that is not there.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_below(
    object: *mut NativeObject,
    headers: *mut ArrayHeader,
    place: *mut ArrayHeader,
    path: *const Str,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let (place, path) = (strings(place), text(path));
    let below = path.clone();
    let open = move || super::files::tree(&place)?.open_regular(&below);
    respond_opened(request(object), strings(headers), &path, "", region, open)
}

/// Responds with the file `open` gives, named `path` for its content type,
/// as `tondo_rt_http_respond_file` says.
fn respond_opened(
    r: &Request,
    mut extra: Vec<String>,
    path: &str,
    download: &str,
    region: *mut crate::regions::Region,
    open: impl FnOnce() -> std::io::Result<std::fs::File> + Send + 'static,
) -> *mut Str {
    let opened = wait(async move {
        let (file, metadata) = blocking(false, move || -> std::io::Result<_> {
            let file = open()?;
            let metadata = file.metadata()?;
            Ok((file, metadata))
        })
        .await??;
        Ok::<_, std::io::Error>((Disk(Some(file)), metadata))
    });
    let (file, metadata) = match opened {
        Some(Ok(opened)) => opened,
        Some(Err(error)) => return crate::strings::str_in(region, error.to_string().as_bytes()),
        None if super::panics::unwinds() => return std::ptr::null_mut(),
        None => return crate::strings::str_in(region, b"the task was cancelled"),
    };
    let length = metadata.len();
    let modified = metadata.modified().ok();
    let seconds = modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    if !download.is_empty() {
        let name = download.replace(['"', '\\'], "_");
        extra.extend(["content-disposition".into(), format!("attachment; filename=\"{name}\"")]);
    }
    let entity = Entity {
        length,
        etag: format!("\"{length:x}-{seconds:x}\""),
        modified: modified.map(|m| (seconds, httpdate::fmt_http_date(m))),
        mime: mime_guess::from_path(path).first_or_octet_stream().to_string(),
    };
    respond_entity(r, extra, entity, |first, size| {
        let chunks = futures_util::stream::unfold((file, first, size), |(mut file, at, left)| async move {
            if left == 0 {
                return None;
            }
            let size = left.min(64 * 1024) as usize;
            let read = file
                .run(move |file| {
                    use std::io::Seek;
                    if at > 0 {
                        file.seek(std::io::SeekFrom::Start(at))?;
                    }
                    let mut buffer = vec![0; size];
                    let count = std::io::Read::read(file, &mut buffer)?;
                    buffer.truncate(count);
                    Ok(buffer)
                })
                .await;
            match read {
                Ok(buffer) if buffer.is_empty() => None,
                Ok(buffer) => {
                    let count = buffer.len() as u64;
                    Some((Ok(Frame::data(Bytes::from(buffer))), (file, 0, left - count)))
                }
                Err(error) => Some((Err(error), (file, 0, 0))),
            }
        });
        Body::Stream(BodyExt::boxed_unsync(StreamBody::new(chunks)))
    });
    crate::strings::str_in(region, b"")
}

/// A file the server reads or writes, each operation done where work that
/// blocks is (`http::blocking`).
struct Disk(Option<std::fs::File>);

impl Disk {
    async fn run<T: Send + 'static>(
        &mut self,
        op: impl FnOnce(&mut std::fs::File) -> std::io::Result<T> + Send + 'static,
    ) -> std::io::Result<T> {
        let mut file = self.0.take().ok_or_else(|| std::io::Error::other("the file failed before"))?;
        let (file, result) = blocking(false, move || {
            let result = op(&mut file);
            (file, result)
        })
        .await?;
        self.0 = Some(file);
        result
    }
}

/// Responds with an embedded file (standard library 14.27) as with a file
/// on disk: its content type from `name`, and the `ETag` of its `tag`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_respond_bytes(
    object: *mut NativeObject,
    headers: *mut ArrayHeader,
    name: *const Str,
    data: *mut ArrayHeader,
    tag: *const Str,
) {
    let (name, tag) = (text(name), text(tag));
    // The array's bytes in place: an embedded array is never changed.
    let data: &[u8] = match data.is_null() {
        true => &[],
        false => unsafe { std::slice::from_raw_parts(super::element(data, 1, 0), (*data).len) },
    };
    let entity = Entity {
        length: data.len() as u64,
        etag: format!("\"{tag}\""),
        modified: None,
        mime: mime_guess::from_path(&name).first_or_octet_stream().to_string(),
    };
    respond_entity(request(object), strings(headers), entity, |first, size| {
        full(Bytes::copy_from_slice(&data[first as usize..(first + size) as usize]))
    });
}

/// What a file answers with: its length, its `ETag`, when it changed, in
/// seconds and as HTTP writes it, and its content type.
struct Entity {
    length: u64,
    etag: String,
    modified: Option<(u64, String)>,
    mime: String,
}

/// Responds with an entity as its request's conditions ask: 304 when it did
/// not change, 416 for a range outside it, or the range asked for (206) or
/// all of it, whose bytes `body` gives from a first byte and a size.
fn respond_entity(r: &Request, mut extra: Vec<String>, entity: Entity, body: impl FnOnce(u64, u64) -> Body) {
    let [none_match, modified_since, asked, if_range] =
        ["if-none-match", "if-modified-since", "range", "if-range"].map(|name| r.header(name).map(String::from));
    let Entity { length, etag, modified, mime } = entity;
    let unchanged = match (none_match, modified_since, &modified) {
        (Some(tags), _, _) => tags.split(',').any(|tag| tag.trim() == etag || tag.trim() == "*"),
        (None, Some(since), Some((seconds, _))) => httpdate::parse_http_date(&since)
            .ok()
            .and_then(|since| since.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|since| since.as_secs() >= *seconds),
        _ => false,
    };
    let last_modified = modified.map(|(_, text)| text).unwrap_or_default();
    extra.extend(["accept-ranges".into(), "bytes".into(), "etag".into(), etag.clone()]);
    if !last_modified.is_empty() {
        extra.extend(["last-modified".into(), last_modified.clone()]);
    }
    if unchanged {
        r.send(response(304, extra.iter().map(String::as_str), Body::Empty));
        return;
    }
    // A range holds only while the file is the one `If-Range` names.
    let asked = asked.filter(|_| if_range.as_ref().is_none_or(|tag| *tag == etag || *tag == last_modified));
    let (status, first, last) = match asked.map(|value| range(&value, length)) {
        Some(Ok(Some((first, last)))) => (206, first, last),
        Some(Err(())) => {
            extra.extend(["content-range".into(), format!("bytes */{length}")]);
            r.send(response(416, extra.iter().map(String::as_str), Body::Empty));
            return;
        }
        _ => (200, 0, length.saturating_sub(1)),
    };
    let size = if length == 0 { 0 } else { last - first + 1 };
    extra.extend(["content-type".into(), mime, "content-length".into(), size.to_string()]);
    if status == 206 {
        extra.extend(["content-range".into(), format!("bytes {first}-{last}/{length}")]);
    }
    if r.method == hyper::Method::HEAD || size == 0 {
        r.send(response(status, extra.iter().map(String::as_str), Body::Empty));
        return;
    }
    r.send(response(status, extra.iter().map(String::as_str), body(first, size)));
}

/// Writes the body to a file as it arrives, which takes the place of the
/// one there once it is whole. How many bytes, or -1 with the failure
/// recorded.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_save_body(object: *mut NativeObject, path: *const Str) -> i64 {
    let path = text(path);
    save_arriving(request(object), 0, move |_| whole(&path))
}

/// Writes the body as it arrives to the file at `path` below the directory
/// `root`, as `App.uploads` takes one, from `offset` on, which keeps the
/// bytes before it: an upload that resumes. The path stays inside the
/// directory (`confined.rs`), and one that would leave it fails as
/// `outside`. How many bytes the file has after, or -1 with the failure
/// recorded.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_save_body_below(
    object: *mut NativeObject,
    root: *const Str,
    path: *const Str,
    offset: i64,
) -> i64 {
    save_arriving(request(object), offset, below(text(root), text(path)))
}

/// Writes the bytes that a middleware gave on for the body to a file, as
/// what arrives is written. The body's limit is on what arrives: these are
/// the program's own, and have none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_save_given(
    object: *mut NativeObject,
    path: *const Str,
    data: *mut ArrayHeader,
) -> i64 {
    let path = text(path);
    save(request(object), 0, Some(given(data)), move |_| whole(&path))
}

/// Writes the bytes given on for the body, as `tondo_rt_http_save_given`
/// does, to the file at `path` below the directory `root`. They are whole
/// already, so from offset 0 they take the place of the file at once, where
/// what arrives is written in it (`tondo_rt_http_save_body_below`), and
/// from another they go after what it has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_save_given_below(
    object: *mut NativeObject,
    root: *const Str,
    path: *const Str,
    offset: i64,
    data: *mut ArrayHeader,
) -> i64 {
    let (r, root, path, given) = (request(object), text(root), text(path), given(data));
    if offset > 0 {
        return save(r, offset, Some(given), below(root, path));
    }
    save(r, 0, Some(given), move |_| whole_below(&root, &path))
}

/// The bytes given on for a body, copied out of the program's array.
fn given(
    data: *mut ArrayHeader,
) -> impl hyper::body::Body<Data = Bytes, Error = Box<dyn std::error::Error + Send + Sync>> + Send + Unpin + 'static {
    let bytes = Bytes::copy_from_slice(unsafe { array_items::<u8>(data) });
    http_body_util::Full::new(bytes).map_err(|never| match never {})
}

/// Makes the folders the file at `path` is in.
fn make_folders(path: &str) -> std::io::Result<()> {
    confined::names_file(path.as_ref())?;
    std::path::Path::new(path).parent().map_or(Ok(()), std::fs::create_dir_all)
}

/// The directory `root`, which is made, held open, with the directories
/// that `path` is in below it made too.
fn folders_below(root: &str, path: &str) -> std::io::Result<Root> {
    confined::names_file(path.as_ref())?;
    // The directory the program gave, made as it gave it.
    std::fs::create_dir_all(root)?;
    let tree = Root::open(root)?;
    if let Some(parent) = std::path::Path::new(path).parent().and_then(|parent| parent.to_str()) {
        tree.create_directories(parent)?;
    }
    Ok(tree)
}

/// The file that takes what arrives, and how it takes the place of the one
/// there once it is whole: dropped before, as when the body fails or its
/// task is cancelled, it goes, and the other stays as it was.
struct Landing {
    file: Disk,
    place: Place,
}

enum Place {
    /// The file is the one there.
    Itself,
    /// The file is beside the one there, whose name it takes, or, when the
    /// system refuses that, as for a file that something is mounted on, is
    /// copied over it: the one there, open to be written, if there is one.
    Beside(Beside<Dir>, Option<std::fs::File>),
    /// The file has no name, and is copied over the one there.
    Over(std::fs::File),
}

/// Whether the system refuses to make or to rename a file where another may
/// still be written: a directory that is not the process's to change, one
/// whose sticky bit keeps the files of others, a disk only to read, and a
/// file that something is mounted on.
fn refuses(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM | libc::EROFS | libc::EBUSY | libc::EXDEV))
}

/// A failure in the system's temporary directory, which it names, as the
/// path of who asked is not at fault.
fn elsewhere(error: std::io::Error) -> std::io::Error {
    std::io::Error::other(format!("the temporary directory {}: {error}", std::env::temp_dir().display()))
}

impl Landing {
    fn itself(file: std::fs::File) -> Landing {
        Landing { file: Disk(Some(file)), place: Place::Itself }
    }

    /// What arrives goes in the file that `beside` makes by the one there,
    /// `there`, or, if none can be made, in one of the system's temporary
    /// directory. So does what goes where the program prints, whoever names
    /// it: what it prints after would go on in the file replaced.
    fn new(
        there: Option<std::fs::File>,
        beside: impl FnOnce() -> std::io::Result<(std::fs::File, Beside<Dir>)>,
    ) -> std::io::Result<Landing> {
        match there {
            Some(there) if prints(&there) => Landing::over(there),
            there => match (beside(), there) {
                (Ok((file, beside)), there) => {
                    Ok(Landing { file: Disk(Some(file)), place: Place::Beside(beside, there) })
                }
                (Err(error), Some(there)) if refuses(&error) => Landing::over(there),
                (Err(error), _) => Err(error),
            },
        }
    }

    /// What arrives goes in a file of the system's temporary directory with
    /// no name, so that nothing is left of it however the program ends.
    fn over(there: std::fs::File) -> std::io::Result<Landing> {
        use std::os::unix::fs::OpenOptionsExt;
        loop {
            let path = std::env::temp_dir().join(confined::temporary_name("body".as_ref()));
            let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path);
            match file.and_then(|file| std::fs::remove_file(&path).map(|()| file)) {
                Ok(file) => return Ok(Landing { file: Disk(Some(file)), place: Place::Over(there) }),
                // Another's, as `Beside::new` may find one: the next count.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(elsewhere(error)),
            }
        }
    }

    async fn write(&mut self, data: Bytes) -> std::io::Result<()> {
        let written = self.file.run(move |file| std::io::Write::write_all(file, &data)).await;
        if let Place::Over(_) = self.place { written.map_err(elsewhere) } else { written }
    }

    /// Gives the file, whole now, the place of the one there.
    async fn place(self) -> std::io::Result<()> {
        let Some(file) = self.file.0 else { return Err(std::io::Error::other("the file failed before")) };
        let (from, over) = match self.place {
            Place::Itself => return Ok(()),
            Place::Over(there) => (file, there),
            Place::Beside(beside, there) => match (blocking(false, move || beside.place(file)).await?, there) {
                (Ok(()), _) => return Ok(()),
                (Err((error, beside)), Some(there)) if refuses(&error) => (beside.again()?, there),
                (Err((error, _)), _) => return Err(error),
            },
        };
        let turn = turn_over(&over)?.lock_owned().await;
        blocking(true, move || {
            let _turn = turn;
            copy_over(from, over)
        })
        .await?
    }
}

/// A body that is copied over a file, which only the disk can hold: the end
/// of the program waits for it, as a process that ends in the middle leaves
/// the file with the start of one and the end of the other.
struct Copying;

struct Copies {
    running: usize,
    /// How many `NoCopies` keep new ones from beginning.
    kept_out: usize,
    /// Whether `copies_end` is to run when the process ends.
    listed: bool,
    /// The program ends: none starts.
    ended: bool,
}

static COPIES: (Mutex<Copies>, std::sync::Condvar) =
    (Mutex::new(Copies { running: 0, kept_out: 0, listed: false, ended: false }), std::sync::Condvar::new());
/// Told as each copy ends, for a task that waits for them.
static COPIED: tokio::sync::Notify = tokio::sync::Notify::const_new();

impl Copying {
    /// On a thread of the pool, which waits here while a `NoCopies` is held.
    fn begin() -> std::io::Result<Copying> {
        let kept_out = |copies: &mut Copies| copies.kept_out > 0 && !copies.ended;
        let mut copies = COPIES.1.wait_while(lock(&COPIES.0), kept_out).unwrap_or_else(|e| e.into_inner());
        if copies.ended {
            return Err(std::io::Error::other("the program is ending"));
        }
        if !std::mem::replace(&mut copies.listed, true) {
            crate::at_exit(copies_end);
        }
        copies.running += 1;
        Ok(Copying)
    }
}

impl Drop for Copying {
    fn drop(&mut self) {
        lock(&COPIES.0).running -= 1;
        COPIES.1.notify_all();
        COPIED.notify_waiters();
    }
}

/// No copy begins while it is held: the program that takes the process's
/// place comes after those under way, and one that began meanwhile would be
/// cut, or would take the time of those before it.
pub(crate) struct NoCopies;

impl NoCopies {
    pub(crate) fn begin() -> NoCopies {
        lock(&COPIES.0).kept_out += 1;
        NoCopies
    }

    /// The task waits for the copies under way, for as long as the program's
    /// end does. False when it was cancelled meanwhile, as by a signal.
    pub(crate) fn wait(&self) -> bool {
        let none = || lock(&COPIES.0).running == 0;
        if none() {
            return true;
        }
        let ended = async move {
            loop {
                // Made before the look, it hears of a copy that ends after.
                let copied = COPIED.notified();
                if none() {
                    return;
                }
                copied.await;
            }
        };
        wait(async move { tokio::time::timeout(crate::tasks::PANIC_GRACE, ended).await.is_ok() }).is_some()
    }
}

impl Drop for NoCopies {
    fn drop(&mut self) {
        lock(&COPIES.0).kept_out -= 1;
        COPIES.1.notify_all();
    }
}

/// The process ends: waits for the copies under way, for as long as the
/// cleanups of a program that ends have (`PANIC_GRACE`), and none starts. A
/// second signal ends the process with no such wait, as it does those
/// cleanups.
extern "C" fn copies_end(_: *mut u8) {
    let mut copies = lock(&COPIES.0);
    copies.ended = true;
    COPIES.1.notify_all();
    let _ = COPIES.1.wait_timeout_while(copies, crate::tasks::PANIC_GRACE, |copies| copies.running > 0);
}

/// A library that ended is called again: it copies as before, and its next
/// end waits for its copies.
pub(crate) fn copy_again() {
    let mut copies = lock(&COPIES.0);
    (copies.listed, copies.ended) = (false, false);
}

/// A turn to copy over a file, which who has it holds.
type Turn = Arc<tokio::sync::Mutex<()>>;

/// The turn to copy over a file: one copy at a time over each, by its
/// device and number, so that two bodies do not mix, and one over another
/// waits for none.
fn turn_over(file: &std::fs::File) -> std::io::Result<Turn> {
    use std::os::unix::fs::MetadataExt;
    static TURNS: Mutex<Vec<((u64, u64), Turn)>> = Mutex::new(Vec::new());
    let id = file.metadata().map(|found| (found.dev(), found.ino()))?;
    let mut turns = lock(&TURNS);
    // Those that nobody has or waits for go.
    turns.retain(|(_, turn)| Arc::strong_count(turn) > 1);
    if let Some((_, turn)) = turns.iter().find(|(of, _)| *of == id) {
        return Ok(turn.clone());
    }
    let turn = Turn::default();
    turns.push((id, turn.clone()));
    Ok(turn)
}

/// Copies `from`, whole, over the file `over`: first what goes past its
/// end, which a full disk refuses while the file can still be cut back to
/// what it was, then the rest, where it has its room already.
fn copy_over(mut from: std::fs::File, mut over: std::fs::File) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let _copying = Copying::begin()?;
    crate::tasks::stalls::here(crate::tasks::stalls::Point::Copy);
    let (new, old) = (from.metadata()?.len(), over.metadata()?.len());
    if new > old {
        from.seek(SeekFrom::Start(old))?;
        over.seek(SeekFrom::Start(old))?;
        if let Err(error) = std::io::copy(&mut from, &mut over) {
            let _ = over.set_len(old);
            return Err(error);
        }
    }
    from.rewind()?;
    over.rewind()?;
    std::io::copy(&mut from.take(old), &mut over)?;
    over.set_len(new)
}

/// Opens the file at `path` below the directory `root` to write in it from
/// an offset, from 0 emptied, with the directories it is in made.
fn below(root: String, path: String) -> impl FnOnce(u64) -> std::io::Result<Landing> + Send + 'static {
    move |offset| {
        let mut options = cap_std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(offset == 0);
        folders_below(&root, &path)?.open_file(&path, &options).map(Landing::itself)
    }
}

/// A file that takes the place of the one at `path` below the directory
/// `root` once it is whole, with the directories it is in made. The one
/// there must be a regular file that may be written: a device or a pipe is
/// refused.
fn whole_below(root: &str, path: &str) -> std::io::Result<Landing> {
    let tree = folders_below(root, path)?;
    let there = found(tree.open_file(path, cap_std::fs::OpenOptions::new().write(true)))?;
    Landing::new(there, || tree.beside(path))
}

/// `whole_below` for a path that the program gave, as it gave it, which may
/// be that of a device or a pipe too: that one is written as it is. A file
/// that the path names by the descriptor that has it open stays the same.
fn whole(path: &str) -> std::io::Result<Landing> {
    use std::path::Path;
    make_folders(path)?;
    let there = match found(std::fs::OpenOptions::new().write(true).open(path))? {
        Some(there) if !there.metadata()?.is_file() => return Ok(Landing::itself(there)),
        Some(there) if ["/dev/fd", "/proc"].iter().any(|own| Path::new(path).starts_with(own)) => {
            return Landing::over(there);
        }
        there => there,
    };
    let beside = || {
        let real = confined::settled(path.as_ref(), |path| path.canonicalize(), |path| path.read_link())?;
        let name = real.file_name().ok_or(ErrorKind::InvalidInput)?;
        let parent = real.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let directory = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
        let permissions = directory.metadata(name).ok().map(|found| found.permissions());
        Beside::new(directory, name, permissions)
    };
    Landing::new(there, beside)
}

/// The file opened, or none where there is none.
fn found(opened: std::io::Result<std::fs::File>) -> std::io::Result<Option<std::fs::File>> {
    match opened {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        opened => opened.map(Some),
    }
}

/// Whether the program's standard output or its errors go to `file`.
fn prints(file: &std::fs::File) -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;
    let id = |file: std::io::Result<std::fs::File>| file.and_then(|file| file.metadata()).map(|m| (m.dev(), m.ino()));
    let own = |fd: std::os::fd::BorrowedFd<'_>| id(fd.try_clone_to_owned().map(Into::into)).ok();
    let there = id(file.try_clone()).ok();
    there.is_some() && [own(std::io::stdout().as_fd()), own(std::io::stderr().as_fd())].contains(&there)
}

/// The kind of a failure to write a file: `outside` for a path that would
/// leave its directory, else `body`.
fn writing(error: &std::io::Error) -> &'static str {
    if super::confined::left(error) { "outside" } else { "body" }
}

/// What a write of a body to a file gives: the file's length, or -1 with the
/// failure recorded; none, when the task was cancelled.
fn saved_as(r: &Request, saved: Option<std::io::Result<u64>>) -> i64 {
    let failure = match saved {
        Some(Ok(length)) => return length as i64,
        Some(Err(error)) => (writing(&error), error.to_string()),
        None => ("body", "the task was cancelled".into()),
    };
    *lock(&r.failure) = Some(failure);
    -1
}

/// Writes the body that arrives as `save` does. One whose length says
/// already that it is past its limit fails before a file is touched, and is
/// left where it is, for the request's end to read (`REFUSED_BODY`).
fn save_arriving(r: &Request, offset: i64, open: impl FnOnce(u64) -> std::io::Result<Landing> + Send + 'static) -> i64 {
    if crate::tasks::refused() {
        return -1;
    }
    if r.past_limit() {
        r.taken.store(true, std::sync::atomic::Ordering::Release);
        r.answering.exceeded.store(true, std::sync::atomic::Ordering::Release);
        return saved_as(r, Some(Err(ErrorKind::FileTooLarge.into())));
    }
    save(r, offset, r.take_body(), open)
}

/// Writes a body to the file `open` gives for an offset, from that offset
/// on. How many bytes the file has after, or -1 with the failure recorded.
fn save<B>(
    r: &Request,
    offset: i64,
    body: Option<B>,
    open: impl FnOnce(u64) -> std::io::Result<Landing> + Send + 'static,
) -> i64
where
    B: hyper::body::Body<Data = Bytes, Error = Box<dyn std::error::Error + Send + Sync>> + Send + Unpin + 'static,
{
    let saved = bring(async move {
        let offset = u64::try_from(offset).unwrap_or(0);
        let mut landing = blocking(false, move || -> std::io::Result<_> {
            use std::io::Seek;
            let mut landing = open(offset)?;
            let Disk(Some(file)) = &mut landing.file else { return Err(ErrorKind::NotFound.into()) };
            let length = file.metadata()?.len();
            if offset > length {
                return Err(std::io::Error::other(format!(
                    "the file has {length} bytes, fewer than the offset {offset}"
                )));
            }
            file.set_len(offset)?;
            file.seek(std::io::SeekFrom::Start(offset))?;
            Ok(landing)
        })
        .await??;
        if let Some(mut body) = body {
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(std::io::Error::other)?;
                if let Ok(data) = frame.into_data() {
                    landing.write(data).await?;
                }
            }
        }
        let length = landing.file.run(|file| Ok(file.metadata()?.len())).await?;
        landing.place().await?;
        Ok(length)
    });
    saved_as(r, saved)
}

// ---------------------------------------------------------------------------
// Multipart uploads
// ---------------------------------------------------------------------------

struct Form {
    failure: Failure,
    reader: Option<Arc<tokio::sync::Mutex<multer::Multipart<'static>>>>,
}

/// One part of a multipart body: its name, file name and content type, and
/// its bytes until read.
struct Upload {
    failure: Failure,
    done: bool,
    name: String,
    file_name: String,
    content_type: String,
    field: Mutex<Option<multer::Field<'static>>>,
}

/// Whether the body was taken to be read already.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_request_taken(object: *mut NativeObject) -> u8 {
    request(object).taken.load(std::sync::atomic::Ordering::Acquire) as u8
}

/// The parts of a `multipart/form-data` body that a middleware read and
/// gave on, from its bytes and the content type the request has now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_request_form_of(
    _object: *mut NativeObject,
    content_type: *const Str,
    data: *mut ArrayHeader,
) -> *mut NativeObject {
    let data = Bytes::copy_from_slice(unsafe { array_items::<u8>(data) });
    match multer::parse_boundary(text(content_type)) {
        Ok(boundary) => {
            let stream = futures_util::stream::once(async move { Ok::<Bytes, std::convert::Infallible>(data) });
            let reader = multer::Multipart::new(stream, boundary);
            native::new(Form { failure: Mutex::new(None), reader: Some(Arc::new(tokio::sync::Mutex::new(reader))) })
        }
        _ => native::new(Form {
            failure: Mutex::new(Some(("body", "it is not multipart/form-data".into()))),
            reader: None,
        }),
    }
}

/// A body's data for multer 3.1, whose end comes a poll after the data
/// that came with it. Looking for the first boundary, multer polls the body
/// a second time within one `poll_next_field` and, at the end, fails with
/// `IncompleteStream` before it looks at the bytes it just took: a form
/// whose last bytes came with the body's end failed.
struct DeferEnd<S> {
    data: S,
    /// Whether data came since the body last made its reader wait.
    came: bool,
    /// Whether the next poll gives the end.
    ended: bool,
}

impl<S, T, E> futures_util::Stream for DeferEnd<S>
where
    S: futures_util::Stream<Item = Result<T, E>> + Unpin,
{
    type Item = Result<T, E>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if std::mem::take(&mut this.ended) {
            return Poll::Ready(None);
        }
        match Pin::new(&mut this.data).poll_next(context) {
            Poll::Ready(Some(Ok(data))) => {
                this.came = true;
                Poll::Ready(Some(Ok(data)))
            }
            Poll::Ready(None) if std::mem::take(&mut this.came) => {
                // multer, woken, polls again, and sees the end then.
                this.ended = true;
                context.waker().wake_by_ref();
                Poll::Pending
            }
            Poll::Pending => {
                this.came = false;
                Poll::Pending
            }
            other => other,
        }
    }
}

/// The reader of a form's parts from its body, whose end it defers
/// (`DeferEnd`).
fn form_reader<B>(body: B, boundary: String) -> multer::Multipart<'static>
where
    B: hyper::body::Body + Unpin + Send + 'static,
    B::Data: Into<Bytes> + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let data = http_body_util::BodyDataStream::new(body);
    multer::Multipart::new(DeferEnd { data, came: false, ended: false }, boundary)
}

/// The parts of a `multipart/form-data` body, read as they arrive, by the
/// content type the request has now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_request_form(
    object: *mut NativeObject,
    content_type: *const Str,
) -> *mut NativeObject {
    let r = request(object);
    let boundary = multer::parse_boundary(text(content_type));
    let body = match crate::panics::alone_cannot("uses an open file or connection") {
        true => None,
        false => r.take_body(),
    };
    match (boundary, body) {
        (Ok(boundary), Some(body)) => {
            let reader = form_reader(body, boundary);
            native::new(Form { failure: Mutex::new(None), reader: Some(Arc::new(tokio::sync::Mutex::new(reader))) })
        }
        (Ok(_), None) => {
            native::new(Form { failure: Mutex::new(Some(("body", "the body was already read".into()))), reader: None })
        }
        _ => native::new(Form {
            failure: Mutex::new(Some(("body", "it is not multipart/form-data".into()))),
            reader: None,
        }),
    }
}

fn upload(failure: Option<(&'static str, String)>, field: Option<multer::Field<'static>>) -> *mut NativeObject {
    let describe = |f: &multer::Field<'static>| {
        (
            f.name().unwrap_or_default().to_string(),
            f.file_name().unwrap_or_default().to_string(),
            f.content_type().map(|m| m.to_string()).unwrap_or_default(),
        )
    };
    let (name, file_name, content_type) = field.as_ref().map(describe).unwrap_or_default();
    native::new(Upload {
        failure: Mutex::new(failure),
        done: field.is_none(),
        name,
        file_name,
        content_type,
        field: Mutex::new(field),
    })
}

/// The next part, or the end.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_form_next(form: *mut NativeObject) -> *mut NativeObject {
    let Some(reader) = native::get::<Form>(form).and_then(|f| f.reader.clone()) else { return upload(None, None) };
    match bring(async move { reader.lock().await.next_field().await }) {
        Some(Ok(field)) => upload(None, field),
        Some(Err(error)) => upload(Some(("body", error.to_string())), None),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => upload(Some(("protocol", "the task was cancelled".into())), None),
    }
}

/// `name\tfileName\tcontentType`, or an empty string at the end.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_upload_head(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    match native::get::<Upload>(object) {
        Some(u) if !u.done => {
            crate::strings::str_in(region, format!("{}\t{}\t{}", u.name, u.file_name, u.content_type).as_bytes())
        }
        _ => crate::strings::str_in(region, b""),
    }
}

/// A part's bytes as they arrive, once: none after that, with the failure
/// recorded as `taken`, which says why a read or a save before failed, when
/// one did.
fn take_field(u: &Upload) -> Option<multer::Field<'static>> {
    let field = lock(&u.field).take();
    if field.is_none() {
        let mut failure = lock(&u.failure);
        let why = failure.take().map_or("its bytes were read or saved already".into(), |(_, why)| why);
        *failure = Some(("taken", why));
    }
    field
}

/// A part's bytes; on a failure, the failure recorded.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_upload_read(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let Some(u) = native::get::<Upload>(object) else { return crate::arrays::byte_array_in(region, &[]) };
    if crate::tasks::refused() {
        return crate::arrays::byte_array_in(region, &[]);
    }
    let Some(field) = take_field(u) else { return crate::arrays::byte_array_in(region, &[]) };
    match wait(async move { field.bytes().await }) {
        Some(Ok(bytes)) => crate::arrays::byte_array_in(region, &bytes),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        outcome => {
            let message = match outcome {
                Some(Err(error)) => error.to_string(),
                _ => "the task was cancelled".into(),
            };
            *lock(&u.failure) = Some(("body", message));
            crate::arrays::byte_array_in(region, &[])
        }
    }
}

/// Writes a part to a file as it arrives, which takes the place of the one
/// there once it is whole; how many bytes, or -1 with the failure recorded.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_upload_save(object: *mut NativeObject, path: *const Str) -> i64 {
    let path = text(path);
    upload_save(object, move || whole(&path))
}

/// Writes a part, as `tondo_rt_http_upload_save` does, to the file at
/// `path` below the directory `root`, as `App.uploads` takes one: the path
/// stays inside the directory (`confined.rs`), and one that would leave it
/// fails as `outside`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_http_upload_save_below(
    object: *mut NativeObject,
    root: *const Str,
    path: *const Str,
) -> i64 {
    let (root, path) = (text(root), text(path));
    upload_save(object, move || whole_below(&root, &path))
}

/// Writes a part to the file `open` gives, as `tondo_rt_http_upload_save`
/// says.
fn upload_save(object: *mut NativeObject, open: impl FnOnce() -> std::io::Result<Landing> + Send + 'static) -> i64 {
    let Some(u) = native::get::<Upload>(object) else { return -1 };
    if crate::tasks::refused() {
        return -1;
    }
    let Some(mut field) = take_field(u) else { return -1 };
    let saved = wait(async move {
        let (mut landing, mut total) = (blocking(false, open).await??, 0u64);
        while let Some(chunk) = field.chunk().await.map_err(std::io::Error::other)? {
            total += chunk.len() as u64;
            landing.write(chunk).await?;
        }
        landing.place().await?;
        Ok::<u64, std::io::Error>(total)
    });
    match saved {
        Some(Ok(total)) => total as i64,
        outcome => {
            let (kind, message) = match outcome {
                Some(Err(error)) => (writing(&error), error.to_string()),
                _ => ("body", "the task was cancelled".into()),
            };
            *lock(&u.failure) = Some((kind, message));
            -1
        }
    }
}

// ---------------------------------------------------------------------------
// WebSockets and event streams
// ---------------------------------------------------------------------------

/// Accepts a WebSocket the request asks for: answers 101 and gives the
/// socket, or one that failed when the request is not a WebSocket's.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_accept_websocket(object: *mut NativeObject) -> *mut NativeObject {
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
    use tokio_tungstenite::tungstenite::protocol::Role;
    let r = request(object);
    let failed = |message: &str| {
        let socket = super::http::Socket::failed("protocol", message.to_string());
        native::new(socket)
    };
    if crate::tasks::refused() {
        return failed("the task was cancelled");
    }
    let (Some((upgrade, counted)), Some(key)) = (lock(&r.upgrade).take(), r.header("sec-websocket-key")) else {
        r.send(plain(400, "a WebSocket handshake was expected"));
        return failed("the request does not open a WebSocket");
    };
    let accept = derive_accept_key(key.as_bytes());
    let headers = ["upgrade", "websocket", "connection", "Upgrade", "sec-websocket-accept", accept.as_str()];
    r.send(built(101, headers, Body::Empty));
    let upgraded = wait(async move {
        let upgraded = upgrade.await?;
        let io = hyper_util::rt::TokioIo::new(upgraded);
        Ok::<_, hyper::Error>(tokio_tungstenite::WebSocketStream::from_raw_socket(io, Role::Server, None).await)
    });
    match upgraded {
        Some(Ok(connection)) => {
            let mut socket = socket(connection);
            socket.served = Mutex::new(Some(counted));
            native::new(socket)
        }
        Some(Err(error)) => failed(&error.to_string()),
        None if super::panics::unwinds() => std::ptr::null_mut(),
        None => failed("the task was cancelled"),
    }
}

/// The running task takes the socket a server accepted, to run its handler:
/// the server's `stop` waits for it (`tondo_rt_http_websocket_served`), and
/// cancels it once its grace passed.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_websocket_serving(socket: *mut NativeObject) {
    let Some(life) = serving_life(socket) else { return };
    let me = super::tasks::current_id();
    // Under the lock `Life::close` takes after it says the phase: either it
    // finds the task there, or this finds the server closed.
    let mut talking = lock(&life.talking);
    match *life.phase.borrow() {
        Phase::Closed => {
            drop(talking);
            super::tasks::cancel_by_id(me);
        }
        _ => talking.push(me),
    }
}

/// The handler of a socket a server accepted ended: the server waits for it
/// no more.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_http_websocket_served(socket: *mut NativeObject) {
    let Some(life) = serving_life(socket) else { return };
    let me = super::tasks::current_id();
    lock(&life.talking).retain(|&task| task != me);
    drop(super::http::served(socket).and_then(|counted| lock(counted).take()));
}

/// Whether the server that accepted the socket stops, while its handler runs.
pub(crate) fn stopping(socket: *mut NativeObject) -> bool {
    serving_life(socket).is_some_and(|life| *life.phase.borrow() != Phase::Serving)
}

/// Ends once the server that accepted the socket stops; for a client's
/// socket, or one whose handler ended, never.
pub(crate) fn stops(socket: *mut NativeObject) -> impl Future<Output = ()> + Send + 'static {
    let phase = serving_life(socket).map(|life| life.phase.subscribe());
    async move {
        match phase {
            Some(mut phase) => _ = phase.wait_for(|phase| *phase != Phase::Serving).await,
            None => std::future::pending().await,
        }
    }
}

/// The life of the server that accepted the socket, while its handler runs.
fn serving_life(socket: *mut NativeObject) -> Option<Arc<Life>> {
    lock(super::http::served(socket)?).as_ref().map(|counted| counted.0.clone())
}

#[cfg(test)]
mod tests {
    /// In a library, a connection's turn that a worker takes after the
    /// library's stop ended the HTTP runtime starts no other, which nothing
    /// would end and whose threads would keep the library loaded: the
    /// connection ends. It runs in a process of its own, a library's, as it
    /// ends the runtime the other tests use.
    #[test]
    fn a_turn_after_the_http_runtime_ended_builds_none() {
        use std::sync::atomic::Ordering::{Relaxed, SeqCst};
        if std::env::var_os("TONDO_HTTP_ENDED_ALONE").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "server::tests::a_turn_after_the_http_runtime_ended_builds_none"])
                .args(["--test-threads", "1", "--nocapture"])
                .env("TONDO_HTTP_ENDED_ALONE", "1")
                .output()
                .unwrap();
            let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}{stderr}");
            return;
        }
        crate::LIBRARY.store(true, Relaxed);
        crate::http::runtime();
        crate::http::stop();
        let connection = super::Turning::new();
        connection.start(std::future::pending::<()>());
        *super::lock(&connection.held) = Some(connection.clone());
        crate::tasks::Turned::turn(connection.clone());
        assert!(crate::http::running().is_none(), "the turn started another runtime");
        assert!(connection.done.load(SeqCst), "the connection did not end");
        assert!(super::lock(&connection.future).is_none() && super::lock(&connection.held).is_none());
    }

    /// A pipe where a body goes takes no file's place: an upload below a
    /// directory is refused, whether or not something reads the pipe, and a
    /// path the program gave is written in the pipe itself.
    #[test]
    fn a_pipe_where_a_body_goes_is_not_replaced() {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        let root = std::env::temp_dir().join(format!("tondo-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let (directory, pipe) = (root.to_str().unwrap(), root.join("pipe"));
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0, "{}", std::io::Error::last_os_error());
        let refused = |when: &str| assert!(super::whole_below(directory, "pipe").is_err(), "taken {when}");
        refused("with no reader");
        // Open to read without waiting for who writes, so that a write
        // does not wait either.
        let reader = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&pipe).unwrap();
        refused("with a reader");
        let landing = super::whole(pipe.to_str().unwrap()).unwrap();
        assert!(matches!(landing.place, super::Place::Itself), "it would take the pipe's place");
        drop(reader);
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap()).collect();
        assert!(left.len() == 1 && left[0].file_type().unwrap().is_fifo(), "{left:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A file whose name the system does not give to another, as in a
    /// directory that is no longer the process's to change, has a body
    /// copied over it once whole, longer or shorter, and stays the same
    /// file. Root changes the directory all the same, and the file.
    #[test]
    fn a_body_is_copied_over_a_file_it_cannot_replace() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = std::env::temp_dir().join(format!("tondo-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let file = root.join("file");
        for (closed_first, body) in [(false, "longer than it"), (true, "longer than it"), (false, "two"), (true, "two")]
        {
            std::fs::write(&file, "the file").unwrap();
            let before = std::fs::metadata(&file).unwrap().ino();
            if closed_first {
                mode(0o555);
            }
            let mut landing = super::whole(file.to_str().unwrap()).unwrap();
            mode(0o555);
            crate::http::runtime().block_on(async {
                landing.write(body.into()).await.unwrap();
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "the file", "before it is whole");
                landing.place().await.unwrap();
            });
            mode(0o755);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), body, "closed first: {closed_first}");
            if unsafe { libc::geteuid() } != 0 {
                assert_eq!(std::fs::metadata(&file).unwrap().ino(), before, "another file took its place");
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A temporary file goes on to the next name while others are taken, as
    /// by a process of the same number that died before it took its own out.
    /// It runs alone, as the names count the process's files.
    #[test]
    fn a_temporary_name_taken_goes_on_to_the_next() {
        if !crate::passes_alone("server::tests::a_temporary_name_taken_goes_on_to_the_next", None) {
            return;
        }
        let taken: Vec<_> = (0..50)
            .map(|count| std::env::temp_dir().join(format!(".body.tondo-{}-{count}", std::process::id())))
            .collect();
        for path in &taken {
            std::fs::write(path, "another's").unwrap();
        }
        let there = std::fs::File::open("/dev/null").unwrap();
        let landing = super::Landing::over(there).map(|landing| landing.file.0.unwrap().metadata().unwrap().len());
        let left = taken.iter().filter(|path| std::fs::remove_file(path).is_ok()).count();
        assert_eq!((landing.unwrap(), left), (0, 50), "it took another's file");
    }

    /// The end of the process waits for a copy under way, and none starts
    /// once it began. The copy ends here only once that end waits for it.
    #[test]
    fn the_end_waits_for_a_copy() {
        let ended = |status: std::process::ExitStatus, out: &str, err: &str| {
            assert!(status.success() && err.contains("the copy ended, and no other began"), "{status}\n{out}\n{err}");
        };
        if !crate::alone_in_process("server::tests::the_end_waits_for_a_copy", ended) {
            return;
        }
        let (begun, under_way) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _copying = super::Copying::begin().unwrap();
            begun.send(()).unwrap();
            let ended = super::COPIES.1.wait_while(super::lock(&super::COPIES.0), |copies| !copies.ended).unwrap();
            drop(ended);
            assert!(super::Copying::begin().is_err());
            eprintln!("the copy ended, and no other began");
        });
        under_way.recv().unwrap();
        std::process::exit(0);
    }

    /// While copies are kept out one that would begin waits, those under way
    /// end, and it begins once they may again.
    #[test]
    fn a_copy_kept_out_begins_once_it_may() {
        let ended = |status: std::process::ExitStatus, out: &str, err: &str| {
            assert!(status.success() && err.contains("it began once it might"), "{status}\n{out}\n{err}");
        };
        if !crate::alone_in_process("server::tests::a_copy_kept_out_begins_once_it_may", ended) {
            return;
        }
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        static MAY: AtomicBool = AtomicBool::new(false);
        let under_way = super::Copying::begin().unwrap();
        let none = super::NoCopies::begin();
        let next = std::thread::spawn(|| {
            let _copying = super::Copying::begin().unwrap();
            assert!(MAY.load(SeqCst), "a copy began while they were kept out");
        });
        drop(under_way);
        assert!(none.wait(), "nothing is under way, and nobody cancelled it");
        MAY.store(true, SeqCst);
        drop(none);
        next.join().unwrap();
        eprintln!("it began once it might");
    }

    /// Bodies copied over one file go one at a time; one over another file
    /// waits for none of them.
    #[test]
    fn copies_over_one_file_take_turns() {
        let root = std::env::temp_dir().join(format!("tondo-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let [one, again, other] = ["one", "one", "other"].map(|name| std::fs::File::create(root.join(name)).unwrap());
        let held = super::turn_over(&one).unwrap().try_lock_owned().unwrap();
        assert!(super::turn_over(&again).unwrap().try_lock_owned().is_err(), "two copies over one file");
        assert!(super::turn_over(&other).unwrap().try_lock_owned().is_ok(), "a copy waits for another file's");
        drop(held);
        assert!(super::turn_over(&again).unwrap().try_lock_owned().is_ok(), "the turn was not given back");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A future that ended, as one a library's end ended and its wake left
    /// among those the workers turn, turns to nothing: it enters no runtime
    /// of HTTP, which the library's next life would build for it.
    #[test]
    fn an_ended_future_turns_without_entering_the_runtime() {
        let turning = super::Turning::new();
        turning.abandon();
        crate::tasks::Turned::turn(turning.clone());
        assert!(!turning.entered.load(std::sync::atomic::Ordering::SeqCst), "an ended future entered the runtime");
    }

    /// A library's end starts a thread to end its host's futures only for
    /// one still turning: their list keeps those that ended, or that
    /// nothing holds, until it fills, and the stop of a library with none
    /// would ask the system for a thread for nothing. When the system gives
    /// none for a second, the end ends them on its own thread, after saying
    /// so. The list and the system's threads are the process's, so it runs
    /// alone in a process of its own.
    #[test]
    fn a_librarys_end_starts_a_thread_only_for_a_future_still_turning() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        if !crate::passes_alone(
            "server::tests::a_librarys_end_starts_a_thread_only_for_a_future_still_turning",
            Some("its host's futures end on the thread that ends it"),
        ) {
            return;
        }
        let (refused, refusals) = (&crate::tasks::THREADS_REFUSED, &crate::tasks::THREADS_REFUSALS);
        let gone = super::Turning::new();
        super::keep(&super::IN_LIBRARY, &gone);
        drop(gone);
        let ended = super::Turning::new();
        super::keep(&super::IN_LIBRARY, &ended);
        ended.abandon();
        refused.store(true, SeqCst);
        super::end_host_futures();
        assert_eq!(refusals.load(SeqCst), 0, "the end asked for a thread with no future still turning");
        super::allow_host_futures();
        struct Held(Arc<AtomicBool>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.store(true, SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let held = Held(dropped.clone());
        let turning = super::Turning::new();
        super::keep(&super::IN_LIBRARY, &turning);
        assert!(turning.start(async move {
            let _held = held;
            std::future::pending::<()>().await
        }));
        crate::tasks::asks_again_until_the_end_waited(super::end_host_futures);
        assert!(dropped.load(SeqCst), "the future still turning did not end");
        refused.store(false, SeqCst);
        super::allow_host_futures();
    }

    /// A library's end ends the futures of its host still turning in the
    /// context of the runtime of HTTP only when one runs: with none, as for
    /// a TLS connection accepted without `std.http`, it builds none, which
    /// would ask the system for threads and end the host when it refused
    /// them. So on a thread of its own, and on its own thread when the
    /// system gives none. As a library's, in a process of its own.
    #[test]
    fn a_librarys_end_with_no_runtime_of_http_builds_none() {
        use std::sync::atomic::Ordering::SeqCst;
        if !crate::passes_alone(
            "server::tests::a_librarys_end_with_no_runtime_of_http_builds_none",
            Some("its host's futures end on the thread that ends it"),
        ) {
            return;
        }
        crate::LIBRARY.store(true, SeqCst);
        for refused in [false, true] {
            let turning = super::Turning::new();
            assert!(turning.start(std::future::pending::<()>()), "the future did not start");
            crate::tasks::THREADS_REFUSED.store(refused, SeqCst);
            super::end_host_futures();
            crate::tasks::THREADS_REFUSED.store(false, SeqCst);
            assert!(turning.done.load(SeqCst), "the future still turning did not end");
            assert!(crate::http::running().is_none(), "the end built a runtime of HTTP");
            super::allow_host_futures();
        }
        crate::LIBRARY.store(false, SeqCst);
    }

    /// A library's end ends its host's futures in the runtime of HTTP when
    /// one runs, as what they hold, as a connection of tokio's, may need
    /// its context to drop.
    #[test]
    fn a_librarys_end_ends_its_futures_in_the_runtime_of_http_that_runs() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
        if !crate::passes_alone("server::tests::a_librarys_end_ends_its_futures_in_the_runtime_of_http_that_runs", None)
        {
            return;
        }
        /// Says, as it drops, whether it dropped in a runtime's context:
        /// 1 for none, 2 for one.
        struct Dropped(Arc<AtomicU8>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(1 + u8::from(tokio::runtime::Handle::try_current().is_ok()), SeqCst);
            }
        }
        crate::LIBRARY.store(true, SeqCst);
        let _ = crate::http::runtime();
        let dropped = Arc::new(AtomicU8::new(0));
        let turning = super::Turning::new();
        let held = Dropped(dropped.clone());
        assert!(
            turning.start(async move {
                let _held = held;
                std::future::pending::<()>().await
            }),
            "the future did not start"
        );
        super::end_host_futures();
        assert!(turning.done.load(SeqCst), "the future still turning did not end");
        assert_eq!(dropped.load(SeqCst), 2, "the future ended out of the runtime of HTTP that runs");
        super::allow_host_futures();
        crate::LIBRARY.store(false, SeqCst);
    }

    /// A wake of a future that ended, as one that what it waited on gives
    /// while a library's end ends it, queues it for no turn of the workers.
    #[test]
    fn an_ended_future_is_not_queued_by_its_wake() {
        let turning = super::Turning::new();
        turning.abandon();
        turning.soon();
        assert!(!turning.queued.load(std::sync::atomic::Ordering::SeqCst), "an ended future was queued");
    }

    /// A stream that a connection lets go as it is polled, as the file a
    /// request's body came from once it is sent, closes after the poll, not
    /// in it, wherever the poll runs: closing may wait, and a task that
    /// polls a connection in place must not wait in the middle of the poll.
    #[test]
    fn a_stream_let_go_in_a_connections_poll_closes_after_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        struct Closing(Arc<AtomicBool>, std::sync::mpsc::Sender<()>);
        impl crate::io::Host for Closing {
            fn finish(&mut self) -> std::io::Result<()> {
                self.0.store(true, SeqCst);
                let _ = self.1.send(());
                Ok(())
            }
        }
        let (closed, done) = (Arc::new(AtomicBool::new(false)), std::sync::mpsc::channel());
        let stream =
            crate::io::stream(Box::new(Closing(closed.clone(), done.0)), crate::io::Mode::Host, false) as usize;
        let (in_poll, seen) = (Arc::new(AtomicBool::new(true)), closed.clone());
        let polled = in_poll.clone();
        let connection = super::Turning::new();
        connection.start(async move {
            unsafe { crate::io::tondo_rt_stream_release(stream as *mut crate::io::StreamObject) };
            polled.store(seen.load(SeqCst), SeqCst);
        });
        connection.run();
        assert!(!in_poll.load(SeqCst), "the stream closed in the poll");
        assert!(done.1.recv_timeout(std::time::Duration::from_secs(10)).is_ok(), "the stream never closed");
    }

    /// A request's head, read into one buffer as hyper reads it, is copied
    /// out of it as it was, sensitive values still so, and the buffer is
    /// left to its reader alone; a request with a body keeps its head there.
    #[test]
    fn a_head_detached_leaves_the_read_buffer() {
        use hyper::header::HeaderValue;
        let read = bytes::Bytes::from(b"/items?id=7x-trace-1application/jsonBearer secret".to_vec());
        // As hyper reads it: each part a slice of the buffer.
        let head = || {
            let mut headers = hyper::HeaderMap::new();
            headers.insert("x-trace", HeaderValue::from_maybe_shared(read.slice(11..20)).unwrap());
            headers.insert("accept", HeaderValue::from_maybe_shared(read.slice(20..36)).unwrap());
            let mut secret = HeaderValue::from_maybe_shared(read.slice(36..)).unwrap();
            secret.set_sensitive(true);
            headers.insert("authorization", secret);
            (hyper::Uri::from_maybe_shared(read.slice(..11)).unwrap(), headers)
        };
        let mut request = hyper::Request::new(http_body_util::Empty::<bytes::Bytes>::new());
        (*request.uri_mut(), *request.headers_mut()) = head();
        assert!(!read.is_unique());
        super::detach_head(&mut request);
        assert!(read.is_unique());
        assert_eq!(request.uri(), "/items?id=7");
        let headers = request.headers();
        assert_eq!(
            (headers["x-trace"].to_str().unwrap(), headers["accept"].to_str().unwrap()),
            ("x-trace-1", "application/json")
        );
        assert_eq!(headers["authorization"].to_str().unwrap(), "Bearer secret");
        assert!(headers["authorization"].is_sensitive() && !headers["x-trace"].is_sensitive());

        let mut posted = hyper::Request::new(http_body_util::Full::new(bytes::Bytes::from_static(b"body")));
        (*posted.uri_mut(), *posted.headers_mut()) = head();
        super::detach_head(&mut posted);
        assert!(!read.is_unique());

        // A target that is a whole URL, as a proxy is sent, or a host and a
        // port, as CONNECT's, keeps its head as it came, as does a request
        // of HTTP/2, whose head is no slice of a buffer of the next.
        let targets = [
            ("http://example.com/items?id=7", hyper::Version::HTTP_11),
            ("example.com:443", hyper::Version::HTTP_11),
            ("/items?id=7", hyper::Version::HTTP_2),
        ];
        for (target, version) in targets {
            let read = bytes::Bytes::from(target.as_bytes().to_vec());
            let mut kept = hyper::Request::new(http_body_util::Empty::<bytes::Bytes>::new());
            (*kept.uri_mut(), *kept.version_mut()) = (hyper::Uri::from_maybe_shared(read.clone()).unwrap(), version);
            super::detach_head(&mut kept);
            assert!(!read.is_unique(), "{target}");
            assert_eq!(kept.uri(), target);
        }
    }

    /// A body that makes its reader wait, then gives a whole form and its
    /// end in one poll of multer 3.1: multer alone fails, and the server's
    /// reader of a form, which gives the end a poll later, reads it; a body
    /// with no form, or with one cut short, still fails.
    #[test]
    fn a_form_whose_end_comes_with_its_last_bytes() {
        use super::{Bytes, Context, Pin, Poll};
        /// Waits once, then gives `data` and its end, after which it is
        /// not to be polled: 0 before it waits, 1 after, 2 at its end.
        struct Late(u8, Option<Bytes>);
        impl futures_util::Stream for Late {
            type Item = Result<Bytes, std::convert::Infallible>;
            fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
                assert!(self.0 < 2, "the body was polled past its end");
                if self.0 == 0 {
                    self.0 = 1;
                    context.waker().wake_by_ref();
                    return Poll::Pending;
                }
                match self.1.take() {
                    Some(data) => Poll::Ready(Some(Ok(data))),
                    None => {
                        self.0 = 2;
                        Poll::Ready(None)
                    }
                }
            }
        }
        let boundary = "b52b17c9721c3e709a76f8fc53428cbf";
        let deferred = |data: Option<&str>| {
            let late = Late(0, data.map(|data| Bytes::from(data.to_owned())));
            let body = http_body_util::StreamBody::new(futures_util::StreamExt::map(late, |data| {
                data.map(hyper::body::Frame::data)
            }));
            super::form_reader(body, boundary.to_owned())
        };
        let form =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nBo\r\n--{boundary}--\r\n");
        let cut = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nBo");
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let mut alone = multer::Multipart::new(Late(0, Some(Bytes::from(form.clone()))), boundary);
            assert!(matches!(alone.next_field().await, Err(multer::Error::IncompleteStream)));

            let mut read = deferred(Some(&form));
            let field = read.next_field().await.unwrap().unwrap();
            assert_eq!(field.name(), Some("name"));
            assert_eq!(field.text().await.unwrap(), "Bo");
            assert!(read.next_field().await.unwrap().is_none());

            assert!(deferred(None).next_field().await.is_err());
            let mut short = deferred(Some(&cut));
            assert!(short.next_field().await.unwrap().unwrap().bytes().await.is_err());
        });
    }

    /// A frame of a request's body counts its bytes in what is left of the
    /// body; trailers, a failure and the end count none.
    #[test]
    fn a_frame_counts_its_bytes() {
        use crate::io::Pieces;
        type Body = Option<http_body_util::Limited<super::Idle>>;
        let data = hyper::body::Frame::data(bytes::Bytes::from_static(b"hello"));
        assert_eq!(Body::size(&Some(Ok(data))), Some(5));
        assert_eq!(Body::size(&Some(Ok(hyper::body::Frame::trailers(hyper::HeaderMap::new())))), Some(0));
        assert_eq!(Body::size(&Some(Err("failed".into()))), None);
        assert_eq!(Body::size(&None), Some(0));
    }
}
