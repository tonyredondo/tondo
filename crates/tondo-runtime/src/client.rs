//! The client of `std.http` (docs/speed.md, H2, step 9): hyper's own
//! connections on the workers' poller, which the task that sends polls in
//! place, with the futures of the connections themselves at the workers'
//! turns, instead of reqwest on tokio's threads. What reqwest gave it does
//! too: a pool of connections by origin, HTTP/2 when TLS's ALPN gives it,
//! the environment's proxies, redirects, cookies, the decompression of
//! gzip, deflate and brotli, and multipart forms.

use bytes::Bytes;
use http_body_util::BodyExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A body as hyper sends it, of a request or of a reply. None, or bytes
/// all there, is held in place: as a boxed body of `http_body_util`'s
/// `Empty` or `Full` it took an allocation of its own for every request
/// and reply. What it says hyper frames by, as `Empty` and `Full` said it:
/// an exact length (`Content-Length`, or none for no bytes) and whether
/// it has ended (`END_STREAM` on the frame of the head, in HTTP/2); a
/// stream gives none, and goes chunked.
pub(crate) enum Outgoing {
    Empty,
    /// Its bytes until they are sent; never empty ones (`full`).
    Full(Option<Bytes>),
    Stream(http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>),
}

/// Bytes all there as a body: none as `Empty`, as `Full` gives no frame
/// and an exact length of 0 for them.
pub(crate) fn full(bytes: Bytes) -> Outgoing {
    if bytes.is_empty() { Outgoing::Empty } else { Outgoing::Full(Some(bytes)) }
}

impl hyper::body::Body for Outgoing {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, std::io::Error>>> {
        use std::task::Poll;
        match self.get_mut() {
            Outgoing::Empty => Poll::Ready(None),
            Outgoing::Full(bytes) => Poll::Ready(bytes.take().map(|bytes| Ok(hyper::body::Frame::data(bytes)))),
            Outgoing::Stream(stream) => std::pin::Pin::new(stream).poll_frame(context),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Outgoing::Empty => true,
            Outgoing::Full(bytes) => bytes.is_none(),
            Outgoing::Stream(stream) => stream.is_end_stream(),
        }
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        match self {
            Outgoing::Empty => hyper::body::SizeHint::with_exact(0),
            Outgoing::Full(bytes) => hyper::body::SizeHint::with_exact(bytes.as_ref().map_or(0, Bytes::len) as u64),
            Outgoing::Stream(stream) => stream.size_hint(),
        }
    }
}

/// What this client says it is, in `User-Agent`.
const AGENT: &str = concat!("tondo/", env!("CARGO_PKG_VERSION"));

/// The header values that requests and replies carry most, made once: one
/// of them is given as a reference to its static text, where any other
/// value is copied to the heap for each request or reply.
static COMMON_VALUES: [hyper::header::HeaderValue; 11] = [
    hyper::header::HeaderValue::from_static("application/json"),
    hyper::header::HeaderValue::from_static("application/octet-stream"),
    hyper::header::HeaderValue::from_static("application/problem+json"),
    hyper::header::HeaderValue::from_static("application/x-www-form-urlencoded"),
    hyper::header::HeaderValue::from_static("bytes"),
    hyper::header::HeaderValue::from_static("gzip, deflate, br"),
    hyper::header::HeaderValue::from_static("no-cache"),
    hyper::header::HeaderValue::from_static("text/event-stream"),
    hyper::header::HeaderValue::from_static("text/html; charset=utf-8"),
    hyper::header::HeaderValue::from_static("text/plain; charset=utf-8"),
    hyper::header::HeaderValue::from_static(AGENT),
];

/// The static value equal to `bytes`, when it is one of the common ones.
pub(crate) fn common_header_value(bytes: &[u8]) -> Option<hyper::header::HeaderValue> {
    COMMON_VALUES.iter().find(|value| value.as_bytes() == bytes).cloned()
}

/// A header's value, static when it is a common one.
pub(crate) fn header_value(value: &str) -> Result<hyper::header::HeaderValue, hyper::header::InvalidHeaderValue> {
    common_header_value(value.as_bytes()).map_or_else(|| hyper::header::HeaderValue::try_from(value), Ok)
}

/// A connection either way, as TLS and hyper read and write it.
trait Duplex: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static> Duplex for T {}

/// Why a request has no response: what kind of failure, as `HttpError`
/// tells them apart, and what it says.
pub(crate) type Failure = (&'static str, String);

fn failed(kind: &'static str, error: impl std::fmt::Display) -> Failure {
    (kind, error.to_string())
}

/// An error with the errors that caused it, as one message.
fn with_causes(error: &(dyn std::error::Error + 'static)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !message.contains(&cause_text) {
            message.push_str(": ");
            message.push_str(&cause_text);
        }
        source = cause.source();
    }
    message
}

