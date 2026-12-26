//! `merchant serve`: a reverse proxy in front of the merchant's server. A request to a priced
//! route reaches it only after the facilitator has answered `serve` for that very request.
//!
//! The request is read whole and held in one value, which is both digested and forwarded, so the
//! upstream is given what was paid for. The client's framing is read and never passed on.

mod config;
mod deadline;
mod facilitator;
mod page;
mod upstream;

use std::convert::Infallible;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::http::request::Parts;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use merchant_client::api::{self, Challenge, Digest, Nonce, Txid, VerifyAnswer};
use merchant_client::{digest, mac};
use pay_core::{folders, params};
use rustix::process::getrlimit;
use rustix::process::Resource;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use self::config::{Config, Route};
use self::deadline::Deadlined;
use self::facilitator::{Facilitator, Failed};
use self::upstream::{Connection, Upstream};

/// The most of a request's head that is read.
const MAX_HEAD: usize = 16 * 1024;
/// The most of a `PAYMENT-SIGNATURE` value that is decoded.
const MAX_PROOF: usize = 4096;
/// The files the process needs beside its connections: standard streams, the listener, the
/// runtime, the connections kept to the facilitator and name lookups.
const SPARE_FILES: u64 = 32;
/// How long what a client still sends is read, once its connection is closed.
const LINGER: Duration = Duration::from_secs(2);

const PAYMENT_SIGNATURE: &str = "payment-signature";
const PAYMENT_REQUIRED: &str = "payment-required";
const PAYMENT_RESPONSE: &str = "payment-response";

/// Headers of the client that are forwarded on every route.
const FORWARDED: [HeaderName; 5] = [
    header::ACCEPT,
    header::ACCEPT_ENCODING,
    header::ACCEPT_LANGUAGE,
    header::CONTENT_TYPE,
    header::USER_AGENT,
];

/// The headers of the upstream's answer that reach the client: those that describe the answer
/// itself. Every other name is dropped, so that none a cache or a server in front would act on,
/// now or later, gets through.
const PASSED_BACK: [&str; 23] = [
    "accept-ranges",
    "access-control-allow-credentials",
    "access-control-allow-origin",
    "access-control-expose-headers",
    "allow",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-range",
    "content-security-policy",
    "content-type",
    "etag",
    "last-modified",
    "link",
    "location",
    "referrer-policy",
    "retry-after",
    "set-cookie",
    "strict-transport-security",
    "vary",
    "www-authenticate",
    "x-content-type-options",
    "x-frame-options",
];

type Answer = Response<Full<Bytes>>;

struct Proxy {
    config: Config,
    facilitator: Facilitator,
    upstream: Upstream,
    in_flight: Arc<Semaphore>,
    /// The half of `in_flight` that reads may take: they need no key and no payment.
    reading: Semaphore,
    /// One permit for each byte of body held, from its arrival until its request is done with.
    body_bytes: Arc<Semaphore>,
    /// As `body_bytes`, for the bodies of the pay page, so that those of the routes leave them room.
    page_bytes: Arc<Semaphore>,
    invoices: PerSecond,
    verifies: PerSecond,
    reads: PerSecond,
}

/// At most `most` of something in each second.
struct PerSecond {
    most: u32,
    /// The start of the current second and what was counted in it.
    window: Mutex<(Instant, u32)>,
}

impl PerSecond {
    fn new(most: u32) -> Self {
        let window = Mutex::new((Instant::now(), 0));
        Self { most, window }
    }

    /// Whether one more may happen now.
    fn take(&self) -> bool {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if window.0.elapsed() >= Duration::from_secs(1) {
            *window = (Instant::now(), 0);
        }
        let may = window.1 < self.most;
        window.1 = window.1.saturating_add(1);
        may
    }
}

