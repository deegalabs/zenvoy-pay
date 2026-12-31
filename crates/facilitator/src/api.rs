//! The API for the proxies of merchants (`spec/v1.md` section 4).
//!
//! Every call goes through `front`, whatever its method and path: who asks is known before
//! anything else is, and a path that exists is told from one that does not only to a merchant. What
//! a call does, and that it was made, are written in one transaction, and a call that is refused in it
//! leaves no row. A verify writes what it read from the chain in one more, after it was accepted.
//!
//! An answer to a refused call is one fixed text for each kind. Neither an answer nor a log line
//! holds a key, a MAC, a nonce or what a decoder said about a body.

use std::future::{poll_fn, Future};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::pin;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, FailedToBufferBody};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State};
use axum::http::header::{HeaderMap, HeaderValue, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::Response;
use axum::serve::Listener;
use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use merchant_client::api::{
    self, Challenge, Extra, InvoiceAnswer, InvoiceRequest, MemoBinding, ReadAnswer, ReadInvoice,
    ReadRequest,
};
use merchant_client::mac::{self, Call, Fingerprint};
use pay_core::params::ChainParams;
use pay_core::settlement::Settlement;
use rand::rngs::SysRng;
use rusqlite::{params, ErrorCode, Transaction};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{timeout_at, Instant};
use zcash_watch::{AccountKeys, ChainSource};

use crate::accepted;
use crate::db::{Db, DbError};
use crate::invoice::{self, Invoice, InvoiceError, IssuedAt, NewInvoice, Unread};
use crate::merchant::MerchantId;
use crate::watch::Birthdays;

mod keys;
mod limits;
mod txid;
mod verify;

pub use crate::accepted::Unusable;
pub use keys::{Keys, KeysError};
pub use limits::Limit;
use limits::{Buckets, Questions};

/// The largest body that is read, for any call.
const MAX_BODY: usize = 16 * 1024;

/// How far the time of a call may be from the server's clock, before it or after it. For as long the
/// id of an accepted call is remembered after its time.
const WINDOW_MS: u64 = 60_000;

/// The backlog requested from the system.
const MOST_QUEUED: u32 = 128;

/// How often one line of the log may come back while its reason stays.
const ONCE_A_MINUTE: Limit = Limit {
    burst: 1,
    every_ms: 60_000,
};

/// The payment option of every invoice: an exact amount, in the coin of the network, tied to the
/// invoice by the memo of `pay_core::memo`, which is version 1.
const SCHEME: &str = "exact";
const ASSET: &str = "ZEC";
const MEMO_VERSION: u8 = 1;

/// What a server is started with.
pub struct Config<S, C, W> {
    pub params: ChainParams,
    pub settlement: S,
    /// Where the transactions of payments are read.
    pub chain: C,
    /// The viewing keys, and the height from which the wallet scans each account.
    pub wallet: W,
    pub keys: Keys,
    /// The server's clock, in milliseconds since the Unix epoch.
    pub clock: Box<dyn Fn() -> u64 + Send + Sync>,
    pub timing: Timing,
}

/// How long a call may take and how many are taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// For the whole call up to the moment it holds the database. What it writes then is never cut.
    pub deadline: Duration,
    /// For the head of a request, from the moment the server waits for it. A connection that has not
    /// sent it by then is closed, so one that says nothing keeps no place.
    pub head: Duration,
    /// How many connections are open at once. One more waits for a place.
    pub connections: usize,
    /// For each merchant, all its calls but those that read an invoice.
    pub per_merchant: Limit,
    /// For each merchant, its calls that read an invoice, apart from the others: how often payers look
    /// at their invoices takes nothing from the calls that issue and verify.
    pub reads_per_merchant: Limit,
    /// For each address a connection comes from, and only for the calls from there that no key of a
    /// merchant signed. A header that names another address changes nothing.
    pub per_peer: Limit,
    /// The transactions that this program may ask its chain source for. Calls have a half. The other
    /// half is meant for the watcher, whose questions nothing counts or limits. One merchant has at
    /// most half of what calls have, and the server does not start when that is not more than the
    /// payments one invoice may hold ([`MOST_TRANSACTIONS`](crate::verify::MOST_TRANSACTIONS)).
    pub questions: Limit,
    /// Transactions that are read because a proof names them. Over one of these two limits a proof is
    /// taken as one that names none: what the wallet finds is read all the same. The last half of a
    /// merchant's is for invoices for which none was read a short while ago.
    pub named_per_merchant: Limit,
    pub named_per_invoice: Limit,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(10),
            head: Duration::from_secs(10),
            connections: 256,
            per_merchant: Limit {
                burst: 30,
                every_ms: 1_000,
            },
            reads_per_merchant: Limit {
                burst: 60,
                every_ms: 100,
            },
            per_peer: Limit {
                burst: 120,
                every_ms: 250,
            },
            questions: Limit {
                burst: 240,
                every_ms: 125,
            },
            named_per_merchant: Limit {
                burst: 30,
                every_ms: 1_000,
            },
            named_per_invoice: Limit {
                burst: 5,
                every_ms: 10_000,
            },
        }
    }
}