/// Where a connection goes: the origin it serves, and the proxy it goes
/// through, or the Unix socket.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Route {
    secure: bool,
    host: String,
    port: u16,
    via: Via,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Via {
    Direct,
    /// A proxy that is sent the whole URL, for a plain origin.
    Forward(Proxy),
    /// A proxy that a `CONNECT` turns into a tunnel to a TLS origin.
    Tunnel(Proxy),
    Socket(std::path::PathBuf),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Proxy {
    secure: bool,
    host: String,
    port: u16,
    /// `Proxy-Authorization`, from the proxy's URL.
    authorization: Option<String>,
}

/// The proxies of the environment: `HTTP_PROXY`, `HTTPS_PROXY`,
/// `ALL_PROXY` and `NO_PROXY`, each in lower case first, as curl reads them.
#[derive(Default)]
struct Proxies {
    http: Option<Proxy>,
    https: Option<Proxy>,
    bypass: Vec<String>,
}

impl Proxies {
    fn from_environment() -> Proxies {
        let read = |upper: &str| {
            let names = [upper.to_lowercase(), upper.to_string()];
            names.into_iter().find_map(|name| std::env::var(name).ok()).filter(|value| !value.is_empty())
        };
        let all = read("ALL_PROXY");
        let proxy = |value: Option<String>| value.or_else(|| all.clone()).and_then(|url| Proxy::parse(&url));
        let bypass = read("NO_PROXY")
            .map(|list| {
                list.split(',').map(|entry| entry.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()).collect()
            })
            .unwrap_or_default();
        Proxies { http: proxy(read("HTTP_PROXY")), https: proxy(read("HTTPS_PROXY")), bypass }
    }

    /// The proxy for a URL, unless `NO_PROXY` names its host: the host
    /// itself, a domain it ends in, or `*`.
    fn of(&self, secure: bool, host: &str) -> Option<&Proxy> {
        // Most programs have no proxy: the host is not looked at then.
        let proxy = if secure { self.https.as_ref() } else { self.http.as_ref() }?;
        let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let bypassed = self.bypass.iter().any(|entry| {
            let entry = entry.trim_start_matches('.');
            entry == "*" || host == entry || host.ends_with(&format!(".{entry}"))
        });
        (!bypassed).then_some(proxy)
    }
}

impl Proxy {
    fn parse(text: &str) -> Option<Proxy> {
        // A proxy written as `host:port` is one of HTTP.
        let text = if text.contains("://") { text.to_string() } else { format!("http://{text}") };
        let url = url::Url::parse(&text).ok()?;
        let secure = match url.scheme() {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        let authorization = (!url.username().is_empty()).then(|| {
            let user = percent_decoded(url.username());
            let password = percent_decoded(url.password().unwrap_or(""));
            let encoded = crate::codec::base64_encode(format!("{user}:{password}").as_bytes(), false);
            format!("Basic {}", String::from_utf8_lossy(&encoded))
        });
        Some(Proxy { secure, host: url.host_str()?.to_string(), port: url.port_or_known_default()?, authorization })
    }
}

fn percent_decoded(text: &str) -> String {
    url::form_urlencoded::parse(text.as_bytes()).map(|(key, _)| key.into_owned()).collect()
}

/// A connection: its sending half, as hyper gives it for each version, and
/// its own future, which runs at the workers' turns and which a task that
/// waits on the connection polls in place too, as the server's do.
struct Sender {
    half: Half,
    connection: Arc<crate::server::Turning>,
}

enum Half {
    One(hyper::client::conn::http1::SendRequest<Outgoing>),
    Two(hyper::client::conn::http2::SendRequest<Outgoing>),
}

impl Sender {
    fn usable(&self) -> bool {
        match &self.half {
            Half::One(sender) => sender.is_ready(),
            Half::Two(sender) => !sender.is_closed(),
        }
    }

    fn closed(&self) -> bool {
        match &self.half {
            Half::One(sender) => sender.is_closed(),
            Half::Two(sender) => sender.is_closed(),
        }
    }

    /// Another sender of a connection of HTTP/2, which takes many requests.
    fn shared(&self) -> Option<Sender> {
        match &self.half {
            Half::Two(sender) => Some(Sender { half: Half::Two(sender.clone()), connection: self.connection.clone() }),
            Half::One(_) => None,
        }
    }
}

/// Whether an HTTP/2 server says that it did not begin a request: it reset its
/// stream with `REFUSED_STREAM`, or its GOAWAY takes only streams before it. A
/// request fails with a GOAWAY for nothing else, as none is read while its
/// stream opens (`Turn`).
pub(crate) fn stream_refused(error: &hyper::Error) -> bool {
    let source = std::error::Error::source(error).and_then(|e| e.downcast_ref::<h2::Error>());
    source.is_some_and(|e| match e.reason() {
        Some(h2::Reason::REFUSED_STREAM) => e.is_reset() && e.is_remote(),
        Some(h2::Reason::NO_ERROR) => e.is_go_away() && e.is_remote(),
        _ => false,
    })
}

/// Polls `future`, and polls in place the connection it waits on first:
/// what the connection read is there at once, not at a worker's next turn.
async fn driven<F: std::future::Future>(connection: &Arc<crate::server::Turning>, future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|context| {
        connection.run();
        future.as_mut().poll(context)
    })
    .await
}

/// The answer to a request, which lets go of the senders of its connection
/// (`let_go`) once that has `ended`. hyper's channel counts a request and then
/// puts it in: a connection that ends on another thread between the two finds
/// the channel empty, and the request that comes after stays in it, with nobody
/// to answer it, until the last sender goes. One the connection had taken has
/// its answer all the same, which over HTTP/2 may come after that end.
async fn answered<F: std::future::Future>(
    answer: F,
    ended: impl std::future::Future<Output = ()>,
    let_go: impl FnOnce(),
) -> F::Output {
    use std::task::Poll;
    let (mut answer, mut ended) = (std::pin::pin!(answer), std::pin::pin!(ended));
    // Not tokio's `select!`, which reads its budget from a thread-local beside
    // a poll that may switch the task (`tests/switches.rs`).
    let first = std::future::poll_fn(|context| match answer.as_mut().poll(context) {
        Poll::Ready(answer) => Poll::Ready(Some(answer)),
        Poll::Pending => ended.as_mut().poll(context).map(|()| None),
    });
    if let Some(answer) = first.await {
        return answer;
    }
    let_go();
    answer.await
}

/// What a client keeps: its TLS, how it connects and how far it follows,
/// its cookies, and the connections its requests let go, by route.
pub(crate) struct Client {
    tls: tokio_rustls::TlsConnector,
    connect_timeout: Option<Duration>,
    redirects: usize,
    socket: Option<std::path::PathBuf>,
    cookies: Option<Mutex<cookie_store::CookieStore>>,
    proxies: Proxies,
    idle: Mutex<HashMap<Route, Vec<Sender>>>,
    /// While a secure route is not known to give HTTP/1, one request
    /// connects and the others wait to share its connection, as HTTP/2's
    /// takes them all; one of HTTP/1 connects as many as want one.
    connecting: Mutex<HashMap<Route, Arc<tokio::sync::Mutex<()>>>>,
    plain: Mutex<std::collections::HashSet<Route>>,
}

/// The connections of one route a client keeps, at most: more than that
/// go when their requests end.
const IDLE: usize = 64;

impl Client {
    pub(crate) fn new(
        tls: rustls::ClientConfig,
        connect_timeout: Option<Duration>,
        redirects: usize,
        socket: Option<std::path::PathBuf>,
        cookies: bool,
    ) -> Client {
        Client {
            tls: tokio_rustls::TlsConnector::from(Arc::new(tls)),
            connect_timeout,
            redirects,
            socket,
            cookies: cookies.then(|| Mutex::new(cookie_store::CookieStore::new())),
            proxies: Proxies::from_environment(),
            idle: Mutex::default(),
            connecting: Mutex::default(),
            plain: Mutex::default(),
        }
    }
}

/// The turn that what opens the streams of a connection of HTTP/2 and what
/// reads it take to be polled. hyper looks at the connection again once it has
/// opened a request's stream: a `GOAWAY` read in between failed a request that
/// the server had taken as if it had refused it. The lock is held for one poll,
/// which waits for nothing of the other: what it wakes is queued, and no waker
/// takes the lock.
#[derive(Default)]
pub(crate) struct Turn {
    lock: Mutex<()>,
    /// Set once hyper has given what reads, the first it does.
    reads: std::sync::OnceLock<()>,
}

impl Turn {
    /// Whether what hyper gives to run now is what reads, which takes the turn;
    /// what it gives after is of the requests, and waits for none.
    pub(crate) fn reads(&self) -> bool {
        self.reads.set(()).is_ok()
    }
}

/// `future`, which has the turn while it is polled.
pub(crate) async fn in_turn(turn: Arc<Turn>, future: impl std::future::Future<Output = ()>) {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|context| {
        let _turn = turn.lock.lock().unwrap_or_else(|e| e.into_inner());
        future.as_mut().poll(context)
    })
    .await
}

/// Runs the futures of hyper's connections at the workers' turns, each until
/// its connection ends.
#[derive(Clone, Default)]
struct Detached(Arc<Turn>);

impl<F: std::future::Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for Detached {
    fn execute(&self, future: F) {
        let _ = match self.0.reads() {
            true => crate::server::detach(in_turn(self.0.clone(), future)),
            false => crate::server::detach(future),
        };
    }
}