/// Why the proxy gave up on a request, for the log: a fixed text, with nothing a peer sent.
#[derive(Clone, Copy)]
enum Why {
    Call(Failed),
    UnknownAnswer,
    /// Its amount or network is not the route's.
    WrongPrice,
    /// The time to pay it is over.
    ClosedInvoice,
    UpstreamUnreachable,
    /// The task that checks and forwards ended without an answer.
    PaidTaskFailed,
    /// The setting, or the budget, that is used up.
    Cap(&'static str),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call(failed) => write!(f, "facilitator={failed}"),
            Self::UnknownAnswer => f.write_str("facilitator=unknown-answer"),
            Self::WrongPrice => f.write_str("facilitator=wrong-price"),
            Self::ClosedInvoice => f.write_str("facilitator=closed-invoice"),
            Self::UpstreamUnreachable => f.write_str("upstream=unreachable"),
            Self::PaidTaskFailed => f.write_str("paid-task=failed"),
            Self::Cap(cap) => write!(f, "cap={cap}"),
        }
    }
}

/// An answer, and why it is not the one the facilitator was asked for.
type Outcome = (Answer, Option<Why>);

/// A request as it arrived. It has no `Debug`: it holds what was bought.
struct Received {
    method: Method,
    /// In the one spelling `digest::host` gives.
    host: String,
    /// The path and the query, as sent.
    target: String,
    headers: HeaderMap,
    body: Bytes,
    /// The share of `Proxy::body_bytes` the body holds, given back with it.
    _held: OwnedSemaphorePermit,
}

/// Why a body was not taken: the status and the text of the answer, and what the log says.
type Refused = (StatusCode, &'static str, Option<Why>);

/// Serves until the process is stopped.
pub fn run(config: &Path) -> Result<()> {
    let mut config = config::load(config)?;
    let limit = getrlimit(Resource::Nofile).current;
    let cap = connections(config.max_connections, config.max_in_flight, limit).context(
        "the limit of open files is too low for max_in_flight: raise it (ulimit -n) or lower \
         max_in_flight",
    )?;
    if cap < config.max_connections {
        let _ = writeln!(
            std::io::stderr(),
            "connections capped at {cap} by the limit of open files"
        );
        config.max_connections = cap;
    }
    // The text of the file is cleared as soon as it is decoded.
    let key = {
        // As the configuration: no one else may put another file in its place.
        let path = folders::followed(&config.key_file).context("the API key file")?;
        let secret = pay_core::secrets::load(&path).context("the API key file")?;
        mac::Key::from_hex(secret.expose()).context("the API key file")?
    };
    let facilitator = Facilitator::new(
        &config.facilitator,
        config.key_id.clone(),
        key,
        config.facilitator_timeout,
    )?;
    let upstream = Upstream::new(&config.upstream, config.upstream_timeout)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("the runtime")?;
    // As many bytes as the requests in flight could hold if each took the largest body.
    let largest = config.routes.iter().map(|r| r.max_body_bytes).max();
    let budget = largest.unwrap_or(0).saturating_mul(config.max_in_flight);
    let proxy = Arc::new(Proxy {
        body_bytes: Arc::new(Semaphore::new(budget.min(Semaphore::MAX_PERMITS))),
        // Room for one from each client.
        page_bytes: Arc::new(Semaphore::new(page::MAX_BODY * config.max_connections)),
        in_flight: Arc::new(Semaphore::new(config.max_in_flight)),
        reading: Semaphore::new((config.max_in_flight / 2).max(1)),
        invoices: PerSecond::new(config.max_invoices_per_second),
        verifies: PerSecond::new(config.max_verifies_per_second),
        reads: PerSecond::new(config.max_reads_per_second),
        config,
        facilitator,
        upstream,
    });
    runtime.block_on(accept(proxy))
}

async fn accept(proxy: Arc<Proxy>) -> Result<()> {
    let listener = TcpListener::bind(proxy.config.listen)
        .await
        .context("cannot listen")?;
    let address = listener.local_addr().context("cannot listen")?;
    writeln!(std::io::stdout(), "listening on {address}").context("cannot write")?;
    let slots = Arc::new(Semaphore::new(proxy.config.max_connections));
    loop {
        // Taken before a connection is: over the cap, clients wait to be accepted.
        let slot = slots.clone().acquire_owned().await.context("connections")?;
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file handles, or a connection that ended while it waited.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let mut stream = Deadlined::new(stream, proxy.config.write_timeout);
            let header_timeout = proxy.config.header_timeout;
            let life = proxy.config.connection_timeout;
            let service = service_fn(move |request| {
                let proxy = proxy.clone();
                async move { Ok::<_, Infallible>(proxy.handle(request).await) }
            });
            {
                let connection = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(header_timeout)
                    .max_buf_size(MAX_HEAD)
                    // A client may close its write side and still wait for what it paid for.
                    .half_close(true)
                    // Lent, so that it is still open when the connection is done with.
                    .serve_connection(TokioIo::new(&mut stream), service);
                let mut connection = std::pin::pin!(connection);
                // What goes wrong on a client's connection is the client's to see.
                if tokio::time::timeout(life, connection.as_mut())
                    .await
                    .is_err()
                {
                    // The request in progress is answered, and no other is read.
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                }
            }
            close(stream).await;
        });
    }
}