macro_rules! refusals {
    ($($(#[$doc:meta])* $variant:ident = $status:ident $code:literal,)+) => {
        /// Why a call is refused.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Refusal {
            $($(#[$doc])* $variant,)+
        }

        impl Refusal {
            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$variant,)+];

            const fn status(self) -> StatusCode {
                match self {
                    $(Self::$variant => StatusCode::$status,)+
                }
            }

            /// The whole body.
            const fn body(self) -> &'static str {
                match self {
                    $(Self::$variant => concat!("{\"error\":\"", $code, "\"}"),)+
                }
            }
        }
    };
}

refusals! {
    BodyTooLarge = PAYLOAD_TOO_LARGE "body-too-large",
    BodyTooSlow = REQUEST_TIMEOUT "body-too-slow",
    /// The one answer for everything that keeps a call from being a registered merchant's.
    NotSigned = UNAUTHORIZED "not-signed",
    Time = UNAUTHORIZED "time",
    Repeated = CONFLICT "repeated",
    TooMany = TOO_MANY_REQUESTS "too-many-calls",
    Busy = SERVICE_UNAVAILABLE "busy",
    NoSuchCall = NOT_FOUND "no-such-call",
    Body = BAD_REQUEST "body",
    Amount = UNPROCESSABLE_ENTITY "amount",
    OpenInvoices = SERVICE_UNAVAILABLE "open-invoices",
    DailyInvoices = SERVICE_UNAVAILABLE "daily-invoices",
    ChainTip = SERVICE_UNAVAILABLE "chain-tip",
    Internal = INTERNAL_SERVER_ERROR "internal",
}