impl Client {
    /// A connection for `route`, and whether it is one the client kept that
    /// can take a request now, or else a new one. A request that goes `again`
    /// takes none kept of HTTP/1, which may have closed as the first had.
    async fn sender(&self, route: &Route, again: bool) -> Result<(Sender, bool), Failure> {
        if let Some(kept) = self.kept(route, again) {
            return Ok((kept, true));
        }
        let alone = route.secure && !self.plain.lock().unwrap_or_else(|e| e.into_inner()).contains(route);
        let turn = alone.then(|| {
            let mut connecting = self.connecting.lock().unwrap_or_else(|e| e.into_inner());
            connecting.entry(route.clone()).or_default().clone()
        });
        let _turn = match &turn {
            Some(turn) => {
                let turn = turn.lock().await;
                // Another made one meanwhile, which may take this request too.
                if let Some(kept) = self.kept(route, again) {
                    return Ok((kept, true));
                }
                Some(turn)
            }
            None => None,
        };
        let connecting = self.connect(route);
        let sender = match self.connect_timeout {
            Some(limit) => tokio::time::timeout(limit, connecting)
                .await
                .map_err(|_| failed("timeout", "the connection timed out"))??,
            None => connecting.await?,
        };
        match sender.shared() {
            Some(shared) => self.keep(route, shared),
            None => _ = self.plain.lock().unwrap_or_else(|e| e.into_inner()).insert(route.clone()),
        }
        Ok((sender, false))
    }

    /// A connection of `route` the client kept that can take a request now,
    /// for one that goes `again` only of HTTP/2.
    fn kept(&self, route: &Route, again: bool) -> Option<Sender> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let kept = idle.get_mut(route)?;
        kept.retain(|sender| !sender.closed());
        let at = kept.iter().position(|sender| sender.usable() && !(again && matches!(sender.half, Half::One(_))))?;
        // HTTP/2 takes many requests at once: it stays.
        Some(kept[at].shared().unwrap_or_else(|| kept.swap_remove(at)))
    }

    /// Lets go of the connections of `route` that have closed, and of
    /// `refusing`, which takes no more requests.
    fn let_go(&self, route: &Route, refusing: Option<&Arc<crate::server::Turning>>) {
        if let Some(kept) = self.idle.lock().unwrap_or_else(|e| e.into_inner()).get_mut(route) {
            kept.retain(|sender| !sender.closed() && !refusing.is_some_and(|one| Arc::ptr_eq(one, &sender.connection)));
        }
    }

    /// Keeps a connection of HTTP/1 its request let go, for the next.
    fn keep(&self, route: &Route, sender: Sender) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        // The route is copied only the first time it keeps a connection.
        let kept = match idle.get_mut(route) {
            Some(kept) => kept,
            None => idle.entry(route.clone()).or_default(),
        };
        if kept.len() < IDLE {
            kept.push(sender);
        }
    }

    /// A new connection for `route`: through its socket, its proxy or to
    /// its host, in TLS for a secure origin, in HTTP/2 when ALPN gives it.
    async fn connect(&self, route: &Route) -> Result<Sender, Failure> {
        let io: Box<dyn Duplex> = match &route.via {
            Via::Socket(path) => Box::new(unix(path).await?),
            Via::Direct => tcp(&route.host, route.port).await?,
            Via::Forward(proxy) => self.to_proxy(proxy).await?,
            Via::Tunnel(proxy) => {
                let through = self.to_proxy(proxy).await?;
                tunnel(through, proxy, &route.host, route.port).await?
            }
        };
        if !route.secure || matches!(route.via, Via::Socket(_)) {
            return one(io).await;
        }
        let name = rustls_pki_types::ServerName::try_from(route.host.trim_start_matches('[').trim_end_matches(']'))
            .map_err(|error| failed("url", error))?
            .to_owned();
        let secured = self.tls.connect(name, io).await.map_err(|error| failed("connect", with_causes(&error)))?;
        let alpn = secured.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
        match alpn.as_deref() {
            Some(b"h2") => two(Box::new(secured)).await,
            _ => one(Box::new(secured)).await,
        }
    }

    async fn to_proxy(&self, proxy: &Proxy) -> Result<Box<dyn Duplex>, Failure> {
        let io = tcp(&proxy.host, proxy.port).await?;
        if !proxy.secure {
            return Ok(io);
        }
        let name = rustls_pki_types::ServerName::try_from(proxy.host.clone()).map_err(|error| failed("url", error))?;
        let secured = self.tls.connect(name, io).await.map_err(|error| failed("connect", with_causes(&error)))?;
        Ok(Box::new(secured))
    }
}

/// A TCP connection to the first address of `host` that takes one, on the
/// workers' poller.
async fn tcp(host: &str, port: u16) -> Result<Box<dyn Duplex>, Failure> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = crate::net::addresses(bare, port).await.map_err(|error| failed("connect", error))?;
    let mut last = failed("connect", format!("{host} has no address"));
    for address in addresses {
        match crate::net::connect(address).await {
            Ok(socket) => {
                let _ = socket.io().set_nodelay(true);
                return Ok(Box::new(crate::net::Polled::from(socket)));
            }
            Err(error) => last = failed("connect", format!("{address}: {error}")),
        }
    }
    Err(last)
}

/// A connection to a Unix socket, which connects at once or not at all.
async fn unix(path: &std::path::Path) -> Result<crate::net::Polled<mio::net::UnixStream>, Failure> {
    let connect = || -> std::io::Result<_> {
        let socket = std::os::unix::net::UnixStream::connect(path)?;
        socket.set_nonblocking(true)?;
        crate::net::Polled::new(mio::net::UnixStream::from_std(socket))
    };
    connect().map_err(|error| failed("connect", format!("{}: {error}", path.display())))
}

/// A tunnel through a proxy to `host`, which `CONNECT` opens.
async fn tunnel(through: Box<dyn Duplex>, proxy: &Proxy, host: &str, port: u16) -> Result<Box<dyn Duplex>, Failure> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(through))
        .await
        .map_err(|error| failed("connect", with_causes(&error)))?;
    let connection = crate::server::detach(async move {
        let _ = connection.with_upgrades().await;
    });
    let authority = format!("{host}:{port}");
    let mut request =
        hyper::Request::builder().method(hyper::Method::CONNECT).uri(&authority).header("host", &authority);
    if let Some(authorization) = &proxy.authorization {
        request = request.header("proxy-authorization", authorization);
    }
    let request = request.body(Outgoing::Empty).map_err(|error| failed("url", error))?;
    let sending = sender.send_request(request);
    let response = answered(sending, connection.ended(), || drop(sender))
        .await
        .map_err(|error| failed("connect", with_causes(&error)))?;
    if !response.status().is_success() {
        return Err(failed("connect", format!("the proxy answered CONNECT with {}", response.status())));
    }
    let upgraded = hyper::upgrade::on(response).await.map_err(|error| failed("connect", with_causes(&error)))?;
    Ok(Box::new(hyper_util::rt::TokioIo::new(upgraded)))
}

async fn one(io: Box<dyn Duplex>) -> Result<Sender, Failure> {
    let (sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io))
        .await
        .map_err(|error| failed("connect", with_causes(&error)))?;
    let connection = crate::server::detach(async move {
        let _ = connection.await;
    });
    Ok(Sender { half: Half::One(sender), connection })
}

async fn two(io: Box<dyn Duplex>) -> Result<Sender, Failure> {
    let runs = Detached::default();
    let (sender, connection) = hyper::client::conn::http2::handshake(runs.clone(), hyper_util::rt::TokioIo::new(io))
        .await
        .map_err(|error| failed("connect", with_causes(&error)))?;
    let connection = crate::server::detach(in_turn(runs.0, async move {
        let _ = connection.await;
    }));
    Ok(Sender { half: Half::Two(sender), connection })
}