/// Closes a connection in two steps, so that the answer sent on it arrives whole: the client is
/// told that it is over, and what it still sends is read before the socket is let go.
async fn close<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) {
    let rest = async {
        // Done already, as a rule, by the server of the connection.
        let _ = stream.shutdown().await;
        let mut unread = [0; 1024];
        while stream.read(&mut unread).await.is_ok_and(|n| n > 0) {}
    };
    let _ = tokio::time::timeout(LINGER, rest).await;
}

/// How many clients to hold at once: what is configured, or as many as the limit of open files
/// leaves beside two more for each request in flight. `None` when it leaves none.
fn connections(configured: usize, in_flight: usize, limit: Option<u64>) -> Option<usize> {
    let Some(limit) = limit else {
        return Some(configured);
    };
    let used = SPARE_FILES + 2 * u64::try_from(in_flight).ok()?;
    let left = usize::try_from(limit.saturating_sub(used)).unwrap_or(usize::MAX);
    Some(configured.min(left)).filter(|cap| *cap > 0)
}

/// What a log line says of a request: the route as configured, never what a client sent.
#[derive(Clone, Copy)]
struct Line {
    route: Option<usize>,
    started: Instant,
    why: Option<Why>,
}

/// The answer of the task that checks and forwards, which has logged it. A task that ended without
/// one is answered here, through `finish`, which logs it.
async fn ended(
    paid: JoinHandle<Answer>,
    line: Line,
    finish: impl FnOnce(Line, Answer) -> Answer,
) -> Answer {
    paid.await.unwrap_or_else(|_| {
        let why = Some(Why::PaidTaskFailed);
        finish(Line { why, ..line }, unchecked())
    })
}

