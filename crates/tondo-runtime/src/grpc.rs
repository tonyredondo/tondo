//! The transport of `std.grpc`'s clients (standard library 14.41): a
//! channel to a server keeps one HTTP/2 connection, over TLS with ALPN or
//! as h2c, which its calls share; a call sends its messages framed as gRPC
//! frames them, as they are given, and receives the server's messages,
//! headers and status, which its task waits for without holding a worker.

use crate::array_items;
use crate::io::{bring, wait_for};
use crate::native::{self, NativeObject};
use crate::{ArrayHeader, Str, str_bytes};
use bytes::{Buf, Bytes, BytesMut};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

type Body = UnsyncBoxBody<Bytes, std::io::Error>;

/// The codes of gRPC's status that the transport gives itself.
const CANCELLED: i64 = 1;
const RESOURCE_EXHAUSTED: i64 = 8;
const INTERNAL: i64 = 13;
const UNAVAILABLE: i64 = 14;
const UNKNOWN: i64 = 2;

fn text(s: *const Str) -> String {
    String::from_utf8_lossy(unsafe { str_bytes(&s) }).into_owned()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

/// How a channel spreads its calls over its target's addresses: all on the
/// first that answers, or each on the next of those that answer.
#[derive(Clone, Copy, PartialEq)]
enum Balancing {
    PickFirst,
    RoundRobin,
}

/// gRPC's backoff between attempts to connect to an address, as its
/// connection-backoff document says: 1 s, then 1.6 times longer each time
/// up to 2 minutes, give or take a fifth, and 20 s for each attempt.
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How often round robin resolves its hosts again, to find the servers a
/// name gains.
const RESOLVE_EVERY: Duration = Duration::from_secs(30);

/// Where a channel connects: the hosts of its target with their ports,
/// and what it knows of the addresses they resolve to.
struct Channel {
    secure: bool,
    hosts: Vec<(String, u16)>,
    /// The target without its scheme, for messages.
    target: String,
    tls: Option<Arc<rustls::ClientConfig>>,
    balancing: Balancing,
    pool: tokio::sync::Mutex<Pool>,
    /// The most bytes a message of a server may have, as it comes or once
    /// decompressed: `GrpcLimits.maxMessageBytes`.
    most: u64,
}

/// The addresses of a channel, and how many calls round robin gave out.
struct Pool {
    backends: Vec<Backend>,
    /// Whether to resolve the hosts again before the next call: at first,
    /// and once a connection dropped or could not be made.
    stale: bool,
    given: usize,
    /// When the hosts were resolved last, and whether they are being
    /// resolved again in the background.
    resolved: Option<Instant>,
    refreshing: bool,
}

/// A connection's sending half, and the word that the connection has ended.
#[derive(Clone)]
struct Sender {
    half: SendRequest<Body>,
    ended: tokio::sync::watch::Receiver<()>,
}

impl Pool {
    /// Lets go of the connections that have closed.
    fn let_go(&mut self) {
        for backend in &mut self.backends {
            if backend.sender.as_ref().is_some_and(|sender| sender.half.is_closed()) {
                backend.sender = None;
                self.stale = true;
            }
        }
    }
}

/// An address of a host of the target: its connection, and when it may be
/// tried again after an attempt failed.
struct Backend {
    host: String,
    port: u16,
    address: SocketAddr,
    sender: Option<Sender>,
    connecting: bool,
    retry: Option<Instant>,
    backoff: Duration,
}

impl Backend {
    /// `host:port`, as `:authority` and messages give it.
    fn authority(&self) -> String {
        match self.host.contains(':') {
            true => format!("[{}]:{}", self.host, self.port),
            false => format!("{}:{}", self.host, self.port),
        }
    }

    /// Whether a call may try to connect to it now.
    fn idle(&self, now: Instant) -> bool {
        self.sender.is_none() && !self.connecting && self.retry.is_none_or(|at| at <= now)
    }

    /// Keeps what an attempt to connect gave: its connection, or when to
    /// try again, and why it failed.
    fn settle(&mut self, outcome: Result<Sender, String>) -> Option<String> {
        self.connecting = false;
        match outcome {
            Ok(sender) => {
                (self.sender, self.retry, self.backoff) = (Some(sender), None, FIRST_BACKOFF);
                None
            }
            Err(problem) => {
                let bytes = crate::codec::entropy(2);
                let random = u16::from_le_bytes([bytes[0], bytes[1]]);
                let jitter = 0.8 + 0.4 * f64::from(random) / f64::from(u16::MAX);
                self.retry = Some(Instant::now() + self.backoff.mul_f64(jitter));
                self.backoff = self.backoff.mul_f64(1.6).min(MAX_BACKOFF);
                Some(problem)
            }
        }
    }
}

/// An HTTP/2 connection to an address, over TLS with the host's name when
/// the channel has TLS.
async fn connect(
    tls: Option<Arc<rustls::ClientConfig>>,
    host: String,
    address: SocketAddr,
    authority: String,
) -> Result<Sender, String> {
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(address)
            .await
            .map_err(|error| format!("cannot connect to {authority}: {error}"))?;
        let _ = tcp.set_nodelay(true);
        let Some(config) = tls else { return handshake(tcp, &authority).await };
        let name = rustls_pki_types::ServerName::try_from(host.clone())
            .map_err(|_| format!("`{host}` is not a name TLS checks"))?;
        let stream = tokio_rustls::TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|error| format!("TLS with {authority} failed: {error}"))?;
        handshake(stream, &authority).await
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
        Ok(outcome) => outcome,
        Err(_) => Err(format!("{authority} did not answer in {} s", CONNECT_TIMEOUT.as_secs())),
    }
}

/// The turn that the task that opens the streams of a connection and the one
/// that reads it take to be polled. hyper looks at the connection again once
/// it has opened a call's stream: a `GOAWAY` read in between failed a call that
/// the server had taken as if it had refused it. The lock is held for one poll,
/// which waits for nothing of the other task: what it wakes is queued, and no
/// waker takes the lock.
#[derive(Default)]
struct Turn {
    lock: Mutex<()>,
    /// Set once hyper has given the task that reads, the first it does.
    reads: OnceLock<()>,
}

/// `future`, which has the turn while it is polled.
async fn in_turn(turn: Arc<Turn>, future: impl Future<Output = ()>) {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        let _turn = lock(&turn.lock);
        future.as_mut().poll(cx)
    })
    .await
}

/// Runs what hyper has to run for a connection. What it gives after the task
/// that reads is of the calls, and waits for no turn.
#[derive(Clone, Default)]
struct Runs(Arc<Turn>);

impl<F: Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for Runs {
    fn execute(&self, future: F) {
        match self.0.reads.set(()) {
            Ok(()) => drop(tokio::spawn(in_turn(self.0.clone(), future))),
            Err(()) => drop(tokio::spawn(future)),
        }
    }
}

async fn handshake<S>(stream: S, authority: &str) -> Result<Sender, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let runs = Runs::default();
    let (sender, connection) = hyper::client::conn::http2::handshake(runs.clone(), TokioIo::new(stream))
        .await
        .map_err(|error| format!("HTTP/2 with {authority} failed: {error}"))?;
    let (ends, ended) = tokio::sync::watch::channel(());
    tokio::spawn(in_turn(runs.0, async move {
        // Goes after the connection, with what that held.
        let _ends = ends;
        let _ = connection.await;
    }));
    Ok(Sender { half: sender, ended })
}