/// What a request sends: its method, URL, headers and body. Its headers are
/// the program's texts, which the call that sends it holds until it ends.
pub(crate) struct Request<'a> {
    pub(crate) method: hyper::Method,
    pub(crate) url: url::Url,
    pub(crate) headers: Vec<(&'a str, &'a str)>,
    pub(crate) body: Body,
    pub(crate) timeout: Option<Duration>,
}

/// A request's body: bytes, which a redirect can send again, or a stream or
/// a form, which it cannot.
pub(crate) enum Body {
    Empty,
    Bytes(Bytes, String),
    Stream(Outgoing, Option<u64>, String),
    Form(Form),
}

/// A response's head, and its body as it comes, decoded.
pub(crate) struct Answer {
    pub(crate) status: hyper::StatusCode,
    pub(crate) version: hyper::Version,
    pub(crate) url: String,
    pub(crate) headers: hyper::HeaderMap,
    pub(crate) body: Received,
}

/// Parses a request's absolute URL without letting its host acquire another
/// meaning. `std.url` keeps RFC 3986 host spelling, while `url` implements the
/// WHATWG rules that turn decimal, hexadecimal, octal and shortened numbers
/// into IPv4 addresses and percent-decode names. Reject those spellings so a
/// program cannot inspect one special-host spelling while this client connects
/// to another.
pub(crate) fn parse_url(text: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(text).map_err(|error| error.to_string())?;
    unambiguous_host(text, &parsed, true)?;
    Ok(parsed)
}

/// Resolves a redirect under the same host rule as an initial request.
fn join_url(base: &url::Url, reference: &str) -> Result<url::Url, String> {
    let parsed = base.join(reference).map_err(|error| error.to_string())?;
    let needs_authority =
        has_scheme(reference) || (explicit_host(reference).is_none() && parsed.origin() != base.origin());
    unambiguous_host(reference, &parsed, needs_authority)?;
    Ok(parsed)
}

/// Requires an explicitly written host when `needs_authority` is true, and
/// refuses host spellings whose security-relevant meaning `url` changed.
fn unambiguous_host(text: &str, parsed: &url::Url, needs_authority: bool) -> Result<(), String> {
    let Some(host) = parsed.host() else {
        return Ok(());
    };
    let Some(spelling) = explicit_host(text) else {
        return if needs_authority {
            Err("an absolute URL with a host writes its authority after `//`".into())
        } else {
            Ok(())
        };
    };
    if spelling.is_empty() {
        return Err("an absolute URL with a host writes a non-empty authority after `//`".into());
    }
    if !spelling.starts_with('[') && spelling.contains('%') {
        return Err(format!("`{spelling}` is an ambiguous host; write it without percent escapes"));
    }
    if let url::Host::Ipv4(address) = host
        && spelling != address.to_string()
    {
        return Err(format!("`{spelling}` is an ambiguous host; write the address as `{address}`"));
    }
    Ok(())
}

/// The host as an RFC-style URL writes it, including IPv6 brackets. This is
/// only compared with `url`'s parsed host; connection routing still uses the
/// library's parser.
fn explicit_host(text: &str) -> Option<&str> {
    let text = text.trim_matches(|character: char| character.is_ascii_control() || character == ' ');
    let after_slashes = match text.strip_prefix("//") {
        Some(rest) => rest,
        None => {
            let colon = scheme_end(text)?;
            text.get(colon + 1..)?.strip_prefix("//")?
        }
    };
    let end = after_slashes
        .find(|character| matches!(character, '/' | '?' | '#'))
        .unwrap_or(after_slashes.len());
    let host_port = after_slashes[..end].rsplit('@').next()?;
    if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        host_port.get(..=close)
    } else {
        Some(host_port.rsplit_once(':').map_or(host_port, |(host, _)| host))
    }
}

fn has_scheme(text: &str) -> bool {
    let text = text.trim_matches(|character: char| character.is_ascii_control() || character == ' ');
    scheme_end(text).is_some()
}