/// Why a call ends without its answer.
#[derive(Debug)]
enum Stop {
    Refused(Refusal),
    /// The service failed. The text is for the log, and is one of this program's own.
    Failed(&'static str),
    /// The same for an invoice that could not be read, with the number of its row.
    FailedFor(&'static str, i64),
}

impl From<Refusal> for Stop {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<DbError> for Stop {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Sqlite(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) =>
            {
                Self::Refused(Refusal::Busy)
            }
            DbError::Corrupt(what) => Self::Failed(what),
            _ => Self::Failed("database"),
        }
    }
}

impl From<Unread> for Stop {
    fn from(unread: Unread) -> Self {
        match (unread.error.into(), unread.row) {
            (Self::Failed(cause), Some(row)) => Self::FailedFor(cause, row),
            (stop, _) => stop,
        }
    }
}

impl From<rusqlite::Error> for Stop {
    fn from(error: rusqlite::Error) -> Self {
        DbError::from(error).into()
    }
}

impl From<InvoiceError> for Stop {
    fn from(error: InvoiceError) -> Self {
        match error {
            InvoiceError::Amount(_)
            | InvoiceError::AboveDailyValueCap
            | InvoiceError::AboveContractDay => Self::Refused(Refusal::Amount),
            InvoiceError::OpenCap => Self::Refused(Refusal::OpenInvoices),
            InvoiceError::DailyCountCap => Self::Refused(Refusal::DailyInvoices),
            InvoiceError::Db(error) => error.into(),
            InvoiceError::NoMerchant => Self::Failed("merchant"),
            InvoiceError::Time => Self::Failed("clock"),
            InvoiceError::Payout(_) => Self::Failed("payout"),
            InvoiceError::Generator | InvoiceError::NonceRepeated => Self::Failed("generator"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0} is not an address of this machine alone")]
    NotLoopback(SocketAddr),
    #[error("cannot listen: {0}")]
    Listen(#[from] io::Error),
    #[error(
        "a merchant may ask the chain for {0} transactions at once, which is not more than the {most} \
        payments one invoice may hold",
        most = crate::verify::MOST_TRANSACTIONS
    )]
    Budget(u32),
    #[error(transparent)]
    Keys(#[from] KeysError),
}

/// The server, with its address and not listening yet.
pub struct Server {
    socket: TcpSocket,
    router: Router,
    head: Duration,
    connections: usize,
}

/// The server, listening.
pub struct Listening {
    listener: TcpListener,
    router: Router,
    head: Duration,
    connections: usize,
}

impl Server {
    /// Takes `address`, which only programs of this machine reach. HTTPS, and everybody else, is the part
    /// of a proxy in front. Nobody can connect before [`Server::listen`].
    pub fn bind<S, C, W>(
        address: SocketAddr,
        db: Db,
        config: Config<S, C, W>,
    ) -> Result<Self, ServerError>
    where
        S: Settlement + Send + Sync + 'static,
        C: ChainSource + Send + Sync + 'static,
        W: AccountKeys + Birthdays + Send + Sync + 'static,
    {
        if !address.ip().is_loopback() {
            return Err(ServerError::NotLoopback(address));
        }
        let Timing {
            head, connections, ..
        } = config.timing;
        let questions = Questions::new(&config.timing).map_err(ServerError::Budget)?;
        // A call may have been accepted since the keys were read. Another server of this process on the
        // same data directory could still accept one before the listener is there: it is to be one server
        // per directory. No other process has the directory, and every call checks its key again.
        config.keys.check(&db)?;
        let held = Held {
            db,
            merchants: Buckets::new(config.timing.per_merchant),
            reads: Buckets::new(config.timing.reads_per_merchant),
            behind: Buckets::new(ONCE_A_MINUTE),
        };
        let socket = match address {
            SocketAddr::V4(_) => TcpSocket::new_v4()?,
            SocketAddr::V6(_) => TcpSocket::new_v6()?,
        };
        // A new start does not have to wait for what the last one left at the address.
        socket.set_reuseaddr(true)?;
        socket.bind(address)?;
        // Without this another program could listen here until this one does.
        socket.set_reuseaddr(false)?;
        let service = Arc::new(Service {
            held: Arc::new(Mutex::new(held)),
            peers: std::sync::Mutex::new(Buckets::new(config.timing.per_peer)),
            questions: std::sync::Mutex::new(questions),
            config,
        });
        Ok(Self {
            socket,
            router: Router::new().fallback(front::<S, C, W>).with_state(service),
            head,
            connections,
        })
    }

    pub fn address(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// From here on the system takes connections, and they wait for [`Listening::run`]. Before this it
    /// refuses them, so no call waits that would be carried out after its client gave up.
    pub fn listen(self) -> io::Result<Listening> {
        // As at the bind: closed connections of the last start may still be at the address.
        self.socket.set_reuseaddr(true)?;
        Ok(Listening {
            listener: self.socket.listen(MOST_QUEUED)?,
            router: self.router,
            head: self.head,
            connections: self.connections,
        })
    }
}

impl Listening {
    /// Answers calls until `stop` ends, and then those that are under way.
    ///
    /// A connection carries one call, and only two times are limited: the one until its head is there,
    /// and the one until its call holds the database. What is written then and the sending of the
    /// answer have no limit of their own.
    pub async fn run(mut self, stop: impl Future<Output = ()>) {
        let mut http = http1::Builder::new();
        http.timer(TokioTimer::new())
            .header_read_timeout(self.head)
            .keep_alive(false);
        let places = Arc::new(Semaphore::new(self.connections));
        let open = GracefulShutdown::new();
        let mut stop = pin!(stop);
        let mut full = Buckets::new(ONCE_A_MINUTE);
        let begin = Instant::now();
        loop {
            let mut next = pin!(async {
                if places.available_permits() == 0 {
                    let now_ms = begin.elapsed().as_millis();
                    if full.take((), u64::try_from(now_ms).unwrap_or(u64::MAX)) {
                        let places = self.connections;
                        tracing::warn!(places, "every place for a connection is taken");
                    }
                }
                let place = Arc::clone(&places).acquire_owned().await;
                (place, Listener::accept(&mut self.listener).await)
            });
            let next = poll_fn(|cx| match stop.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(None),
                Poll::Pending => next.as_mut().poll(cx).map(Some),
            });
            let Some((place, (stream, peer))) = next.await else {
                break;
            };
            let router = self.router.clone().layer(Extension(ConnectInfo(peer)));
            let service = TowerToHyperService::new(router);
            let connection = open.watch(http.serve_connection(TokioIo::new(stream), service));
            tokio::spawn(async move {
                // An error is the client's: it left, or sent no request in time.
                let _ = connection.await;
                drop(place);
            });
        }
        drop(self.listener);
        open.shutdown().await;
    }
}

struct Service<S, C, W> {
    config: Config<S, C, W>,
    held: Arc<Mutex<Held>>,
    /// Apart from `held`, for which a call waits.
    peers: std::sync::Mutex<Buckets<IpAddr>>,
    questions: std::sync::Mutex<Questions>,
}

impl<S, C, W> Service<S, C, W> {
    fn peers(&self) -> MutexGuard<'_, Buckets<IpAddr>> {
        // A call that panicked while it had this changed at most one bucket.
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn questions(&self) -> MutexGuard<'_, Questions> {
        self.questions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one call at a time has.
struct Held {
    db: Db,
    merchants: Buckets<MerchantId>,
    /// The same for the calls that read an invoice, which take nothing from `merchants`.
    reads: Buckets<MerchantId>,
    /// When it was last told that the clock is behind an accepted call.
    behind: Buckets<()>,
}

/// A call whose MAC was checked, with the merchant its key belongs to.
struct Signed {
    merchant: MerchantId,
    stamp_ms: u64,
    request_id: String,
    /// That of the key.
    fingerprint: Fingerprint,
}

/// The one way in, for every method and path.
async fn front<S, C, W>(
    State(service): State<Arc<Service<S, C, W>>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response
where
    S: Settlement + Send + Sync + 'static,
    C: ChainSource + Send + Sync + 'static,
    W: AccountKeys + Birthdays + Send + Sync + 'static,
{
    match call(service, peer, request).await {
        Ok(body) => respond(StatusCode::OK, Body::from(body)),
        Err(stop) => {
            let refusal = match stop {
                Stop::Refused(refusal) => refusal,
                Stop::Failed(cause) => {
                    tracing::error!(cause, "a call of a merchant failed");
                    Refusal::Internal
                }
                Stop::FailedFor(cause, invoice) => {
                    tracing::error!(cause, invoice, "an invoice of a merchant cannot be read");
                    Refusal::Internal
                }
            };
            respond(refusal.status(), Body::from(refusal.body()))
        }
    }
}

fn respond(status: StatusCode, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

async fn call<S, C, W>(
    service: Arc<Service<S, C, W>>,
    peer: SocketAddr,
    request: Request,
) -> Result<Vec<u8>, Stop>
where
    S: Settlement + Send + Sync + 'static,
    C: ChainSource + Send + Sync + 'static,
    W: AccountKeys + Birthdays + Send + Sync + 'static,
{
    let deadline = Instant::now() + service.config.timing.deadline;
    let (head, body) = request.into_parts();
    let (body, signed) = match admit(&service.config.keys, &head, body, deadline).await {
        Ok(admitted) => admitted,
        // Counted here and nowhere else, so that a merchant's calls count for that merchant only.
        Err(refusal) => {
            let is_within = service
                .peers()
                .take(address_of(peer.ip()), (service.config.clock)());
            return Err(if is_within { refusal } else { Refusal::TooMany }.into());
        }
    };
    // Asked again once the database is held. Here it keeps an old call from waiting for that.
    if !in_time(signed.stamp_ms, (service.config.clock)()) {
        return Err(Refusal::Time.into());
    }
    let mut held = timeout_at(deadline, Arc::clone(&service.held).lock_owned())
        .await
        .map_err(|_| Refusal::Busy)?;
    // Not under the deadline: what is written is committed or not, and the answer says which.
    let of_call = Arc::clone(&service);
    let written = tokio::task::spawn_blocking(move || {
        let held = &mut *held;
        let asked = Asked::of(&head);
        once(
            &of_call.config,
            held,
            &signed,
            asked,
            deadline,
            |tx, now_ms| handle(&of_call, tx, &signed, now_ms, asked, &body),
        )
    });
    match written.await.map_err(|_| Stop::Failed("task"))?? {
        Next::Answer(body) => Ok(body),
        Next::Look(look) => look.finish(service, deadline).await,
    }
}

/// The body of a call and the merchant that signed it.
async fn admit(
    keys: &Keys,
    head: &Parts,
    body: Body,
    deadline: Instant,
) -> Result<(Bytes, Signed), Refusal> {
    let mut body = Request::new(body);
    DefaultBodyLimit::max(MAX_BODY).apply(&mut body);
    let body = timeout_at(deadline, Bytes::from_request(body, &()))
        .await
        .map_err(|_| Refusal::BodyTooSlow)?
        .map_err(|error| match error {
            BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_)) => {
                Refusal::BodyTooLarge
            }
            // It broke off, or its framing is wrong.
            _ => Refusal::Body,
        })?;
    let signed = signed(keys, head, &body).ok_or(Refusal::NotSigned)?;
    Ok((body, signed))
}

/// The address that the calls of `ip` count for. This machine has many loopback addresses and is one
/// caller.
fn address_of(ip: IpAddr) -> IpAddr {
    let ip = ip.to_canonical();
    if ip.is_loopback() {
        return Ipv4Addr::LOCALHOST.into();
    }
    ip
}

/// What the transaction that accepted a call leaves to do.
enum Next {
    /// Nothing: this is the answer.
    Answer(Vec<u8>),
    /// To ask the chain.
    Look(Box<verify::Look>),
}

/// The merchant whose key signed this call, over these bytes. `None` for every reason there can be
/// not to know one.
fn signed(keys: &Keys, head: &Parts, body: &Bytes) -> Option<Signed> {
    let key_id = only(&head.headers, api::KEY_ID)?;
    let timestamp_ms = mac::timestamp(only(&head.headers, api::TIMESTAMP)?).ok()?;
    let request_id = only(&head.headers, api::REQUEST_ID)?;
    let tag = tag(only(&head.headers, api::MAC)?)?;
    let call = Call {
        method: head.method.as_str(),
        target: head.uri.path_and_query()?.as_str().as_bytes(),
        timestamp_ms,
        request_id,
        body,
    };
    let Some(known) = keys.get(key_id) else {
        // As much work as for a key id that is known, so the time taken does not name them.
        let _ = mac::verify(keys.nobodys(), &call, &tag);
        return None;
    };
    mac::verify(&known.key, &call, &tag).then(|| Signed {
        merchant: known.merchant,
        stamp_ms: timestamp_ms,
        request_id: request_id.to_owned(),
        fingerprint: known.fingerprint,
    })
}

/// The value of a header that is there once.
fn only<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

/// A MAC as the header carries it, in the one spelling it has.
fn tag(text: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(text, &mut bytes).ok()?;
    (hex::encode(bytes) == text).then_some(bytes)
}

fn in_time(stamp_ms: u64, now_ms: u64) -> bool {
    now_ms.abs_diff(stamp_ms) <= WINDOW_MS
}

/// What a call asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Invoice,
    Read,
    Verify,
    /// What no call does.
    Unknown,
}

impl Asked {
    /// By its method and path alone.
    fn of(head: &Parts) -> Self {
        let target = head.uri.path_and_query().map(|target| target.as_str());
        match (&head.method, target) {
            (&Method::POST, Some(api::INVOICES)) => Self::Invoice,
            (&Method::POST, Some(api::READ)) => Self::Read,
            (&Method::POST, Some(api::VERIFY)) => Self::Verify,
            _ => Self::Unknown,
        }
    }
}

/// Runs `work` for a call that was not accepted before, and remembers the call with what `work`
/// wrote.
fn once<S, C, W, T>(
    config: &Config<S, C, W>,
    held: &mut Held,
    signed: &Signed,
    asked: Asked,
    deadline: Instant,
    work: impl FnOnce(&Transaction<'_>, u64) -> Result<T, Stop>,
) -> Result<T, Stop> {
    let Held {
        db,
        merchants,
        reads,
        behind,
    } = held;
    db.write(|tx| {
        // The wait for another writer of the database is over here.
        if Instant::now() >= deadline {
            return Err(Refusal::Busy.into());
        }
        // Read under the lock: while this call waited, a later one may have forgotten its id.
        let now_ms = (config.clock)();
        if !in_time(signed.stamp_ms, now_ms) {
            return Err(Refusal::Time.into());
        }
        let latest_ms = accepted::latest(tx)?.max(now_ms);
        if signed.stamp_ms < oldest_kept(latest_ms) {
            if behind.take((), now_ms) {
                tracing::error!(
                    accepted_ms = latest_ms,
                    clock_ms = now_ms,
                    "the clock is behind the latest time at which a call was accepted"
                );
            }
            return Err(Refusal::Time.into());
        }
        if is_remembered(tx, signed)? {
            return Err(Refusal::Repeated.into());
        }
        let calls = match asked {
            Asked::Read => reads,
            Asked::Invoice | Asked::Verify | Asked::Unknown => merchants,
        };
        if !calls.take(signed.merchant, now_ms) {
            return Err(Refusal::TooMany.into());
        }
        // Before the work, which takes from the questions of all merchants, and those are not given back.
        // After the limit of the merchant's own calls, which holds for the calls refused here too.
        accepted::may_use(tx, signed.merchant, &signed.fingerprint)?;
        let done = work(tx, now_ms)?;
        remember(tx, signed, latest_ms)?;
        Ok(done)
    })
}

/// The id of a call that is signed for an earlier time than this may have been let go, so the call is
/// not accepted, whatever the clock says now.
fn oldest_kept(latest_ms: u64) -> u64 {
    latest_ms.saturating_sub(WINDOW_MS)
}

fn is_remembered(tx: &Transaction<'_>, signed: &Signed) -> Result<bool, DbError> {
    let sql =
        "SELECT EXISTS (SELECT 1 FROM seen_request WHERE merchant_id = ?1 AND request_id = ?2)";
    let of_call = params![signed.merchant.row_id(), signed.request_id];
    Ok(tx.query_row(sql, of_call, |row| row.get(0))?)
}

/// Keeps the id and the key of this call, and lets go of those whose time is no longer accepted. `latest_ms` is
/// the latest time at which a call was accepted, this one included.
fn remember(tx: &Transaction<'_>, signed: &Signed, latest_ms: u64) -> Result<(), Stop> {
    let ms = |time: u64| i64::try_from(time).map_err(|_| Stop::Failed("clock"));
    let oldest = ms(oldest_kept(latest_ms))?;
    accepted::note(tx, ms(latest_ms)?, signed.merchant, &signed.fingerprint)?;
    tx.execute("DELETE FROM seen_request WHERE stamp_ms < ?1", [oldest])?;
    tx.execute(
        "INSERT INTO seen_request (merchant_id, request_id, stamp_ms) VALUES (?1, ?2, ?3)",
        params![
            signed.merchant.row_id(),
            signed.request_id,
            ms(signed.stamp_ms)?
        ],
    )?;
    Ok(())
}

/// What a call of a merchant does.
fn handle<S: Settlement, C, W>(
    service: &Service<S, C, W>,
    tx: &Transaction<'_>,
    signed: &Signed,
    now_ms: u64,
    asked: Asked,
    body: &Bytes,
) -> Result<Next, Stop> {
    let config = &service.config;
    match asked {
        Asked::Invoice => {
            let answer = invoices(config, tx, signed.merchant, now_ms, body)?;
            Ok(Next::Answer(written(serde_json::to_vec(&answer))?))
        }
        Asked::Read => {
            let answer = read(&config.params, tx, signed.merchant, now_ms, body)?;
            Ok(Next::Answer(written(serde_json::to_vec(&answer))?))
        }
        Asked::Verify => {
            let questions = &mut service.questions();
            verify::look(config, tx, signed.merchant, now_ms, body, questions)
        }
        Asked::Unknown => Err(Refusal::NoSuchCall.into()),
    }
}

/// The bytes of an answer. What the encoder said about one that has none is not kept.
fn written(answer: serde_json::Result<Vec<u8>>) -> Result<Vec<u8>, Stop> {
    answer.map_err(|_| Stop::Failed("answer"))
}

/// The chain tip that was read last, and when that was.
fn tip(tx: &Transaction<'_>) -> Result<(u32, u64), Stop> {
    let sql = "SELECT tip, tip_read_at_ms FROM scan";
    let tip: (Option<u32>, Option<u64>) =
        tx.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    match tip {
        (Some(height), Some(read_ms)) => Ok((height, read_ms)),
        _ => Err(Refusal::ChainTip.into()),
    }
}

/// `POST /v1/invoices`.
fn invoices<S: Settlement, C, W>(
    config: &Config<S, C, W>,
    tx: &Transaction<'_>,
    merchant: MerchantId,
    now_ms: u64,
    body: &[u8],
) -> Result<InvoiceAnswer, Stop> {
    let asked: InvoiceRequest = api::read(body).map_err(|_| Refusal::Body)?;
    let (height, read_ms) = tip(tx)?;
    if !config.params.tip_is_recent(read_ms, now_ms) {
        return Err(Refusal::ChainTip.into());
    }
    let new = NewInvoice {
        merchant,
        request_digest: *asked.request_digest.bytes(),
        amount_zat: asked.amount.zatoshis(),
    };
    let at = IssuedAt { height, now_ms };
    let issued = invoice::issue_in(
        tx,
        &config.params,
        &config.settlement,
        &mut SysRng,
        at,
        &new,
    )?;
    let issued_at_ms = issued.issued_at_ms;
    answer(&config.params, issued, issued_at_ms)
}

/// `POST /v1/invoices/read`. What a payer may see is chosen by [`invoice::read`]; here it is only
/// written as the API spells it.
fn read(
    params: &ChainParams,
    tx: &Transaction<'_>,
    merchant: MerchantId,
    now_ms: u64,
    body: &[u8],
) -> Result<ReadAnswer, Stop> {
    let asked: ReadRequest = api::read(body).map_err(|_| Refusal::Body)?;
    let Some(seen) = invoice::read(tx, params, merchant, asked.nonce.as_str())? else {
        return Ok(ReadAnswer::None);
    };
    let challenge = challenge(
        params,
        seen.network,
        seen.address,
        seen.amount_zat,
        seen.nonce,
    )?;
    Ok(ReadAnswer::Invoice(Box::new(ReadInvoice {
        state: seen.state.name().to_owned(),
        challenge,
        closes_at_ms: seen.closes_at_ms,
        server_time_ms: now_ms,
        payout_amount: seen.payout_amount,
        payout_decimals: params.settlement.token_decimals,
        invoice_key: seen.invoice_key.into(),
        received: seen.received_zat.map(Into::into),
        reason: seen.reason.map(|reason| reason.name().to_owned()),
        // No payout is stored yet, so there is no hash to give.
        payout_tx: None,
    })))
}

/// The answer for an invoice, from its row, at `server_time_ms`.
fn answer(
    params: &ChainParams,
    invoice: Invoice,
    server_time_ms: u64,
) -> Result<InvoiceAnswer, Stop> {
    Ok(InvoiceAnswer {
        challenge: challenge(
            params,
            invoice.network,
            invoice.address,
            invoice.amount_zat,
            invoice.nonce,
        )?,
        closes_at_ms: invoice.closes_at_ms,
        server_time_ms,
    })
}

/// The payment option of an invoice. It is the same in every answer about it.
fn challenge(
    params: &ChainParams,
    network: String,
    address: String,
    amount_zat: u64,
    nonce: String,
) -> Result<Challenge, Stop> {
    let corrupt = |_| Stop::Failed("invoice");
    Ok(Challenge {
        scheme: SCHEME.to_owned(),
        network,
        asset: ASSET.to_owned(),
        amount: amount_zat.try_into().map_err(corrupt)?,
        pay_to: address,
        max_timeout_seconds: params.invoice.max_timeout_secs.into(),
        extra: Extra {
            memo_binding: MemoBinding {
                version: MEMO_VERSION,
                nonce: nonce.try_into().map_err(corrupt)?,
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list of the spec has each refusal as it is sent and no other.
    #[test]
    fn the_refusals_of_the_api_are_those_of_the_spec() {
        let spec = include_str!("../../../spec/v1.md");
        let (_, list) = spec.split_once("A refused call gets").unwrap();
        let (list, _) = list.split_once("- Test").unwrap();
        let mut listed: Vec<_> = list
            .lines()
            .filter_map(|line| line.strip_prefix("- `"))
            .map(|line| line.split_once('`').unwrap())
            .map(|(code, rest)| (code.to_owned(), rest[2..5].parse().unwrap()))
            .collect();
        let mut sent = Vec::new();
        for refusal in Refusal::ALL {
            let body: serde_json::Value = serde_json::from_str(refusal.body()).unwrap();
            assert_eq!(body.as_object().unwrap().len(), 1);
            let code = body["error"].as_str().unwrap().to_owned();
            sent.push((code, refusal.status().as_u16()));
        }
        listed.sort_unstable();
        sent.sort_unstable();
        assert_eq!(sent, listed);
        sent.dedup_by(|a, b| a.0 == b.0);
        assert_eq!(sent.len(), Refusal::ALL.len());
    }
}