impl Channel {
    /// A connection for a call, and its `host:port`, as the channel's
    /// balancing picks it: with none, it connects to the addresses that
    /// may be tried, all at once for round robin and in order for pick
    /// first; an address whose attempt failed waits for its backoff.
    async fn pick(self: &Arc<Self>) -> Result<(Sender, String), String> {
        let mut guard = self.pool.lock().await;
        let pool = &mut *guard;
        pool.let_go();
        if pool.stale {
            self.resolve(pool).await?;
        }
        let now = Instant::now();
        let mut problem = None;
        if pool.backends.iter().all(|b| b.sender.is_none()) {
            let idle: Vec<usize> = (0..pool.backends.len()).filter(|&i| pool.backends[i].idle(now)).collect();
            let attempt = |b: &Backend| connect(self.tls.clone(), b.host.clone(), b.address, b.authority());
            match self.balancing {
                Balancing::PickFirst => {
                    for at in idle {
                        let outcome = attempt(&pool.backends[at]).await;
                        problem = pool.backends[at].settle(outcome);
                        if problem.is_none() {
                            break;
                        }
                    }
                }
                Balancing::RoundRobin => {
                    let outcomes = futures_util::future::join_all(idle.iter().map(|&at| attempt(&pool.backends[at])));
                    for (at, outcome) in idle.iter().zip(outcomes.await) {
                        problem = pool.backends[*at].settle(outcome).or(problem);
                    }
                }
            }
            pool.stale |= problem.is_some();
        }
        let ready: Vec<usize> = (0..pool.backends.len()).filter(|&i| pool.backends[i].sender.is_some()).collect();
        let chosen = match (self.balancing, ready.len()) {
            (_, 0) => return Err(problem.unwrap_or_else(|| self.waiting(pool, now))),
            (Balancing::PickFirst, _) => ready[0],
            (Balancing::RoundRobin, count) => {
                pool.given = pool.given.wrapping_add(1);
                self.reconnect(pool, now);
                self.refresh(pool, now);
                ready[(pool.given - 1) % count]
            }
        };
        let backend = &pool.backends[chosen];
        Ok((
            backend.sender.clone().unwrap_or_else(|| unreachable!("a ready address has a connection")),
            backend.authority(),
        ))
    }

    /// Why no address answers while each waits for its backoff.
    fn waiting(&self, pool: &Pool, now: Instant) -> String {
        let next = pool.backends.iter().filter_map(|b| b.retry).min().map_or(0.0, |at| (at - now).as_secs_f64());
        format!("no address of {} answers; the channel tries again in {next:.1} s", self.target)
    }

    /// Connects round robin's other addresses in the background, so that
    /// the calls that follow have them.
    fn reconnect(self: &Arc<Self>, pool: &mut Pool, now: Instant) {
        for backend in pool.backends.iter_mut().filter(|b| b.idle(now)) {
            backend.connecting = true;
            let (channel, host, address) = (self.clone(), backend.host.clone(), backend.address);
            let attempt = connect(self.tls.clone(), host.clone(), address, backend.authority());
            tokio::spawn(async move {
                let outcome = attempt.await;
                let mut pool = channel.pool.lock().await;
                if let Some(backend) = pool.backends.iter_mut().find(|b| b.address == address && b.host == host)
                    && backend.settle(outcome).is_some()
                {
                    pool.stale = true;
                }
            });
        }
    }

    /// Resolves round robin's hosts again in the background once
    /// `RESOLVE_EVERY` passed since the last time, so that its calls reach
    /// the servers a name gains, and leave those it loses.
    fn refresh(self: &Arc<Self>, pool: &mut Pool, now: Instant) {
        let recent = pool.resolved.is_some_and(|at| now.saturating_duration_since(at) < RESOLVE_EVERY);
        if pool.refreshing || recent {
            return;
        }
        pool.refreshing = true;
        let channel = self.clone();
        tokio::spawn(async move {
            let found = channel.lookup().await;
            let mut pool = channel.pool.lock().await;
            let _ = channel.adopt(&mut pool, found);
            pool.refreshing = false;
        });
    }

    /// Resolves the hosts again.
    async fn resolve(&self, pool: &mut Pool) -> Result<(), String> {
        let found = self.lookup().await;
        self.adopt(pool, found)
    }

    /// The addresses each host resolves to now, or why it does not.
    async fn lookup(&self) -> Vec<Result<Vec<SocketAddr>, String>> {
        let mut found = Vec::new();
        for (host, port) in &self.hosts {
            found.push(match crate::net::addresses(host, *port).await {
                Ok(addresses) => Ok(addresses),
                Err(error) => Err(format!("cannot resolve {host}: {error}")),
            });
        }
        found
    }

    /// Takes the addresses the hosts resolved to, keeping what it knows of
    /// those still there; a host that did not resolve keeps its addresses.
    fn adopt(&self, pool: &mut Pool, found: Vec<Result<Vec<SocketAddr>, String>>) -> Result<(), String> {
        let mut known = std::mem::take(&mut pool.backends);
        let mut problem = None;
        for ((host, port), addresses) in self.hosts.iter().zip(found) {
            let same = |b: &Backend| b.host == *host && b.port == *port;
            match addresses {
                Ok(addresses) => {
                    for address in addresses {
                        if pool.backends.iter().any(|b| same(b) && b.address == address) {
                            continue;
                        }
                        pool.backends.push(match known.iter().position(|b| same(b) && b.address == address) {
                            Some(at) => known.remove(at),
                            None => Backend {
                                host: host.clone(),
                                port: *port,
                                address,
                                sender: None,
                                connecting: false,
                                retry: None,
                                backoff: FIRST_BACKOFF,
                            },
                        });
                    }
                }
                Err(failure) => {
                    problem = Some(failure);
                    let (kept, others) = known.into_iter().partition(|b| same(b));
                    pool.backends.extend::<Vec<Backend>>(kept);
                    known = others;
                }
            }
        }
        pool.resolved = Some(Instant::now());
        if pool.backends.is_empty() {
            pool.stale = true;
            return Err(problem.unwrap_or_else(|| format!("{} has no address", self.target)));
        }
        pool.stale = false;
        Ok(())
    }
}

/// A channel to `target`, `http://host:port` or `https://host:port`, or
/// several `host:port` after the scheme separated by commas, or why there
/// is none; `trust`, `cert` and `key` are its TLS's, as the HTTP client's,
/// and `balancing` 0 for pick first or 1 for round robin.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_channel(
    target: *const Str,
    trust: *const Str,
    cert: *const Str,
    key: *const Str,
    balancing: i64,
    most: i64,
) -> *mut NativeObject {
    let (target, most) = (text(target), most.max(0) as u64);
    let made = (|| {
        let (secure, rest) = match (target.strip_prefix("https://"), target.strip_prefix("http://")) {
            (Some(rest), _) => (true, rest),
            (None, Some(rest)) => (false, rest),
            _ => {
                return Err(format!(
                    "`{target}` is no target of gRPC: write `http://host:port`, or `https://host:port` for TLS"
                ));
            }
        };
        let rest = rest.trim_end_matches('/');
        let mut hosts = Vec::new();
        for authority in rest.split(',').map(str::trim) {
            hosts.push(match authority.rsplit_once(':') {
                Some((host, port)) if !host.ends_with(']') || host.starts_with('[') => {
                    let port = port.parse().map_err(|_| format!("`{port}` is not a port"))?;
                    (host.trim_start_matches('[').trim_end_matches(']').to_string(), port)
                }
                _ => (authority.to_string(), if secure { 443 } else { 80 }),
            });
        }
        if hosts.iter().any(|(host, _)| host.is_empty()) {
            return Err(format!("`{target}` names no host: write `http://host:port`"));
        }
        let tls = match secure {
            true => {
                let mut config = crate::http::tls(&text(trust), &text(cert), &text(key), 0)?;
                config.alpn_protocols = vec![b"h2".to_vec()];
                Some(Arc::new(config))
            }
            false => None,
        };
        let balancing = if balancing == 1 { Balancing::RoundRobin } else { Balancing::PickFirst };
        let pool = Pool { backends: Vec::new(), stale: true, given: 0, resolved: None, refreshing: false };
        let target = rest.to_string();
        Ok(Arc::new(Channel { secure, hosts, target, tls, balancing, pool: tokio::sync::Mutex::new(pool), most }))
    })();
    native::new(made)
}