impl Proxy {
    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Answer {
        let mut line = Line {
            route: None,
            started: Instant::now(),
            why: None,
        };
        let (head, body) = request.into_parts();
        let (host, target) = match self.front(&head) {
            Ok(front) => front,
            Err(status) => return self.finish(line, text(status, "the request is refused\n")),
        };
        if let (Some(origin), page::TARGET) = (&self.config.pay_page_origin, target.as_str()) {
            let (answer, why) = self.page(origin, &head.method, &head.headers, body).await;
            return self.finish(Line { why, ..line }, answer);
        }
        let path = head.uri.path();
        let Some(index) = route(&self.config.routes, head.method.as_str(), path) else {
            return self.finish(line, text(StatusCode::NOT_FOUND, "no such route\n"));
        };
        line.route = Some(index);
        let route = &self.config.routes[index];
        let (body, held) = match self
            .read(body, route.max_body_bytes, &self.body_bytes)
            .await
        {
            Ok(read) => read,
            Err((status, said, why)) => {
                return self.finish(Line { why, ..line }, text(status, said))
            }
        };
        let received = Received {
            method: head.method,
            host,
            target,
            headers: head.headers,
            body,
            _held: held,
        };
        let Ok(request_digest) = digest(&received, route.body_in_digest) else {
            return self.finish(
                line,
                text(StatusCode::BAD_REQUEST, "the request is refused\n"),
            );
        };
        // Taken once the request is here whole, so a slow client holds none, and held until the
        // answer is made, by the forward too when the client has left.
        let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
            let why = Some(Why::Cap("max_in_flight"));
            return self.finish(
                Line { why, ..line },
                text(StatusCode::SERVICE_UNAVAILABLE, "too many requests\n"),
            );
        };
        if !received.headers.contains_key(PAYMENT_SIGNATURE) {
            let (answer, why) = self.invoice(route, request_digest).await;
            return self.finish(Line { why, ..line }, answer);
        }
        let Some((nonce, txid)) = proof(&received.headers) else {
            return self.finish(line, refusal("invalid-payload"));
        };
        let verify = api::VerifyRequest {
            nonce,
            txid,
            request_digest,
        };
        // A task of its own: once the facilitator says `serve`, the payment is spent, and a
        // client that leaves must not stop the forward.
        let proxy = self.clone();
        let paid = tokio::spawn(async move {
            let _permit = permit;
            let route = &proxy.config.routes[index];
            let (answer, why) = proxy.paid(route, received, &verify).await;
            proxy.finish(Line { why, ..line }, answer)
        });
        ended(paid, line, |line, answer| self.finish(line, answer)).await
    }

    /// Marks an answer of the proxy's own or of the upstream, and logs it.
    fn finish(&self, line: Line, mut answer: Answer) -> Answer {
        let no_store = HeaderValue::from_static("no-store");
        answer.headers_mut().insert(header::CACHE_CONTROL, no_store);
        let route = line.route.map(|i| &self.config.routes[i]);
        let method = route.map_or("-", |r| r.method.as_str());
        let number = line.route.map_or("-".to_owned(), |i| (i + 1).to_string());
        let status = answer.status().as_u16();
        let millis = line.started.elapsed().as_millis();
        let why = line.why.map(|why| format!(" {why}"));
        let why = why.unwrap_or_default();
        // A log that cannot be written stops no request.
        let _ = writeln!(
            std::io::stderr(),
            "{method} route={number} status={status} {millis}ms{why}"
        );
        answer
    }

    /// The host and the target of a request whose form is one the proxy takes. Nothing of the
    /// body has been read.
    fn front(&self, head: &Parts) -> Result<(String, String), StatusCode> {
        let bad = StatusCode::BAD_REQUEST;
        if head.version != Version::HTTP_11 || head.headers.contains_key(header::UPGRADE) {
            return Err(bad);
        }
        // A path and a query alone: an absolute target names a host beside `Host`.
        if head.uri.scheme().is_some() || head.uri.authority().is_some() {
            return Err(bad);
        }
        let target = head.uri.path_and_query().ok_or(bad)?.as_str();
        let mut hosts = head.headers.get_all(header::HOST).iter();
        let (Some(host), None) = (hosts.next(), hosts.next()) else {
            return Err(bad);
        };
        let host = digest::host(host.to_str().map_err(|_| bad)?).map_err(|_| bad)?;
        if !self.config.allowed_hosts.contains(&host) {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        let request = digest::Request {
            method: head.method.as_str(),
            host: &host,
            target: target.as_bytes(),
            body: digest::Body::NotPart,
        };
        if !target.starts_with('/') || digest::of(&request).is_err() {
            return Err(bad);
        }
        if !plain_path(head.uri.path()) {
            return Err(bad);
        }
        Ok((host, target.to_owned()))
    }

    /// The whole body, up to `limit`, and its share of the bytes that `budget` lets be held at once.
    async fn read(
        &self,
        body: Incoming,
        limit: usize,
        budget: &Arc<Semaphore>,
    ) -> Result<(Bytes, OwnedSemaphorePermit), Refused> {
        let refused = |status| (status, "the body is refused\n", None);
        let full = (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many requests\n",
            Some(Why::Cap("body-bytes")),
        );
        let read = async {
            let mut body = Limited::new(body, limit);
            let share = |bytes| budget.clone().try_acquire_many_owned(bytes).ok();
            let mut held = share(0).ok_or(full)?;
            let mut all = Vec::new();
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| {
                    refused(match e.is::<LengthLimitError>() {
                        // A route that takes no body: the request is not one of its kind.
                        true if limit == 0 => StatusCode::BAD_REQUEST,
                        true => StatusCode::PAYLOAD_TOO_LARGE,
                        false => StatusCode::BAD_REQUEST,
                    })
                })?;
                // Trailers are not passed on.
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                // Taken as the bytes arrive, so a length that is only announced holds none.
                let bytes = u32::try_from(data.len()).ok();
                held.merge(bytes.and_then(share).ok_or(full)?);
                all.extend_from_slice(&data);
            }
            Ok((Bytes::from(all), held))
        };
        let in_time = tokio::time::timeout(self.config.body_timeout, read).await;
        in_time.unwrap_or_else(|_| Err(refused(StatusCode::REQUEST_TIMEOUT)))
    }

    async fn invoice(&self, route: &Route, request_digest: Digest) -> Outcome {
        let none = || {
            text(
                StatusCode::SERVICE_UNAVAILABLE,
                "no invoice could be made\n",
            )
        };
        if !self.invoices.take() {
            return (none(), Some(Why::Cap("max_invoices_per_second")));
        }
        // Never 0: the configuration refuses it.
        let Ok(amount) = api::Amount::try_from(route.amount_zat) else {
            return (none(), Some(Why::WrongPrice));
        };
        let request = api::InvoiceRequest {
            request_digest,
            amount,
        };
        let call = self.facilitator.call(api::INVOICES, &request);
        match call.await {
            Ok(api::InvoiceAnswer {
                challenge,
                closes_at_ms,
                server_time_ms,
            }) => match offer(route, challenge, closes_at_ms, server_time_ms) {
                Ok(answer) => (answer, None),
                Err(why) => (none(), Some(why)),
            },
            Err(failed) => (none(), Some(Why::Call(failed))),
        }
    }

    /// Asks whether the payment serves this request, and forwards it only on `serve`.
    async fn paid(
        &self,
        route: &Route,
        received: Received,
        verify: &api::VerifyRequest,
    ) -> Outcome {
        if !self.verifies.take() {
            return (unchecked(), Some(Why::Cap("max_verifies_per_second")));
        }
        // Before the call: once it says `serve`, the payment is spent.
        let Some(open) = self.upstream.connect().await else {
            let said = "the shop cannot be reached\n";
            let why = Some(Why::UpstreamUnreachable);
            return (text(StatusCode::SERVICE_UNAVAILABLE, said), why);
        };
        let answer = match self.facilitator.call(api::VERIFY, verify).await {
            Ok(VerifyAnswer::Serve { txid, network }) => {
                let mut answer = forward(&self.upstream, open, route, received).await;
                let paid = Settlement {
                    success: true,
                    txid: txid.as_str(),
                    network: &network,
                };
                if let Some(value) = encoded(&paid) {
                    answer.headers_mut().insert(PAYMENT_RESPONSE, value);
                }
                answer
            }
            Ok(VerifyAnswer::NotYet {
                challenge,
                closes_at_ms,
                server_time_ms,
            }) => match offer(route, challenge, closes_at_ms, server_time_ms) {
                Ok(answer) => answer,
                Err(why) => return (unchecked(), Some(why)),
            },
            Ok(VerifyAnswer::AlreadyServed) => refusal("payment-replayed"),
            Ok(VerifyAnswer::Refused { .. }) => refusal("invalid-payload"),
            Ok(VerifyAnswer::Unknown) => return (unchecked(), Some(Why::UnknownAnswer)),
            Err(failed) => return (unchecked(), Some(Why::Call(failed))),
        };
        (answer, None)
    }
}