fn scheme_end(text: &str) -> Option<usize> {
    let colon = text.find(':')?;
    let scheme = text.get(..colon)?;
    (scheme.as_bytes().first().is_some_and(|byte| byte.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')))
    .then_some(colon)
}

/// The statuses that redirect, and whether the next request keeps the
/// method and the body: 307 and 308 do; 301, 302 and 303 make it a GET,
/// as browsers and reqwest do, but for a HEAD.
fn redirects(status: hyper::StatusCode) -> Option<bool> {
    match status.as_u16() {
        301..=303 => Some(false),
        307 | 308 => Some(true),
        _ => None,
    }
}

impl Client {
    /// Sends a request and follows its redirects: the response's head,
    /// once it comes, or why there is none.
    pub(crate) async fn send(&self, request: Request<'_>) -> Result<Answer, Failure> {
        let deadline = request.timeout.map(|limit| Instant::now() + limit);
        let sending = self.follow(request, deadline);
        match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline.into(), sending)
                .await
                .map_err(|_| failed("timeout", "the request timed out"))?,
            None => sending.await,
        }
    }

    async fn follow(&self, request: Request<'_>, deadline: Option<Instant>) -> Result<Answer, Failure> {
        let Request { mut method, mut url, mut headers, mut body, .. } = request;
        let mut hops = 0;
        loop {
            // A body sent once is gone: bytes go again, a stream does not.
            let again = match &body {
                Body::Empty => Some(Body::Empty),
                Body::Bytes(data, kind) => Some(Body::Bytes(data.clone(), kind.clone())),
                _ => None,
            };
            let mut answer = self.exchange(&method, &url, &headers, body, deadline).await?;
            let location = answer.headers.get(hyper::header::LOCATION).and_then(|value| value.to_str().ok());
            let (Some(keeps), Some(location)) = (redirects(answer.status), location) else {
                answer.url = url.into();
                return Ok(answer);
            };
            if self.redirects == 0 {
                answer.url = url.into();
                return Ok(answer);
            }
            if hops == self.redirects {
                return Err(failed("protocol", format!("{url}: more than {} redirects", self.redirects)));
            }
            hops += 1;
            let next = join_url(&url, location).map_err(|error| failed("url", format!("{location}: {error}")))?;
            // What tells the server who asks goes only to the same origin.
            if next.origin() != url.origin() {
                headers.retain(|(name, _)| {
                    !["authorization", "cookie", "proxy-authorization"].contains(&name.to_ascii_lowercase().as_str())
                });
            }
            body = match (keeps, again) {
                (true, Some(again)) => again,
                (true, None) => {
                    answer.url = url.into();
                    return Ok(answer);
                }
                (false, _) => {
                    if method != hyper::Method::HEAD {
                        method = hyper::Method::GET;
                    }
                    headers.retain(|(name, _)| {
                        !["content-type", "content-length"].contains(&name.to_ascii_lowercase().as_str())
                    });
                    Body::Empty
                }
            };
            url = next;
        }
    }

    /// One request to one URL. One that no server began goes again, once and
    /// on another connection: the server of a connection the client kept may
    /// close it, or go away, as the request comes to it, and a server of
    /// HTTP/2 may refuse it on any.
    async fn exchange(
        &self,
        method: &hyper::Method,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: Body,
        deadline: Option<Instant>,
    ) -> Result<Answer, Failure> {
        let (mut body, length, kind) = match body {
            Body::Empty => (Outgoing::Empty, None, None),
            Body::Bytes(data, kind) => {
                let length = data.len() as u64;
                (full(data), Some(length), Some(kind))
            }
            Body::Stream(stream, length, kind) => (stream, length, Some(kind)),
            Body::Form(form) => {
                let (stream, length, kind) = form.into_body();
                (stream, length, Some(kind))
            }
        };
        let described = (length, kind.as_deref());
        let mut again = false;
        loop {
            match self.ask(method, url, headers, body, described, deadline, again).await {
                Ok(answer) => return Ok(answer),
                Err((_, Some(whole))) if !again => (body, again) = (whole, true),
                Err((failure, _)) => return Err(failure),
            }
        }
    }

    /// Sends a request once, with a body of the length and the type that
    /// `described` says: its connection, its head and its body; the
    /// response's head, with the cookies it sets kept. A failure gives the
    /// body back when no server began the request: it was not sent, on a
    /// connection the client had kept, or it was refused.
    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &self,
        method: &hyper::Method,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: Outgoing,
        described: (Option<u64>, Option<&str>),
        deadline: Option<Instant>,
        again: bool,
    ) -> Result<Answer, (Failure, Option<Outgoing>)> {
        let secure = match url.scheme() {
            "http" => false,
            "https" => true,
            other => return Err((failed("url", format!("{url}: `{other}` is not http or https")), None)),
        };
        let host = url.host_str().ok_or_else(|| (failed("url", format!("{url}: no host")), None))?.to_string();
        let port = url.port_or_known_default().unwrap_or(if secure { 443 } else { 80 });
        let via = match (&self.socket, self.proxies.of(secure, &host)) {
            (Some(path), _) => Via::Socket(path.clone()),
            (None, Some(proxy)) if secure => Via::Tunnel(proxy.clone()),
            (None, Some(proxy)) => Via::Forward(proxy.clone()),
            (None, None) => Via::Direct,
        };
        let route = Route { secure, host: host.clone(), port, via };
        let (mut sender, kept) = self.sender(&route, again).await.map_err(|failure| (failure, None))?;
        let two = matches!(sender.half, Half::Two(_));
        // HTTP/2 names the origin in the URI; HTTP/1 in `Host`, and a
        // proxy that forwards takes the whole URL.
        let target = match (&route.via, two) {
            (Via::Forward(_), _) | (_, true) => url.as_str().to_string(),
            _ => match url.query() {
                Some(query) => format!("{}?{query}", url.path()),
                None => url.path().to_string(),
            },
        };
        let mut builder = hyper::Request::builder().method(method.clone()).uri(target);
        let has = |name: &str| headers.iter().any(|(given, _)| given.eq_ignore_ascii_case(name));
        if !two {
            let authority = match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.clone(),
            };
            builder = builder.header(hyper::header::HOST, authority);
        }
        if let Via::Forward(Proxy { authorization: Some(authorization), .. }) = &route.via {
            builder = builder.header("proxy-authorization", authorization);
        }
        if !has("user-agent") {
            builder = builder.header(hyper::header::USER_AGENT, hyper::header::HeaderValue::from_static(AGENT));
        }
        // What this client decodes, unless the program asks for another.
        let decodes = !has("accept-encoding");
        if decodes {
            builder = builder
                .header(hyper::header::ACCEPT_ENCODING, hyper::header::HeaderValue::from_static("gzip, deflate, br"));
        }
        if let Some(cookies) = &self.cookies
            && !has("cookie")
        {
            let jar = cookies.lock().unwrap_or_else(|e| e.into_inner());
            let pairs: Vec<String> =
                jar.get_request_values(url).map(|(name, value)| format!("{name}={value}")).collect();
            if !pairs.is_empty() {
                builder = builder.header(hyper::header::COOKIE, pairs.join("; "));
            }
        }
        for &(name, value) in headers {
            builder = match (hyper::header::HeaderName::try_from(name), header_value(value)) {
                (Ok(name), Ok(value)) => builder.header(name, value),
                // The builder keeps what is wrong with them, which sending says.
                _ => builder.header(name, value),
            };
        }
        let (length, kind) = described;
        if let Some(kind) = kind.filter(|kind| !kind.is_empty() && !has("content-type")) {
            builder = match header_value(kind) {
                Ok(value) => builder.header(hyper::header::CONTENT_TYPE, value),
                Err(_) => builder.header(hyper::header::CONTENT_TYPE, kind),
            };
        }
        if let Some(length) = length.filter(|_| !has("content-length")) {
            builder = builder.header(hyper::header::CONTENT_LENGTH, length);
        }
        // Bytes go again to who refuses them, where a stream may have begun.
        let same = match &body {
            Outgoing::Empty => Some(Outgoing::Empty),
            Outgoing::Full(bytes) => Some(Outgoing::Full(bytes.clone())),
            Outgoing::Stream(_) => None,
        };
        let request = builder.body(body).map_err(|error| (failed("url", with_causes(&error)), None))?;
        let connection = sender.connection.clone();
        let sending = match &mut sender.half {
            Half::One(one) => futures_util::future::Either::Left(one.try_send_request(request)),
            Half::Two(two) => futures_util::future::Either::Right(two.try_send_request(request)),
        };
        let mut sender = Some(sender);
        let let_go = || {
            sender = None;
            self.let_go(&route, None);
        };
        let sent = answered(driven(&connection, sending), connection.ended(), let_go).await;
        let response = sent.map_err(|mut failure| {
            // hyper gives back a request that it never sent. A server that
            // hangs up on a new connection means it.
            let unsent = failure.take_message().map(hyper::Request::into_body);
            let refused = same.filter(|_| stream_refused(failure.error()));
            if unsent.is_some() || refused.is_some() {
                self.let_go(&route, Some(&connection));
            }
            let whole = unsent.filter(|_| kept).or(refused);
            let why = with_causes(&failure.into_error());
            (failed("protocol", format!("{method} {url}: {why}")), whole)
        })?;
        if let Some(sender) = sender.filter(|sender| matches!(sender.half, Half::One(_))) {
            // Ready again once the program read the body.
            self.keep(&route, sender);
        }
        if let Some(cookies) = &self.cookies {
            let set = response.headers().get_all(hyper::header::SET_COOKIE).iter();
            let parsed = set
                .filter_map(|value| value.to_str().ok())
                .filter_map(|text| cookie::Cookie::parse(text.to_owned()).ok());
            cookies.lock().unwrap_or_else(|e| e.into_inner()).store_response_cookies(parsed, url);
        }
        let (mut parts, incoming) = response.into_parts();
        let encoding = parts.headers.get(hyper::header::CONTENT_ENCODING).and_then(|value| value.to_str().ok());
        let decoder = encoding.filter(|_| decodes).and_then(Decoder::of).map(Box::new);
        if decoder.is_some() {
            // The program reads what was decoded, which has other lengths.
            parts.headers.remove(hyper::header::CONTENT_ENCODING);
            parts.headers.remove(hyper::header::CONTENT_LENGTH);
        }
        Ok(Answer {
            status: parts.status,
            version: parts.version,
            // Its URL, the last of the redirects, is given once they end.
            url: String::new(),
            headers: parts.headers,
            body: Received { incoming: Some(incoming), decoder, deadline, sleep: None, connection, room: PASSED - 1 },
        })
    }
}