/// Why a channel could not be made, or empty.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_channel_error(
    channel: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    match native::get::<Result<Arc<Channel>, String>>(channel) {
        Some(Err(problem)) => crate::strings::str_in(region, problem.as_bytes()),
        Some(Ok(_)) => crate::strings::str_in(region, b""),
        None => crate::strings::str_in(region, b"not a channel"),
    }
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

/// What a call receives, in order.
enum Event {
    Headers(Vec<String>),
    Message(Bytes),
    /// The status: its code, its message and the trailers.
    End(i64, String, Vec<String>),
}

/// Where a call's task puts what arrives, and the status as soon as it
/// comes.
struct Events {
    sender: mpsc::UnboundedSender<Event>,
    ended: Arc<Ended>,
}

impl Events {
    fn send(&self, event: Event) {
        let _ = self.sender.send(event);
    }

    fn end(&self, code: i64, message: String, trailers: Vec<String>) {
        self.ended.set(code, &message, &trailers);
        self.send(Event::End(code, message, trailers));
    }
}

/// A call's status once it ended, while its messages may still wait to be
/// read: what the `next` of interceptors waits for.
#[derive(Default)]
struct Ended {
    status: Mutex<Option<(i64, String, Vec<String>)>>,
    notify: tokio::sync::Notify,
}

impl Ended {
    fn set(&self, code: i64, message: &str, trailers: &[String]) {
        let mut status = lock(&self.status);
        if status.is_none() {
            *status = Some((code, message.to_string(), trailers.to_vec()));
            self.notify.notify_waiters();
            if code != 0 {
                crate::diagnostics::GRPC_CLIENT_FAILED.add(1);
            }
        }
    }
}

struct Call {
    /// The messages to send, framed; dropped when the client has sent all.
    outgoing: Mutex<Option<mpsc::Sender<Bytes>>>,
    /// What arrives; a lock of tokio's, which a task that waits on it may
    /// let go of on another thread.
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    task: tokio::task::JoinHandle<()>,
    headers: Mutex<Vec<String>>,
    /// The message received last, and the status once it came.
    message: Mutex<Bytes>,
    status: Mutex<(i64, String, Vec<String>)>,
    ended: Arc<Ended>,
    /// Whether it sends its messages compressed with gzip.
    compressed: bool,
    /// The call counted among those of clients that run.
    _active: crate::diagnostics::Open,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.task.abort();
        self.ended.set(CANCELLED, "the call was cancelled", &[]);
    }
}

fn pairs(map: &hyper::HeaderMap) -> Vec<String> {
    map.iter()
        .flat_map(|(name, value)| [name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()])
        .collect()
}

/// The status a map of headers or trailers holds, if it holds one.
fn status_of(map: &hyper::HeaderMap) -> Option<(i64, String)> {
    let code = map.get("grpc-status")?.to_str().ok()?.trim().parse().unwrap_or(UNKNOWN);
    let message = map.get("grpc-message").and_then(|m| m.to_str().ok()).map(percent_decoded).unwrap_or_default();
    Some((code, message))
}

/// `grpc-message`, which gRPC percent-encodes.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let Some(byte) = text.get(at + 1..at + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            at += 3;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The code of gRPC for an HTTP status that is not 200, as gRPC maps them.
fn code_of_http(status: u16) -> i64 {
    match status {
        400 => INTERNAL,
        401 => 16,
        403 => 7,
        404 => 12,
        429 | 502..=504 => UNAVAILABLE,
        _ => UNKNOWN,
    }
}

/// A call's request: its path and headers, and what it sends, its one
/// message, which it can send again, or the stream of its messages.
struct Prepared {
    path: String,
    headers: hyper::HeaderMap,
    one: Option<Bytes>,
    stream: Option<Body>,
}

impl Prepared {
    /// The request to `authority`, or `None` when its stream was sent.
    fn request(&mut self, scheme: &str, authority: &str) -> Result<Option<hyper::Request<Body>>, String> {
        let body = match (&self.one, self.stream.take()) {
            (Some(message), _) => {
                let full = http_body_util::Full::new(message.clone());
                BodyExt::boxed_unsync(full.map_err(|never| match never {}))
            }
            (None, Some(stream)) => stream,
            (None, None) => return Ok(None),
        };
        let mut request = hyper::Request::post(format!("{scheme}://{authority}{}", self.path))
            .body(body)
            .map_err(|error| format!("the call's path is not valid: {error}"))?;
        *request.headers_mut() = self.headers.clone();
        Ok(Some(request))
    }
}

/// Whether the server refused a request before it began: `REFUSED_STREAM`,
/// or a stream after the last its GOAWAY takes.
fn refused(error: &hyper::Error) -> bool {
    let source = std::error::Error::source(error).and_then(|e| e.downcast_ref::<h2::Error>());
    source.is_some_and(|e| {
        e.reason() == Some(h2::Reason::REFUSED_STREAM)
            || (e.is_go_away() && e.is_remote() && e.reason() == Some(h2::Reason::NO_ERROR))
    })
}