/// The 402 that offers the option the facilitator gave, or why it is not one to offer: it must ask
/// what the route costs, on the network of this service, and its time to pay must not be over. Both
/// times are the facilitator's: this machine's clock may be wrong and decides nothing.
fn offer(
    route: &Route,
    option: Challenge,
    closes_at_ms: u64,
    server_time_ms: u64,
) -> Result<Answer, Why> {
    let priced = option.amount.zatoshis() == route.amount_zat
        && option.network == params::TESTNET.zcash.caip2;
    if !priced {
        return Err(Why::WrongPrice);
    }
    // From that time on the option only names the invoice (`spec/v1.md` section 4): a payer that
    // was shown it could pay too late.
    if server_time_ms >= closes_at_ms {
        return Err(Why::ClosedInvoice);
    }
    Ok(challenge(None, Some(option)))
}

/// The route of exactly this method and path.
fn route(routes: &[Route], method: &str, path: &str) -> Option<usize> {
    routes
        .iter()
        .position(|r| r.method == method && r.path == path)
}

/// Whether a path reads one way only. A server that resolves `..`, merges `//`, drops a last `/`,
/// reads `\` as `/` or decodes `%2F` would take another path for another route.
fn plain_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let coded = ["%2e", "%2f", "%5c"].iter().any(|c| lower.contains(c));
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let segment = |s: &str| !s.is_empty() && s != "." && s != "..";
    !coded && !path.contains('\\') && (rest.is_empty() || rest.split('/').all(segment))
}