/// A response's body as it comes: its chunks, decoded when the server
/// encoded them for this client, until the request's time is up.
pub(crate) struct Received {
    incoming: Option<hyper::body::Incoming>,
    /// Boxed: a decoder is far larger than the rest of a response, which
    /// most responses, that come unencoded, would carry for nothing.
    decoder: Option<Box<Decoder>>,
    deadline: Option<Instant>,
    /// What wakes a read of the body at the deadline, made at the first
    /// read that waits.
    sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    connection: Arc<crate::server::Turning>,
    /// How many more bytes the body may give once decoded, of the bound its
    /// reader gives (`ClientLimits.maxBodyBytes`, or `Response.limitBody`'s),
    /// or `PASSED`. The reader, which knows the bound, words its failure.
    room: u64,
}

/// `Received.room` once the body went past its bound.
const PASSED: u64 = u64::MAX;

impl Received {
    /// The body bounded to `most` bytes once decoded.
    pub(crate) fn bounded(mut self, most: u64) -> Received {
        self.room = most.min(PASSED - 1);
        self
    }

    /// Whether the body went past its bound.
    pub(crate) fn passed(&self) -> bool {
        self.room == PASSED
    }

    /// `bytes` given, unless they pass the bound.
    fn counted(&mut self, bytes: Bytes) -> Result<Bytes, Failure> {
        match self.room.checked_sub(bytes.len() as u64) {
            Some(room) => {
                self.room = room;
                Ok(bytes)
            }
            None => Err(self.past()),
        }
    }

    /// The failure of a body past its bound, which stays so.
    fn past(&mut self) -> Failure {
        self.room = PASSED;
        failed("too large", "")
    }

    /// A failure of the decoder, which a bomb that passes the bound is.
    fn refused(&mut self, failure: Failure) -> Failure {
        if failure.0 == "too large" { self.past() } else { failure }
    }

    /// The next chunk, or none once it ended, if it is there now; if not,
    /// the waker is woken when it comes or when the request's time is up.
    /// Polled by hand, so that a read of the body's stream tries it in
    /// place, on its task, and the body keeps one timer: a future of
    /// `frame()` under `timeout_at` for each chunk made one for each.
    pub(crate) fn poll_chunk(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<Option<Bytes>, Failure>> {
        use std::task::Poll;
        if self.passed() {
            return Poll::Ready(Err(failed("too large", "")));
        }
        loop {
            let Some(incoming) = self.incoming.as_mut() else { return Poll::Ready(Ok(None)) };
            // What the connection read is there at once, not at a worker's
            // next turn.
            self.connection.run();
            let frame = match hyper::body::Body::poll_frame(std::pin::Pin::new(incoming), context) {
                Poll::Ready(frame) => frame,
                Poll::Pending => return self.timed_out(context),
            };
            if let Some(chunk) = self.decoded(frame).transpose() {
                return Poll::Ready(chunk);
            }
        }
    }

    /// Past the request's deadline, the body fails; until then its read
    /// waits for that too.
    fn timed_out(&mut self, context: &mut std::task::Context<'_>) -> std::task::Poll<Result<Option<Bytes>, Failure>> {
        use std::future::Future;
        let Some(deadline) = self.deadline else { return std::task::Poll::Pending };
        // Its timer is the runtime's; once a library's end closed it, the
        // body fails.
        let Some(using) = crate::http::using() else {
            return std::task::Poll::Ready(Err(failed("body", "the runtime of the library ended")));
        };
        let _context = using.runtime().enter();
        let sleep = self.sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline.into())));
        sleep.as_mut().poll(context).map(|()| Err(failed("timeout", "the request timed out")))
    }

    /// What a frame gives: a chunk or the end, or nothing yet when it had
    /// trailers or the decoder keeps its bytes until more come.
    fn decoded(
        &mut self,
        frame: Option<Result<hyper::body::Frame<Bytes>, hyper::Error>>,
    ) -> Result<Option<Option<Bytes>>, Failure> {
        let data = match frame {
            Some(Ok(frame)) => match frame.into_data() {
                Ok(data) => data,
                // Trailers.
                Err(_) => return Ok(None),
            },
            Some(Err(error)) => return Err(failed("body", with_causes(&error))),
            None => {
                self.incoming = None;
                let Some(decoder) = self.decoder.take() else { return Ok(Some(None)) };
                let rest = (*decoder).finish(self.room).map_err(|f| self.refused(f))?;
                return Ok(Some(Some(self.counted(rest)?).filter(|rest| !rest.is_empty())));
            }
        };
        let room = self.room;
        let decoded = match &mut self.decoder {
            None => return self.counted(data).map(|data| Some(Some(data))),
            Some(decoder) => decoder.feed(&data, room),
        };
        let decoded = decoded.map_err(|f| self.refused(f))?;
        if decoded.is_empty() {
            return Ok(None);
        }
        self.counted(decoded).map(|decoded| Some(Some(decoded)))
    }

    /// The next chunk, or none once it ended.
    pub(crate) async fn chunk(&mut self) -> Result<Option<Bytes>, Failure> {
        std::future::poll_fn(|context| self.poll_chunk(context)).await
    }

    /// How many bytes of the body are still to come, when its length is
    /// known and nothing decodes it.
    pub(crate) fn left(&self) -> Option<usize> {
        match (&self.incoming, &self.decoder) {
            (_, Some(_)) => None,
            (Some(incoming), None) => usize::try_from(hyper::body::Body::size_hint(incoming).exact()?).ok(),
            (None, None) => Some(0),
        }
    }

    /// The whole body: as it came when it came in one chunk, as most do.
    pub(crate) async fn all(mut self) -> Result<Bytes, Failure> {
        let Some(first) = self.chunk().await? else { return Ok(Bytes::new()) };
        let Some(second) = self.chunk().await? else { return Ok(first) };
        let mut whole = bytes::BytesMut::with_capacity(first.len() + second.len());
        whole.extend_from_slice(&first);
        whole.extend_from_slice(&second);
        while let Some(chunk) = self.chunk().await? {
            whole.extend_from_slice(&chunk);
        }
        Ok(whole.freeze())
    }
}

/// What decodes a body of `Content-Encoding` gzip, deflate (zlib's, as
/// HTTP means it) or br, as the bytes come.
enum Decoder {
    Gzip(flate2::write::GzDecoder<Bounded>),
    Zlib(flate2::write::ZlibDecoder<Bounded>),
    Brotli(Box<brotli_decompressor::DecompressorWriter<Bounded>>),
}

/// What a decoder writes to: no more than `room` bytes, so that a few
/// bytes that decode to gigabytes stop at the bound inside the decoding.
#[derive(Default)]
struct Bounded {
    out: Vec<u8>,
    room: u64,
}

impl std::io::Write for Bounded {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if (self.out.len() + data.len()) as u64 > self.room {
            return Err(crate::too_large(self.room as usize));
        }
        self.out.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A decoder's error: `too large` past its room, else the body's.
fn undecoded(error: std::io::Error) -> Failure {
    match crate::limit_passed(&error) {
        Some(_) => failed("too large", String::new()),
        None => failed("body", format!("the body does not decode: {error}")),
    }
}

impl Decoder {
    fn of(encoding: &str) -> Option<Decoder> {
        let sink = Bounded::default;
        match encoding.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(Decoder::Gzip(flate2::write::GzDecoder::new(sink()))),
            "deflate" => Some(Decoder::Zlib(flate2::write::ZlibDecoder::new(sink()))),
            "br" => Some(Decoder::Brotli(Box::new(brotli_decompressor::DecompressorWriter::new(sink(), 4096)))),
            _ => None,
        }
    }