/// Runs a call: sends its request, then gives what comes back as events.
/// A request no server began, as one a connection that closed never sent
/// or one a server going away refused, goes again, as gRPC's transparent
/// retry does: a stream only when it was never sent.
async fn exchange(channel: Arc<Channel>, mut prepared: Prepared, events: Events) {
    let end = |code: i64, message: String| events.end(code, message, Vec::new());
    let scheme = if channel.secure { "https" } else { "http" };
    let mut tries = 0;
    let response = loop {
        tries += 1;
        let (mut sender, authority) = match channel.pick().await {
            Ok(picked) => picked,
            Err(problem) => return end(UNAVAILABLE, problem),
        };
        if let Err(error) = sender.half.ready().await {
            match tries {
                3 => return end(UNAVAILABLE, format!("the connection to {authority} closed: {error}")),
                _ => continue,
            }
        }
        let request = match prepared.request(scheme, &authority) {
            Ok(Some(request)) => request,
            Ok(None) => return end(UNAVAILABLE, format!("the connection to {authority} closed")),
            Err(problem) => return end(INTERNAL, problem),
        };
        let sending = sender.half.try_send_request(request);
        let mut sending = std::pin::pin!(sending);
        let answer = tokio::select! {
            biased;
            answer = sending.as_mut() => answer,
            _ = sender.ended.changed() => {
                // A request that came to the connection's channel as it ended
                // stays there until its last sender goes (`client::answered`).
                // The answer of one the server had taken may come meanwhile,
                // and a call that connects holds the pool for up to
                // `CONNECT_TIMEOUT` for each address.
                drop(sender);
                tokio::select! {
                    biased;
                    answer = sending.as_mut() => answer,
                    mut pool = channel.pool.lock() => {
                        pool.let_go();
                        drop(pool);
                        sending.await
                    }
                }
            }
        };
        match answer {
            Ok(response) => break response,
            Err(mut failure) => {
                let unsent = failure.take_message();
                if tries < 3 && (unsent.is_some() || (prepared.one.is_some() && refused(failure.error()))) {
                    if let Some(request) = unsent.filter(|_| prepared.one.is_none()) {
                        prepared.stream = Some(request.into_body());
                    }
                    continue;
                }
                return end(UNAVAILABLE, format!("the request to {authority} failed: {}", failure.into_error()));
            }
        }
    };
    let (head, mut body) = response.into_parts();
    if head.status != 200 {
        return end(code_of_http(head.status.as_u16()), format!("the server answered HTTP {}", head.status));
    }
    events.send(Event::Headers(pairs(&head.headers)));
    let encoding = head.headers.get("grpc-encoding").and_then(|v| v.to_str().ok()).unwrap_or("identity").to_string();
    // A status in the headers is the whole answer.
    if let Some((code, message)) = status_of(&head.headers) {
        return events.end(code, message, pairs(&head.headers));
    }
    let mut buffer = BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => return end(UNAVAILABLE, format!("the reply stopped: {error}")),
        };
        match frame.into_data() {
            Ok(data) => {
                buffer.extend_from_slice(&data);
                while buffer.len() >= 5 {
                    let length = u32::from_be_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]) as usize;
                    // Refused before its bytes are gathered.
                    if length as u64 > channel.most {
                        let what = format!("a message of the server of {length} bytes");
                        return end(RESOURCE_EXHAUSTED, too_large(&what, channel.most));
                    }
                    if buffer.len() < 5 + length {
                        break;
                    }
                    let compressed = buffer[0] != 0;
                    buffer.advance(5);
                    let message = buffer.split_to(length).freeze();
                    let message = match (compressed, encoding.as_str()) {
                        (false, _) => message,
                        (true, "gzip") => match gunzip(&message, channel.most, false) {
                            Ok(message) => Bytes::from(message),
                            Err((code, problem)) => return end(code, problem),
                        },
                        (true, other) => {
                            let problem = format!(
                                "the server compressed a message with `{other}`, which this client does not read"
                            );
                            return end(INTERNAL, problem);
                        }
                    };
                    events.send(Event::Message(message));
                }
            }
            Err(frame) => {
                if let Ok(trailers) = frame.into_trailers() {
                    let (code, message) =
                        status_of(&trailers).unwrap_or((INTERNAL, "the server gave no status".into()));
                    return events.end(code, message, pairs(&trailers));
                }
            }
        }
    }
    end(INTERNAL, "the reply ended without a status".into())
}

/// A call of `path`, `/package.Service/Method`, with the headers of its
/// metadata as names and values; with `single`, `message` is its one
/// request and it sends no more, and without, its messages follow with
/// `send`. `None` for what is not a channel.
fn begin(
    channel: *mut NativeObject,
    path: *const Str,
    headers: *mut ArrayHeader,
    message: *mut ArrayHeader,
    single: bool,
) -> Option<Call> {
    let channel = native::get::<Result<Arc<Channel>, String>>(channel)?;
    crate::diagnostics::GRPC_CLIENT_CALLS.add(1);
    let channel = match channel {
        Ok(channel) => channel.clone(),
        Err(problem) => return Some(finished(UNAVAILABLE, problem.clone())),
    };
    // The address the call goes to gives the rest of its URI.
    let mut head = hyper::Request::post(text(path))
        .header("content-type", "application/grpc+proto")
        .header("te", "trailers")
        .header("grpc-accept-encoding", "gzip")
        .header("user-agent", concat!("grpc-tondo/", env!("CARGO_PKG_VERSION")));
    // A call whose metadata says `grpc-encoding: gzip` compresses its messages.
    let mut compressed = false;
    for pair in crate::http::strings(headers).chunks(2) {
        if let [name, value] = pair {
            compressed |= name == "grpc-encoding" && value == "gzip";
            head = head.header(name.as_str(), value.as_str());
        }
    }
    let headers = match head.body(()) {
        Ok(request) => request.into_parts().0.headers,
        Err(error) => return Some(finished(INTERNAL, format!("the call's metadata is not valid: {error}"))),
    };
    let (outgoing, mut messages) = mpsc::channel::<Bytes>(16);
    let prepared = match single {
        true => Prepared {
            path: text(path),
            headers,
            one: Some(framed(unsafe { array_items::<u8>(message) }, compressed)),
            stream: None,
        },
        false => {
            let body = futures_util::stream::poll_fn(move |context| {
                messages.poll_recv(context).map(|m| m.map(|b| Ok(Frame::data(b))))
            });
            Prepared {
                path: text(path),
                headers,
                one: None,
                stream: Some(BodyExt::boxed_unsync(StreamBody::new(body))),
            }
        }
    };
    let (sender, incoming) = mpsc::unbounded_channel();
    let ended = Arc::new(Ended::default());
    let task = crate::http::runtime().spawn(exchange(channel, prepared, Events { sender, ended: ended.clone() }));
    Some(Call {
        outgoing: Mutex::new((!single).then_some(outgoing)),
        incoming: tokio::sync::Mutex::new(incoming),
        task,
        headers: Mutex::new(Vec::new()),
        message: Mutex::new(Bytes::new()),
        status: Mutex::new((UNKNOWN, String::new(), Vec::new())),
        ended,
        compressed,
        _active: crate::diagnostics::Open::new(&crate::diagnostics::GRPC_CLIENT_ACTIVE),
    })
}

/// A call that ended before it began, with this status.
fn finished(code: i64, message: String) -> Call {
    let (sender, incoming) = mpsc::unbounded_channel();
    let ended = Arc::new(Ended::default());
    Events { sender, ended: ended.clone() }.end(code, message, Vec::new());
    Call {
        outgoing: Mutex::new(None),
        incoming: tokio::sync::Mutex::new(incoming),
        task: crate::http::runtime().spawn(async {}),
        headers: Mutex::new(Vec::new()),
        message: Mutex::new(Bytes::new()),
        status: Mutex::new((UNKNOWN, String::new(), Vec::new())),
        ended,
        compressed: false,
        _active: crate::diagnostics::Open::new(&crate::diagnostics::GRPC_CLIENT_ACTIVE),
    }
}

/// A message as gRPC frames it: whether it is compressed, its length and
/// its bytes.
fn framed(message: &[u8], compressed: bool) -> Bytes {
    let packed;
    let message = if compressed {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let _ = std::io::Write::write_all(&mut encoder, message);
        packed = encoder.finish().unwrap_or_default();
        &packed[..]
    } else {
        message
    };
    let mut framed = BytesMut::with_capacity(5 + message.len());
    framed.extend_from_slice(&[compressed as u8]);
    framed.extend_from_slice(&(message.len() as u32).to_be_bytes());
    framed.extend_from_slice(message);
    framed.freeze()
}