/// The request digest of what arrived.
fn digest(received: &Received, body_in_digest: bool) -> Result<Digest, merchant_client::Error> {
    let body = if body_in_digest {
        digest::Body::Bytes(&received.body)
    } else {
        digest::Body::NotPart
    };
    let request = digest::Request {
        method: received.method.as_str(),
        host: &received.host,
        target: received.target.as_bytes(),
        body,
    };
    Ok(Digest::from(digest::of(&request)?))
}

/// The nonce and the transaction id of the one proof a request carries.
fn proof(headers: &HeaderMap) -> Option<(Nonce, Option<Txid>)> {
    #[derive(Deserialize)]
    struct Proof {
        accepted: Accepted,
        #[serde(default)]
        payload: Payload,
    }
    #[derive(Deserialize)]
    struct Accepted {
        extra: Extra,
    }
    #[derive(Deserialize)]
    struct Extra {
        #[serde(rename = "memoBinding")]
        memo_binding: Binding,
    }
    #[derive(Deserialize)]
    struct Binding {
        nonce: Nonce,
    }
    #[derive(Deserialize, Default)]
    struct Payload {
        #[serde(default)]
        txid: Option<Txid>,
    }

    let mut values = headers.get_all(PAYMENT_SIGNATURE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    if value.len() > MAX_PROOF {
        return None;
    }
    let json = STANDARD.decode(value.as_bytes()).ok()?;
    let proof: Proof = serde_json::from_slice(&json).ok()?;
    Some((proof.accepted.extra.memo_binding.nonce, proof.payload.txid))
}

/// A 402: the x402 envelope in `PAYMENT-REQUIRED`, with the facilitator's option as it gave it.
fn challenge(error: Option<&str>, option: Option<Challenge>) -> Answer {
    #[derive(Serialize)]
    struct Envelope<'a> {
        #[serde(rename = "x402Version")]
        version: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
        accepts: Vec<Challenge>,
    }
    let envelope = Envelope {
        version: 2,
        error,
        accepts: option.into_iter().collect(),
    };
    let Some(value) = encoded(&envelope) else {
        return unchecked();
    };
    let mut answer = Response::new(Full::default());
    *answer.status_mut() = StatusCode::PAYMENT_REQUIRED;
    answer.headers_mut().insert(PAYMENT_REQUIRED, value);
    answer
}

/// A 402 that offers nothing to pay.
fn refusal(error: &str) -> Answer {
    challenge(Some(error), None)
}

/// The answer when a payment could not be checked: nothing is known of it, and nothing is served.
fn unchecked() -> Answer {
    let why = "the payment could not be checked\n";
    text(StatusCode::SERVICE_UNAVAILABLE, why)
}

