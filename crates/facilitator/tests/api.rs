//! The API for merchants over HTTP on the loopback address (`spec/v1.md` section 4), with the
//! database on disk, the settlement adapter of the tests and a clock that only a test moves.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::api::{Config, Keys, KeysError, Limit, Server, ServerError, Timing};
use facilitator::clock_reset::{self, ClockReset, IssuedLater, ResetError};
use facilitator::db::{Db, FILE};
use facilitator::merchant::{self, NewMerchant};
use facilitator::registration::{self, Place};
use merchant_client::api::{read, InvoiceAnswer, INVOICES, READ};
use merchant_client::mac::{self, Call};
use pay_core::datadir::DataDir;
use pay_core::params::TESTNET;
use rand::rngs::SysRng;
use rusqlite::Connection;

mod http;
mod world;

use http::{ask_with, fresh_id, key, logged, serve, Answer, Ask, NoChain, Running, LOG, MANY};
use world::EveryAccount;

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
const DAILY_INVOICES: (u16, &str) = (503, r#"{"error":"daily-invoices"}"#);
const CHAIN_TIP: (u16, &str) = (503, r#"{"error":"chain-tip"}"#);
const TOO_LARGE: (u16, &str) = (413, r#"{"error":"body-too-large"}"#);
const TOO_SLOW: (u16, &str) = (408, r#"{"error":"body-too-slow"}"#);
const INTERNAL: (u16, &str) = (500, r#"{"error":"internal"}"#);

const TWO: Limit = Limit {
    burst: 2,
    every_ms: 60_000,
};
const TIMING: Timing = Timing {
    deadline: Duration::from_secs(60),
    head: Duration::from_secs(60),
    connections: 256,
    per_merchant: MANY,
    reads_per_merchant: MANY,
    per_peer: MANY,
    questions: MANY,
    named_per_merchant: MANY,
    named_per_invoice: MANY,
};

struct Shop {
    running: Option<Running>,
    tmp: tempfile::TempDir,
    clock: Arc<AtomicU64>,
    /// How often the server looked at its clock.
    looked: Arc<AtomicU64>,
    timing: Timing,
}

/// Two merchants, `shop-1` and `shop-2`, with a chain tip read just now.
fn shop() -> Shop {
    shop_with(TIMING)
}

/// The place for a data directory and one for the keys.
fn directories() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["data", "keys"] {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    tmp
}

fn shop_with(timing: Timing) -> Shop {
    let mut shop = Shop {
        running: None,
        tmp: directories(),
        clock: Arc::new(AtomicU64::new(NOW)),
        looked: Arc::default(),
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
        account: n % 2,
        diversifier_index: world::FIRST + n / 2,
        payee: PAYEE.to_owned(),
        open_cap: 3,
        daily_count_cap: 100,
        daily_value_cap_zat: 50_000_000,
    };
    merchant::register::<FakeSettlement>(db, &TESTNET, &EveryAccount, &new, NOW).unwrap();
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

    /// What a server needs to start on the database as it is on disk.
    fn config(&self) -> (Db, Config<FakeSettlement, NoChain, NoChain>) {
        let db = self.open();
        let (clock, looked) = (Arc::clone(&self.clock), Arc::clone(&self.looked));
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let config = Config {
            params: TESTNET,
            settlement: FakeSettlement::new(id, CONTRACT.parse().unwrap(), 100),
            chain: NoChain,
            wallet: NoChain,
            keys: Keys::load(&db, &self.keys()).unwrap(),
            clock: Box::new(move || {
                looked.fetch_add(1, Ordering::SeqCst);
                clock.load(Ordering::SeqCst)
            }),
            timing: self.timing,
        };
        (db, config)
    }

    fn start(&mut self) {
        let (db, config) = self.config();
        self.running = Some(serve(db, config));
    }

    fn restart(&mut self) {
        self.running = None;
        self.start();
    }

    fn at(&self, now_ms: u64) {
        self.clock.store(now_ms, Ordering::SeqCst);
    }

    /// Waits until a call that was sent after `looked` was read is under way: its time was checked,
    /// which is before it waits for the database.
    fn wait_for_a_call(&self, looked: u64) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.looked.load(Ordering::SeqCst) == looked {
            assert!(Instant::now() < end, "no call came as far as its time");
            std::thread::sleep(Duration::from_millis(1));
        }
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

    /// Every file of a stopped shop once more, in a place of its own.
    fn copy(&self) -> Self {
        assert!(self.running.is_none());
        let tmp = directories();
        for name in ["data", "keys"] {
            for entry in std::fs::read_dir(self.tmp.path().join(name)).unwrap() {
                let entry = entry.unwrap();
                let to = tmp.path().join(name).join(entry.file_name());
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
        Self {
            running: None,
            tmp,
            clock: Arc::clone(&self.clock),
            looked: Arc::default(),
            timing: self.timing,
        }
    }

    /// The service is stopped and the command runs, by the clock of the shop.
    fn reset(&mut self) -> Result<ClockReset, ResetError> {
        self.running = None;
        let now_ms = i64::try_from(self.clock.load(Ordering::SeqCst)).unwrap();
        clock_reset::run(&self.tmp.path().join("data"), &self.keys(), now_ms)
    }

    /// The command refuses for `why`, and the database holds what it held.
    #[track_caller]
    fn refuses_a_reset(&mut self, why: &str) {
        self.running = None;
        let before = self.kept();
        let error = self.reset().unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
        assert_eq!(self.kept(), before);
    }

    /// What the database keeps of the accepted calls.
    fn kept(&self) -> Vec<String> {
        let sql = "SELECT 'accepted ' || latest_ms || ' ' || resets FROM accepted \
            UNION ALL SELECT 'key ' || merchant_id || ' ' || resets || hex(fingerprint) \
                FROM used_key \
            UNION ALL SELECT 'seen ' || merchant_id || request_id || stamp_ms FROM seen_request \
            UNION ALL SELECT 'invoice ' || id || ' ' || issued_at_ms || state FROM invoice \
            ORDER BY 1";
        let raw = self.raw();
        let mut statement = raw.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// How many invoices and how many calls are stored.
    fn rows(&self) -> (i64, i64) {
        let sql = "SELECT (SELECT count(*) FROM invoice), (SELECT count(*) FROM seen_request)";
        let raw = self.raw();
        raw.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
    }

    fn server(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    fn send(&self, ask: &Ask) -> Answer {
        self.server().send(ask)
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

fn invoice_body(amount: &str) -> Vec<u8> {
    format!(r#"{{"request_digest":"{DIGEST}","amount":"{amount}"}}"#).into_bytes()
}

/// A call of merchant `n`, signed for this moment.
fn ask(n: u32, stamp_ms: u64) -> Ask {
    ask_with(n, stamp_ms, "POST", INVOICES, invoice_body("1000000"))
}

/// The call of [`ask`] under another key than the one that merchant `n` had at first.
fn ask_under(other: u32, n: u32, stamp_ms: u64) -> Ask {
    let mut call = ask(n, stamp_ms);
    call.sign(other);
    call
}

/// The same for a call that reads an invoice, one that nobody has.
fn ask_read(n: u32, stamp_ms: u64) -> Ask {
    let body = br#"{"nonce":"AAAAAAAAAAAAAAAAAAAAAA"}"#.to_vec();
    ask_with(n, stamp_ms, "POST", READ, body)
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

/// `shop-1` is of the evidence account, whose incoming viewing key is meant to be published, and `shop-2`
/// of the hosted one. A call that names the other shop needs the key of that shop.
#[test]
fn a_key_gets_and_reads_invoices_of_its_own_account_only() {
    let shop = shop();
    let issued = [1, 2].map(|n| shop.accepts(&ask(n, NOW)).challenge);
    // Both are the first shop of their account but for the position, which `register` gives them.
    let addresses = [world::address(1, 0), world::address(0, 1)];
    assert_eq!(issued.each_ref().map(|c| c.pay_to.clone()), addresses);
    for (n, theirs) in [(2, &issued[0]), (1, &issued[1])] {
        let nonce = theirs.extra.memo_binding.nonce.as_str();
        let read_as = |n| {
            let body = format!(r#"{{"nonce":"{nonce}"}}"#).into_bytes();
            shop.send(&ask_with(n, NOW, "POST", READ, body)).body
        };
        assert_eq!(read_as(n), r#"{"result":"none"}"#);
        assert!(read_as(3 - n).contains(nonce));
        shop.refuses(&ask_under(n, 3 - n, NOW), NOT_SIGNED);
    }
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
    let id = call.header("Zenvoy-Request-Id").clone();
    let signed = Call {
        method: "POST",
        target: INVOICES.as_bytes(),
        timestamp_ms: NOW,
        request_id: &id,
        body: &call.body,
    };
    let known = mac::Key::from_hex(&[b'1'; 64]).unwrap();
    let tag = mac::tag(&known, &signed).unwrap();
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
        let read = ask_read(1, stamp);
        if taken {
            shop.accepts(&ask(1, stamp));
            shop.send(&read).is((200, r#"{"result":"none"}"#));
        } else {
            shop.refuses(&ask(1, stamp), TIME);
            shop.refuses(&read, TIME);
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
    for (n, why) in [NOT_SIGNED, NOT_SIGNED, TOO_MANY, TOO_MANY]
        .iter()
        .enumerate()
    {
        // The address is the one the connection comes from, whatever a header says: another one in
        // each call.
        let mut call = ask(1, NOW);
        call.header("Zenvoy-Mac").clear();
        let claimed = format!("192.0.2.{}", n + 10);
        call.headers.push(("X-Forwarded-For", claimed.clone()));
        call.headers.push(("X-Real-Ip", claimed.clone()));
        call.headers.push(("Forwarded", format!("for={claimed}")));
        per_peer.refuses(&call, *why);
    }
    per_peer.at(NOW + 60_000);
    per_peer.set_tip(Some((TIP, NOW + 60_000)));
    per_peer.refuses(&unsigned, NOT_SIGNED);
}

#[test]
fn the_limit_of_an_address_counts_the_calls_that_no_key_signed() {
    let mut unsigned = ask(1, NOW);
    unsigned.header("Zenvoy-Mac").clear();
    let mut other_mac = ask(1, NOW);
    *other_mac.header("Zenvoy-Mac") = "0".repeat(64);
    let mut unsigned_read = ask_read(1, NOW);
    unsigned_read.header("Zenvoy-Mac").clear();
    let mut other_mac_read = ask_read(1, NOW);
    *other_mac_read.header("Zenvoy-Mac") = "0".repeat(64);
    let large = ask_with(1, NOW, "POST", INVOICES, vec![b' '; 16 * 1024 + 1]);
    for (refused, why) in [
        (unsigned, NOT_SIGNED),
        (other_mac, NOT_SIGNED),
        (unsigned_read, NOT_SIGNED),
        (other_mac_read, NOT_SIGNED),
        (large, TOO_LARGE),
    ] {
        let shop = shop_with(Timing {
            per_peer: TWO,
            ..TIMING
        });
        // What a key signed takes nothing from the address, also when it is refused.
        let good = ask(1, NOW);
        shop.accepts(&good);
        for _ in 0..3 {
            shop.refuses(&good, REPEATED);
            shop.refuses(&ask(1, NOW - 60_001), TIME);
        }
        shop.refuses(&refused, why);
        shop.refuses(&refused, why);
        shop.refuses(&refused, TOO_MANY);
        // And an address that has used up its limit keeps no merchant out.
        shop.accepts(&ask(1, NOW));
        shop.accepts(&ask(2, NOW));
    }
}

#[test]
fn the_calls_of_one_merchant_count_for_that_merchant_only() {
    let shop = shop_with(Timing {
        deadline: TIMING.deadline,
        ..Timing::default()
    });
    let raw = shop.raw();
    raw.execute("UPDATE merchant SET open_cap = 1000", [])
        .unwrap();
    let statuses: Vec<_> = (0..121).map(|_| shop.send(&ask(1, NOW)).status).collect();
    assert_eq!(statuses.iter().filter(|s| **s == 200).count(), 30);
    assert_eq!(statuses.iter().filter(|s| **s == 429).count(), 91);
    shop.accepts(&ask(2, NOW));
}

#[test]
fn every_loopback_address_is_one_address() {
    let shop = shop_with(Timing {
        per_peer: TWO,
        ..TIMING
    });
    let mut unsigned = ask(1, NOW);
    unsigned.header("Zenvoy-Mac").clear();
    let from = |address: &str| shop.server().send_from(address, &unsigned);
    from("127.0.0.1").is(NOT_SIGNED);
    from("127.0.0.2").is(NOT_SIGNED);
    from("127.9.8.7").is(TOO_MANY);
    from("127.0.0.1").is(TOO_MANY);
}

#[test]
fn a_body_above_16_kib_is_refused_before_any_other_check() {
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
    shop.server()
        .send_raw(head, chunks.as_bytes())
        .is(TOO_LARGE);
    assert_eq!(shop.rows(), (0, 0));
}

#[test]
fn a_body_that_cannot_be_read_to_its_end_is_a_bad_body() {
    let shop = shop();
    let head = "POST /v1/invoices HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n";
    let chunked = head.to_owned() + "Transfer-Encoding: chunked\r\n\r\n";
    shop.server().send_raw(&chunked, b"no size\r\n").is(BODY);
    // The client ends in the middle.
    let mut stream = TcpStream::connect(shop.server().address).unwrap();
    let cut = head.to_owned() + "Content-Length: 9\r\n\r\n{";
    stream.write_all(cut.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    Running::talk(stream, "", b"").is(BODY);
}

#[test]
fn a_head_that_is_no_request_is_answered_before_a_key_is_read() {
    let shop = shop();
    let long = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(1 << 20));
    for (head, status) in [("nonsense\r\n\r\n", 400), (&long, 431)] {
        let answer = shop.server().send_raw(head, b"");
        assert_eq!((answer.status, answer.body.as_str()), (status, ""));
    }
}

#[test]
fn a_call_that_takes_too_long_is_refused_and_writes_nothing() {
    let mut shop = shop_with(Timing {
        deadline: Duration::from_secs(1),
        ..TIMING
    });
    // A body that never comes.
    let call = ask(1, NOW);
    shop.server().send_raw(&call.head(), b"").is(TOO_SLOW);
    assert_eq!(shop.rows(), (0, 0));

    // Another writer has the database until after the deadline.
    let mut raw = shop.raw();
    let tx = raw
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    std::thread::scope(|scope| {
        let looked = shop.looked.load(Ordering::SeqCst);
        let first = scope.spawn(|| shop.send(&call));
        shop.wait_for_a_call(looked);
        // This one waits for the first and not for the database. It began later, so the time of the
        // first is over as well when it is answered.
        shop.send(&ask(2, NOW)).is(BUSY);
        assert!(!first.is_finished(), "it waited longer than its own time");
        tx.commit().unwrap();
        first.join().unwrap().is(BUSY);
    });
    assert_eq!(shop.rows(), (0, 0));
    // The answer was the truth: the same call is still good. This one has time.
    shop.timing = TIMING;
    shop.restart();
    shop.accepts(&call);
}

/// The end of the connection, which only the server can bring here. It comes well before the 30
/// seconds after which the HTTP library ends one that was given no time of its own.
fn is_closed(mut stream: TcpStream) {
    let limit = Some(Duration::from_secs(10));
    stream.set_read_timeout(limit).unwrap();
    std::io::copy(&mut stream, &mut std::io::sink()).unwrap();
}

#[test]
fn a_connection_that_sends_no_request_is_closed() {
    let shop = shop_with(Timing {
        head: Duration::from_millis(500),
        ..TIMING
    });
    let address = shop.server().address;
    let said = |text: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(text.as_bytes()).unwrap();
        stream
    };
    let call = ask(1, NOW).head().replace("Connection: close\r\n", "");
    let half = &call[..call.len() - 2];
    let answered = call.replace("Zenvoy-Mac", "X") + &"x".repeat(invoice_body("1000000").len());
    for stream in ["", half, &answered].map(said) {
        is_closed(stream);
    }
}

#[test]
fn a_connection_over_the_limit_waits_for_a_place() {
    let shop = shop_with(Timing {
        connections: 2,
        ..TIMING
    });
    let address = shop.server().address;
    let open = [(); 2].map(|()| TcpStream::connect(address).unwrap());
    std::thread::scope(|scope| {
        let (tell, told) = std::sync::mpsc::channel();
        let shop = &shop;
        scope.spawn(move || tell.send(shop.send(&ask(1, NOW)).status).unwrap());
        assert!(told.recv_timeout(Duration::from_millis(500)).is_err());
        open[0].shutdown(Shutdown::Both).unwrap();
        assert_eq!(told.recv().unwrap(), 200);
    });
    // A connection carries one call, also when its client would send more.
    let call = ask(1, NOW).head().replace("Connection: close\r\n", "");
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(call.as_bytes()).unwrap();
    stream.write_all(&invoice_body("1000000")).unwrap();
    is_closed(stream);
    // The other one still has its place, and a server that ends does not wait for it.
    let end = Instant::now();
    drop(shop);
    assert!(end.elapsed() < Duration::from_secs(30));
    drop(open);
    // A place was missing more than once. That is said, and not for each time.
    let said = logged("places=2");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("WARN "), "{said:?}");
}

#[test]
fn the_time_of_a_call_is_checked_when_its_turn_comes() {
    let shop = shop();
    let mut raw = shop.raw();
    // Its id could be forgotten by the first of these times. By the second it is of a time that is
    // still to come.
    for then in [NOW + 60_001, NOW - 60_001] {
        shop.at(NOW);
        let tx = raw
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        std::thread::scope(|scope| {
            let looked = shop.looked.load(Ordering::SeqCst);
            let waits = scope.spawn(|| shop.send(&ask(1, NOW)));
            shop.wait_for_a_call(looked);
            shop.at(then);
            tx.commit().unwrap();
            waits.join().unwrap().is(TIME);
        });
    }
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
    // Above the merchant's own cap only, and above what the contract pays in a day only.
    for (cap, amount) in [(999_999, 1_000_000), (50_000_001, 50_000_001)] {
        let cap = format!("UPDATE merchant SET daily_value_cap_zat = {cap}");
        shop.raw().execute(&cap, []).unwrap();
        let call = ask_with(1, NOW, "POST", INVOICES, invoice_body(&amount.to_string()));
        shop.refuses(&call, AMOUNT);
    }
}

#[test]
fn a_clock_that_is_set_back_makes_no_old_call_new() {
    let mut shop = shop();
    let call = ask(1, NOW);
    shop.accepts(&call);
    shop.refuses(&call, REPEATED);

    // Later the id of the call is forgotten, when a call of anybody is accepted.
    shop.at(NOW + 61_000);
    // Recent at every time of this test.
    shop.set_tip(Some((TIP, NOW + 30_000)));
    shop.accepts(&ask(2, NOW + 61_000));
    shop.at(NOW + 1_000);
    for _ in 0..2 {
        shop.refuses(&call, TIME);
        shop.refuses(&ask(1, NOW + 999), TIME);
        shop.restart();
    }
    // What was signed later than all that was forgotten is still taken, and moves nothing back.
    shop.accepts(&ask(1, NOW + 1_000));
    shop.refuses(&call, TIME);
}

#[test]
fn a_clock_that_is_behind_an_accepted_call_is_told_once_in_a_while() {
    let mut shop = shop();
    let ahead = NOW + 7_777_000;
    shop.at(ahead);
    shop.set_tip(Some((TIP, ahead)));
    shop.accepts(&ask(1, ahead));
    let told = || logged(&format!("accepted_ms={ahead}"));
    assert!(told().is_empty());
    for (now, lines) in [(NOW, 1), (NOW + 59_999, 1), (NOW + 60_000, 2)] {
        shop.at(now);
        for n in [1, 2] {
            shop.refuses(&ask(n, now), TIME);
        }
        assert_eq!(told().len(), lines, "{:?}", told());
    }
    // It names the two times and nothing of the call.
    let line = &told()[0];
    assert!(line.starts_with("ERROR message="), "{line}");
    let fields = format!(" accepted_ms={ahead} clock_ms={NOW}");
    assert!(line.ends_with(&fields) && !line.contains("shop"), "{line}");

    // What the operator does when the time is too far away.
    shop.running = None;
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.reset().unwrap();
    shop.start();
    shop.set_tip(Some((TIP, NOW + 60_000)));
    shop.accepts(&ask_under(11, 1, NOW + 60_000));
}

/// A shop whose clock was `AHEAD` when it accepted a call of each merchant, and is right again.
fn shop_that_was_ahead() -> Shop {
    let shop = shop();
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    for n in [1, 2] {
        shop.accepts(&ask(n, AHEAD));
    }
    shop.at(NOW);
    shop.set_tip(Some((TIP, NOW)));
    shop
}

/// Another time than the test above has, which looks for its own in the log that all tests share.
const AHEAD: u64 = NOW + 8_888_000;

#[test]
fn a_clock_reset_makes_no_old_call_new() {
    let mut shop = shop();
    let call = ask(1, NOW);
    shop.accepts(&call);
    // The id of the call is let go when a later one is accepted.
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask(2, AHEAD));
    assert_eq!(shop.rows(), (2, 1));
    shop.at(NOW + 1_000);
    shop.set_tip(Some((TIP, NOW)));
    shop.refuses(&call, TIME);
    shop.refuses(&ask(1, NOW + 1_000), TIME);

    // With the time set back by hand and the old key in place, the call is a new one.
    shop.running = None;
    let mut by_hand = shop.copy();
    let sql = "DROP TRIGGER accepted_time_goes_forward; UPDATE accepted SET latest_ms = 0";
    by_hand.raw().execute_batch(sql).unwrap();
    by_hand.start();
    by_hand.accepts(&call);

    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    let done = ClockReset {
        accepted_ms: AHEAD,
        keys: 2,
        later: vec![IssuedLater {
            merchant_row: 2,
            invoices: 1,
            latest_ms: AHEAD as i64,
        }],
    };
    assert_eq!(shop.reset().unwrap(), done);
    // The ids that are still remembered stay.
    assert_eq!(shop.rows(), (2, 1));
    shop.start();
    shop.refuses(&call, NOT_SIGNED);
    shop.refuses(&ask(1, NOW + 1_000), NOT_SIGNED);
    shop.accepts(&ask_under(11, 1, NOW + 1_000));
    shop.refuses(&call, NOT_SIGNED);
}

#[test]
fn a_clock_reset_takes_no_key_that_anybody_used_before() {
    let mut shop = shop_that_was_ahead();
    for (first, second, named) in [
        (1, 2, "before: shop-1, shop-2"),
        (11, 2, "before: shop-2"),
        (1, 12, "before: shop-1"),
        // Each has the key of the other.
        (
            2,
            1,
            "shop-1 (used by another merchant), shop-2 (used by another merchant)",
        ),
        (12, 1, "used: shop-2 (used by another merchant)"),
    ] {
        shop.write_key(1, &key(first));
        shop.write_key(2, &key(second));
        shop.refuses_a_reset(named);
    }
    shop.write_key(1, &key(11));
    shop.write_key(2, &key(12));
    shop.reset().unwrap();
}

#[test]
fn a_clock_reset_takes_no_key_that_was_changed_long_before() {
    let mut shop = shop();
    shop.accepts(&ask(1, NOW));
    shop.write_key(1, &key(11));
    shop.restart();
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask_under(11, 1, AHEAD));
    shop.at(NOW);

    shop.write_key(1, &key(1));
    shop.refuses_a_reset("before: shop-1");
    // The second merchant never made a call, so its key is as good as a new one.
    shop.write_key(1, &key(21));
    shop.reset().unwrap();
}

#[test]
fn a_key_from_before_a_clock_reset_stops_every_later_start() {
    let mut shop = shop_that_was_ahead();
    let load = |shop: &Shop| Keys::load(&shop.open(), &shop.keys()).map(drop);
    let refused = |shop: &mut Shop, n: u32, old: u32| {
        shop.running = None;
        let present = std::fs::read_to_string(shop.keys().join(format!("shop-{n}"))).unwrap();
        shop.write_key(n, &key(old));
        let error = load(shop).unwrap_err();
        let said = format!("these keys may not be used: shop-{n} (replaced after a clock reset)");
        assert_eq!(error.to_string(), said);
        // The command does not take it either.
        shop.refuses_a_reset(&said);
        shop.write_key(n, &present);
        load(shop).unwrap();
    };

    shop.running = None;
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.reset().unwrap();
    for (n, old) in [(1, 1), (2, 2), (1, 2), (2, 1)] {
        refused(&mut shop, n, old);
    }
    // Nor after a call under the new key.
    shop.start();
    shop.accepts(&ask_under(11, 1, NOW));
    for (n, old) in [(1, 1), (2, 2), (1, 2), (2, 1)] {
        refused(&mut shop, n, old);
    }

    // The clock jumps once more: the keys of both times are refused.
    shop.start();
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask_under(12, 2, AHEAD));
    shop.at(NOW);
    for n in [1, 2] {
        shop.write_key(n, &key(n + 20));
    }
    shop.reset().unwrap();
    for (n, old) in [(1, 1), (1, 11), (2, 12), (1, 12)] {
        refused(&mut shop, n, old);
    }
}

/// A key stays with the merchant whose calls were accepted under it.
#[test]
fn a_key_that_a_merchant_used_is_taken_for_no_other() {
    let mut shop = shop();
    shop.accepts(&ask(1, NOW));
    shop.running = None;
    let load = |shop: &Shop| Keys::load(&shop.open(), &shop.keys()).map(drop);
    load(&shop).unwrap();

    shop.write_key(1, &key(2));
    shop.write_key(2, &key(1));
    // No call was accepted under the other key, so it is as good as a new one.
    let said = "these keys may not be used: shop-2 (used by another merchant)";
    assert_eq!(load(&shop).unwrap_err().to_string(), said);

    for n in [1, 2] {
        shop.write_key(n, &key(n));
    }
    shop.start();
    shop.accepts(&ask(2, NOW));
    shop.running = None;
    shop.write_key(1, &key(2));
    shop.write_key(2, &key(1));
    let said = "these keys may not be used: shop-1 (used by another merchant), \
        shop-2 (used by another merchant)";
    assert_eq!(load(&shop).unwrap_err().to_string(), said);

    for n in [1, 2] {
        shop.write_key(n, &key(n));
    }
    load(&shop).unwrap();
}

/// The rule of the start holds for every call too.
#[test]
fn a_running_service_takes_no_call_under_a_key_from_before_a_reset() {
    let mut shop = shop();
    let call = ask(1, NOW);
    shop.accepts(&call);
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask(2, AHEAD));
    shop.at(NOW + 1_000);
    shop.set_tip(Some((TIP, NOW)));
    let by_hand = "UPDATE accepted SET latest_ms = 0, resets = resets + 1";
    shop.raw().execute(by_hand, []).unwrap();

    let before = shop.kept();
    shop.refuses(&call, INTERNAL);
    shop.refuses(&ask(1, NOW + 1_000), INTERNAL);
    shop.refuses(&ask_read(1, NOW + 1_000), INTERNAL);
    assert_eq!(shop.kept(), before);

    shop.running = None;
    let said = "these keys may not be used: shop-1 (replaced after a clock reset), \
        shop-2 (replaced after a clock reset)";
    let error = Keys::load(&shop.open(), &shop.keys()).map(drop);
    assert_eq!(error.unwrap_err().to_string(), said);
}

/// So an operator who put several old files back learns of all of them in one start.
#[test]
fn every_replaced_key_is_named_at_once() {
    let mut shop = shop_that_was_ahead();
    shop.running = None;
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.reset().unwrap();
    for n in [1, 2] {
        shop.write_key(n, &key(n));
    }
    let said = "these keys may not be used: shop-1 (replaced after a clock reset), \
        shop-2 (replaced after a clock reset)";
    let error = Keys::load(&shop.open(), &shop.keys()).map(drop);
    assert_eq!(error.unwrap_err().to_string(), said);
    shop.refuses_a_reset(said);
}

#[test]
fn a_clock_that_is_not_behind_is_not_reset() {
    let mut shop = shop_that_was_ahead();
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    for now in [AHEAD, AHEAD + 1] {
        shop.at(now);
        shop.refuses_a_reset(&format!(
            "the clock is not behind; nothing to reset: it is at {now}, and the last call was \
            accepted at {AHEAD}"
        ));
    }
    shop.at(AHEAD - 1);
    assert_eq!(shop.reset().unwrap().later.len(), 2);
    // An invoice from this very time is from no later one.
    shop.at(AHEAD);
    assert_eq!(shop.reset().unwrap().later, []);
}

#[test]
fn a_second_clock_reset_changes_nothing_and_gives_the_same_list() {
    let mut shop = shop_that_was_ahead();
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    let first = shop.reset().unwrap();
    assert_eq!(first.later.len(), 2);
    let after = shop.kept();
    assert_eq!(after[0], "accepted 0 1");
    let again = ClockReset {
        accepted_ms: 0,
        ..first
    };
    assert_eq!(shop.reset().unwrap(), again);
    assert_eq!(shop.kept(), after);
}

/// The steps of `crates/README.md`, with the keys that the command for a new key writes.
#[test]
fn a_new_key_for_every_merchant_and_a_clock_reset_let_the_service_accept_calls() {
    let mut shop = shop();
    let accepted = ask(1, NOW);
    shop.accepts(&accepted);
    // Its id is let go when a later call is accepted.
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask(2, AHEAD));
    shop.at(NOW);
    shop.set_tip(Some((TIP, NOW)));
    shop.running = None;
    let (data_dir, keys_dir) = (shop.tmp.path().join("data"), shop.keys());
    let place = Place {
        data_dir: &data_dir,
        keys_dir: &keys_dir,
    };
    registration::new_key(place, &mut SysRng, "shop-1").unwrap();
    shop.refuses_a_reset("before: shop-2");
    registration::new_key(place, &mut SysRng, "shop-2").unwrap();
    // From a version that did not write the keys down: the new keys do not tell which were used.
    let mut older = shop.copy();
    let sql = "DROP TRIGGER used_key_is_kept; DELETE FROM used_key";
    older.raw().execute_batch(sql).unwrap();
    older.refuses_a_reset("does not hold which keys");

    assert_eq!(shop.reset().unwrap().accepted_ms, AHEAD);
    shop.start();
    shop.refuses(&accepted, NOT_SIGNED);
    shop.refuses(&ask(1, NOW), NOT_SIGNED);
    for n in [1, 2] {
        let made = std::fs::read_to_string(shop.keys().join(format!("shop-{n}"))).unwrap();
        let mut call = ask(n, NOW);
        call.sign_with(made.trim_end());
        shop.accepts(&call);
    }
    shop.refuses(&accepted, NOT_SIGNED);
}

/// The mark of the upgrade stays when the service accepts calls after it, under keys it then writes down.
#[test]
fn a_call_after_the_upgrade_does_not_stand_for_the_ones_before_it() {
    let mut shop = shop();
    shop.accepts(&ask(1, NOW));
    shop.running = None;
    // What the versions after 8 added is taken away, so the start brings the file to them again.
    let to_version_8 = "DROP TABLE payout_wait; \
        DROP TABLE payout_attempt; \
        DROP TABLE payout; \
        ALTER TABLE listed DROP COLUMN tried; \
        DROP TABLE used_key; \
        DROP TRIGGER accepted_time_goes_forward; \
        DROP TRIGGER accepted_is_kept; \
        DROP TRIGGER accepted_is_one_row; \
        ALTER TABLE accepted DROP COLUMN resets; \
        ALTER TABLE accepted DROP COLUMN keys_unknown; \
        PRAGMA user_version = 8";
    shop.raw().execute_batch(to_version_8).unwrap();
    shop.start();
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    shop.accepts(&ask(2, AHEAD));
    shop.at(NOW);
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.refuses_a_reset("does not hold which keys");
}

/// The answer to a second run is not given for a first one that has nothing to do.
#[test]
fn a_clock_reset_is_refused_when_no_call_was_ever_accepted() {
    let mut shop = shop();
    shop.refuses_a_reset("is 0 and was never set back; nothing to reset");
}

/// Each reset uses up the keys of the time before it.
#[test]
fn a_second_clock_reset_takes_no_key_that_was_used_since_the_first() {
    let mut shop = shop_that_was_ahead();
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.reset().unwrap();
    shop.start();
    shop.at(AHEAD);
    shop.set_tip(Some((TIP, AHEAD)));
    for n in [1, 2] {
        shop.accepts(&ask_under(n + 10, n, AHEAD));
    }
    shop.at(NOW);
    let used = "every key must be a new one, and these were used before: shop-1, shop-2";
    shop.refuses_a_reset(used);
    // Also when no key from before the first reset is known.
    let mut later_keys = shop.copy();
    let sql = "DROP TRIGGER used_key_is_kept; DELETE FROM used_key WHERE resets = 0";
    later_keys.raw().execute_batch(sql).unwrap();
    later_keys.refuses_a_reset(used);

    let load = |shop: &Shop| Keys::load(&shop.open(), &shop.keys()).map(drop);
    let new_keys = |shop: &Shop| {
        for n in [1, 2] {
            shop.write_key(n, &key(n + 20));
        }
    };
    new_keys(&shop);
    assert_eq!(shop.reset().unwrap().accepted_ms, AHEAD);
    load(&shop).unwrap();
    for (n, old) in [(1, 1), (2, 2), (1, 11), (2, 12)] {
        shop.write_key(n, &key(old));
        let said = format!("these keys may not be used: shop-{n} (replaced after a clock reset)");
        assert_eq!(load(&shop).unwrap_err().to_string(), said);
        new_keys(&shop);
    }
    shop.start();
    shop.set_tip(Some((TIP, NOW)));
    shop.accepts(&ask_under(21, 1, NOW));
}

/// As in a file that an earlier version of the service wrote.
#[test]
fn a_clock_reset_is_refused_when_no_used_key_is_known() {
    let mut shop = shop_that_was_ahead();
    shop.running = None;
    let sql = "DROP TRIGGER used_key_is_kept; DELETE FROM used_key";
    shop.raw().execute_batch(sql).unwrap();
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    shop.refuses_a_reset("does not hold which keys its accepted calls were signed with");
}

#[test]
fn a_merchant_gets_no_more_invoices_in_a_day_than_it_may_have() {
    let shop = shop();
    let change = |sql: &str| shop.raw().execute(sql, []).unwrap();
    change("UPDATE merchant SET daily_count_cap = 1");
    shop.accepts(&ask(1, NOW));
    // One that is over counts for the day all the same.
    change("UPDATE invoice SET state = 'EXPIRED'");
    let call = ask(1, NOW);
    shop.refuses(&call, DAILY_INVOICES);
    // The cap is each merchant's own, and the refusal left no row.
    shop.accepts(&ask(2, NOW));
    change("UPDATE merchant SET daily_count_cap = 2");
    shop.accepts(&call);
    change("UPDATE merchant SET daily_count_cap = 1");

    let next_day = NOW + 24 * 60 * 60 * 1000;
    let at = |now: u64| {
        shop.at(now);
        shop.set_tip(Some((TIP, now)));
        ask(1, now)
    };
    shop.refuses(&at(next_day - 1), DAILY_INVOICES);
    shop.accepts(&at(next_day));
    // A clock that was set back forgets none.
    shop.refuses(&at(next_day - 1_000), DAILY_INVOICES);
}

#[test]
fn an_invoice_from_a_clock_that_was_ahead_counts_until_a_day_after_its_time() {
    const HOUR: u64 = 60 * 60 * 1000;
    let mut shop = shop();
    let change = |shop: &Shop, sql: &str| shop.raw().execute(sql, []).unwrap();
    change(&shop, "UPDATE merchant SET daily_count_cap = 3");
    let at = |shop: &Shop, now: u64| {
        shop.at(now);
        shop.set_tip(Some((TIP, now)));
    };
    let ahead = NOW + 10 * 24 * HOUR;
    at(&shop, ahead);
    for _ in 0..3 {
        shop.accepts(&ask(1, ahead));
    }
    // None of them is open, so only the limit of a day is left.
    change(&shop, "UPDATE invoice SET state = 'EXPIRED'");

    at(&shop, NOW);
    for n in [1, 2] {
        shop.write_key(n, &key(n + 10));
    }
    let three = IssuedLater {
        merchant_row: 1,
        invoices: 3,
        latest_ms: ahead as i64,
    };
    assert_eq!(shop.reset().unwrap().later, [three]);
    let from_then = "SELECT count(*) FROM invoice WHERE issued_at_ms = ?1";
    let left: u32 = shop
        .raw()
        .query_row(from_then, [ahead], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 3);
    shop.start();

    for now in [NOW, NOW + 25 * HOUR, ahead, ahead + 24 * HOUR - 1] {
        at(&shop, now);
        shop.refuses(&ask_under(11, 1, now), DAILY_INVOICES);
        shop.accepts(&ask_under(12, 2, now));
        change(&shop, "UPDATE invoice SET state = 'EXPIRED'");
    }
    let day_after = ahead + 24 * HOUR;
    at(&shop, day_after);
    shop.accepts(&ask_under(11, 1, day_after));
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
        let (db, config) = shop.config();
        let bound = Server::bind(address.parse().unwrap(), db, config);
        let refused = matches!(bound, Err(ServerError::NotLoopback(_)));
        assert!(refused, "{address}");
    }
}

/// A call that waited until then could be carried out after its client gave up.
#[tokio::test]
async fn nobody_can_connect_before_the_server_listens() {
    let mut shop = shop();
    shop.running = None;
    let bind = |address: &str, shop: &Shop| {
        let (db, config) = shop.config();
        Server::bind(address.parse().unwrap(), db, config)
    };
    let first = bind("127.0.0.1:0", &shop).unwrap();
    let address = first.address().unwrap();
    // The socket has the address that was looked at.
    assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
    let refused = |address| {
        let error = TcpStream::connect(address).unwrap_err();
        error.kind() == std::io::ErrorKind::ConnectionRefused
    };
    assert!(refused(address));
    drop(first);

    // Nobody else can take the address meanwhile, and a program that has it already is an error.
    let waiting = bind(&address.to_string(), &shop).unwrap();
    assert!(bind_and_listen(address).is_err());
    waiting.listen().unwrap();
    let taken = bind_and_listen(address).unwrap();
    let bound = bind(&address.to_string(), &shop);
    assert!(matches!(bound.map(drop), Err(ServerError::Listen(_))));
    drop(taken);

    let v6 = bind("[::1]:0", &shop).unwrap();
    assert_eq!(v6.address().unwrap().ip(), Ipv6Addr::LOCALHOST);
    v6.listen().unwrap();
}

/// What the last start leaves at the address is a connection that it closed first.
#[tokio::test]
async fn a_new_start_listens_at_the_address_of_the_last_one() {
    let mut shop = shop();
    shop.running = None;
    let last = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = last.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    drop(last.accept().unwrap());
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    drop((client, last));
    let (db, config) = shop.config();
    let server = Server::bind(address, db, config).unwrap();
    server.listen().unwrap();
}

/// As another server of this machine does that starts at the same address.
fn bind_and_listen(address: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_reuseaddr(true).unwrap();
    socket.bind(address)?;
    socket.listen(1)
}

/// The keys were good when they were read, and a call was accepted under them for others since.
#[tokio::test]
async fn the_server_does_not_start_with_keys_that_went_bad_since_they_were_read() {
    let mut shop = shop();
    shop.running = None;
    let (db, config) = shop.config();
    for (n, other) in [(1, 2), (2, 1)] {
        let fingerprint = mac::fingerprint(&mac::Key::from_hex(key(n).as_bytes()).unwrap());
        let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES (?1, ?2, 0)";
        let row = (fingerprint.unwrap().bytes().to_vec(), other);
        shop.raw().execute(sql, row).unwrap();
    }
    let bound = Server::bind("127.0.0.1:0".parse().unwrap(), db, config);
    let said = "these keys may not be used: shop-1 (used by another merchant), \
        shop-2 (used by another merchant)";
    assert_eq!(bound.map(drop).unwrap_err().to_string(), said);
}

#[tokio::test]
async fn a_budget_too_small_for_the_payments_of_one_invoice_is_refused_at_the_start() {
    let mut shop = shop();
    shop.running = None;
    // A merchant has a quarter of it, and one invoice holds 32 payments at most.
    for (burst, is_enough) in [(0, false), (131, false), (132, true)] {
        shop.timing.questions = Limit { burst, every_ms: 1 };
        let (db, config) = shop.config();
        let bound = Server::bind("127.0.0.1:0".parse().unwrap(), db, config);
        assert_eq!(bound.is_ok(), is_enough, "{burst}");
        if let Err(error) = bound {
            assert!(matches!(error, ServerError::Budget(_)), "{error}");
        }
    }
}

#[test]
fn the_keys_are_read_from_a_directory_that_only_the_service_can_change() {
    let mut shop = shop();
    shop.running = None;
    let db = shop.open();
    let load = |dir: &Path| Keys::load(&db, dir).map(drop);
    let dir = shop.keys();
    load(&dir).unwrap();
    for mode in [0o777, 0o770, 0o755, 0o750, 0o711, 0o701, 0o500, 0o1700] {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(load(&dir).is_err(), "{mode:o}");
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    load(&dir).unwrap();

    let link = shop.tmp.path().join("link");
    symlink(&dir, &link).unwrap();
    assert!(load(&link).is_err());
    assert!(load(&dir.join("shop-1")).is_err());
    assert!(load(&shop.tmp.path().join("missing")).is_err());

    // A file is the one that lies there, and never one that its name leads to.
    let elsewhere = shop.tmp.path().join("elsewhere");
    std::fs::rename(dir.join("shop-2"), &elsewhere).unwrap();
    symlink(&elsewhere, dir.join("shop-2")).unwrap();
    assert!(matches!(load(&dir), Err(KeysError::File(id, _)) if id == "shop-2"));
}

#[test]
fn the_keys_of_all_merchants_are_read_or_the_start_fails() {
    let mut shop = shop();
    shop.running = None;
    let db = shop.open();
    let load = || Keys::load(&db, &shop.keys()).map(drop);
    load().unwrap();

    let secret = key(1);
    // Nobody's keys: the second one stands in for that of a key id nobody has.
    let [zeros, ones] = ["0", "1"].map(|digit| digit.repeat(64));
    for text in [
        "",
        "a1",
        &secret.to_uppercase(),
        &format!(" {secret}"),
        &zeros,
        &ones,
    ] {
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