    /// What the bytes so far decode to, up to `room` bytes.
    fn feed(&mut self, data: &[u8], room: u64) -> Result<Bytes, Failure> {
        use std::io::Write;
        let output = match self {
            Decoder::Gzip(decoder) => {
                decoder.get_mut().room = room;
                decoder.write_all(data).and_then(|()| decoder.flush()).map_err(undecoded)?;
                decoder.get_mut()
            }
            Decoder::Zlib(decoder) => {
                decoder.get_mut().room = room;
                decoder.write_all(data).and_then(|()| decoder.flush()).map_err(undecoded)?;
                decoder.get_mut()
            }
            Decoder::Brotli(decoder) => {
                decoder.get_mut().room = room;
                decoder.write_all(data).and_then(|()| decoder.flush()).map_err(undecoded)?;
                decoder.get_mut()
            }
        };
        Ok(Bytes::from(std::mem::take(&mut output.out)))
    }

    /// What is left once the body ended, up to `room` bytes, which must end
    /// the encoding too.
    fn finish(mut self, room: u64) -> Result<Bytes, Failure> {
        match &mut self {
            Decoder::Gzip(decoder) => decoder.get_mut().room = room,
            Decoder::Zlib(decoder) => decoder.get_mut().room = room,
            Decoder::Brotli(decoder) => decoder.get_mut().room = room,
        }
        let rest = match self {
            Decoder::Gzip(decoder) => decoder.finish().map_err(undecoded)?,
            Decoder::Zlib(decoder) => decoder.finish().map_err(undecoded)?,
            Decoder::Brotli(decoder) => {
                decoder.into_inner().map_err(|_| failed("body", "the body ends before its brotli does"))?
            }
        };
        Ok(Bytes::from(rest.out))
    }
}

/// A chunk of a body that is read as it is sent.
type Chunks = std::pin::Pin<Box<dyn futures_util::Stream<Item = std::io::Result<Bytes>> + Send>>;

/// A body read from chunks as it is sent.
pub(crate) fn streamed(chunks: impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send + 'static) -> Outgoing {
    use futures_util::TryStreamExt;
    Outgoing::Stream(http_body_util::StreamBody::new(chunks.map_ok(hyper::body::Frame::data)).boxed_unsync())
}

/// A multipart form (RFC 7578), its parts in order.
#[derive(Default)]
pub(crate) struct Form {
    parts: Vec<Part>,
}

pub(crate) struct Part {
    pub(crate) name: String,
    pub(crate) file_name: String,
    pub(crate) content_type: String,
    pub(crate) content: Content,
}

pub(crate) enum Content {
    Bytes(Bytes),
    /// Read as it is sent, of its length when it is known.
    Stream(Chunks, Option<u64>),
}

impl Form {
    pub(crate) fn add(&mut self, part: Part) {
        self.parts.push(part);
    }

    /// The form as a body: its chunks, its length when every part has one,
    /// and its content type, with the boundary.
    fn into_body(self) -> (Outgoing, Option<u64>, String) {
        use futures_util::StreamExt;
        let boundary = boundary();
        let mut length = Some(0u64);
        let mut pieces: Vec<Chunks> = Vec::new();
        let text = |text: String, length: &mut Option<u64>, pieces: &mut Vec<Chunks>| {
            *length = length.map(|length| length + text.len() as u64);
            pieces.push(Box::pin(futures_util::stream::once(async move { Ok(Bytes::from(text)) })));
        };
        for part in self.parts {
            let mut head = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", quoted(&part.name));
            if !part.file_name.is_empty() {
                head.push_str(&format!("; filename=\"{}\"", quoted(&part.file_name)));
            }
            if !part.content_type.is_empty() {
                head.push_str(&format!("\r\nContent-Type: {}", part.content_type));
            }
            head.push_str("\r\n\r\n");
            text(head, &mut length, &mut pieces);
            match part.content {
                Content::Bytes(data) => {
                    length = length.map(|length| length + data.len() as u64);
                    pieces.push(Box::pin(futures_util::stream::once(async move { Ok(data) })));
                }
                Content::Stream(chunks, size) => {
                    length = length.zip(size).map(|(length, size)| length + size);
                    pieces.push(chunks);
                }
            }
            text("\r\n".to_string(), &mut length, &mut pieces);
        }
        text(format!("--{boundary}--\r\n"), &mut length, &mut pieces);
        let body = streamed(futures_util::stream::iter(pieces).flatten());
        (body, length, format!("multipart/form-data; boundary={boundary}"))
    }
}

/// A name in a part's head, with what would end it written as browsers
/// write it.
fn quoted(name: &str) -> String {
    name.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A")
}

