//! The server on the loopback address, and calls to it as a proxy makes them.

#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

use facilitator::api::{Config, Limit, Server};
use facilitator::db::Db;
use facilitator::watch::Birthdays;
use merchant_client::mac::{self, Call};
use pay_core::settlement::Settlement;
use tokio::sync::oneshot;
use zcash_watch::{AccountKeys, ChainSource, Found, SourceError, ViewingKey, WalletError};

/// More calls than any test makes.
pub const MANY: Limit = Limit {
    burst: 1_000_000,
    every_ms: 1,
};
/// The key of the test merchant `n`, as its file holds it.
pub fn key(n: u32) -> String {
    format!("{:02x}", 0xa0 + n).repeat(32)
}

/// A server that runs until it is dropped or stopped.
pub struct Running {
    pub address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // The thread's own message is printed already.
            let _ = thread.join();
        }
    }
}

/// Starts the server and gives it once it listens.
pub fn serve<S, C, W>(db: Db, config: Config<S, C, W>) -> Running
where
    S: Settlement + Send + Sync + 'static,
    C: ChainSource + Send + Sync + 'static,
    W: AccountKeys + Birthdays + Send + Sync + 'static,
{
    collect_the_log();
    let (stop, stopped) = oneshot::channel::<()>();
    let (tell, told) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread();
        let runtime = { runtime }.worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(async {
            let any_port = "127.0.0.1:0".parse().unwrap();
            let server = Server::bind(any_port, db, config).unwrap();
            let address = server.address().unwrap();
            let server = server.listen().unwrap();
            tell.send(address).unwrap();
            let stopped = async move { drop(stopped.await) };
            server.run(stopped).await;
        });
    });
    Running {
        address: told.recv().unwrap(),
        stop: Some(stop),
        thread: Some(thread),
    }
}

impl Running {
    pub fn send(&self, ask: &Ask) -> Answer {
        self.send_raw(&ask.head(), &ask.body)
    }

    /// As `send`, from another address of this machine.
    pub fn send_from(&self, from: &str, ask: &Ask) -> Answer {
        let runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = { runtime }.enable_all().build().unwrap();
        let stream = runtime.block_on(async {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket
                .bind(SocketAddr::new(from.parse().unwrap(), 0))
                .unwrap();
            let stream = socket.connect(self.address).await.unwrap();
            stream.into_std().unwrap()
        });
        stream.set_nonblocking(false).unwrap();
        Self::talk(stream, &ask.head(), &ask.body)
    }

    pub fn send_raw(&self, head: &str, body: &[u8]) -> Answer {
        let stream = TcpStream::connect(self.address).unwrap();
        Self::talk(stream, head, body)
    }

    pub fn talk(mut stream: TcpStream, head: &str, body: &[u8]) -> Answer {
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        // The server may answer and close before it took a body that is too large.
        let _ = stream.write_all(body);
        let mut text = Vec::new();
        let _ = stream.read_to_end(&mut text);
        let text = String::from_utf8(text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or_else(|| {
            panic!("no answer: {text:?}");
        });
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        Answer {
            status,
            head: head.to_ascii_lowercase(),
            body: body.to_owned(),
        }
    }
}

/// A chain that cannot be asked, and a wallet that has no account.
pub struct NoChain;

impl ChainSource for NoChain {
    async fn tip(&self) -> Result<u32, SourceError> {
        Err(SourceError::Unavailable)
    }

    async fn transaction(&self, _: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        Err(SourceError::Unavailable)
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Err(SourceError::Unavailable)
    }
}

impl AccountKeys for NoChain {
    fn viewing_key(&self, _: u32) -> Result<Option<ViewingKey>, WalletError> {
        Ok(None)
    }
}

impl Birthdays for NoChain {
    fn birthday(&self, _: u32) -> Result<Option<u32>, WalletError> {
        Ok(None)
    }
}

pub struct Answer {
    pub status: u16,
    /// In lower case.
    pub head: String,
    pub body: String,
}

impl Answer {
    #[track_caller]
    pub fn is(&self, refusal: (u16, &str)) {
        assert_eq!((self.status, self.body.as_str()), refusal);
        self.has_the_headers_of_every_answer();
    }