/// That `what` passed `most`, the bound of `GrpcLimits.maxMessageBytes`
/// that holds a message as it comes or once decompressed, so that a small
/// one cannot take all the memory: a server reads a call's messages one by
/// one and holds each to it, not the call's whole body to the server's.
/// A client's bound is `connect`'s `limits:`, a service's what builds it
/// takes: the same words raise either.
fn too_large(what: &str, most: u64) -> String {
    crate::limits::passed(what, "is larger than", most, "grpc", "GrpcLimits", "maxMessageBytes", "")
}

/// A message compressed with gzip, of the client when a server `served`
/// it, up to `most` bytes once decompressed, or the code and why it is not
/// one.
fn gunzip(message: &[u8], most: u64, served: bool) -> Result<Vec<u8>, (i64, String)> {
    let whose = if served { "a message of the client" } else { "a message of the server" };
    use std::io::Read;
    let mut out = Vec::new();
    let mut decoder = flate2::read::MultiGzDecoder::new(message).take(most.saturating_add(1));
    if decoder.read_to_end(&mut out).is_err() {
        return Err((INTERNAL, format!("{whose} does not decompress")));
    }
    if out.len() as u64 > most {
        return Err((RESOURCE_EXHAUSTED, too_large(&format!("{whose} once decompressed"), most)));
    }
    Ok(out)
}

/// Starts a call (`begin`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_start(
    channel: *mut NativeObject,
    path: *const Str,
    headers: *mut ArrayHeader,
    message: *mut ArrayHeader,
    single: u8,
) -> *mut NativeObject {
    begin(channel, path, headers, message, single != 0).map_or(std::ptr::null_mut(), native::new)
}

fn call<'a>(object: *mut NativeObject) -> Option<&'a Call> {
    native::get::<Call>(object)
}

/// Sends a message; false once the call ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_send(object: *mut NativeObject, message: *mut ArrayHeader) -> u8 {
    let message = unsafe { array_items::<u8>(message) };
    let Some(call) = call(object) else { return 0 };
    let Some(sender) = lock(&call.outgoing).clone() else { return 0 };
    matches!(wait_for(sender.send(framed(message, call.compressed))), Some(Ok(()))) as u8
}

/// Says the client sent all its messages.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_close_send(object: *mut NativeObject) {
    if let Some(call) = call(object) {
        lock(&call.outgoing).take();
    }
}

/// Waits for what comes next: 1 for a message, which `message` gives, or 0
/// for the end, whose status `code`, `detail` and `trailers` give; -1 when
/// the task is cancelled: as it waits, which ends the call, or before, when
/// the call goes on for who asks next.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_next(object: *mut NativeObject) -> i64 {
    let Some(call) = call(object) else { return 0 };
    loop {
        if super::tasks::refused() {
            return -1;
        }
        let Some(next) = wait_for(async { call.incoming.lock().await.recv().await }) else {
            call.task.abort();
            *lock(&call.status) = (CANCELLED, "the call was cancelled".into(), Vec::new());
            return -1;
        };
        match next {
            Some(Event::Headers(headers)) => *lock(&call.headers) = headers,
            Some(Event::Message(message)) => {
                *lock(&call.message) = message;
                return 1;
            }
            Some(Event::End(code, message, trailers)) => {
                *lock(&call.status) = (code, message, trailers);
                return 0;
            }
            None => return 0,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_message(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    call(object).map_or_else(
        || crate::arrays::byte_array_in(region, &[]),
        |c| crate::arrays::byte_array_in(region, &lock(&c.message)),
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_code(object: *mut NativeObject) -> i64 {
    call(object).map_or(UNKNOWN, |c| lock(&c.status).0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_detail(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    call(object).map_or_else(
        || crate::strings::str_in(region, b""),
        |c| crate::strings::str_in(region, lock(&c.status).1.as_bytes()),
    )
}

/// The headers the server answered with, as names and values.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_headers(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::string_array_in(region, &call(object).map_or(Vec::new(), |c| lock(&c.headers).clone()))
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_trailers(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::string_array_in(region, &call(object).map_or(Vec::new(), |c| lock(&c.status).2.clone()))
}

// ---------------------------------------------------------------------------
// Calls through a client's interceptors
// ---------------------------------------------------------------------------

/// Where the `next` of a client's interceptors puts the call it makes,
/// for the code that called to take; or the status the interceptors ended
/// with when they made none.
#[derive(Default)]
struct Slot {
    held: Mutex<Held>,
    notify: tokio::sync::Notify,
}

/// The half of a slot that the task of the interceptors has: once it lets go of
/// it, also without having run, as the program ends (language 11.11), nobody
/// makes the call that the caller waits for.
struct Giver(Arc<Slot>);

impl Drop for Giver {
    fn drop(&mut self) {
        self.0.close(CANCELLED, || "the call was cancelled".into());
    }
}

impl Slot {
    /// No call comes: the caller's ends with `code`, if none was made.
    fn close(&self, code: i64, message: impl FnOnce() -> String) {
        let mut held = lock(&self.held);
        if matches!(*held, Held::Waiting) {
            *held = Held::Closed(code, message());
        }
        drop(held);
        self.notify.notify_waiters();
    }
}

/// The slot of an object that is one, or the half of one.
fn slot<'a>(object: *mut NativeObject) -> Option<&'a Slot> {
    let whole = native::get::<Arc<Slot>>(object);
    whole.or_else(|| native::get::<Giver>(object).map(|giver| &giver.0)).map(|slot| &**slot)
}

#[derive(Default)]
enum Held {
    #[default]
    Waiting,
    /// Boxed, as a call is large where a lock is, as on macOS.
    Made(Box<Call>),
    Taken,
    Closed(i64, String),
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_slot() -> *mut NativeObject {
    native::new(Arc::new(Slot::default()))
}

/// The half of a slot for the task that makes its call.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_giver(object: *mut NativeObject) -> *mut NativeObject {
    let Some(slot) = native::get::<Arc<Slot>>(object) else { return std::ptr::null_mut() };
    native::new(Giver(slot.clone()))
}

/// `next`: makes the call, which the slot keeps for the caller in place of
/// one made before, and gives what says when it ends.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_open(
    slot: *mut NativeObject,
    channel: *mut NativeObject,
    path: *const Str,
    headers: *mut ArrayHeader,
    message: *mut ArrayHeader,
    single: u8,
) -> *mut NativeObject {
    let (Some(slot), Some(call)) = (self::slot(slot), begin(channel, path, headers, message, single != 0)) else {
        return std::ptr::null_mut();
    };
    let ended = call.ended.clone();
    // A call made after the caller took one is nobody's, and ends.
    let _replaced = {
        let mut held = lock(&slot.held);
        match *held {
            Held::Taken => Some(Box::new(call)),
            _ => match std::mem::replace(&mut *held, Held::Made(Box::new(call))) {
                Held::Made(before) => Some(before),
                _ => None,
            },
        }
    };
    slot.notify.notify_waiters();
    native::new(ended)
}

/// Waits until a call ends and gives its status: its code, its message and
/// the trailers' names and values.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_ended(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let Some(ended) = native::get::<Arc<Ended>>(object).cloned() else {
        return crate::arrays::string_array_in(region, &[]);
    };
    let status = bring(async move {
        loop {
            let notified = ended.notify.notified();
            if let Some(status) = lock(&ended.status).clone() {
                return status;
            }
            notified.await;
        }
    });
    if status.is_none() && super::panics::unwinds() {
        return std::ptr::null_mut();
    }
    let (code, message, trailers) = status.unwrap_or((CANCELLED, "the call was cancelled".into(), Vec::new()));
    let mut list = vec![code.to_string(), message];
    list.extend(trailers);
    crate::arrays::string_array_in(region, &list)
}

/// The call the interceptors made, once `next` made it; or one that ended
/// with the status they closed the slot with.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_take(object: *mut NativeObject) -> *mut NativeObject {
    let Some(slot) = slot(object) else { return std::ptr::null_mut() };
    let taken = bring(async {
        loop {
            let notified = slot.notify.notified();
            {
                let mut held = lock(&slot.held);
                match std::mem::replace(&mut *held, Held::Taken) {
                    Held::Made(call) => return *call,
                    Held::Closed(code, message) => return finished(code, message),
                    other => *held = other,
                }
            }
            notified.await;
        }
    });
    if taken.is_none() {
        // The call that comes, or came as the wait was cut, is nobody's.
        let left = std::mem::replace(&mut *lock(&slot.held), Held::Taken);
        drop(left);
    }
    if taken.is_none() && super::panics::unwinds() {
        return std::ptr::null_mut();
    }
    native::new(taken.unwrap_or_else(|| finished(CANCELLED, "the call was cancelled".into())))
}

/// The interceptors returned: if they made no call, the caller's ends with
/// `code` and `message`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_close(object: *mut NativeObject, code: i64, message: *const Str) {
    if let Some(slot) = slot(object) {
        slot.close(code, || text(message));
    }
}

// ---------------------------------------------------------------------------
// The messages a server reads
// ---------------------------------------------------------------------------

/// The frames of a request's body: a stream of `std.io`, its bytes read
/// and not yet a whole frame, and the message read last or why reading
/// failed.
struct Frames {
    /// `None` for frames given whole.
    source: Option<crate::http::Source>,
    buffer: BytesMut,
    message: Bytes,
    error: String,
    /// The request's `grpc-encoding`.
    encoding: String,
    /// The Base64 text of a gRPC-Web body sent as text not yet decoded, or
    /// `None` for a body of bytes.
    text: Option<Vec<u8>>,
    /// The most bytes a message may have: `GrpcLimits.maxMessageBytes`.
    most: u64,
    /// Whether the call it serves ended with its status; one let go of
    /// before, as its client went, failed.
    served: bool,
    /// The call counted among those the server serves.
    _active: crate::diagnostics::Open,
}

impl Frames {
    /// The frames of a call a server serves, which it counts.
    fn new(
        source: Option<crate::http::Source>,
        buffer: BytesMut,
        encoding: String,
        text: Option<Vec<u8>>,
        most: i64,
    ) -> Frames {
        crate::diagnostics::GRPC_SERVER_CALLS.add(1);
        let active = crate::diagnostics::Open::new(&crate::diagnostics::GRPC_SERVER_ACTIVE);
        Frames {
            source,
            buffer,
            message: Bytes::new(),
            error: String::new(),
            encoding,
            text,
            most: most.max(0) as u64,
            served: false,
            _active: active,
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        if !self.served {
            crate::diagnostics::GRPC_SERVER_FAILED.add(1);
        }
    }
}

/// The status a server's call ended with: one but `Ok` failed.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_served(object: *mut NativeObject, code: i64) {
    if let Some(frames) = native::get::<Mutex<Frames>>(object) {
        lock(frames).served = true;
        if code != 0 {
            crate::diagnostics::GRPC_SERVER_FAILED.add(1);
        }
    }
}

/// The frames of a request body's stream, compressed with `encoding`, and
/// in Base64 text with `text`, as `application/grpc-web-text` sends them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_frames(
    input: *mut crate::io::StreamObject,
    encoding: *const Str,
    text_body: u8,
    most: i64,
) -> *mut NativeObject {
    unsafe { crate::tasks::tondo_rt_handle_retain(input as *mut u8) };
    let source = Some(crate::http::Source(input));
    let frames = Frames::new(source, BytesMut::new(), text(encoding), (text_body != 0).then(Vec::new), most);
    native::new(Mutex::new(frames))
}

