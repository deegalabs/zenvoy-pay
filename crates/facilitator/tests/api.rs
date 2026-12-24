//! The API for merchants over HTTP on the loopback address (`spec/v1.md` section 4), with the
//! database on disk, the settlement adapter of the tests and a clock that only a test moves.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::api::{Config, Keys, KeysError, Limit, Server, ServerError, Timing};
use facilitator::db::{Db, FILE};
use facilitator::merchant::{self, NewMerchant};
use merchant_client::api::{read, InvoiceAnswer, INVOICES};
use merchant_client::mac::{self, Call};
use pay_core::datadir::DataDir;
use pay_core::params::TESTNET;
use rusqlite::Connection;
use tokio::sync::oneshot;

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const PAYEE: &str = "0x00000000000000000000000000000000000A11cE";
const NOW: u64 = 1_800_000_000_000;
const TIP: u32 = 3_000_000;
const DIGEST: &str = "0707070707070707070707070707070707070707070707070707070707070707";

const NOT_SIGNED: (u16, &str) = (401, r#"{"error":"not-signed"}"#);
const TIME: (u16, &str) = (401, r#"{"error":"time"}"#);
const REPEATED: (u16, &str) = (409, r#"{"error":"repeated"}"#);
const TOO_MANY: (u16, &str) = (429, r#"{"error":"too-many-calls"}"#);
const BUSY: (u16, &str) = (503, r#"{"error":"busy"}"#);
const NO_SUCH_CALL: (u16, &str) = (404, r#"{"error":"no-such-call"}"#);
const BODY: (u16, &str) = (400, r#"{"error":"body"}"#);
const AMOUNT: (u16, &str) = (422, r#"{"error":"amount"}"#);
const OPEN_INVOICES: (u16, &str) = (503, r#"{"error":"open-invoices"}"#);
const CHAIN_TIP: (u16, &str) = (503, r#"{"error":"chain-tip"}"#);
const TOO_LARGE: (u16, &str) = (413, r#"{"error":"body-too-large"}"#);
const TOO_SLOW: (u16, &str) = (408, r#"{"error":"body-too-slow"}"#);
const INTERNAL: (u16, &str) = (500, r#"{"error":"internal"}"#);

/// More calls than any test makes.
const MANY: Limit = Limit {
    burst: 1_000_000,
    every_ms: 1,
};
const TWO: Limit = Limit {
    burst: 2,
    every_ms: 60_000,
};
const TIMING: Timing = Timing {
    deadline: Duration::from_secs(60),
    per_merchant: MANY,
    per_peer: MANY,
};

/// The key of the test merchant `n`, as its file holds it.
fn key(n: u32) -> String {
    format!("{:02x}", 0xa0 + n).repeat(32)
}

/// A server that runs until it is dropped or stopped.
struct Running {
    address: SocketAddr,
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

struct Shop {
    running: Option<Running>,
    tmp: tempfile::TempDir,
    clock: Arc<AtomicU64>,
    timing: Timing,
}

/// Two merchants, `shop-1` and `shop-2`, with a chain tip read just now.
fn shop() -> Shop {
    shop_with(TIMING)
}

fn shop_with(timing: Timing) -> Shop {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["data", "keys"] {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut shop = Shop {
        running: None,
        tmp,
        clock: Arc::new(AtomicU64::new(NOW)),
        timing,
    };
    let db = shop.open();
    for n in [1, 2] {
        register(&db, n);
        shop.write_key(n, &key(n));
    }
    drop(db);
    shop.set_tip(Some((TIP, NOW)));
    shop.start();
    shop
}

fn register(db: &Db, n: u32) {
    let new = NewMerchant {
        key_id: format!("shop-{n}"),
        account: n,
        diversifier_index: 0,
        address: format!("utest1shop{n}"),
        receiver: [n as u8; 43],
        payee: PAYEE.to_owned(),
        open_cap: 3,
        daily_count_cap: 100,
        daily_value_cap_zat: 50_000_000,
    };
    merchant::register::<FakeSettlement>(db, &TESTNET, &new, NOW).unwrap();
}

impl Shop {
    fn open(&self) -> Db {
        let dir = DataDir::open(&self.tmp.path().join("data")).unwrap();
        Db::open(&Arc::new(dir)).unwrap()
    }

    fn keys(&self) -> PathBuf {
        self.tmp.path().join("keys")
    }

    fn write_key(&self, n: u32, text: &str) {
        let file = self.keys().join(format!("shop-{n}"));
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Starts the server on the database as it is on disk.
    fn start(&mut self) {
        collect_the_log();
        let db = self.open();
        let clock = Arc::clone(&self.clock);
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let config = Config {
            params: TESTNET,
            settlement: FakeSettlement::new(id, CONTRACT.parse().unwrap(), 100),
            keys: Keys::load(&db, &self.keys()).unwrap(),
            clock: Box::new(move || clock.load(Ordering::SeqCst)),
            timing: self.timing,
        };
        let (stop, stopped) = oneshot::channel::<()>();
        let (tell, told) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread();
            let runtime = { runtime }.worker_threads(2).enable_all().build().unwrap();
            runtime.block_on(async {
                let any_port = "127.0.0.1:0".parse().unwrap();
                let server = Server::bind(any_port, db, config).await.unwrap();
                tell.send(server.address().unwrap()).unwrap();
                let stopped = async move { drop(stopped.await) };
                server.run(stopped).await.unwrap();
            });
        });
        self.running = Some(Running {
            address: told.recv().unwrap(),
            stop: Some(stop),
            thread: Some(thread),
        });
    }

    fn restart(&mut self) {
        self.running = None;
        self.start();
    }

    fn at(&self, now_ms: u64) {
        self.clock.store(now_ms, Ordering::SeqCst);
    }

    /// A connection of the test's own.
    fn raw(&self) -> Connection {
        Connection::open(self.tmp.path().join("data").join(FILE)).unwrap()
    }

    fn set_tip(&self, tip: Option<(u32, u64)>) {
        let sql = "UPDATE scan SET tip = ?1, tip_read_at_ms = ?2";
        let (height, read) = tip.unzip();
        self.raw().execute(sql, (height, read)).unwrap();
    }

    /// How many invoices and how many calls are stored.
    fn rows(&self) -> (i64, i64) {
        let sql = "SELECT (SELECT count(*) FROM invoice), (SELECT count(*) FROM seen_request)";
        let raw = self.raw();
        raw.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
    }

    fn send(&self, ask: &Ask) -> Answer {
        self.send_raw(&ask.head(), &ask.body)
    }

    fn send_raw(&self, head: &str, body: &[u8]) -> Answer {
        let address = self.running.as_ref().unwrap().address;
        let mut stream = TcpStream::connect(address).unwrap();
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

    /// The call is refused with exactly this, and nothing was written for it.
    #[track_caller]
    fn refuses(&self, ask: &Ask, refusal: (u16, &str)) {
        let before = self.rows();
        let answer = self.send(ask);
        answer.is(refusal);
        assert_eq!(self.rows(), before, "a refused call wrote a row");
    }

    #[track_caller]
    fn accepts(&self, ask: &Ask) -> InvoiceAnswer {
        let (invoices, _) = self.rows();
        let answer = self.send(ask);
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.has_the_headers_of_every_answer();
        assert_eq!(self.rows().0, invoices + 1);
        read(answer.body.as_bytes()).unwrap()
    }
}

struct Answer {
    status: u16,
    /// In lower case.
    head: String,
    body: String,
}

impl Answer {
    #[track_caller]
    fn is(&self, refusal: (u16, &str)) {
        assert_eq!((self.status, self.body.as_str()), refusal);
        self.has_the_headers_of_every_answer();
    }

    #[track_caller]
    fn has_the_headers_of_every_answer(&self) {
        for line in ["cache-control: no-store", "content-type: application/json"] {
            assert_eq!(self.head.matches(line).count(), 1, "{}", self.head);
        }
    }
}

/// A call as a proxy makes it. A test changes one part of it before or after it is signed.
#[derive(Clone)]
struct Ask {
    method: &'static str,
    target: String,
    /// The four, and what a test adds.
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

/// A request id that no other call of the tests has.
fn fresh_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("id-{:019}", NEXT.fetch_add(1, Ordering::SeqCst))
}

fn invoice_body(amount: &str) -> Vec<u8> {
    format!(r#"{{"request_digest":"{DIGEST}","amount":"{amount}"}}"#).into_bytes()
}

/// A call of merchant `n`, signed for this moment.
fn ask(n: u32, stamp_ms: u64) -> Ask {
    ask_with(n, stamp_ms, "POST", INVOICES, invoice_body("1000000"))
}

fn ask_with(n: u32, stamp_ms: u64, method: &'static str, target: &str, body: Vec<u8>) -> Ask {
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
    fn header(&mut self, name: &str) -> &mut String {
        let mut headers = self.headers.iter_mut();
        &mut headers.find(|(n, _)| *n == name).unwrap().1
    }

    fn sign(&mut self, n: u32) {
        let mut of = |name| self.header(name).clone();
        let (timestamp_ms, request_id) = (of("Zenvoy-Timestamp"), of("Zenvoy-Request-Id"));
        let call = Call {
            method: self.method,
            target: self.target.as_bytes(),
            timestamp_ms: &timestamp_ms,
            request_id: &request_id,
            body: &self.body,
        };
        let key = mac::Key::from_hex(key(n).as_bytes()).unwrap();
        let mut text = String::new();
        for byte in mac::tag(key.bytes(), &call).unwrap() {
            write!(text, "{byte:02x}").unwrap();
        }
        *self.header("Zenvoy-Mac") = text;
    }

    fn head(&self) -> String {
        let mut head = format!("{} {} HTTP/1.1\r\n", self.method, self.target);
        write!(head, "Host: localhost\r\nConnection: close\r\n").unwrap();
        write!(head, "Content-Length: {}\r\n", self.body.len()).unwrap();
        for (name, value) in &self.headers {
            write!(head, "{name}: {value}\r\n").unwrap();
        }
        head + "\r\n"
    }
}

#[test]
fn a_signed_call_gets_the_invoice_that_was_stored() {
    let shop = shop();
    shop.at(NOW + 1_234);
    let answer = shop.accepts(&ask(2, NOW));
    assert_eq!(shop.rows(), (1, 1));

    let raw = shop.raw();
    let sql = "SELECT m.key_id, m.address, i.nonce, i.network, i.amount_zat, i.closes_at_ms,
                      i.issued_at_ms, i.issued_height, i.request_digest
               FROM invoice i JOIN merchant m ON m.id = i.merchant_id";
    let challenge = &answer.challenge;
    raw.query_row(sql, [], |row| {
        // The merchant is the one whose key signed the call.
        assert_eq!(row.get::<_, String>(0)?, "shop-2");
        assert_eq!(row.get::<_, String>(1)?, challenge.pay_to);
        let nonce = &challenge.extra.memo_binding.nonce;
        assert_eq!(row.get::<_, String>(2)?, nonce.as_str());
        assert_eq!(row.get::<_, String>(3)?, challenge.network);
        assert_eq!(row.get::<_, u64>(4)?, challenge.amount.zatoshis());
        assert_eq!(row.get::<_, u64>(5)?, answer.closes_at_ms);
        assert_eq!(row.get::<_, u64>(6)?, answer.server_time_ms);
        assert_eq!(row.get::<_, u32>(7)?, TIP);
        assert_eq!(row.get::<_, Vec<u8>>(8)?, [7; 32]);
        Ok(())
    })
    .unwrap();
    assert_eq!(challenge.amount.zatoshis(), 1_000_000);
    assert_eq!(answer.server_time_ms, NOW + 1_234);
    assert_eq!(
        answer.closes_at_ms,
        TESTNET.payment_closes_at_ms(NOW + 1_234)
    );
    let timeout = u64::from(TESTNET.invoice.max_timeout_secs);
    assert_eq!(challenge.max_timeout_seconds, timeout);
    // The values of the example an outside implementation is checked against.
    let vector = include_str!("../../../spec/vectors/x402/accept-memo-binding.json");
    let vector: serde_json::Value = serde_json::from_str(vector).unwrap();
    let option = &vector["body"]["accepts"][0];
    assert_eq!(option["scheme"], challenge.scheme.as_str());
    assert_eq!(option["asset"], challenge.asset.as_str());
    let version = &option["extra"]["memoBinding"]["version"];
    assert_eq!(*version, challenge.extra.memo_binding.version);
}

#[test]
fn a_call_has_each_of_its_four_headers_exactly_once() {
    let shop = shop();
    for at in 0..4 {
        let mut missing = ask(1, NOW);
        missing.headers.remove(at);
        shop.refuses(&missing, NOT_SIGNED);

        let mut doubled = ask(1, NOW);
        doubled.headers.push(doubled.headers[at].clone());
        shop.refuses(&doubled, NOT_SIGNED);

        // Another value first: neither the first nor the last one is taken.
        let mut other = ask(1, NOW);
        let name = other.headers[at].0;
        other.headers.insert(0, (name, "x".to_owned()));
        shop.refuses(&other, NOT_SIGNED);
    }
    shop.accepts(&ask(1, NOW));
}

#[test]
fn a_call_that_its_key_did_not_sign_is_refused_in_one_way() {
    let shop = shop();
    let changed = |change: &dyn Fn(&mut Ask)| {
        let mut call = ask(1, NOW);
        change(&mut call);
        shop.refuses(&call, NOT_SIGNED);
    };
    changed(&|call| *call.header("Zenvoy-Key-Id") = "shop-9".to_owned());
    changed(&|call| *call.header("Zenvoy-Key-Id") = "shop-2".to_owned());
    changed(&|call| *call.header("Zenvoy-Key-Id") = "../shop-1".to_owned());
    changed(&|call| call.sign(2));
    changed(&|call| call.method = "PUT");
    changed(&|call| call.target.push('?'));
    changed(&|call| *call.header("Zenvoy-Timestamp") = (NOW + 1).to_string());
    changed(&|call| *call.header("Zenvoy-Request-Id") = fresh_id());
    changed(&|call| call.body = invoice_body("1000001"));
    changed(&|call| call.body.push(b'\n'));
    // One MAC has one spelling.
    changed(&|call| call.header("Zenvoy-Mac").make_ascii_uppercase());
    changed(&|call| call.header("Zenvoy-Mac").truncate(63));
    changed(&|call| call.header("Zenvoy-Mac").push_str("00"));
    changed(&|call| call.header("Zenvoy-Mac").clear());
    // A key id that nobody has, with a MAC under a key that anybody knows.
    let mut call = ask(1, NOW);
    *call.header("Zenvoy-Key-Id") = "shop-9".to_owned();
    let (stamp, id) = (
        call.header("Zenvoy-Timestamp").clone(),
        call.header("Zenvoy-Request-Id").clone(),
    );
    let signed = Call {
        method: "POST",
        target: INVOICES.as_bytes(),
        timestamp_ms: &stamp,
        request_id: &id,
        body: &call.body,
    };
    let tag = mac::tag(&[0; 32], &signed).unwrap();
    let text = tag.iter().map(|byte| format!("{byte:02x}")).collect();
    *call.header("Zenvoy-Mac") = text;
    shop.refuses(&call, NOT_SIGNED);
}

#[test]
fn a_call_is_taken_up_to_60_seconds_before_and_after_its_time() {
    let shop = shop();
    for (stamp, taken) in [
        (NOW - 60_000, true),
        (NOW - 60_001, false),
        (NOW - 61_000, false),
        (NOW + 60_000, true),
        (NOW + 60_001, false),
        (NOW + 61_000, false),
        (0, false),
        (u64::MAX, false),
    ] {
        if taken {
            shop.accepts(&ask(1, stamp));
        } else {
            shop.refuses(&ask(1, stamp), TIME);
        }
    }
}

#[test]
fn a_call_is_accepted_once_also_after_a_restart() {
    let mut shop = shop();
    let call = ask(1, NOW);
    shop.accepts(&call);
    shop.refuses(&call, REPEATED);
    // The id decides, whatever else the call says.
    let mut again = ask(1, NOW + 5);
    let id = "Zenvoy-Request-Id";
    *again.header(id) = call.clone().header(id).clone();
    again.sign(1);
    shop.refuses(&again, REPEATED);

    shop.restart();
    shop.refuses(&call, REPEATED);
    shop.refuses(&again, REPEATED);

    // Each merchant has its own ids.
    let mut other = again.clone();
    *other.header("Zenvoy-Key-Id") = "shop-2".to_owned();
    other.sign(2);
    shop.accepts(&other);
}

#[test]
fn a_request_id_is_remembered_for_as_long_as_its_call_could_be_taken() {
    let mut shop = shop();
    // The longest: a call that comes 60 s before its time.
    let call = ask(1, NOW + 60_000);
    shop.accepts(&call);
    let last = NOW + 120_000;
    shop.at(last);
    shop.set_tip(Some((TIP, last)));
    // The calls that are accepted now are what makes the server forget.
    shop.accepts(&ask(2, last));
    shop.refuses(&call, REPEATED);
    shop.restart();
    shop.refuses(&call, REPEATED);
    assert_eq!(shop.rows(), (2, 2));

    shop.at(last + 1);
    shop.refuses(&call, TIME);
    shop.accepts(&ask(2, last));
    assert_eq!(shop.rows(), (3, 2), "the id is no longer needed");
    shop.refuses(&call, TIME);
}

#[test]
fn one_call_sent_many_times_at_once_is_accepted_once() {
    let shop = shop();
    let call = ask(1, NOW);
    let answers: Vec<_> = std::thread::scope(|scope| {
        let send = || shop.send(&call).status;
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(send)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(answers.iter().filter(|s| **s == 200).count(), 1);
    assert_eq!(answers.iter().filter(|s| **s == 409).count(), 7);
    assert_eq!(shop.rows(), (1, 1));
}

#[test]
fn a_merchant_and_an_address_have_each_a_limit_of_calls() {
    let per_merchant = shop_with(Timing {
        per_merchant: TWO,
        ..TIMING
    });
    let one = ask(1, NOW);
    per_merchant.accepts(&one);
    // What is refused before the limit does not use it up.
    per_merchant.refuses(&one, REPEATED);
    let mut unsigned = ask(1, NOW);
    unsigned.header("Zenvoy-Mac").clear();
    per_merchant.refuses(&unsigned, NOT_SIGNED);
    per_merchant.accepts(&ask(1, NOW));
    per_merchant.refuses(&ask(1, NOW), TOO_MANY);
    per_merchant.accepts(&ask(2, NOW));

    let per_peer = shop_with(Timing {
        per_peer: TWO,
        ..TIMING
    });
    for (n, taken) in [(1, true), (2, true), (1, false), (2, false)] {
        // The address is the one the connection comes from, whatever a header says.
        let mut call = ask(n, NOW);
        let claimed = format!("192.0.2.{}", per_peer.rows().0 + 10);
        call.headers.push(("X-Forwarded-For", claimed.clone()));
        call.headers.push(("X-Real-Ip", claimed.clone()));
        call.headers.push(("Forwarded", format!("for={claimed}")));
        if taken {
            per_peer.accepts(&call);
        } else {
            per_peer.refuses(&call, TOO_MANY);
        }
    }
    per_peer.at(NOW + 60_000);
    per_peer.set_tip(Some((TIP, NOW + 60_000)));
    per_peer.accepts(&ask(1, NOW));
}

#[test]
fn the_limit_of_an_address_counts_every_call() {
    let mut unsigned = ask(1, NOW);
    unsigned.header("Zenvoy-Mac").clear();
    let mut other_mac = ask(1, NOW);
    *other_mac.header("Zenvoy-Mac") = "0".repeat(64);
    let large = ask_with(1, NOW, "POST", INVOICES, vec![b' '; 16 * 1024 + 1]);
    let old = ask(1, NOW - 60_001);
    for (refused, why) in [
        (unsigned, NOT_SIGNED),
        (other_mac, NOT_SIGNED),
        (large, TOO_LARGE),
        (old, TIME),
    ] {
        let shop = shop_with(Timing {
            per_peer: TWO,
            ..TIMING
        });
        shop.refuses(&refused, why);
        shop.refuses(&refused, why);
        // Whoever calls next from there, signed or not, is told the same before anything is read.
        shop.refuses(&ask(1, NOW), TOO_MANY);
        shop.refuses(&refused, TOO_MANY);
    }
}

#[test]
fn a_body_above_16_kib_is_refused_before_anything_is_read() {
    let shop = shop();
    let plain = |length: usize| ask_with(1, NOW, "POST", INVOICES, vec![b' '; length]);
    // The largest one gets as far as the reader of bodies.
    shop.refuses(&plain(16 * 1024), BODY);
    shop.refuses(&plain(16 * 1024 + 1), TOO_LARGE);
    // Before the headers are looked at.
    let mut nameless = plain(16 * 1024 + 1);
    nameless.headers.clear();
    shop.refuses(&nameless, TOO_LARGE);
    // A body that does not say its length is counted as it comes.
    let head = "POST /v1/invoices HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
                Transfer-Encoding: chunked\r\n\r\n";
    let chunks = format!("1000\r\n{}\r\n", " ".repeat(0x1000)).repeat(5) + "0\r\n\r\n";
    shop.send_raw(head, chunks.as_bytes()).is(TOO_LARGE);
    assert_eq!(shop.rows(), (0, 0));
}

#[test]
fn a_call_that_takes_too_long_is_refused_and_writes_nothing() {
    let shop = shop_with(Timing {
        deadline: Duration::from_secs(1),
        ..TIMING
    });
    // A body that never comes.
    let call = ask(1, NOW);
    shop.send_raw(&call.head(), b"").is(TOO_SLOW);
    assert_eq!(shop.rows(), (0, 0));

    // Another writer has the database until after the deadline.
    let mut raw = shop.raw();
    let tx = raw
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| shop.send(&call));
        std::thread::sleep(Duration::from_millis(100));
        // This one waits for the first and not for the database.
        shop.send(&ask(2, NOW)).is(BUSY);
        tx.commit().unwrap();
        first.join().unwrap().is(BUSY);
    });
    assert_eq!(shop.rows(), (0, 0));
    // The answer was the truth: the same call is still good.
    shop.accepts(&call);
}

#[test]
fn the_time_of_a_call_is_checked_when_its_turn_comes() {
    let shop = shop();
    let mut raw = shop.raw();
    let tx = raw
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    std::thread::scope(|scope| {
        let waits = scope.spawn(|| shop.send(&ask(1, NOW)));
        std::thread::sleep(Duration::from_millis(500));
        // Its id could be forgotten by now, so it may not be taken any more.
        shop.at(NOW + 60_001);
        tx.commit().unwrap();
        waits.join().unwrap().is(TIME);
    });
    assert_eq!(shop.rows(), (0, 0));
}

#[test]
fn a_call_the_api_does_not_have_is_named_only_to_a_merchant() {
    let shop = shop();
    let body = || invoice_body("1000000");
    for (method, target) in [
        ("GET", INVOICES),
        ("PUT", INVOICES),
        ("POST", "/"),
        ("POST", "/v1/invoices/"),
        ("POST", "/v1/invoices?"),
        ("POST", "/v1/invoices?a=b"),
        ("POST", "/V1/invoices"),
        ("POST", "//v1/invoices"),
        ("POST", "/v1/%69nvoices"),
        ("POST", "/v1/verify"),
    ] {
        shop.refuses(&ask_with(1, NOW, method, target, body()), NO_SUCH_CALL);
        let mut unsigned = ask_with(1, NOW, method, target, body());
        unsigned.headers.clear();
        shop.refuses(&unsigned, NOT_SIGNED);
    }
}

#[test]
fn a_body_that_is_not_the_one_of_the_spec_is_refused_in_one_way() {
    let shop = shop();
    let good = String::from_utf8(invoice_body("1000000")).unwrap();
    let with = |field: &str| good.replacen('{', &format!("{{{field},"), 1);
    for body in [
        String::new(),
        "null".to_owned(),
        good.clone() + "x",
        format!("[{good}]"),
        // The values without their names.
        format!(r#"["{DIGEST}","1000000"]"#),
        with(r#""merchant":2"#),
        with(r#""merchant_id":2"#),
        with(r#""key_id":"shop-2""#),
        with(r#""payTo":"utest1shop2""#),
        with(r#""amount":"1""#),
        with(r#""amount":"1000000""#),
        good.replace(r#""1000000""#, "1000000"),
        good.replace("1000000", "0"),
        good.replace("1000000", "01000000"),
        good.replace(DIGEST, "07"),
    ] {
        let call = ask_with(1, NOW, "POST", INVOICES, body.clone().into_bytes());
        shop.refuses(&call, BODY);
    }
}

#[test]
fn an_amount_that_cannot_be_invoiced_is_refused_and_named() {
    let shop = shop();
    for amount in ["50000001", "18446744073709551615"] {
        let call = ask_with(1, NOW, "POST", INVOICES, invoice_body(amount));
        shop.refuses(&call, AMOUNT);
    }
}

#[test]
fn a_merchant_at_its_open_cap_is_told_so_and_its_call_stays_good() {
    let shop = shop();
    for _ in 0..3 {
        shop.accepts(&ask(1, NOW));
    }
    let call = ask(1, NOW);
    shop.refuses(&call, OPEN_INVOICES);
    shop.accepts(&ask(2, NOW));
    // The refusal left no row, so the same call may come again.
    let closed = "UPDATE invoice SET state = 'EXPIRED' WHERE id = 1";
    shop.raw().execute(closed, []).unwrap();
    shop.accepts(&call);
}

#[test]
fn no_invoice_is_issued_at_a_chain_tip_that_is_old() {
    let shop = shop();
    let call = ask(1, NOW);
    for tip in [None, Some(NOW - 50_001), Some(NOW + 50_001)] {
        shop.set_tip(tip.map(|read| (TIP, read)));
        shop.refuses(&call, CHAIN_TIP);
    }
    shop.set_tip(Some((TIP, NOW - 50_000)));
    shop.accepts(&call);
}

#[tokio::test]
async fn the_server_listens_on_a_loopback_address_only() {
    let mut shop = shop();
    shop.running = None;
    for address in ["0.0.0.0:0", "192.0.2.1:0", "[::]:0", "[::ffff:127.0.0.1]:0"] {
        let db = shop.open();
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let config = Config {
            params: TESTNET,
            settlement: FakeSettlement::new(id, CONTRACT.parse().unwrap(), 100),
            keys: Keys::load(&db, &shop.keys()).unwrap(),
            clock: Box::new(|| NOW),
            timing: TIMING,
        };
        let bound = Server::bind(address.parse().unwrap(), db, config).await;
        let refused = matches!(bound, Err(ServerError::NotLoopback(_)));
        assert!(refused, "{address}");
    }
}

#[test]
fn the_keys_of_all_merchants_are_read_or_the_start_fails() {
    let mut shop = shop();
    shop.running = None;
    let db = shop.open();
    let load = || Keys::load(&db, &shop.keys()).map(drop);
    load().unwrap();

    let secret = key(1);
    for text in ["", "a1", &secret.to_uppercase(), &format!(" {secret}")] {
        shop.write_key(2, text);
        let error = load().unwrap_err();
        assert!(error.to_string().contains("shop-2"), "{error}");
        assert!(!format!("{error:?}{error}").contains(&secret));
    }
    // A call does not sign its key id, so a key belongs to one merchant.
    shop.write_key(2, &secret);
    let error = load().unwrap_err();
    assert!(matches!(&error, KeysError::Shared(id) if id == "shop-2"));
    assert!(!format!("{error:?}{error}").contains(&secret));

    std::fs::remove_file(shop.keys().join("shop-2")).unwrap();
    assert!(matches!(load(), Err(KeysError::File(id, _)) if id == "shop-2"));
    shop.write_key(2, &key(2));
    load().unwrap();

    // The name of a file comes from a key id of the rule only.
    let other = "UPDATE merchant SET key_id = '../keys/shop-2' WHERE key_id = 'shop-2'";
    shop.raw().execute(other, []).unwrap();
    assert!(matches!(load(), Err(KeysError::Db(_))));
}

/// Everything the process logs, at every level, as text.
static LOG: Mutex<String> = Mutex::new(String::new());

struct Collect;

impl tracing::field::Visit for Collect {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        writeln!(LOG.lock().unwrap(), "{field}={value:?}").unwrap();
    }
}

impl tracing::Subscriber for Collect {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut Self);
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut Self);
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Self);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn collect_the_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| tracing::subscriber::set_global_default(Collect).unwrap());
}

#[test]
fn a_failure_is_logged_without_what_the_call_carried() {
    let shop = shop();
    let mut good = ask(1, NOW);
    let answer = shop.accepts(&good);
    let mut unsigned = ask(1, NOW);
    unsigned.header("Zenvoy-Mac").replace_range(..2, "00");
    shop.refuses(&unsigned, NOT_SIGNED);

    // The service cannot do its part.
    shop.raw().execute("DROP TABLE seen_request", []).unwrap();
    let mut failed = ask(1, NOW);
    shop.send(&failed).is(INTERNAL);
    let sql = "SELECT count(*) FROM invoice";
    let invoices: i64 = shop.raw().query_row(sql, [], |row| row.get(0)).unwrap();
    assert_eq!(invoices, 1);

    let log = LOG.lock().unwrap().clone();
    assert!(log.contains("cause=\"database\""), "{log}");
    let nonce = answer.challenge.extra.memo_binding.nonce.as_str();
    let mut secrets = vec![nonce.to_owned(), key(1), key(2), DIGEST.to_owned()];
    for call in [&mut good, &mut unsigned, &mut failed] {
        secrets.push(call.header("Zenvoy-Mac").clone());
        secrets.push(call.header("Zenvoy-Request-Id").clone());
    }
    for secret in secrets {
        assert!(!log.contains(&secret), "the log holds a value of a call");
    }
}