    #[track_caller]
    pub fn has_the_headers_of_every_answer(&self) {
        for line in ["cache-control: no-store", "content-type: application/json"] {
            assert_eq!(self.head.matches(line).count(), 1, "{}", self.head);
        }
    }
}

/// A call as a proxy makes it. A test changes one part of it before or after it is signed.
#[derive(Clone)]
pub struct Ask {
    pub method: &'static str,
    pub target: String,
    /// The four, and what a test adds.
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// A request id that no other call of the tests has.
pub fn fresh_id() -> String {
    pub static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("id-{:019}", NEXT.fetch_add(1, Ordering::SeqCst))
}

pub fn ask_with(n: u32, stamp_ms: u64, method: &'static str, target: &str, body: Vec<u8>) -> Ask {
    let mut ask = Ask {
        method,
        target: target.to_owned(),
        headers: vec![
            ("Zenvoy-Key-Id", format!("shop-{n}")),
            ("Zenvoy-Timestamp", stamp_ms.to_string()),
            ("Zenvoy-Request-Id", fresh_id()),
            ("Zenvoy-Mac", String::new()),
        ],
        body,
    };
    ask.sign(n);
    ask
}

impl Ask {
    pub fn header(&mut self, name: &str) -> &mut String {
        let mut headers = self.headers.iter_mut();
        &mut headers.find(|(n, _)| *n == name).unwrap().1
    }

    pub fn sign(&mut self, n: u32) {
        self.sign_with(&key(n));
    }

    /// The same with a key as its file holds it.
    pub fn sign_with(&mut self, key: &str) {
        let mut of = |name| self.header(name).clone();
        let (stamp, request_id) = (of("Zenvoy-Timestamp"), of("Zenvoy-Request-Id"));
        let call = Call {
            method: self.method,
            target: self.target.as_bytes(),
            timestamp_ms: mac::timestamp(&stamp).unwrap(),
            request_id: &request_id,
            body: &self.body,
        };
        let key = mac::Key::from_hex(key.as_bytes()).unwrap();
        let mut text = String::new();
        for byte in mac::tag(&key, &call).unwrap() {
            write!(text, "{byte:02x}").unwrap();
        }
        *self.header("Zenvoy-Mac") = text;
    }

    pub fn head(&self) -> String {
        let mut head = format!("{} {} HTTP/1.1\r\n", self.method, self.target);
        write!(head, "Host: localhost\r\nConnection: close\r\n").unwrap();
        write!(head, "Content-Length: {}\r\n", self.body.len()).unwrap();
        for (name, value) in &self.headers {
            write!(head, "{name}: {value}\r\n").unwrap();
        }
        head + "\r\n"
    }
}

/// One line for each event: its level and its fields.
pub static LOG: Mutex<String> = Mutex::new(String::new());

pub struct Collect;

struct Line(String);

impl tracing::field::Visit for Line {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        write!(self.0, " {field}={value:?}").unwrap();
    }
}

impl Line {
    fn log(self) {
        writeln!(LOG.lock().unwrap(), "{}", self.0).unwrap();
    }
}

impl tracing::Subscriber for Collect {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut line = Line("span".to_owned());
        span.record(&mut line);
        line.log();
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        let mut line = Line("span".to_owned());
        values.record(&mut line);
        line.log();
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = Line(event.metadata().level().to_string());
        event.record(&mut line);
        line.log();
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The lines so far that hold this field.
pub fn logged(field: &str) -> Vec<String> {
    let log = LOG.lock().unwrap();
    let holds = |line: &&str| line.split(' ').any(|part| part == field);
    log.lines().filter(holds).map(str::to_owned).collect()
}

pub fn collect_the_log() {
    pub static ONCE: Once = Once::new();
    ONCE.call_once(|| tracing::subscriber::set_global_default(Collect).unwrap());
}