/// A boundary no part holds, but by a chance of one in 2^128.
fn boundary() -> String {
    use ring::rand::SecureRandom;
    let mut random = [0u8; 16];
    ring::rand::SystemRandom::new().fill(&mut random).expect("the system's entropy");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every alternate spelling that WHATWG turns into an address or another
    /// name is refused, both when first requested and when supplied by a
    /// redirect.
    #[test]
    fn ambiguous_hosts_are_not_request_targets() {
        for text in [
            "http://2852039166/",
            "http://0xa9fea9fe/",
            "http://0251.0376.0251.0376/",
            "http://169.254.43518/",
            "http://%31%36%39.%32%35%34.%31%36%39.%32%35%34/",
            "http://%6cocalhost/",
        ] {
            let error = parse_url(text).expect_err("an ambiguous host");
            assert!(error.contains("ambiguous host"), "{text}: {error}");
        }
        for text in ["http:2852039166", "http:///2852039166"] {
            let error = parse_url(text).expect_err("a host without an explicit authority");
            assert!(error.contains("authority"), "{text}: {error}");
        }

        let base = parse_url("https://example.com/start").expect("an ordinary URL");
        for location in [
            "//2852039166/next",
            "http://0xa9fea9fe/next",
            "//%6cocalhost/next",
        ] {
            let error = join_url(&base, location).expect_err("an ambiguous redirect host");
            assert!(error.contains("ambiguous host"), "{location}: {error}");
        }
        let location = "\\\\2852039166/next";
        let error =
            join_url(&base, location).expect_err("a redirect host without an explicit authority");
        assert!(error.contains("authority"), "{location}: {error}");
    }

    /// Canonical addresses, ordinary and international names, credentials,
    /// ports and relative redirects keep their existing URL behavior.
    #[test]
    fn unambiguous_urls_keep_working() {
        for text in [
            "http://169.254.169.254/",
            "https://example.com:8443/path?q=one",
            "https://EXAMPLE.com/",
            "https://b\u{fc}cher.example/",
            "https://ada%20lovelace:secret@example.com/a%20b?q=%31",
            "http://[::1]:8080/",
        ] {
            parse_url(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        }

        let base = parse_url("https://example.com/a/b").expect("an ordinary URL");
        assert_eq!(
            join_url(&base, "../next?q=one").expect("a relative redirect").as_str(),
            "https://example.com/next?q=one"
        );
        assert_eq!(
            join_url(&base, "//cdn.example.com/file").expect("a named redirect").host_str(),
            Some("cdn.example.com")
        );
    }

    /// A request that stays in the channel of a connection that has ended,
    /// which here only its sender keeps, is answered: the request lets go of
    /// that sender, once the connection ends and not before. Alone, as its wakes
    /// stay among those that the workers turn, which other tests read.
    #[test]
    fn a_request_left_in_the_channel_of_an_ended_connection_is_answered() {
        const NAME: &str = "client::tests::a_request_left_in_the_channel_of_an_ended_connection_is_answered";
        if !crate::passes_alone(NAME, None) {
            return;
        }
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (ends, end) = tokio::sync::oneshot::channel::<()>();
        let connection = crate::server::Turning::of(async { _ = end.await });
        let (sender, answer) = tokio::sync::oneshot::channel::<()>();
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (told, seen) = (ended.clone(), ended.clone());
        let sending = answered(driven(&connection, answer), connection.ended(), || {
            assert!(seen.load(std::sync::atomic::Ordering::SeqCst), "a sender went before its connection ended");
            drop(sender);
        });
        let other = connection.clone();
        runtime.block_on(async {
            let ending = async {
                // The request waits by now: `join` polls it first.
                told.store(true, std::sync::atomic::Ordering::SeqCst);
                ends.send(()).unwrap();
                std::thread::spawn(move || other.run()).join().unwrap();
            };
            let both = async { tokio::join!(biased; sending, ending).0 };
            let answer = tokio::time::timeout(Duration::from_secs(60), both).await;
            assert!(answer.expect("a request without an answer").is_err(), "nobody answers it");
        });
    }

    /// Every common value is found as itself, by its bytes, whatever its
    /// length; another is not, and is copied when valid.
    #[test]
    fn every_common_value_is_found_by_its_bytes() {
        for value in &COMMON_VALUES {
            let found = common_header_value(value.as_bytes()).expect("a common value is found");
            assert_eq!(found.as_bytes(), value.as_bytes());
        }
        assert!(common_header_value(b"application/jsonx").is_none());
        assert!(common_header_value(b"").is_none());
        assert_eq!(header_value("text/x-other").unwrap(), "text/x-other");
        assert!(header_value("bad\nvalue").is_err());
    }

    /// A body all there says what hyper frames by as `Empty` and `Full`
    /// say it, before its frame and after: its exact length and whether it
    /// ended. Its bytes are one frame, and empty bytes none, as `Empty`.
    #[test]
    fn a_body_all_there_frames_as_empty_and_full() {
        use hyper::body::Body;
        use std::task::{Context, Poll, Waker};
        fn said<B: Body>(body: &B) -> (bool, Option<u64>) {
            (body.is_end_stream(), body.size_hint().exact())
        }
        fn frame<B: Body<Data = Bytes> + Unpin>(body: &mut B) -> Option<Bytes> {
            match std::pin::Pin::new(body).poll_frame(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(Some(Ok(frame))) => frame.into_data().ok(),
                Poll::Ready(None) => None,
                _ => panic!("a body all there neither waits nor fails"),
            }
        }
        let mut empty = Outgoing::Empty;
        let mut theirs = http_body_util::Empty::<Bytes>::new();
        assert_eq!(said(&empty), said(&theirs));
        assert_eq!((frame(&mut empty), frame(&mut theirs)), (None, None));
        for bytes in [Bytes::new(), Bytes::from_static(b"hello")] {
            let (mut ours, mut theirs) = (full(bytes.clone()), http_body_util::Full::new(bytes.clone()));
            assert_eq!(said(&ours), said(&theirs), "{bytes:?}");
            let given = frame(&mut ours);
            assert_eq!(given, frame(&mut theirs));
            assert_eq!(given, Some(bytes.clone()).filter(|bytes| !bytes.is_empty()));
            assert_eq!(said(&ours), said(&theirs), "{bytes:?}");
            assert_eq!((frame(&mut ours), frame(&mut theirs)), (None, None));
        }
    }

    const SETTINGS: [u8; 9] = [0, 0, 0, 4, 0, 0, 0, 0, 0];
    const GOAWAY: [u8; 17] = [0, 0, 8, 7, 0, 0, 0, 0, 0, 0x7f, 0xff, 0xff, 0xff, 0, 0, 0, 0];
    const PING: [u8; 17] = [0, 0, 8, 6, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];

    /// A request's body, asked whether it ended between hyper's look at the
    /// connection and its opening of the stream: there it says so, and waits.
    struct Held {
        opening: std::cell::Cell<Option<tokio::sync::oneshot::Sender<()>>>,
        left: std::sync::mpsc::Receiver<()>,
    }

    impl hyper::body::Body for Held {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
            std::task::Poll::Ready(None)
        }

        fn is_end_stream(&self) -> bool {
            if let Some(opening) = self.opening.take() {
                opening.send(()).expect("the server waits");
                // Time is what is under test: nothing reads the GOAWAY meanwhile.
                _ = self.left.recv_timeout(std::time::Duration::from_secs(1));
            }
            true
        }
    }

    /// A GOAWAY that takes every stream, the first of a server that stops, may
    /// come as a request opens its own: the request has its answer, and is not
    /// taken for one that the server refused. Two threads turn what the workers
    /// would, one of which waits in `Held`, in a process of its own.
    #[test]
    fn a_goaway_that_comes_as_a_request_opens_its_stream_does_not_fail_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if !crate::passes_alone(
            "client::tests::a_goaway_that_comes_as_a_request_opens_its_stream_does_not_fail_it",
            None,
        ) {
            return;
        }
        for _ in 0..2 {
            std::thread::spawn(|| {
                loop {
                    crate::tasks::turn_host();
                    std::thread::yield_now();
                }
            });
        }
        let answer = crate::http::runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            let (opening, opens) = tokio::sync::oneshot::channel();
            let (reads, left) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.expect("a client");
                socket.write_all(&SETTINGS).await.expect("the client reads");
                socket.read_exact(&mut [0; 24]).await.expect("the preface");
                opens.await.expect("a request opens its stream");
                socket.write_all(&[&GOAWAY[..], &PING].concat()).await.expect("the client reads");
                let mut head = [0; 9];
                while socket.read_exact(&mut head).await.is_ok() {
                    let size = u32::from_be_bytes([0, head[0], head[1], head[2]]);
                    socket.read_exact(&mut vec![0; size as usize]).await.expect("a frame");
                    match (head[3], head[4]) {
                        // It has read the GOAWAY when it answers the PING.
                        (6, 1) => drop(reads.send(())),
                        // `:status: 200`, whole, which ends the first stream.
                        (1, _) => {
                            socket.write_all(&[0, 0, 1, 1, 5, 0, 0, 0, 1, 0x88]).await.expect("the client reads");
                        }
                        _ => {}
                    }
                }
            });
            let socket = tokio::net::TcpStream::connect(address).await.expect("a server");
            let mut sender = super::two(Box::new(socket)).await.expect("HTTP/2");
            let held = Held { opening: std::cell::Cell::new(Some(opening)), left };
            let body = Outgoing::Stream(held.map_err(|never| match never {}).boxed_unsync());
            let request = hyper::Request::post(format!("http://{address}/")).body(body).expect("a request");
            let super::Half::Two(two) = &mut sender.half else { panic!("not HTTP/2") };
            two.try_send_request(request).await.map(|answer| answer.status())
        });
        assert_eq!(answer.map_err(|failure| failure.into_error()).expect("the answer"), 200);
    }
}