/// Frames given whole, compressed with `encoding`, as the message of a
/// unary call of Connect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_grpc_frames_of(
    bytes: *mut ArrayHeader,
    encoding: *const Str,
    most: i64,
) -> *mut NativeObject {
    let frames = Frames::new(None, BytesMut::from(unsafe { array_items::<u8>(bytes) }), text(encoding), None, most);
    native::new(Mutex::new(frames))
}

/// The bytes of the whole groups of four characters of Base64 text, which
/// leaves the rest for the next piece. A client may pad each piece it
/// sends, so a group that ends in `=` ends a piece.
fn decoded(text: &mut Vec<u8>) -> Result<Vec<u8>, usize> {
    let whole = text.len() / 4 * 4;
    let mut bytes = Vec::with_capacity(whole / 4 * 3);
    let mut start = 0;
    for group in (0..whole).step_by(4) {
        if text[group + 3] == b'=' || group + 4 == whole {
            bytes.extend(crate::codec::base64_decode(&text[start..group + 4], false).map_err(|at| start + at)?);
            start = group + 4;
        }
    }
    text.drain(..whole);
    Ok(bytes)
}

/// Reads the next message: 1 when there is one, which `frame` gives, 0 at
/// the end of the body, -1 when it is not gRPC's, -2 when it is compressed
/// as this server does not read, or -3 when it is larger than a message may
/// be, as it comes or decompressed, which `frameError` says.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_read_frame(object: *mut NativeObject) -> i64 {
    let Some(frames) = native::get::<Mutex<Frames>>(object) else { return -1 };
    if crate::tasks::refused() {
        return -1;
    }
    let mut frames = lock(frames);
    loop {
        if frames.buffer.len() >= 5 {
            let length =
                u32::from_be_bytes([frames.buffer[1], frames.buffer[2], frames.buffer[3], frames.buffer[4]]) as usize;
            // Refused before its bytes are gathered.
            if length as u64 > frames.most {
                frames.error = too_large(&format!("a message of the client of {length} bytes"), frames.most);
                return -3;
            }
            if frames.buffer.len() >= 5 + length {
                let compressed = frames.buffer[0] != 0;
                frames.buffer.advance(5);
                let message = frames.buffer.split_to(length).freeze();
                if !compressed {
                    frames.message = message;
                    return 1;
                }
                if frames.encoding != "gzip" {
                    frames.error = format!(
                        "the client compressed a message with `{}`, which this server does not read: send `grpc-encoding: gzip`",
                        frames.encoding
                    );
                    return -2;
                }
                match gunzip(&message, frames.most, true) {
                    Ok(message) => {
                        frames.message = Bytes::from(message);
                        return 1;
                    }
                    Err((code, problem)) => {
                        frames.error = problem;
                        return if code == RESOURCE_EXHAUSTED { -3 } else { -1 };
                    }
                }
            }
        }
        let read = match &frames.source {
            Some(source) => crate::io::run(source.0, |s| s.read(64 * 1024)),
            None => Ok(None),
        };
        match read {
            Ok(Some(chunk)) => {
                let Some(text) = frames.text.as_mut() else {
                    frames.buffer.extend_from_slice(&chunk);
                    continue;
                };
                text.extend_from_slice(&chunk);
                match decoded(text) {
                    Ok(bytes) => frames.buffer.extend_from_slice(&bytes),
                    Err(at) => {
                        frames.error = format!("the request's Base64 text is wrong near character {at} of its piece");
                        return -1;
                    }
                }
            }
            Ok(None) if frames.text.as_ref().is_some_and(|text| !text.is_empty()) => {
                frames.error = "the request's Base64 text ends in the middle of a group of four characters".into();
                return -1;
            }
            Ok(None) if frames.buffer.is_empty() => return 0,
            Ok(None) => {
                frames.error = "the request ended inside a message".into();
                return -1;
            }
            Err(error) => {
                frames.error = format!("cannot read the request: {error}");
                return -1;
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_frame(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    native::get::<Mutex<Frames>>(object).map_or_else(
        || crate::arrays::byte_array_in(region, &[]),
        |f| crate::arrays::byte_array_in(region, &lock(f).message),
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_frame_error(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    native::get::<Mutex<Frames>>(object).map_or_else(
        || crate::strings::str_in(region, b""),
        |f| crate::strings::str_in(region, lock(f).error.as_bytes()),
    )
}

// ---------------------------------------------------------------------------
// A client that goes
// ---------------------------------------------------------------------------

/// Cancels the running task if the reader of the pipe `writer` writes to is
/// gone before the writer: the server dropped the reply, as its client
/// went, or dropped the request's handler before it answered.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_follow(writer: *mut crate::io::StreamObject) {
    let Some(gone) = crate::io::other_end_gone(writer) else { return };
    let task = crate::tasks::current_id();
    crate::http::runtime().spawn(async move {
        if gone.await {
            crate::tasks::cancel_by_id(task);
        }
    });
}

// ---------------------------------------------------------------------------
// When a server's headers may go
// ---------------------------------------------------------------------------

/// Set once, by the method's first message or its end; waited for by the
/// task that answers with the headers.
#[derive(Default)]
struct Signal {
    set: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_signal() -> *mut NativeObject {
    native::new(Arc::new(Signal::default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_signal_set(object: *mut NativeObject) {
    if let Some(signal) = native::get::<Arc<Signal>>(object) {
        signal.set.store(true, std::sync::atomic::Ordering::SeqCst);
        signal.notify.notify_waiters();
    }
}

/// Waits until the signal is set; false when the task is cancelled first.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_grpc_signal_wait(object: *mut NativeObject) -> u8 {
    let Some(signal) = native::get::<Arc<Signal>>(object).cloned() else { return 0 };
    let waited = bring(async move {
        loop {
            let notified = signal.notify.notified();
            if signal.set.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    });
    waited.is_some() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A server that refuses the first stream, as one going away does, and
    /// answers the next with an `Ok` status; and how many it was sent.
    async fn refusing() -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("an address");
        let streams = Arc::new(AtomicUsize::new(0));
        let counted = streams.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("a client");
            let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
            while let Some(Ok((_, mut respond))) = connection.accept().await {
                if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                    respond.send_reset(h2::Reason::REFUSED_STREAM);
                    continue;
                }
                let head = hyper::Response::builder().header("content-type", "application/grpc").body(());
                let mut stream = respond.send_response(head.expect("a head"), false).expect("a reply");
                let mut trailers = hyper::HeaderMap::new();
                trailers.insert("grpc-status", hyper::header::HeaderValue::from_static("0"));
                stream.send_trailers(trailers).expect("trailers");
            }
        });
        (address, streams)
    }

    /// A channel to `address`.
    fn channel(address: SocketAddr, balancing: Balancing) -> Arc<Channel> {
        let pool = Pool { backends: Vec::new(), stale: true, given: 0, resolved: None, refreshing: false };
        Arc::new(Channel {
            secure: false,
            hosts: vec![("127.0.0.1".into(), address.port())],
            target: address.to_string(),
            tls: None,
            balancing,
            pool: tokio::sync::Mutex::new(pool),
            most: 16 << 20,
        })
    }

    /// The status a call to `address` ends with.
    async fn called(address: SocketAddr, one: Option<Bytes>, stream: Option<Body>) -> i64 {
        called_on(channel(address, Balancing::PickFirst), one, stream).await
    }

    /// The status a call of `channel` ends with.
    async fn called_on(channel: Arc<Channel>, one: Option<Bytes>, stream: Option<Body>) -> i64 {
        let prepared = Prepared { path: "/demo.Greeter/Hello".into(), headers: hyper::HeaderMap::new(), one, stream };
        let (sender, mut incoming) = mpsc::unbounded_channel();
        exchange(channel, prepared, Events { sender, ended: Arc::new(Ended::default()) }).await;
        loop {
            match incoming.recv().await {
                Some(Event::End(code, ..)) => return code,
                Some(_) => {}
                None => return -1,
            }
        }
    }

    #[test]
    fn a_refused_call_goes_again() {
        let (code, streams) = crate::http::runtime().block_on(async {
            let (address, streams) = refusing().await;
            (called(address, Some(framed(b"hello", false)), None).await, streams)
        });
        assert_eq!((code, streams.load(Ordering::SeqCst)), (0, 2));
    }

    #[test]
    fn a_refused_stream_that_was_sent_does_not() {
        let (code, streams) = crate::http::runtime().block_on(async {
            let (address, streams) = refusing().await;
            let body = http_body_util::Full::new(framed(b"hello", false)).map_err(|never| match never {});
            (called(address, None, Some(BodyExt::boxed_unsync(body))).await, streams)
        });
        assert_eq!((code, streams.load(Ordering::SeqCst)), (UNAVAILABLE, 1));
    }

    /// A call whose server goes away and then answers it takes its answer
    /// though another call, as one that connects, holds the channel's pool.
    #[test]
    fn a_call_answered_after_a_goaway_waits_for_no_other() {
        let code = crate::http::runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            let (took, taken) = tokio::sync::oneshot::channel();
            let (leave, leaves) = tokio::sync::oneshot::channel::<()>();
            let (answer, answers) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(async move {
                let (socket, _) = listener.accept().await.expect("a client");
                let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
                let (_, mut respond) = connection.accept().await.expect("a call").expect("a call");
                took.send(()).expect("the test waits");
                leaves.await.expect("the test tells");
                connection.graceful_shutdown();
                // What it writes goes as it is asked for the next stream. Those
                // that still come are reset, as it lets go of them.
                let mut answers = std::pin::pin!(answers);
                loop {
                    tokio::select! {
                        more = connection.accept() => drop(more.expect("a stream is open")),
                        told = answers.as_mut() => break told.expect("the test tells"),
                    }
                }
                let head = hyper::Response::builder()
                    .header("content-type", "application/grpc")
                    .header("grpc-status", "0")
                    .body(());
                respond.send_response(head.expect("a head"), true).expect("a reply");
                while connection.accept().await.is_some() {}
            });
            let channel = channel(address, Balancing::PickFirst);
            let prepared = Prepared {
                path: "/demo.Greeter/Hello".into(),
                headers: hyper::HeaderMap::new(),
                one: Some(framed(b"hello", false)),
                stream: None,
            };
            let (sender, mut incoming) = mpsc::unbounded_channel();
            let events = Events { sender, ended: Arc::new(Ended::default()) };
            let call = tokio::spawn(exchange(channel.clone(), prepared, events));
            taken.await.expect("the server takes the call");
            let pool = channel.pool.lock().await;
            let Sender { mut half, mut ended } = pool.backends[0].sender.clone().expect("the call's connection");
            leave.send(()).expect("the server waits");
            // hyper sees that the server goes away at its next request, and
            // the look fails once the connection's task has ended.
            let ends = async {
                while ended.has_changed().is_ok() {
                    let body = http_body_util::Empty::new().map_err(|never| match never {});
                    let request = hyper::Request::post(format!("http://{address}/more"));
                    let request = request.body(BodyExt::boxed_unsync(body)).expect("a request");
                    // One that comes to hyper's channel as the connection ends
                    // stays there while a sender does, as the pool's.
                    tokio::select! {
                        _ = half.try_send_request(request) => {}
                        _ = ended.changed() => {}
                    }
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(Duration::from_secs(60), ends).await.expect("the connection ends");
            answer.send(()).expect("the server waits");
            let over = tokio::time::timeout(Duration::from_secs(60), call).await;
            drop(pool);
            over.expect("the answer waited for the pool").expect("no panic");
            loop {
                match incoming.recv().await {
                    Some(Event::End(code, ..)) => return code,
                    Some(_) => {}
                    None => return -1,
                }
            }
        });
        assert_eq!(code, 0);
    }

    /// A call whose request waits for room that its server does not give holds
    /// no other call of its connection.
    #[test]
    fn a_call_that_waits_for_room_holds_no_other() {
        let codes = crate::http::runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            let (took, taken) = tokio::sync::oneshot::channel();
            let (read, reads) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(async move {
                let (socket, _) = listener.accept().await.expect("a client");
                // Each stream has room for 1 KiB, and the connection for more.
                let mut server = h2::server::Builder::new();
                server.initial_window_size(1 << 10).initial_connection_window_size(1 << 20);
                let mut connection = server.handshake::<_, Bytes>(socket).await.expect("HTTP/2");
                let mut first = Some((took, reads));
                while let Some(Ok((request, mut respond))) = connection.accept().await {
                    let first = first.take();
                    tokio::spawn(async move {
                        let mut body = request.into_body();
                        if let Some((took, reads)) = first {
                            took.send(()).expect("the test waits");
                            reads.await.expect("the test tells");
                        }
                        while let Some(data) = body.data().await {
                            let size = data.expect("the request's bytes").len();
                            body.flow_control().release_capacity(size).expect("room again");
                        }
                        let head = hyper::Response::builder().header("grpc-status", "0").body(());
                        respond.send_response(head.expect("a head"), true).expect("a reply");
                    });
                }
            });
            let channel = channel(address, Balancing::PickFirst);
            let waits = tokio::spawn(called_on(channel.clone(), Some(framed(&[0; 100_000], false)), None));
            taken.await.expect("the server takes the call");
            let others = async {
                let mut codes = Vec::new();
                for _ in 0..20 {
                    codes.push(called_on(channel.clone(), Some(framed(b"hello", false)), None).await);
                }
                codes
            };
            let mut codes = tokio::time::timeout(Duration::from_secs(60), others).await.expect("the others end");
            assert!(!waits.is_finished(), "the first call waits for room");
            read.send(()).expect("the server waits");
            codes.push(waits.await.expect("no panic"));
            codes
        });
        assert_eq!(codes, [0; 21]);
    }

    /// A request's empty body. hyper asks it whether it is over between its look
    /// at the connection and its opening of the stream: there the server goes
    /// away, and the client has a second to read that.
    struct Held {
        opening: std::cell::Cell<Option<tokio::sync::oneshot::Sender<()>>>,
        read: std::sync::mpsc::Receiver<()>,
    }

    impl hyper::body::Body for Held {
        type Data = Bytes;
        type Error = std::io::Error;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            std::task::Poll::Ready(None)
        }

        fn is_end_stream(&self) -> bool {
            if let Some(opening) = self.opening.take() {
                opening.send(()).expect("the server waits");
                // Another thread turns the runtime meanwhile.
                let _ = tokio::task::block_in_place(|| self.read.recv_timeout(Duration::from_secs(1)));
            }
            true
        }
    }

    /// A GOAWAY that takes every stream, the first of a server that stops, may
    /// come as a call opens its own: the call has its answer, and is not taken
    /// for one that the server refused.
    #[test]
    fn a_goaway_that_comes_as_a_call_opens_its_stream_does_not_fail_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const SETTINGS: [u8; 9] = [0, 0, 0, 4, 0, 0, 0, 0, 0];
        const GOAWAY: [u8; 17] = [0, 0, 8, 7, 0, 0, 0, 0, 0, 0x7f, 0xff, 0xff, 0xff, 0, 0, 0, 0];
        const PING: [u8; 17] = [0, 0, 8, 6, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        // `:status: 200`, whole, which ends the first stream.
        const ANSWER: [u8; 10] = [0, 0, 1, 1, 5, 0, 0, 0, 1, 0x88];
        let answer = crate::http::runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            let (opening, opens) = tokio::sync::oneshot::channel();
            let (reads, read) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.expect("a client");
                socket.write_all(&SETTINGS).await.expect("the client reads");
                socket.read_exact(&mut [0; 24]).await.expect("the preface");
                opens.await.expect("a call opens its stream");
                socket.write_all(&[&GOAWAY[..], &PING].concat()).await.expect("the client reads");
                let mut head = [0; 9];
                while socket.read_exact(&mut head).await.is_ok() {
                    let size = u32::from_be_bytes([0, head[0], head[1], head[2]]);
                    socket.read_exact(&mut vec![0; size as usize]).await.expect("a frame");
                    match (head[3], head[4]) {
                        // It has read the GOAWAY when it answers the PING.
                        (6, 1) => drop(reads.send(())),
                        (1, _) => socket.write_all(&ANSWER).await.expect("the client reads"),
                        _ => {}
                    }
                }
            });
            let stream = tokio::net::TcpStream::connect(address).await.expect("a server");
            let mut sender = handshake(stream, "the server").await.expect("HTTP/2");
            let body = BodyExt::boxed_unsync(Held { opening: std::cell::Cell::new(Some(opening)), read });
            let request = hyper::Request::post(format!("http://{address}/")).body(body).expect("a request");
            sender.half.try_send_request(request).await
        });
        assert_eq!(answer.expect("the call's answer").status(), 200);
    }

    #[test]
    fn round_robin_resolves_its_hosts_again() {
        let addresses = crate::http::runtime().block_on(async {
            let (address, _) = refusing().await;
            let channel = channel(address, Balancing::RoundRobin);
            let sender = connect(None, "127.0.0.1".into(), address, address.to_string()).await.expect("a connection");
            let backend = |address: SocketAddr, sender: Option<Sender>| Backend {
                host: "127.0.0.1".into(),
                port: channel.hosts[0].1,
                address,
                sender,
                connecting: false,
                retry: Some(Instant::now() + Duration::from_secs(60)),
                backoff: FIRST_BACKOFF,
            };
            {
                // A pool resolved 31 s ago, with an address the name lost.
                let mut pool = channel.pool.lock().await;
                pool.backends =
                    vec![backend(address, Some(sender)), backend("127.0.0.1:9".parse().expect("an address"), None)];
                (pool.stale, pool.resolved) = (false, Instant::now().checked_sub(Duration::from_secs(31)));
            }
            channel.pick().await.expect("a connection");
            loop {
                let pool = channel.pool.lock().await;
                if !pool.refreshing {
                    return pool.backends.iter().map(|b| (b.address, b.sender.is_some())).collect::<Vec<_>>();
                }
                drop(pool);
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(addresses.len(), 1);
        assert!(addresses[0].1, "the connection to the address still there is kept");
    }
}