/// What `PAYMENT-RESPONSE` holds.
#[derive(Serialize)]
struct Settlement<'a> {
    success: bool,
    txid: &'a str,
    network: &'a str,
}

/// A header value holding JSON in base64.
fn encoded(value: &impl Serialize) -> Option<HeaderValue> {
    let json = serde_json::to_vec(value).ok()?;
    HeaderValue::from_str(&STANDARD.encode(json)).ok()
}

fn text(status: StatusCode, body: &'static str) -> Answer {
    let mut answer = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *answer.status_mut() = status;
    answer
}

/// The names a message's `Connection` header lists: they are for that connection alone.
fn listed(headers: &HeaderMap) -> Vec<String> {
    let values = headers.get_all(header::CONNECTION).iter();
    let names = values.filter_map(|v| v.to_str().ok());
    names
        .flat_map(|v| v.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect()
}

/// Sends the request that was digested to the upstream and gives its answer.
async fn forward(
    upstream: &Upstream,
    open: Connection,
    route: &Route,
    received: Received,
) -> Answer {
    let failed = || text(StatusCode::BAD_GATEWAY, "the shop did not answer\n");
    let dropped = listed(&received.headers);
    let head = received.method == Method::HEAD;
    let length = received.body.len();
    let mut request = Request::new(Full::new(received.body));
    *request.method_mut() = received.method;
    let (Ok(target), Ok(host)) = (received.target.parse(), received.host.parse()) else {
        return failed();
    };
    *request.uri_mut() = target;
    let headers = request.headers_mut();
    headers.insert(header::HOST, host);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    // One request for each connection.
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    for name in FORWARDED.iter().chain(&route.forward_headers) {
        if dropped.iter().any(|d| d == name.as_str()) {
            continue;
        }
        // A name listed twice is forwarded once.
        if headers.contains_key(name) {
            continue;
        }
        for value in received.headers.get_all(name) {
            headers.append(name, value.clone());
        }
    }

    let Some(response) = upstream.send(open, request).await else {
        return failed();
    };
    let (mut parts, body) = response.into_parts();
    if parts.status == StatusCode::SWITCHING_PROTOCOLS {
        return failed();
    }
    let dropped = listed(&parts.headers);
    let gone: Vec<HeaderName> = parts
        .headers
        .keys()
        .filter(|name| {
            let name = name.as_str();
            // A HEAD answer has no body to count: its length is the upstream's to say.
            let passed = PASSED_BACK.contains(&name) || (head && name == "content-length");
            !passed || dropped.iter().any(|d| d == name)
        })
        .cloned()
        .collect();
    for name in gone {
        parts.headers.remove(name);
    }
    let mut answer = Response::new(Full::new(body));
    *answer.status_mut() = parts.status;
    *answer.headers_mut() = parts.headers;
    answer
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use hyper::StatusCode;

    use super::{connections, ended, Line};

    #[test]
    fn a_paid_task_that_ends_without_an_answer_is_a_503_that_says_so() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let line = Line {
            route: Some(0),
            started: Instant::now(),
            why: None,
        };
        let mut logged = None;
        let answer = runtime.block_on(async {
            // Aborted before it runs: it ends, as one that failed does, with nothing to give.
            let paid = tokio::spawn(std::future::pending());
            paid.abort();
            let finish = |line, answer| {
                logged = Some(line);
                answer
            };
            ended(paid, line, finish).await
        });
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        let line = logged.unwrap();
        assert_eq!(line.route, Some(0));
        assert_eq!(line.why.unwrap().to_string(), "paid-task=failed");
    }

    #[test]
    fn connections_leave_the_files_a_paid_request_needs() {
        assert_eq!(connections(512, 64, Some(1024)), Some(512));
        assert_eq!(connections(512, 4, Some(64)), Some(24));
        assert_eq!(connections(512, 64, Some(160)), None);
        assert_eq!(connections(512, 64, Some(161)), Some(1));
        assert_eq!(connections(512, 64, None), Some(512));
    }
}
