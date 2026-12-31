//! `POST /v1/verify` and `POST /v1/invoices/read` over HTTP on the loopback address (`spec/v1.md` section 4), with the database on
//! disk, transactions that are built here and are valid on no network, and a chain and a wallet that
//! say what a test sets.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::api::{Config, Keys, Limit, Timing};
use facilitator::db::{Db, Refused, Restored, FILE};
use facilitator::invoice::{self, Invoice};
use merchant_client::api::{INVOICES, READ, VERIFY};
use merchant_client::mac;
use pay_core::invoice::State;
use pay_core::params::TESTNET;
use rusqlite::{Connection, Transaction};
use serde_json::{json, Value};
use zcash_watch::{ChainSource, Found, Place, SourceError};

mod http;
mod world;

use http::{ask_with, key, logged, serve, Answer, Ask, Running, LOG, MANY};
use world::support::{blocks, data_dir, transaction, Feed, Pool, TestTransaction, HEIGHT};
use world::{pay, to, transfer, world, Said, Source, World, AMOUNT};

/// Where the payment is, as the offer says it too.
const NETWORK: &str = "zcash:testnet";
const NOW: u64 = 1_800_000_000_000;
const DIGEST: &str = "0707070707070707070707070707070707070707070707070707070707070707";
const OTHER_DIGEST: &str = "0808080808080808080808080808080808080808080808080808080808080808";
/// A nonce that no invoice has.
const NOBODYS: &str = "AAAAAAAAAAAAAAAAAAAAAA";

/// The last block a payment may be in, and the last tip at which a proof is accepted, of an invoice
/// that was issued at [`HEIGHT`].
const E: u32 = HEIGHT + 132;
const L: u32 = HEIGHT + 152;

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

/// The chain of the server and of the test.
struct Shared(Arc<Source>);

impl ChainSource for Shared {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.0.tip().await
    }

    async fn transaction(&self, txid: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        self.0.transaction(txid).await
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        self.0.mempool().await
    }
}

/// The three merchants of [`world()`], `shop-1` to `shop-3`, and a server.
struct Shop {
    running: Option<Running>,
    world: World,
    chain: Arc<Source>,
    keys: tempfile::TempDir,
    clock: Arc<AtomicU64>,
    timing: Timing,
}

fn shop() -> Shop {
    shop_with(TIMING)
}

fn shop_with(timing: Timing) -> Shop {
    let world = world();
    // No test here is about the limits of a merchant's invoices.
    world.change(
        "UPDATE merchant SET open_cap = 1000000, daily_count_cap = 1000000, \
        daily_value_cap_zat = 1000000000000",
    );
    let keys = tempfile::tempdir().unwrap();
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(keys.path(), mode(0o700)).unwrap();
    for n in 1..=3 {
        let file = keys.path().join(format!("shop-{n}"));
        std::fs::write(&file, key(n)).unwrap();
        std::fs::set_permissions(&file, mode(0o600)).unwrap();
    }
    let chain = Arc::new(Source::of(Feed::of(&blocks(HEIGHT, &[&[]]))));
    let mut shop = Shop {
        running: None,
        world,
        chain,
        keys,
        clock: Arc::new(AtomicU64::new(NOW)),
        timing,
    };
    shop.read_to(HEIGHT + 1);
    shop.start();
    shop
}

impl Shop {
    fn start(&mut self) {
        self.running = None;
        let db = Db::open(&self.world.dir).unwrap();
        let clock = Arc::clone(&self.clock);
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let contract = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
        let config = Config {
            params: TESTNET,
            settlement: FakeSettlement::new(id, contract.parse().unwrap(), 100),
            chain: Shared(Arc::clone(&self.chain)),
            wallet: Said {
                accounts: self.world.said.accounts.clone(),
                ..Said::default()
            },
            keys: Keys::load(&db, self.keys.path()).unwrap(),
            clock: Box::new(move || clock.load(Ordering::SeqCst)),
            timing: self.timing,
        };
        self.running = Some(serve(db, config));
    }

    /// The service is stopped, its database is put back from `backup`, when there is one, the restore
    /// rule is run, and the service starts again.
    fn restored(&mut self, backup: Option<&Path>, now_ms: i64) -> Restored {
        self.running = None;
        let restored = self.world.restored(backup, now_ms);
        self.start();
        restored
    }

    /// The invoice as the restore rule lists it, when payments of `found_zat` were found.
    fn listed(&self, invoice: &Invoice, found_zat: u64) -> Refused {
        Refused {
            row: self.world.id(invoice),
            merchant_row: 1,
            key_id: "shop-1".to_owned(),
            issued_at_ms: i64::try_from(invoice.issued_at_ms).unwrap(),
            refused_at_ms: RESTORED,
            lifetime: invoice.heights.lifetime,
            state: self.world.state(invoice),
            amount_zat: AMOUNT,
            found_zat,
        }
    }

    /// A call that began before the next step, or before the next call, stores this payment of the whole
    /// amount when that one takes the number of its first question.
    fn stores_in_the_first_question(&self, to: &Invoice, paid: &TestTransaction, place: &str) {
        // The next number is of the step or the call itself, and the one after that of its question.
        let sql = "SELECT cast(last_reading AS TEXT) FROM scan";
        let first: i64 = self.world.texts(sql)[0].parse().unwrap();
        let hex: String = paid.txid.iter().map(|b| format!("{b:02x}")).collect();
        self.world.change(&format!(
            "CREATE TRIGGER a_call AFTER UPDATE OF last_reading ON scan WHEN NEW.last_reading = {} \
            BEGIN INSERT INTO payment (invoice_id, txid, value_zat, place, seen_mined, \
            first_seen_decided, reading, tried) VALUES ({}, x'{hex}', {AMOUNT}, '{place}', 0, \
            (SELECT decided_height FROM scan), {first}, {first}); END",
            first + 2,
            self.world.id(to),
        ));
    }

    fn raw(&self) -> Connection {
        Connection::open(self.world.tmp.path().join(FILE)).unwrap()
    }

    /// The chain has its tip at `height`, was read up to there, and that was just now.
    fn read_to(&self, height: u32) {
        let sql = "UPDATE scan SET tip = ?1, scanned_height = ?1, decided_height = ?1, \
            tip_read_at_ms = ?2";
        self.raw().execute(sql, (height, NOW)).unwrap();
    }

    /// An invoice of merchant `n`, issued at [`HEIGHT`].
    fn issue(&mut self, n: usize) -> Invoice {
        self.world.issue(n - 1, HEIGHT)
    }

    /// A transaction that pays the invoice of the first merchant, at this place of the chain.
    fn paid(&mut self, invoice: &Invoice, value_zat: u64, place: Place) -> TestTransaction {
        let transaction = pay(invoice, value_zat);
        self.place(&transaction, place);
        transaction
    }

    /// The chain has the transaction at this place, and the wallet lists it when that is a block.
    ///
    /// The watcher wrote down what the wallet lists and is still to read it: its step is cut there.
    fn place(&mut self, transaction: &TestTransaction, place: Place) {
        self.chain.place(transaction, place);
        if let Place::Mined(height) = place {
            let sql = "SELECT scanned_height FROM scan";
            let scanned = self.raw().query_row(sql, [], |row| row.get(0)).unwrap();
            self.world.scan(scanned);
            self.world.list(transaction, height);
            let first = self.world.said.listed[0].txid;
            wait(self.world.cut_step(first));
        }
    }

    /// Stores `count` payments of the least amount.
    fn stored(&mut self, invoice: &Invoice, count: usize) {
        let sql = "INSERT INTO payment (invoice_id, txid, value_zat, place, seen_mined, \
            first_seen_decided, reading, tried) VALUES (?1, ?2, 1, 'mempool', 0, ?3, 1, 1)";
        let id = self.world.id(invoice);
        for _ in 0..count {
            let payment = self.paid(invoice, 1, Place::Mempool);
            let row = (id, payment.txid, HEIGHT);
            self.raw().execute(sql, row).unwrap();
        }
    }

    fn put(&self, invoice: &Invoice, state: State) {
        let id = self.world.id(invoice);
        if state == State::UnderReview {
            self.world.change(&format!(
                "INSERT INTO review (invoice_id, reason, received_zat, at_tip) \
                VALUES ({id}, 'dropped', 0, {HEIGHT})"
            ));
        }
        for step in way(self.world.state(invoice), state) {
            let sql = format!("UPDATE invoice SET state = '{step}' WHERE id = {id}");
            self.world.change(&sql);
        }
    }

    fn server(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    fn send(&self, ask: &Ask) -> Answer {
        self.server().send(ask)
    }

    #[track_caller]
    fn answer(&self, ask: &Ask) -> Value {
        answer_of(self.server(), ask)
    }

    /// The answer to the first merchant about its invoice.
    #[track_caller]
    fn verify(&self, invoice: &Invoice, txid: Option<&TestTransaction>) -> Value {
        self.answer(&proof(1, &invoice.nonce, txid))
    }

    /// Every invoice with when it was served, and every payment, as they are stored.
    fn rows(&self) -> Vec<String> {
        self.world.texts(
            "SELECT 'invoice ' || id || state || ifnull(served_at_ms, '-') FROM invoice \
            UNION ALL SELECT 'payment ' || id || invoice_id || hex(txid) || place || value_zat \
            FROM payment \
            UNION ALL SELECT 'reported ' || id FROM reported \
            UNION ALL SELECT 'detection ' || hex(txid) FROM detection \
            UNION ALL SELECT 'listed ' || hex(txid) || height FROM listed ORDER BY 1",
        )
    }

    /// Every value of every row, the tables in `except` aside.
    fn everything(&self, except: &[&str]) -> Vec<String> {
        let raw = self.raw();
        let mut rows = Vec::new();
        let tables = "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name";
        for table in self.world.texts(tables) {
            if except.contains(&table.as_str()) {
                continue;
            }
            let mut statement = raw.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = statement.column_count();
            let mut found = statement.query([]).unwrap();
            while let Some(row) = found.next().unwrap() {
                let value = |at| format!("{:?}", row.get_ref(at).unwrap());
                let values: Vec<_> = (0..columns).map(value).collect();
                rows.push(format!("{table} {}", values.join(" ")));
            }
        }
        rows
    }

    /// Stores a payment of the invoice as a reading placed it, and gives its id. No transaction is
    /// built for it: that takes long, and only its row is read.
    fn store(
        &self,
        invoice: &Invoice,
        value_zat: u64,
        place: &str,
        mined: Option<u32>,
    ) -> [u8; 32] {
        let count = "SELECT count(*) FROM payment";
        let stored: u8 = self.raw().query_row(count, [], |row| row.get(0)).unwrap();
        let txid = std::array::from_fn(|at| stored + at as u8);
        let sql = "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, \
            seen_mined, first_seen_decided, reading) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1)";
        let id = self.world.id(invoice);
        let row = (id, txid, value_zat, place, mined, mined.is_some(), HEIGHT);
        self.raw().execute(sql, row).unwrap();
        txid
    }

    /// An invoice of the first merchant in this state, with payments that count and ones that do
    /// not, and the ids of them all.
    fn paid_in_part(&mut self, state: State) -> (Invoice, Vec<[u8; 32]>) {
        let invoice = self.issue(1);
        let payments = vec![
            self.store(&invoice, 30, "mined", Some(E)),
            self.store(&invoice, 4, "mempool", None),
            self.store(&invoice, 500, "mined", Some(E + 1)),
            self.store(&invoice, 6000, "gone", None),
        ];
        self.put(&invoice, state);
        if state == State::UnderReview {
            let id = self.world.id(&invoice);
            for txid in &payments {
                let sql = "INSERT INTO review_tx (invoice_id, txid) VALUES (?1, ?2)";
                self.raw().execute(sql, (id, txid)).unwrap();
            }
        }
        (invoice, payments)
    }

    fn is_served(&self, invoice: &Invoice) -> bool {
        let sql = "SELECT served_at_ms IS NOT NULL FROM invoice WHERE nonce = ?1";
        let served = self.raw();
        let served = served.query_row(sql, [&invoice.nonce], |row| row.get(0));
        served.unwrap()
    }
}

fn wait<T>(work: impl std::future::Future<Output = T>) -> T {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build().unwrap().block_on(work)
}

/// The states from `from` to `to`, by the shortest way that the rules allow.
fn way(from: State, to: State) -> Vec<State> {
    let mut ways = vec![vec![from]];
    let mut at = 0;
    while *ways[at].last().unwrap() != to {
        let way = ways[at].clone();
        for next in State::ALL {
            let is_new = ways.iter().all(|way| way.last() != Some(next));
            if is_new && way.last().unwrap().can_become(*next) {
                ways.push([way.as_slice(), &[*next]].concat());
            }
        }
        at += 1;
    }
    ways[at][1..].to_vec()
}

/// The answer of a call that is not refused.
#[track_caller]
fn answer_of(server: &Running, ask: &Ask) -> Value {
    read_answer(&server.send(ask))
}

#[track_caller]
fn read_answer(answer: &Answer) -> Value {
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.has_the_headers_of_every_answer();
    serde_json::from_str(&answer.body).unwrap()
}

/// The id as wallets and explorers show it, from the library that reads the transactions.
fn shown(transaction: &TestTransaction) -> String {
    zcash_protocol::TxId::from_bytes(transaction.txid).to_string()
}

fn ask_verify(n: u32, body: &Value) -> Ask {
    ask_with(n, NOW, "POST", VERIFY, body.to_string().into_bytes())
}

/// A proof as the proxy of merchant `n` sends it.
fn proof(n: u32, nonce: &str, transaction: Option<&TestTransaction>) -> Ask {
    let mut body = json!({ "nonce": nonce, "request_digest": DIGEST });
    if let Some(transaction) = transaction {
        body["txid"] = json!(shown(transaction));
    }
    ask_verify(n, &body)
}

fn serves(transaction: &TestTransaction) -> Value {
    json!({ "result": "serve", "txid": shown(transaction), "network": NETWORK })
}

fn already_served() -> Value {
    json!({ "result": "already-served" })
}

fn no_valid_nonce() -> Value {
    json!({ "result": "refused", "reason": "no-valid-nonce" })
}

/// The question of merchant `n` for what the payer of `nonce` may see.
fn ask_read(n: u32, nonce: &str) -> Ask {
    let body = json!({ "nonce": nonce }).to_string();
    ask_with(n, NOW, "POST", READ, body.into_bytes())
}

/// What a caller learns, without the values of an offer.
fn result(answer: &Value) -> &str {
    let reason = answer["reason"].as_str();
    reason.unwrap_or_else(|| answer["result"].as_str().unwrap())
}

/// The whole answer as it was sent, without the line that holds the time.
fn bytes(answer: &Answer) -> (u16, Vec<String>, String) {
    let lines = answer
        .head
        .lines()
        .filter(|line| !line.starts_with("date:"));
    let head = lines.map(str::to_owned).collect();
    (answer.status, head, answer.body.clone())
}

#[test]
fn a_mempool_payment_is_served_and_queues_no_payout() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment));
    assert!(shop.is_served(&invoice));
    // Being served changes nothing of when it is paid out: not from this state.
    assert_eq!(shop.world.state(&invoice), State::Seen);
    let settle = "UPDATE invoice SET state = 'SETTLING'";
    assert!(shop.raw().execute(settle, []).is_err());
    assert_eq!(shop.world.payments(), [format!("mempool - {AMOUNT}")]);
}

#[test]
fn an_answer_that_there_is_no_payment_yet_holds_the_offer_of_the_invoice() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.clock.store(NOW + 1_500, Ordering::SeqCst);
    let offer = json!({
        "result": "not-yet",
        "challenge": {
            "scheme": "exact",
            "network": invoice.network,
            "asset": "ZEC",
            "amount": AMOUNT.to_string(),
            "payTo": invoice.address,
            "maxTimeoutSeconds": TESTNET.invoice.max_timeout_secs,
            "extra": { "memoBinding": { "version": 1, "nonce": invoice.nonce } },
        },
        "closes_at_ms": invoice.closes_at_ms,
        "server_time_ms": NOW + 1_500,
    });
    // The clock is long after the time the page stops at, which refuses nothing.
    assert!(invoice.closes_at_ms < NOW);
    assert_eq!(shop.verify(&invoice, None), offer);
    // Without a payment there is nothing to ask the chain for.
    assert!(shop.chain.take_asked().is_empty());

    // The same when the invoice cannot be paid any more: its payment is known, and nobody can say
    // now where it is.
    let payment = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 1));
    shop.put(&invoice, State::Expired);
    assert_eq!(shop.verify(&invoice, Some(&payment)), offer);
    let other = shop.issue(1);
    let payment = shop.paid(&other, AMOUNT, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&other, Some(&payment))), "not-yet");
    assert!(!shop.world.state(&other).is_payable());
    shop.read_to(HEIGHT + 1);
    shop.chain
        .answer(payment.txid, Err(SourceError::Unavailable));
    let answer = shop.verify(&other, None);
    assert_eq!(result(&answer), "not-yet");
    let nonce = &answer["challenge"]["extra"]["memoBinding"]["nonce"];
    assert_eq!(*nonce, json!(other.nonce));
    assert!(!shop.is_served(&other));
}

#[test]
fn values_in_the_proof_do_not_change_what_is_checked() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT - 1, Place::Mined(HEIGHT + 1));
    let named = json!({
        "nonce": invoice.nonce, "request_digest": DIGEST, "txid": shown(&payment),
    });
    // A value that belongs to the invoice has no place in the body.
    for (field, value) in [
        ("amount", json!((AMOUNT - 1).to_string())),
        ("address", json!(invoice.address)),
        ("payTo", json!(invoice.address)),
        ("merchant", json!(1)),
        ("mined_height", json!(HEIGHT)),
    ] {
        let mut body = named.clone();
        body[field] = value;
        shop.send(&ask_verify(1, &body))
            .is((400, r#"{"error":"body"}"#));
    }
    assert!(shop.chain.take_asked().is_empty());
    // The amount is the one of the row, and the offer says it.
    let answer = shop.answer(&ask_verify(1, &named));
    assert_eq!(result(&answer), "not-yet");
    assert_eq!(answer["challenge"]["amount"], json!(AMOUNT.to_string()));
    let rest = shop.paid(&invoice, 1, Place::Mined(HEIGHT + 1));
    // The two are enough together, and the first that was stored is named.
    assert_eq!(shop.verify(&invoice, Some(&rest)), serves(&payment));
}

#[test]
fn a_nonce_is_accepted_at_tip_l_and_refused_at_l_plus_1() {
    let mut shop = shop();
    let (early, late) = (shop.issue(1), shop.issue(1));
    let first = shop.paid(&early, AMOUNT, Place::Mined(E));
    let second = shop.paid(&late, AMOUNT, Place::Mined(E));
    shop.read_to(L);
    assert_eq!(shop.verify(&early, Some(&first)), serves(&first));
    assert_eq!(shop.verify(&early, Some(&first)), already_served());
    shop.read_to(L + 1);
    shop.chain.take_asked();
    assert_eq!(shop.verify(&late, Some(&second)), no_valid_nonce());
    assert_eq!(shop.verify(&early, Some(&first)), no_valid_nonce());
    assert!(!shop.is_served(&late));
    assert!(shop.chain.take_asked().is_empty());
}

#[test]
fn a_nonce_whose_lifetime_ends_while_the_chain_is_asked_is_refused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mined(E));
    shop.read_to(L);
    // It is stored, but with a tip that is old nothing is served.
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    shop.read_to(L);
    // The call asks about another transaction, which the chain does not know.
    let other = pay(&invoice, AMOUNT);
    let answer = while_asked(&shop, &invoice, &other, || shop.read_to(L + 1));
    assert_eq!(answer, no_valid_nonce());
    assert!(!shop.is_served(&invoice));
}

/// The answer to a proof that names `silent`. `then` runs after the chain was asked for it and before
/// the chain answers, however long each of these takes.
fn while_asked(
    shop: &Shop,
    invoice: &Invoice,
    silent: &TestTransaction,
    then: impl FnOnce(),
) -> Value {
    let ask = proof(1, &invoice.nonce, Some(silent));
    read_answer(&sent_while_asked(shop, &ask, silent, then))
}

fn sent_while_asked(
    shop: &Shop,
    ask: &Ask,
    silent: &TestTransaction,
    then: impl FnOnce(),
) -> Answer {
    *shop.chain.silent.lock().unwrap() = Some(silent.txid);
    shop.chain.take_asked();
    let server = shop.server();
    std::thread::scope(|scope| {
        let answer = scope.spawn(|| server.send(ask));
        while !shop.chain.asked.lock().unwrap().contains(&silent.txid) {
            assert!(!answer.is_finished(), "answered without asking the chain");
            std::thread::yield_now();
        }
        then();
        *shop.chain.silent.lock().unwrap() = None;
        answer.join().unwrap()
    })
}

#[test]
fn a_place_that_the_wallet_does_not_agree_with_changes_nothing() {
    let mut shop = shop();
    // The wallet has read that block, and did not find the payment there.
    shop.read_to(HEIGHT + 20);
    let invoice = shop.issue(1);
    let payment = pay(&invoice, AMOUNT);
    let before = shop.rows();
    for scanned in [1, 20] {
        let place = Place::Mined(HEIGHT + scanned);
        shop.chain.place(&payment, place);
        let answer = shop.verify(&invoice, Some(&payment));
        assert_eq!(result(&answer), "not-yet", "{scanned}");
        assert_eq!(shop.world.state(&invoice), State::Created);
        assert_eq!(shop.rows(), before);
    }

    // One that is stored is as one that could not be read: what else is known does not serve.
    shop.chain.place(&payment, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    shop.read_to(HEIGHT + 20);
    let stored = shop.rows();
    shop.chain.place(&payment, Place::Mined(HEIGHT + 1));
    assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Seen);
    assert_eq!(shop.rows(), stored);

    // In a block the wallet has not read yet nothing speaks against it.
    shop.chain.place(&payment, Place::Mined(HEIGHT + 21));
    assert_eq!(shop.verify(&invoice, None), serves(&payment));
    assert_eq!(shop.world.state(&invoice), State::Seen);

    // Where the wallet found it, it counts there and nowhere else.
    let other = shop.issue(1);
    let found = shop.paid(&other, AMOUNT, Place::Mined(HEIGHT + 2));
    shop.chain.place(&found, Place::Mined(HEIGHT + 3));
    assert_eq!(result(&shop.verify(&other, Some(&found))), "not-yet");
    shop.chain.place(&found, Place::Mined(HEIGHT + 2));
    assert_eq!(shop.verify(&other, Some(&found)), serves(&found));
    assert_eq!(shop.world.state(&other), State::Confirmed);
}

#[test]
fn a_payment_the_wallet_lists_is_served_before_the_watcher_has_read_it() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = pay(&invoice, AMOUNT);
    shop.world.mine(&payment, HEIGHT + 1);
    shop.world.scan(HEIGHT + 1);
    // The source has no answer for the watcher, and has one for the call.
    let nothing = Err(SourceError::Unavailable);
    shop.world.source.answer(payment.txid, nothing);
    for _ in 0..2 {
        let outcome = wait(shop.world.step()).unwrap();
        assert_eq!((outcome.applied, outcome.left.len()), (0, 1));
    }
    assert!(shop.world.payments().is_empty());
    shop.chain.place(&payment, Place::Mined(HEIGHT + 1));
    assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment));
}

#[test]
fn a_payment_the_wallet_lists_in_another_block_now_takes_its_invoice_back() {
    let mut shop = shop();
    let deep = |mined| mined + TESTNET.zcash.confirmations - 1;
    let [moved, other] = [1; 2].map(|n| shop.issue(n));
    let payments = [&moved, &other].map(|invoice| pay(invoice, AMOUNT));
    // In two steps, so that the next one asks for the first one first.
    for payment in &payments {
        shop.world.mine(payment, HEIGHT + 1);
        wait(shop.world.step_at(deep(HEIGHT + 1)));
    }
    shop.world.mine(&payments[0], HEIGHT + 2);
    shop.world.mine(&payments[1], HEIGHT + 3);
    shop.world.scan(deep(HEIGHT + 3));
    // The step has written what the wallet lists, and waits for the first transaction.
    wait(shop.world.cut_step(payments[0].txid));
    let states = |shop: &Shop| [&moved, &other].map(|invoice| shop.world.state(invoice));
    assert_eq!(states(&shop), [State::Seen; 2]);

    shop.chain.place(&payments[0], Place::Mined(HEIGHT + 2));
    assert_eq!(shop.verify(&moved, None), serves(&payments[0]));
    assert_eq!(states(&shop), [State::Confirmed, State::Seen]);
    // The block it was in before is not its place any more.
    shop.chain.place(&payments[1], Place::Mined(HEIGHT + 1));
    assert_eq!(result(&shop.verify(&other, None)), "not-yet");
    assert!(!shop.is_served(&other));
}

/// The payment was stored when its block was not scanned yet, by another call. The first call had no
/// payment to read, and waits for its answer while a whole step runs.
#[test]
fn a_payment_the_wallet_did_not_find_is_not_counted_by_a_call_from_before_the_scan() {
    // Whether the payment is the whole amount, and whether the source still answers for it.
    for (whole, answers) in [(true, true), (false, true), (true, false)] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        let [claimed, half] = [if whole { AMOUNT } else { AMOUNT / 2 }, AMOUNT / 2]
            .map(|value_zat| pay(&invoice, value_zat));
        let other = pay(&invoice, AMOUNT);
        for source in [&*shop.chain, &shop.world.source] {
            source.place(&claimed, Place::Mined(HEIGHT + 2));
        }
        // The tip is old, so that the second call serves nothing.
        shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
        *shop.chain.silent.lock().unwrap() = Some(other.txid);
        shop.chain.take_asked();
        let calls = [&other, &claimed].map(|named| proof(1, &invoice.nonce, Some(named)));
        let (server, chain) = (shop.running.as_ref().unwrap(), &shop.chain);
        let world = &mut shop.world;
        let answer = std::thread::scope(|scope| {
            let first = scope.spawn(|| answer_of(server, &calls[0]));
            while !chain.asked.lock().unwrap().contains(&other.txid) {
                std::thread::yield_now();
            }
            assert_eq!(result(&answer_of(server, &calls[1])), "not-yet");
            assert_eq!(world.payments().len(), 1);
            // The wallet scans the block, and the payment is not in it.
            if !whole {
                world.mine(&half, HEIGHT + 3);
            }
            if !answers {
                let answer = Err(SourceError::Unavailable);
                world.source.answer(claimed.txid, answer);
            }
            let done = wait(world.step_at(HEIGHT + 6));
            assert!(done.left.iter().any(|left| left.txid == claimed.txid));
            *chain.silent.lock().unwrap() = None;
            first.join().unwrap()
        });
        assert_eq!(result(&answer), "not-yet", "{whole} {answers}");
        assert!(!shop.is_served(&invoice));
        assert_ne!(shop.world.state(&invoice), State::Confirmed);
    }
}

/// Nothing says yet that the wallet did not find it.
#[test]
fn a_block_is_no_place_of_a_payment_while_the_wallet_scanned_none() {
    // The list can hold what was found before an account made the wallet scan from below again.
    for listed in [false, true] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        let payment = pay(&invoice, AMOUNT);
        shop.world.scan(E + 3);
        shop.world.said.scanned = None;
        shop.world.at_tip = false;
        if listed {
            shop.world.mine(&payment, HEIGHT + 1);
        }
        wait(shop.world.step()).unwrap();
        shop.chain.place(&payment, Place::Mined(HEIGHT + 1));
        let answer = shop.verify(&invoice, Some(&payment));
        assert_eq!(result(&answer), "not-yet", "{listed}");
        assert!(shop.world.payments().is_empty());

        shop.world.mine(&payment, HEIGHT + 1);
        shop.world.at_tip = true;
        wait(shop.world.step_at(E + 3));
        assert_eq!(shop.verify(&invoice, None), serves(&payment));
    }
}

/// One transaction pays two merchants, and the account of one of them was missing when it was applied.
#[test]
fn a_block_is_not_decided_before_its_payment_is_read_for_the_account_that_is_back() {
    for the_other_is_gone in [false, true] {
        let mut shop = shop();
        let (mine, theirs) = (shop.issue(1), shop.issue(3));
        let paid = [to(&mine, 0, 0, AMOUNT), to(&theirs, 1, 0, AMOUNT)];
        let paid = transaction(Pool::Paid, &paid);
        shop.chain.place(&paid, Place::Mined(HEIGHT + 5));
        let account = shop.world.said.accounts.remove(&0).unwrap();
        shop.world.mine(&paid, HEIGHT + 5);
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.state(&mine), State::Created);
        assert_eq!(shop.world.state(&theirs), State::Confirmed);

        shop.world.said.accounts.insert(0, account);
        if the_other_is_gone {
            shop.world.said.accounts.remove(&1);
        }
        wait(shop.world.cut_step(paid.txid));
        let decided = format!("{L} {} {L}", HEIGHT + 4);
        assert_eq!(shop.world.stored(), decided, "{the_other_is_gone}");
        assert_eq!(result(&shop.verify(&mine, None)), "not-yet");
        assert_eq!(shop.world.state(&mine), State::Created);
        wait(shop.world.step()).unwrap();
        assert_eq!(shop.world.state(&mine), State::Confirmed);
    }
}

/// The wallet of the step is another one than the call asked, and does not have the account.
#[test]
fn a_call_closes_no_invoice_by_a_scan_that_ended_after_it_began() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let paid = pay(&invoice, AMOUNT);
    wait(shop.world.step_at(L - 1));
    let other = pay(&invoice, AMOUNT);
    *shop.chain.silent.lock().unwrap() = Some(other.txid);
    shop.chain.take_asked();
    let call = proof(1, &invoice.nonce, Some(&other));
    let (server, chain) = (shop.running.as_ref().unwrap(), &shop.chain);
    let world = &mut shop.world;
    let (answer, account) = std::thread::scope(|scope| {
        let call = scope.spawn(|| answer_of(server, &call));
        while !chain.asked.lock().unwrap().contains(&other.txid) {
            std::thread::yield_now();
        }
        let account = world.said.accounts.remove(&0).unwrap();
        wait(world.step_at(L));
        *chain.silent.lock().unwrap() = None;
        (call.join().unwrap(), account)
    });
    assert_eq!(result(&answer), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Created);

    shop.world.said.accounts.insert(0, account);
    shop.world.mine(&paid, E);
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.state(&invoice), State::Confirmed);
}

/// Such a payment counts only when it is mined, and up to L the wallet's list has none of it.
#[test]
fn a_payment_first_named_after_e_keeps_no_invoice_open_when_it_is_not_read() {
    // The source says a block without it, nothing, or the mempool. In the last case the reading is
    // refused, since the row has another amount. At L the heights of the step are there, and its reading
    // of the invoices is not.
    let block = Some(Place::Mined(HEIGHT + 5));
    for (named_at, place, covered) in [
        (E, block, true),
        (E, None, true),
        (E, Some(Place::Mempool), true),
        (L, block, true),
        (E, block, false),
        (E, Some(Place::Mempool), false),
    ] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        shop.read_to(named_at);
        let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
        assert_eq!(shop.world.payments().len(), 1);
        assert_eq!(shop.world.state(&invoice), State::Created);

        if let Some(place) = place {
            shop.world.source.place(&named, place);
        } else {
            let silent = Err(SourceError::Unavailable);
            shop.world.source.answer(named.txid, silent);
        }
        if place == Some(Place::Mempool) {
            let other = "UPDATE payment SET value_zat = value_zat - 1";
            shop.world.change(other);
        }
        if !covered {
            shop.world.said.accounts.get_mut(&0).unwrap().1 = HEIGHT + 1;
        }
        // One step without it closes nothing.
        let first = if named_at < L { L - 1 } else { L };
        wait(shop.world.step_at(first));
        assert_eq!(shop.world.state(&invoice), State::Created);
        let done = wait(shop.world.step_at(L));
        assert_eq!(done.left.len(), 1);
        let wanted = if covered {
            State::Expired
        } else {
            State::Created
        };
        let case = format!("{named_at} {place:?} {covered}");
        assert_eq!(shop.world.state(&invoice), wanted, "{case}");
        if !covered {
            // The wallet of the call covers the account. It closes nothing, also not by a part.
            shop.chain.answer(named.txid, Err(SourceError::Unavailable));
            assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
            assert_eq!(shop.world.state(&invoice), State::Created, "{case}");
        }
    }
}

/// The source can be silent once, and the wallet can still have the blocks from before a reorganisation.
#[test]
fn a_payment_that_one_step_did_not_read_leaves_its_invoice_open() {
    for (place, report) in [(None, "not_read"), (Some(Place::Mined(E)), "other_place")] {
        for listed in [true, false] {
            let mut shop = shop();
            let invoice = shop.issue(1);
            shop.read_to(E);
            let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
            assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
            match place {
                Some(place) => shop.world.source.place(&named, place),
                None => {
                    let silent = Err(SourceError::Unavailable);
                    shop.world.source.answer(named.txid, silent);
                }
            }
            wait(shop.world.step_at(L));
            assert_eq!(shop.world.state(&invoice), State::Created);

            if listed {
                shop.world.mine(&named, E);
            }
            wait(shop.world.step()).unwrap();
            let state = shop.world.state(&invoice);
            if listed {
                assert_eq!(state, State::Confirmed, "{report}");
            } else {
                assert_eq!(state, State::Expired, "{report}");
                let told = format!("{report} transaction -1 - 1");
                assert_eq!(shop.world.reported(), [told]);
            }
        }
    }
}

/// Each step has time for one question.
#[test]
fn an_invoice_that_waits_for_its_turn_after_l_is_not_closed_without_it() {
    let mut shop = shop();
    let invoices = [(); 2].map(|()| shop.issue(1));
    shop.read_to(E);
    let named = invoices.each_ref().map(|invoice| {
        let named = shop.paid(invoice, AMOUNT, Place::Mempool);
        assert_eq!(result(&shop.verify(invoice, Some(&named))), "not-yet");
        named.txid
    });
    shop.world.source.mute.lock().unwrap().extend(named);
    shop.world.listed = Some(Duration::from_secs(1));
    shop.world.limit = Duration::from_secs(2);
    let (created, expired) = (State::Created, State::Expired);
    for (asked, states) in [
        (0, [created, created]),
        (1, [created, created]),
        (0, [expired, created]),
        (1, [expired, expired]),
    ] {
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.source.take_asked(), [named[asked]]);
        let now = invoices.each_ref().map(|invoice| shop.world.state(invoice));
        assert_eq!(now, states);
    }
}

#[test]
fn an_invoice_whose_payments_need_more_than_a_step_is_closed() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    let named = [1, 2].map(|value| {
        let named = shop.paid(&invoice, value, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
        named.txid
    });
    shop.world.source.mute.lock().unwrap().extend(named);
    shop.world.listed = Some(Duration::from_secs(1));
    shop.world.limit = Duration::from_secs(2);
    for state in [State::Created, State::Expired] {
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.source.take_asked(), [named[0]]);
        assert_eq!(shop.world.state(&invoice), state);
    }
}

/// The step before L gets an answer, and the database fails where it is stored.
#[test]
fn an_answer_that_could_not_be_stored_is_not_a_missing_one() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
    shop.world.source.place(&named, Place::Mempool);
    shop.world.change(
        "CREATE TRIGGER broken BEFORE INSERT ON payment BEGIN SELECT RAISE(ABORT, 'broken'); END",
    );
    shop.world.scan(L - 1);
    assert!(wait(shop.world.step()).is_err());
    shop.world.change("DROP TRIGGER broken");

    let silent = Err(SourceError::Unavailable);
    shop.world.source.answer(named.txid, silent);
    for state in [State::Created, State::Expired] {
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.state(&invoice), state);
    }
}

/// A call took its number before the step did, and stores a payment after the step made its list.
#[test]
fn a_payment_that_a_call_stores_while_a_step_reads_is_asked_for_before_the_invoice_is_closed() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    let named = shop.paid(&invoice, 1, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
    let second = pay(&invoice, AMOUNT);
    for one in [&named, &second] {
        shop.world.source.place(one, Place::Mempool);
    }
    shop.stores_in_the_first_question(&invoice, &second, "mempool");
    shop.world.source.take_asked();
    wait(shop.world.step_at(L));
    assert_eq!(shop.world.source.take_asked(), [named.txid]);
    assert_eq!(shop.world.payments().len(), 2);
    assert_eq!(shop.world.state(&invoice), State::Created);
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.source.take_asked(), [named.txid, second.txid]);
    assert_eq!(shop.world.state(&invoice), State::Expired);
}

/// The call read it in no block and not in the mempool, where it is back when the step reads the other one.
#[test]
fn a_payment_that_a_call_stores_while_a_step_reads_is_asked_for_before_a_review() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let small = shop.paid(&invoice, 1, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&small))), "not-yet");
    let whole = pay(&invoice, AMOUNT);
    shop.world.source.answer(small.txid, Ok(None));
    shop.world.source.place(&whole, Place::Mempool);
    shop.stores_in_the_first_question(&invoice, &whole, "not_on_chain");
    shop.world.source.take_asked();
    wait(shop.world.step_at(HEIGHT + 1));
    assert_eq!(shop.world.source.take_asked(), [small.txid]);
    assert_eq!(shop.world.payments().len(), 2);
    assert_eq!(shop.world.state(&invoice), State::Underpaid);
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.source.take_asked(), [small.txid, whole.txid]);
    assert_eq!(shop.world.state(&invoice), State::Seen);
}

/// The same between two calls, whether the second one names another payment or not.
#[test]
fn a_payment_that_another_call_stores_while_a_call_reads_is_asked_for_before_a_review() {
    for names_one in [false, true] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        let small = shop.paid(&invoice, 1, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&small))), "not-yet");
        let whole = shop.paid(&invoice, AMOUNT, Place::Mempool);
        let other = shop.paid(&invoice, 2, Place::Mempool);
        shop.chain.answer(small.txid, Ok(None));
        shop.stores_in_the_first_question(&invoice, &whole, "not_on_chain");
        let named = names_one.then_some(&other);
        assert_eq!(
            result(&shop.verify(&invoice, named)),
            "not-yet",
            "{names_one}"
        );
        assert_eq!(shop.world.state(&invoice), State::Underpaid);
        assert_eq!(result(&shop.verify(&invoice, named)), "serve");
        assert_eq!(shop.world.state(&invoice), State::Seen);
    }
}

/// Another call finds that the payment is gone, and this one gets no answer for it, whether it names
/// another payment or not.
#[test]
fn a_call_without_an_answer_does_not_take_the_one_of_another_call_for_its_own() {
    for names_one in [false, true] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        let small = shop.paid(&invoice, 1, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&small))), "not-yet");
        let other = shop.paid(&invoice, 2, Place::Mempool);
        // The next number is of the call itself, and the one after that of its question.
        let sql = "SELECT cast(last_reading AS TEXT) FROM scan";
        let last: i64 = shop.world.texts(sql)[0].parse().unwrap();
        shop.world.change(&format!(
            "CREATE TRIGGER a_call AFTER UPDATE OF last_reading ON scan WHEN NEW.last_reading = {} \
            BEGIN UPDATE payment SET reading = NEW.last_reading, place = 'gone'; END",
            last + 2
        ));
        let silent = Err(SourceError::Unavailable);
        shop.chain.answer(small.txid, silent);
        let named = names_one.then_some(&other);
        let answer = shop.verify(&invoice, named);
        assert_eq!(result(&answer), "not-yet", "{names_one}");
        assert_eq!(shop.world.texts("SELECT place FROM payment"), ["gone"]);
        assert_eq!(shop.world.state(&invoice), State::Underpaid);
    }
}

/// A call from before the last reading ends between two steps that get no answer.
#[test]
fn an_older_answer_takes_no_miss_back() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    let old = invoice::begin_reading(&shop.world.db).unwrap();
    let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
    let silent = Err(SourceError::Unavailable);
    shop.world.source.answer(named.txid, silent);
    wait(shop.world.step_at(L));
    assert_eq!(shop.world.state(&invoice), State::Created);

    let (chain, said) = (&*shop.chain, &shop.world.said);
    let read = invoice::read_transaction(chain, said, 0, &named.txid, old, L);
    let reading = wait(read).unwrap();
    let apply =
        |tx: &Transaction<'_>| invoice::step_back(tx, &TESTNET, &invoice.nonce, old, &[reading]);
    shop.world.db.write(apply).unwrap();
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.state(&invoice), State::Expired);
}

/// One payment is gone, which is a reason for a review at any height, and no one can read the other one.
#[test]
fn a_call_that_cannot_read_a_payment_brings_its_invoice_to_no_review() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let paid = [1, 2].map(|value| {
        let paid = shop.paid(&invoice, value, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&paid))), "not-yet");
        paid.txid
    });
    assert_eq!(shop.world.state(&invoice), State::Underpaid);
    let silent = || Err(SourceError::Unavailable);
    shop.world.source.answer(paid[0], Ok(None));
    shop.world.source.answer(paid[1], silent());
    wait(shop.world.step_at(HEIGHT + 2));
    shop.world.source.answer(paid[0], silent());
    for height in [3, 4] {
        wait(shop.world.step_at(HEIGHT + height));
    }
    // The steps left it as it was, so it is the call that is looked at below.
    assert_eq!(shop.world.state(&invoice), State::Underpaid);
    for txid in paid {
        shop.chain.answer(txid, silent());
    }
    assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Underpaid);
}

/// None of the readings is stored then, so each of the payments was missed.
#[test]
fn payments_that_are_refused_together_keep_no_invoice_open() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    for value in 1..=3 {
        let named = shop.paid(&invoice, value, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
        shop.world.source.place(&named, Place::Mempool);
    }
    let other = "UPDATE payment SET value_zat = 9 WHERE value_zat = 2";
    shop.world.change(other);
    for state in [State::Created, State::Expired] {
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.state(&invoice), state);
    }
}

/// The stored rows add up to more than a number can hold, so what is stored is refused too.
#[test]
fn payments_that_are_refused_as_they_are_stored_count_no_miss() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    for value in 1..=3 {
        let named = shop.paid(&invoice, value, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
        shop.world.source.place(&named, Place::Mempool);
    }
    let most = i64::MAX;
    shop.world
        .change(&format!("UPDATE payment SET value_zat = {most}"));
    for height in [L, L + 1, L + 2] {
        wait(shop.world.step_at(height));
        assert_eq!(shop.world.state(&invoice), State::Underpaid);
        let missed = "SELECT cast(missed AS TEXT) FROM payment";
        assert_eq!(shop.world.texts(missed), ["0"; 3]);
    }
}

/// A call at L can read what the steps could not. After L none is taken.
#[test]
fn a_call_after_l_does_not_keep_an_invoice_open() {
    for (tip, after_the_call) in [(L, State::Created), (L + 1, State::Expired)] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        shop.read_to(E);
        let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");
        let silent = Err(SourceError::Unavailable);
        shop.world.source.answer(named.txid, silent);
        wait(shop.world.step_at(tip));
        assert_eq!(shop.world.state(&invoice), State::Created);
        shop.verify(&invoice, Some(&named));
        wait(shop.world.step()).unwrap();
        assert_eq!(shop.world.state(&invoice), after_the_call, "{tip}");
        wait(shop.world.step()).unwrap();
        assert_eq!(shop.world.state(&invoice), State::Expired, "{tip}");
    }
}

/// A call finds a payment in a block above E that the wallet did not scan yet. The wallet never lists
/// it, and the source goes on to say that block.
#[test]
fn a_late_payment_that_is_never_read_again_brings_its_invoice_to_a_review() {
    for state in [State::Created, State::Underpaid, State::Seen] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        if state == State::Underpaid {
            let small = shop.paid(&invoice, 1, Place::Mined(HEIGHT + 2));
            shop.world.source.place(&small, Place::Mined(HEIGHT + 2));
            assert_eq!(result(&shop.verify(&invoice, Some(&small))), "not-yet");
        }
        if state == State::Seen {
            let first = shop.paid(&invoice, AMOUNT, Place::Mempool);
            shop.world.source.place(&first, Place::Mempool);
            assert_eq!(result(&shop.verify(&invoice, Some(&first))), "serve");
        }
        let late = pay(&invoice, AMOUNT);
        shop.world.source.place(&late, Place::Mined(E + 5));
        if state == State::Seen {
            // An invoice that was served takes no more calls, so this one is stored as a call would.
            let sql = "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, seen_mined, \
                first_seen_decided, reading, tried) VALUES (?1, ?2, ?3, 'mined', ?4, 1, ?5, 1, 1)";
            let row = (shop.world.id(&invoice), late.txid, AMOUNT, E + 5, E - 1);
            shop.raw().execute(sql, row).unwrap();
        } else {
            shop.read_to(E - 1);
            shop.world
                .change(&format!("UPDATE scan SET tip = {}", E + 6));
            shop.chain.place(&late, Place::Mined(E + 5));
            assert_eq!(result(&shop.verify(&invoice, Some(&late))), "not-yet");
        }
        assert_eq!(shop.world.state(&invoice), state);

        wait(shop.world.step_at(L));
        assert_eq!(shop.world.state(&invoice), state);
        wait(shop.world.step()).unwrap();
        assert_eq!(shop.world.state(&invoice), State::UnderReview, "{state}");
        let review =
            "SELECT reason || ' ' || count(*) FROM review JOIN review_tx USING (invoice_id)";
        let payments = shop.world.payments().len();
        assert_eq!(shop.world.texts(review), [format!("late {payments}")]);

        // The wallet finds one in time after all.
        shop.world.mine(&pay(&invoice, AMOUNT), E);
        wait(shop.world.step()).unwrap();
        assert_eq!(shop.world.state(&invoice), State::Confirmed, "{state}");
    }
}

/// The first write of the step puts the decided height below E again, so a payment that is first named
/// then counts as found although it is too late.
#[test]
fn a_late_payment_named_while_a_step_reads_is_reviewed_and_one_in_time_still_counts() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let moved = transaction(Pool::Paid, &[transfer("no invoice", 0, 0, 1)]);
    shop.world.mine(&moved, HEIGHT + 2);
    wait(shop.world.step_at(E));
    shop.world.mine(&moved, E - 1);
    wait(shop.world.cut_step(moved.txid));
    assert_eq!(shop.world.stored(), format!("{E} {} {E}", E - 2));

    let late = shop.paid(&invoice, AMOUNT, Place::Mempool);
    shop.world.source.place(&late, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&late))), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Seen);
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.state(&invoice), State::UnderReview);

    shop.world.mine(&pay(&invoice, AMOUNT), E);
    wait(shop.world.step_at(L));
    assert_eq!(shop.world.state(&invoice), State::Confirmed);
}

#[test]
fn a_payment_in_time_that_is_listed_and_not_read_keeps_its_invoice_open() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    shop.read_to(E);
    let named = shop.paid(&invoice, AMOUNT, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&named))), "not-yet");

    // The chain went back, and the payment is in the block E of the new one.
    shop.world.mine(&named, E);
    let silent = Err(SourceError::Unavailable);
    shop.world.source.answer(named.txid, silent);
    wait(shop.world.step_at(L));
    assert_eq!(shop.world.state(&invoice), State::Created);
    shop.world.source.place(&named, Place::Mined(E));
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.state(&invoice), State::Confirmed);
}

#[test]
fn a_proof_for_another_request_is_refused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 1));
    let mut body = json!({
        "nonce": invoice.nonce, "request_digest": OTHER_DIGEST, "txid": shown(&payment),
    });
    let before = shop.rows();
    assert_eq!(shop.answer(&ask_verify(1, &body)), no_valid_nonce());
    assert_eq!(shop.rows(), before);
    assert!(shop.chain.take_asked().is_empty());
    body["request_digest"] = json!(DIGEST);
    assert_eq!(shop.answer(&ask_verify(1, &body)), serves(&payment));
}

#[test]
fn a_proof_without_a_nonce_is_refused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 1));
    let before = shop.rows();
    let txid = shown(&payment);
    for body in [
        json!({ "request_digest": DIGEST, "txid": txid }),
        json!({ "nonce": null, "request_digest": DIGEST, "txid": txid }),
        json!({ "nonce": "", "request_digest": DIGEST, "txid": txid }),
        json!({ "nonce": txid.clone() + "0", "request_digest": DIGEST }),
        // An id that is none is refused the same for a nonce that is good and one that is not.
        json!({ "nonce": invoice.nonce, "request_digest": DIGEST, "txid": "00" }),
        json!({ "nonce": NOBODYS, "request_digest": DIGEST, "txid": "00" }),
    ] {
        shop.send(&ask_verify(1, &body))
            .is((400, r#"{"error":"body"}"#));
    }
    let unknown = shop.answer(&proof(1, NOBODYS, Some(&payment)));
    assert_eq!(unknown, no_valid_nonce());
    assert_eq!(shop.rows(), before);
    assert!(shop.chain.take_asked().is_empty());
}

#[test]
fn another_merchants_key_or_address_is_refused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 1));
    // The second merchant has the same account. Neither it nor the third is told anything.
    for n in [2, 3] {
        let answer = shop.answer(&proof(n, &invoice.nonce, Some(&payment)));
        assert_eq!(answer, no_valid_nonce());
    }
    // Somebody who has the whole proof, and no key.
    let mut unsigned = proof(1, &invoice.nonce, Some(&payment));
    unsigned.headers.clear();
    shop.send(&unsigned).is((401, r#"{"error":"not-signed"}"#));
    assert!(shop.chain.take_asked().is_empty());
    assert!(!shop.is_served(&invoice));

    // The right memo to the address of another merchant, of the same account and of another one.
    let second = shop.issue(1);
    for (account, position) in [(0, 1), (1, 0)] {
        let elsewhere = to(&second, account, position, AMOUNT);
        let elsewhere = transaction(Pool::Paid, &[elsewhere]);
        shop.place(&elsewhere, Place::Mined(HEIGHT + 1));
        assert_eq!(result(&shop.verify(&second, Some(&elsewhere))), "not-yet");
    }
    assert!(shop.world.payments().is_empty());
    // The invoice is still good for its own merchant.
    assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment));
}

#[test]
fn every_case_without_a_valid_nonce_gets_the_same_bytes() {
    let mut shop = shop();
    let nobodys = bytes(&shop.send(&proof(1, NOBODYS, None)));
    assert_eq!(nobodys.0, 200);
    let refused: Value = serde_json::from_str(&nobodys.2).unwrap();
    assert_eq!(refused, no_valid_nonce());

    let mut invoices = Vec::new();
    for state in [
        None,
        Some(State::Created),
        Some(State::UnderReview),
        Some(State::Expired),
        Some(State::Settled),
    ] {
        let invoice = shop.issue(1);
        let payment = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 1));
        match state {
            Some(state) => shop.put(&invoice, state),
            None => assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment)),
        }
        invoices.push((invoice, payment));
    }
    let strange = pay(&invoices[0].0, AMOUNT);
    shop.chain.take_asked();
    let before = shop.rows();
    for (invoice, payment) in &invoices {
        for transaction in [None, Some(payment), Some(&strange)] {
            let mut other_request = json!({
                "nonce": invoice.nonce, "request_digest": OTHER_DIGEST,
            });
            if let Some(transaction) = transaction {
                other_request["txid"] = json!(shown(transaction));
            }
            for ask in [
                ask_verify(1, &other_request),
                proof(2, &invoice.nonce, transaction),
                proof(3, &invoice.nonce, transaction),
            ] {
                assert_eq!(bytes(&shop.send(&ask)), nobodys);
            }
            shop.read_to(L + 1);
            let too_late = proof(1, &invoice.nonce, transaction);
            assert_eq!(bytes(&shop.send(&too_late)), nobodys);
            shop.read_to(HEIGHT + 1);
        }
    }
    assert_eq!(shop.rows(), before);
    assert!(shop.chain.take_asked().is_empty(), "the chain was asked");

    // Without a tip the lifetime of none can be told, and each gets the same again.
    shop.world
        .change("UPDATE scan SET tip = NULL, tip_read_at_ms = NULL");
    for nonce in [NOBODYS, &invoices[0].0.nonce, &invoices[1].0.nonce] {
        let answer = shop.send(&proof(1, nonce, None));
        answer.is((503, r#"{"error":"chain-tip"}"#));
    }
}

#[test]
fn a_txid_that_does_not_pay_the_invoice_changes_no_answer() {
    let mut shop = shop();
    let another = shop.issue(1);
    let of_the_third = shop.issue(3);
    let invoice = shop.issue(1);

    let mined = Place::Mined(HEIGHT + 1);
    let pays_another = shop.paid(&another, AMOUNT, mined);
    let to_the_third = to(&of_the_third, 1, 0, AMOUNT);
    let to_the_third = transaction(Pool::Paid, &[to_the_third]);
    shop.place(&to_the_third, mined);
    let no_memo = transaction(Pool::Paid, &[transfer("a gift", 0, 0, AMOUNT)]);
    shop.place(&no_memo, mined);
    // Each of these would pay the invoice.
    let unknown = pay(&invoice, AMOUNT);
    let refused = pay(&invoice, AMOUNT);
    shop.chain
        .answer(refused.txid, Err(SourceError::Unavailable));
    let oversize = pay(&invoice, AMOUNT);
    shop.chain.answer(oversize.txid, Err(SourceError::TooMuch));
    let other_bytes = pay(&invoice, AMOUNT);
    let bytes = unknown.bytes.clone();
    let place = Place::Mempool;
    let found = Found { bytes, place };
    shop.chain.answer(other_bytes.txid, Ok(Some(found)));
    let named = [
        ("pays another invoice", pays_another),
        ("pays another merchant", to_the_third),
        ("pays no invoice", no_memo),
        ("unknown", unknown),
        ("refused", refused),
        ("oversize", oversize),
        ("other bytes", other_bytes),
    ];

    let plain = shop.verify(&invoice, None);
    assert_eq!(result(&plain), "not-yet");
    let before = shop.rows();
    for (why, transaction) in &named {
        shop.chain.take_asked();
        let answer = shop.verify(&invoice, Some(transaction));
        assert_eq!(answer, plain, "{why}");
        assert_eq!(shop.chain.take_asked(), [transaction.txid], "{why}");
        assert_eq!(shop.rows(), before, "{why}");
    }

    // Once more for invoices that are paid, whose answer is the same with each of them.
    for (why, transaction) in &named {
        let paid = shop.issue(1);
        let payment = shop.paid(&paid, AMOUNT, mined);
        shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
        assert_eq!(result(&shop.verify(&paid, Some(&payment))), "not-yet");
        shop.read_to(HEIGHT + 1);
        let before = shop.world.payments();
        let answer = shop.verify(&paid, Some(transaction));
        assert_eq!(answer, serves(&payment), "{why}");
        assert_eq!(shop.world.payments(), before, "{why}");
    }
    for other in [&another, &of_the_third, &invoice] {
        assert!(!shop.is_served(other));
        assert_eq!(shop.world.state(other), State::Created);
    }
}

#[test]
fn a_transaction_that_is_not_answered_in_time_is_as_if_not_named() {
    // Half of this passes in the call. The other half is for the rest of it.
    let mut shop = shop_with(Timing {
        deadline: Duration::from_secs(8),
        ..TIMING
    });
    let invoice = shop.issue(1);
    let silent = pay(&invoice, AMOUNT);
    *shop.chain.silent.lock().unwrap() = Some(silent.txid);
    let plain = shop.verify(&invoice, None);
    let before = shop.rows();
    assert_eq!(shop.verify(&invoice, Some(&silent)), plain);
    assert_eq!(shop.chain.take_asked(), [silent.txid]);
    assert_eq!(shop.rows(), before);
}

#[test]
fn a_failed_check_leaves_the_nonce_unused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let little = shop.paid(&invoice, 1, Place::Mempool);
    let whole = pay(&invoice, AMOUNT);
    let mut other_request = json!({ "nonce": invoice.nonce, "request_digest": OTHER_DIGEST });
    for transaction in [None, Some(&little), Some(&whole)] {
        assert_eq!(result(&shop.verify(&invoice, transaction)), "not-yet");
        let other_key = proof(2, &invoice.nonce, transaction);
        assert_eq!(shop.answer(&other_key), no_valid_nonce());
        other_request["txid"] = json!(transaction.map(shown));
        let other_request = ask_verify(1, &other_request);
        assert_eq!(shop.answer(&other_request), no_valid_nonce());
        assert!(!shop.is_served(&invoice));
    }
    shop.place(&whole, Place::Mempool);
    // The two count together, and the little one was stored first.
    assert_eq!(shop.verify(&invoice, Some(&whole)), serves(&little));
}

#[test]
fn two_requests_with_one_nonce_are_served_once() {
    let mut shop = shop();
    for _ in 0..5 {
        let invoice = shop.issue(1);
        let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
        let server = shop.server();
        let asks: [Ask; 8] = std::array::from_fn(|_| proof(1, &invoice.nonce, Some(&payment)));
        let answers: Vec<Value> = std::thread::scope(|scope| {
            let calls = asks
                .iter()
                .map(|ask| scope.spawn(|| answer_of(server, ask)));
            let calls: Vec<_> = calls.collect();
            calls.into_iter().map(|call| call.join().unwrap()).collect()
        });
        let served = answers.iter().filter(|a| **a == serves(&payment)).count();
        let again = answers.iter().filter(|a| **a == already_served()).count();
        assert_eq!((served, again), (1, 7));
    }

    // Another server on the same database, and one after a restart.
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let first = shop.running.take();
    shop.start();
    let calls = [first.as_ref().unwrap(), shop.server()];
    let calls = calls.map(|server| (server, proof(1, &invoice.nonce, Some(&payment))));
    let answers = std::thread::scope(|scope| {
        let calls = calls.each_ref();
        let calls = calls.map(|(server, ask)| scope.spawn(|| answer_of(server, ask)));
        calls.map(|call| call.join().unwrap())
    });
    let served = answers.iter().filter(|a| **a == serves(&payment)).count();
    assert_eq!(served, 1, "{answers:?}");
    drop(first);
    shop.start();
    shop.chain.take_asked();
    assert_eq!(shop.verify(&invoice, Some(&payment)), already_served());
    // Nothing is read for an invoice that was served.
    assert!(shop.chain.take_asked().is_empty());
}

#[test]
fn an_invoice_served_while_a_call_asks_the_chain_is_already_served() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let answer = while_asked(&shop, &invoice, &payment, || {
        shop.world.change("UPDATE invoice SET served_at_ms = 1");
        // So the call has found nothing that it could serve.
        shop.chain.answer(payment.txid, Ok(None));
    });
    assert_eq!(answer, already_served());
}

#[test]
fn a_chain_that_does_not_answer_leaves_the_time_to_serve_without_it() {
    let mut shop = shop_with(Timing {
        deadline: Duration::from_secs(4),
        ..TIMING
    });
    let invoice = shop.issue(1);
    let little = shop.paid(&invoice, 1, Place::Mempool);
    let whole = shop.paid(&invoice, AMOUNT, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    for payment in [&little, &whole] {
        assert_eq!(result(&shop.verify(&invoice, Some(payment))), "not-yet");
    }
    shop.read_to(HEIGHT + 1);
    // Named, and never answered for.
    let silent = pay(&invoice, AMOUNT);
    *shop.chain.silent.lock().unwrap() = Some(silent.txid);
    assert_eq!(shop.verify(&invoice, Some(&silent)), serves(&little));
}

#[test]
fn nothing_is_served_after_the_time_of_the_call() {
    let mut shop = shop_with(Timing {
        deadline: Duration::from_secs(2),
        ..TIMING
    });
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let raw = shop.raw();
    let answer = while_asked(&shop, &invoice, &payment, || {
        raw.execute_batch("BEGIN IMMEDIATE").unwrap();
        // The payment is found, and the time is over before it can be stored.
        *shop.chain.silent.lock().unwrap() = None;
        std::thread::sleep(Duration::from_millis(2_100));
        raw.execute_batch("ROLLBACK").unwrap();
    });
    assert_eq!(result(&answer), "not-yet");
    assert!(!shop.is_served(&invoice));
    assert!(shop.world.payments().is_empty());
}

#[test]
fn a_call_that_asked_the_chain_waits_for_another_no_longer_than_its_time() {
    let mut shop = shop_with(Timing {
        deadline: Duration::from_secs(2),
        ..TIMING
    });
    let [invoice, other] = [1; 2].map(|n| shop.issue(n));
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let raw = shop.raw();
    let next = proof(1, &other.nonce, None);
    let server = shop.server();
    std::thread::scope(|scope| {
        let mut second = None;
        let answer = while_asked(&shop, &invoice, &payment, || {
            raw.execute_batch("BEGIN IMMEDIATE").unwrap();
            // This one has the server's connection and waits for the other writer.
            second = Some(scope.spawn(|| server.send(&next)));
            std::thread::sleep(Duration::from_millis(200));
        });
        assert_eq!(result(&answer), "not-yet");
        let second = second.unwrap();
        assert!(!second.is_finished(), "it waited longer than its own time");
        raw.execute_batch("ROLLBACK").unwrap();
        second.join().unwrap();
    });
}

#[test]
fn a_stored_payment_that_cannot_be_read_serves_nothing() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let half = AMOUNT / 2;
    let first = shop.paid(&invoice, half, Place::Mempool);
    let second = shop.paid(&invoice, half, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    for payment in [&first, &second] {
        assert_eq!(result(&shop.verify(&invoice, Some(payment))), "not-yet");
    }
    shop.read_to(HEIGHT + 1);
    let refused = Err(SourceError::Unavailable);
    shop.chain.answer(second.txid, refused);
    // The one that is named waits as well: the answer is the one without it.
    let third = shop.paid(&invoice, AMOUNT, Place::Mempool);
    for named in [None, Some(&third)] {
        assert_eq!(result(&shop.verify(&invoice, named)), "not-yet");
        assert_eq!(shop.world.payments().len(), 2);
    }
    shop.place(&second, Place::Mempool);
    assert_eq!(shop.verify(&invoice, Some(&third)), serves(&first));

    // Those that could be read are enough without it.
    let other = shop.issue(1);
    let whole = shop.paid(&other, AMOUNT, Place::Mempool);
    let more = shop.paid(&other, 1, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    for payment in [&more, &whole] {
        assert_eq!(result(&shop.verify(&other, Some(payment))), "not-yet");
    }
    shop.read_to(HEIGHT + 1);
    shop.chain.answer(more.txid, Err(SourceError::Unavailable));
    assert_eq!(shop.verify(&other, None), serves(&whole));
}

/// Every state, served or not, with a payment in a block, one in the mempool or none, at the tips
/// where something ends.
#[test]
fn what_is_answered_follows_from_the_state_the_payment_and_the_tip() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Payment {
        No,
        Waiting,
        InABlock,
    }
    let mut shop = shop();
    for (tip, payment, was_served, state) in [E - 1, E, L, L + 1]
        .into_iter()
        .flat_map(|tip| [Payment::No, Payment::Waiting, Payment::InABlock].map(|p| (tip, p)))
        .flat_map(|(tip, p)| [false, true].map(|served| (tip, p, served)))
        .flat_map(|(tip, p, served)| State::ALL.iter().map(move |s| (tip, p, served, *s)))
    {
        let invoice = shop.issue(1);
        let place = match payment {
            Payment::No => None,
            Payment::Waiting => Some(Place::Mempool),
            Payment::InABlock => Some(Place::Mined(E - 1)),
        };
        let transaction = place.map(|place| shop.paid(&invoice, AMOUNT, place));
        shop.put(&invoice, state);
        if was_served {
            let id = shop.world.id(&invoice);
            let sql = format!("UPDATE invoice SET served_at_ms = 5 WHERE id = {id}");
            shop.world.change(&sql);
        }
        shop.read_to(tip);

        let counts = match payment {
            Payment::No => false,
            // One that is first found when its last block has passed is as good as none.
            Payment::Waiting => tip < E,
            Payment::InABlock => true,
        };
        let wanted = match state {
            _ if tip > L => "no-valid-nonce",
            _ if was_served => "already-served",
            // No payment that comes now makes it payable again.
            State::Expired => "not-yet",
            _ if counts => "serve",
            State::UnderReview => "under-review",
            _ => "not-yet",
        };
        let answer = shop.verify(&invoice, transaction.as_ref());
        let case = format!("{state} {payment:?} at {tip}, served: {was_served}");
        assert_eq!(result(&answer), wanted, "{case}");
        assert_eq!(
            shop.is_served(&invoice),
            was_served || wanted == "serve",
            "{case}"
        );
    }
}

#[test]
fn a_stored_payment_is_read_again_before_it_serves() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let first = shop.paid(&invoice, AMOUNT, Place::Mempool);
    // Found, and not served: how far the chain is was read too long ago.
    shop.clock.store(NOW + 30_000, Ordering::SeqCst);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&invoice, Some(&first))), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Seen);
    shop.read_to(HEIGHT + 2);

    // It is gone since, or cannot be read: what the row says is no reason to serve.
    let mut same = proof(1, &invoice.nonce, None);
    for (answer, wanted) in [
        (Err(SourceError::Unavailable), "not-yet"),
        (Ok(None), "under-review"),
    ] {
        shop.chain.answer(first.txid, answer);
        shop.chain.take_asked();
        assert_eq!(result(&shop.answer(&same)), wanted);
        assert_eq!(shop.chain.take_asked(), [first.txid]);
        same = proof(1, &invoice.nonce, None);
    }
    assert!(!shop.is_served(&invoice));

    // It is back, and the proof names another one: the first that was stored is the one named.
    shop.place(&first, Place::Mined(HEIGHT + 2));
    let second = shop.paid(&invoice, AMOUNT, Place::Mined(HEIGHT + 2));
    assert_eq!(shop.verify(&invoice, Some(&second)), serves(&first));
}

#[test]
fn the_transactions_that_proofs_name_are_read_only_so_often() {
    let named = |shop: &Shop, invoice: &Invoice| {
        shop.chain.take_asked();
        assert_eq!(
            result(&shop.verify(invoice, Some(&pay(invoice, 1)))),
            "not-yet"
        );
        shop.chain.take_asked().len()
    };
    let mut of_invoice = shop_with(Timing {
        named_per_invoice: TWO,
        ..TIMING
    });
    let (one, other) = (of_invoice.issue(1), of_invoice.issue(1));
    let asked = [&one, &one, &one, &other].map(|invoice| named(&of_invoice, invoice));
    assert_eq!(asked, [1, 1, 0, 1]);
    // What is stored is read all the same, and asks for nothing of the limit.
    let payment = of_invoice.paid(&other, AMOUNT, Place::Mempool);
    of_invoice
        .world
        .change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(
        result(&of_invoice.verify(&other, Some(&payment))),
        "not-yet"
    );
    of_invoice.read_to(HEIGHT + 1);
    assert_eq!(of_invoice.verify(&other, Some(&payment)), serves(&payment));

    let mut of_merchant = shop_with(Timing {
        named_per_merchant: TWO,
        ..TIMING
    });
    let invoices = [1, 1, 1].map(|n| of_merchant.issue(n));
    let asked = [0, 1, 2].map(|n| named(&of_merchant, &invoices[n]));
    assert_eq!(asked, [1, 1, 0]);
    let third = of_merchant.issue(3);
    let ask = proof(3, &third.nonce, Some(&pay(&third, 1)));
    assert_eq!(result(&of_merchant.answer(&ask)), "not-yet");
    assert_eq!(of_merchant.chain.take_asked().len(), 1);
}

#[test]
fn the_questions_of_all_calls_come_from_one_budget() {
    // For the payments that are stored, and for the ones that proofs name.
    for is_named in [false, true] {
        let mut shop = shop_with(Timing {
            deadline: TIMING.deadline,
            per_merchant: MANY,
            named_per_merchant: MANY,
            named_per_invoice: MANY,
            ..Timing::default()
        });
        let invoices = [1, 2, 3].map(|n| shop.issue(n));
        let mut asked = [0; 3];
        for (n, invoice) in invoices.iter().enumerate() {
            if !is_named {
                shop.stored(invoice, 1);
            }
            let named = is_named.then(|| pay(invoice, 1));
            for _ in 0..62 {
                shop.answer(&proof(n as u32 + 1, &invoice.nonce, named.as_ref()));
            }
            asked[n] = shop.chain.take_asked().len();
        }
        // One merchant has a half of the 120 for all. The other half is for the first 17 of each.
        assert_eq!(asked, [60, 17, 17], "named: {is_named}");
    }
}

#[test]
fn the_payments_of_an_invoice_are_all_read_or_none() {
    let mut shop = shop_with(Timing {
        deadline: TIMING.deadline,
        ..Timing::default()
    });
    let invoice = shop.issue(1);
    shop.stored(&invoice, 16);
    let read = || {
        assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
        shop.chain.take_asked().len()
    };
    assert_eq!([(); 5].map(|()| read()), [16, 16, 16, 0, 0]);
}

#[test]
fn two_merchants_that_ask_all_the_time_leave_questions_for_a_third() {
    let mut shop = shop_with(Timing {
        deadline: TIMING.deadline,
        ..Timing::default()
    });
    let busy = [1, 2].map(|n| (n as u32, shop.issue(n)));
    for (_, invoice) in &busy {
        shop.stored(invoice, 4);
    }
    let ask_at = |n, invoice: &Invoice, named: Option<&TestTransaction>, now: u64| {
        let mut ask = proof(n, &invoice.nonce, named);
        *ask.header("Zenvoy-Timestamp") = now.to_string();
        ask.sign(n);
        ask
    };
    let mut served = 0;
    for second in 0..120 {
        let now = NOW + second * 1_000;
        shop.clock.store(now, Ordering::SeqCst);
        let tip = format!("UPDATE scan SET tip_read_at_ms = {now}");
        shop.world.change(&tip);
        for (n, invoice) in &busy {
            shop.answer(&ask_at(*n, invoice, None, now));
        }
        // A question without an answer is a question all the same, and is quick.
        for txid in shop.chain.take_asked() {
            shop.chain.answer(txid, Err(SourceError::Unavailable));
        }
        if second % 8 == 7 {
            let invoice = shop.issue(3);
            let payment = transaction(Pool::Paid, &[to(&invoice, 1, 0, AMOUNT)]);
            shop.place(&payment, Place::Mempool);
            let answer = shop.answer(&ask_at(3, &invoice, Some(&payment), now));
            served += usize::from(answer == serves(&payment));
        }
    }
    assert_eq!(served, 15);
}

#[test]
fn a_call_without_a_question_left_serves_nothing_and_changes_nothing() {
    let mut shop = shop_with(Timing {
        deadline: TIMING.deadline,
        per_merchant: MANY,
        ..Timing::default()
    });
    let paid = shop.issue(1);
    let payment = shop.paid(&paid, AMOUNT, Place::Mined(HEIGHT + 1));
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&paid, Some(&payment))), "not-yet");
    shop.read_to(HEIGHT + 20);
    let (review, more) = (shop.issue(1), shop.issue(1));
    let little = shop.paid(&review, 1, Place::Mempool);
    assert_eq!(result(&shop.verify(&review, Some(&little))), "not-yet");
    shop.put(&review, State::UnderReview);
    shop.put(&paid, State::Confirmed);
    shop.stored(&more, 1);
    for _ in 0..60 {
        shop.verify(&more, None);
    }

    shop.chain.take_asked();
    let before = shop.rows();
    let named = pay(&paid, 1);
    assert_eq!(result(&shop.verify(&paid, None)), "not-yet");
    assert_eq!(result(&shop.verify(&paid, Some(&named))), "not-yet");
    assert_eq!(result(&shop.verify(&review, None)), "under-review");
    assert!(shop.chain.take_asked().is_empty());
    assert_eq!(shop.rows(), before);

    // Another merchant has its own part of the budget.
    let other = shop.issue(3);
    let there = transaction(Pool::Paid, &[to(&other, 1, 0, AMOUNT)]);
    shop.place(&there, Place::Mempool);
    let ask = proof(3, &other.nonce, Some(&there));
    assert_eq!(shop.answer(&ask), serves(&there));
    // The questions come back with time.
    shop.clock.store(NOW + 10_000, Ordering::SeqCst);
    assert_eq!(shop.verify(&paid, None), serves(&payment));
}

#[test]
fn each_invoice_has_its_first_named_transaction_read() {
    let mut shop = shop_with(Timing {
        deadline: TIMING.deadline,
        ..Timing::default()
    });
    let invoices: Vec<_> = (0..15).map(|_| shop.issue(1)).collect();
    let other = shop.issue(1);
    for invoice in &invoices {
        shop.verify(invoice, Some(&pay(invoice, 1)));
    }
    let payment = shop.paid(&other, AMOUNT, Place::Mempool);
    assert_eq!(shop.verify(&other, Some(&payment)), serves(&payment));
}

#[test]
fn a_named_transaction_that_one_limit_refuses_takes_nothing_from_the_other() {
    let limit = |burst, every_ms| Limit { burst, every_ms };
    let named = |shop: &Shop, invoice: &Invoice| {
        shop.chain.take_asked();
        shop.verify(invoice, Some(&pay(invoice, 1)));
        shop.chain.take_asked().len()
    };
    let mut shop = shop_with(Timing {
        named_per_merchant: limit(1, 60_000),
        named_per_invoice: limit(1, 600_000),
        ..TIMING
    });
    let (one, two) = (shop.issue(1), shop.issue(1));
    assert_eq!([&one, &two, &two].map(|i| named(&shop, i)), [1, 0, 0]);
    shop.clock.store(NOW + 60_000, Ordering::SeqCst);
    assert_eq!(named(&shop, &two), 1);

    let mut shop = shop_with(Timing {
        named_per_merchant: limit(4, 60_000),
        named_per_invoice: TWO,
        ..TIMING
    });
    let [a, b, c, d] = [1; 4].map(|n| shop.issue(n));
    let asked = [&a, &a, &a, &a, &b, &b, &c, &d].map(|i| named(&shop, i));
    // The last half is for invoices for which nothing was read yet.
    assert_eq!(asked, [1, 1, 0, 0, 1, 0, 1, 0]);

    // An invoice over its limit takes nothing of its merchant, however often it is asked for.
    let mut shop = shop_with(Timing {
        named_per_merchant: limit(10, 60_000),
        named_per_invoice: TWO,
        ..TIMING
    });
    let [a, b] = [1; 2].map(|n| shop.issue(n));
    let asked = [&a, &a, &a, &a, &a, &a, &b, &b].map(|i| named(&shop, i));
    assert_eq!(asked, [1, 1, 0, 0, 0, 0, 1, 1]);
}

#[test]
fn the_operator_is_told_once_when_a_call_finds_the_last_payment_an_invoice_holds() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    for n in 1..=16 {
        assert!(shop.world.reported().is_empty(), "at {n}");
        let payment = shop.paid(&invoice, 1, Place::Mempool);
        assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    }
    let told = ["bound_reached transaction -1 1 1"];
    assert_eq!(shop.world.reported(), told);
    assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
    assert_eq!(shop.world.reported(), told);
}

#[test]
fn why_a_transaction_was_not_read_is_logged_without_naming_it() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let found = |bytes: &[u8], place| {
        let bytes = bytes.to_vec();
        Ok(Some(Found { bytes, place }))
    };
    let named: [TestTransaction; 6] = std::array::from_fn(|_| pay(&invoice, AMOUNT));
    let answers = [
        (Err(SourceError::Unavailable), "source unavailable"),
        (Err(SourceError::Deadline), "no answer in time"),
        (Err(SourceError::TooMuch), "answer too large"),
        (Err(SourceError::Answer("height")), "answer not possible"),
        (found(&named[0].bytes, Place::Mempool), "other bytes"),
        (found(&named[5].bytes, Place::Mined(HEIGHT)), "other place"),
    ];
    for (payment, (answer, cause)) in named.iter().zip(answers) {
        shop.chain.answer(payment.txid, answer);
        assert_eq!(result(&shop.verify(&invoice, Some(payment))), "not-yet");
        let log = LOG.lock().unwrap().clone();
        assert!(log.contains(&format!("cause=\"{cause}\"")), "{cause}");
    }
    let log = LOG.lock().unwrap().clone();
    for payment in &named {
        let stored: String = payment.txid.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!log.contains(&stored) && !log.contains(&shown(payment)));
    }
}

#[test]
fn a_database_that_is_busy_marks_nothing_and_asks_to_come_again() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    shop.read_to(HEIGHT + 1);
    let silent = pay(&invoice, AMOUNT);
    let raw = shop.raw();
    let answer = while_asked(&shop, &invoice, &silent, || {
        raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    });
    assert_eq!(result(&answer), "not-yet");
    raw.execute_batch("ROLLBACK").unwrap();
    assert!(!shop.is_served(&invoice));
    assert_eq!(shop.verify(&invoice, None), serves(&payment));
}

/// A step does, and only when the account is scanned since the issue.
#[test]
fn a_call_closes_no_invoice_and_the_next_step_does() {
    for (birthday, state) in [(HEIGHT, State::Expired), (HEIGHT + 1, State::Created)] {
        let mut shop = shop();
        shop.world.said.accounts.get_mut(&0).unwrap().1 = birthday;
        shop.start();
        let invoice = shop.issue(1);
        shop.read_to(L);
        assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
        assert_eq!(shop.world.state(&invoice), State::Created);
        wait(shop.world.step_at(L));
        assert_eq!(shop.world.state(&invoice), state);
    }
}

/// The heights are those of a wallet without the account, and the call asks one that has it.
#[test]
fn a_call_closes_no_invoice_by_the_scan_of_another_wallet() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let paid = pay(&invoice, AMOUNT);
    let account = shop.world.said.accounts.remove(&0).unwrap();
    wait(shop.world.step_at(L));
    assert_eq!(result(&shop.verify(&invoice, None)), "not-yet");
    assert_eq!(shop.world.state(&invoice), State::Created);

    shop.world.said.accounts.insert(0, account);
    shop.world.mine(&paid, E);
    wait(shop.world.step()).unwrap();
    assert_eq!(shop.world.state(&invoice), State::Confirmed);
}

#[test]
fn a_named_transaction_that_pays_more_than_a_row_holds_is_as_if_not_named() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let most = i64::MAX as u64;
    let outputs = [to(&invoice, 0, 0, most), to(&invoice, 0, 0, 1)];
    let too_much = transaction(Pool::Paid, &outputs);
    shop.place(&too_much, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&too_much))), "not-yet");
    assert!(shop.world.payments().is_empty());
    // The payment that is stored serves next to it.
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    shop.world.change("UPDATE scan SET tip_read_at_ms = 0");
    assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    shop.read_to(HEIGHT + 1);
    assert_eq!(shop.verify(&invoice, Some(&too_much)), serves(&payment));
}

#[test]
fn an_invoice_whose_row_cannot_be_read_answers_like_an_unknown_one() {
    let mut shop = shop();
    let nobodys = bytes(&shop.send(&proof(1, NOBODYS, None)));
    shop.world
        .change("DROP TRIGGER invoice_state_moves_forward");
    shop.world.change("DROP TRIGGER invoice_terms_are_fixed");
    for (broken, cause) in [("state = 'X'", "state"), ("lifetime = 1 << 40", "invoice")] {
        let invoice = shop.issue(1);
        let sql = format!(
            "UPDATE invoice SET {broken} WHERE nonce = '{}'",
            invoice.nonce
        );
        shop.world.change(&sql);
        assert_eq!(bytes(&shop.send(&proof(1, &invoice.nonce, None))), nobodys);
        let log = LOG.lock().unwrap().clone();
        assert!(log.contains(&format!("cause=\"{cause}\"")), "{cause}");
        assert!(!log.contains(&invoice.nonce));
    }
}

#[test]
fn a_verify_that_was_accepted_keeps_its_id_whatever_follows() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let call = proof(1, &invoice.nonce, Some(&payment));
    let repeated = (409, r#"{"error":"repeated"}"#);

    // Refused by its first step: it stores nothing, and the same call may come again.
    shop.world
        .change("UPDATE scan SET tip = NULL, tip_read_at_ms = NULL");
    for _ in 0..2 {
        shop.send(&call).is((503, r#"{"error":"chain-tip"}"#));
    }
    shop.read_to(HEIGHT + 1);
    // Failed after it was accepted.
    let rename = |from, to| {
        shop.world
            .change(&format!("ALTER TABLE {from} RENAME TO {to}"))
    };
    let failed = sent_while_asked(&shop, &call, &payment, || rename("payment", "gone"));
    failed.is((500, r#"{"error":"internal"}"#));
    rename("gone", "payment");
    shop.send(&call).is(repeated);
    // A new id asks again.
    let again = proof(1, &invoice.nonce, Some(&payment));
    assert_eq!(shop.answer(&again), serves(&payment));
    shop.send(&again).is(repeated);
}

#[test]
fn no_log_line_holds_what_a_proof_carried() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let refused = pay(&invoice, AMOUNT);
    shop.chain
        .answer(refused.txid, Err(SourceError::Unavailable));
    let mut calls = vec![
        proof(1, &invoice.nonce, Some(&refused)),
        proof(2, &invoice.nonce, Some(&payment)),
        proof(1, &invoice.nonce, Some(&payment)),
        proof(1, &invoice.nonce, Some(&payment)),
    ];
    let results = ["not-yet", "no-valid-nonce", "serve", "already-served"];
    for (call, wanted) in calls.iter().zip(results) {
        assert_eq!(result(&shop.answer(call)), wanted);
    }
    // A call that fails, which is the one thing that is logged.
    let other = shop.issue(1);
    shop.world.change("ALTER TABLE payment RENAME TO gone");
    let failed = proof(1, &other.nonce, Some(&payment));
    shop.send(&failed).is((500, r#"{"error":"internal"}"#));
    calls.push(failed);

    let log = LOG.lock().unwrap().clone();
    assert!(log.contains("cause=\"database\""), "{log}");
    let mut secrets = vec![invoice.nonce, other.nonce, DIGEST.to_owned()];
    secrets.extend((1..=3).map(key));
    for transaction in [&payment, &refused] {
        let stored = transaction.txid.iter().map(|byte| format!("{byte:02x}"));
        secrets.extend([shown(transaction), stored.collect()]);
    }
    for call in &mut calls {
        secrets.push(call.header("Zenvoy-Mac").clone());
        secrets.push(call.header("Zenvoy-Request-Id").clone());
    }
    for secret in secrets {
        assert!(!log.contains(&secret), "the log holds a value of a call");
    }
}

/// The states and the reasons of a review as `spec/vectors/states.json` names them.
fn names() -> (Vec<String>, Vec<String>) {
    let vectors = include_str!("../../../spec/vectors/states.json");
    let vectors: Value = serde_json::from_str(vectors).unwrap();
    let states = vectors["states"].as_object().unwrap();
    let reasons = vectors["review_reasons"].as_array().unwrap();
    let reasons = reasons.iter().map(|name| name.as_str().unwrap().to_owned());
    (states.keys().cloned().collect(), reasons.collect())
}

#[test]
fn a_read_without_the_key_or_with_a_wrong_mac_is_refused_and_records_nothing() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let good = ask_read(1, &invoice.nonce);
    let before = shop.everything(&[]);
    let changes: [&dyn Fn(&mut Ask); 7] = [
        &|call| call.headers.retain(|(name, _)| *name != "Zenvoy-Mac"),
        &|call| call.headers.retain(|(name, _)| *name != "Zenvoy-Key-Id"),
        &|call| call.header("Zenvoy-Mac").clear(),
        &|call| *call.header("Zenvoy-Mac") = "0".repeat(64),
        &|call| call.sign(2),
        &|call| *call.header("Zenvoy-Key-Id") = "shop-9".to_owned(),
        &|call| call.body = json!({ "nonce": NOBODYS }).to_string().into_bytes(),
    ];
    for change in changes {
        let mut call = good.clone();
        change(&mut call);
        shop.send(&call).is((401, r#"{"error":"not-signed"}"#));
    }
    assert_eq!(shop.everything(&[]), before);
    // The call itself was a good one, and its id was not used up.
    assert_eq!(shop.answer(&good)["result"], "invoice");
}

#[test]
fn another_merchant_gets_no_nonce_and_no_key() {
    let mut shop = shop();
    let nobodys = bytes(&shop.send(&ask_read(2, NOBODYS)));
    assert_eq!(
        (nobodys.0, nobodys.2.as_str()),
        (200, r#"{"result":"none"}"#)
    );

    shop.chain.take_questions();
    for state in State::ALL {
        let (invoice, _) = shop.paid_in_part(*state);
        // The second merchant has the account of the first one, the third another.
        for n in [2, 3] {
            let answer = shop.send(&ask_read(n, &invoice.nonce));
            assert_eq!(bytes(&answer), nobodys, "{state}");
        }
        assert_eq!(
            shop.answer(&ask_read(1, &invoice.nonce))["result"],
            "invoice"
        );
    }
    assert_eq!(shop.chain.take_questions(), [""; 0]);

    // Not even that the row is broken is told to another merchant.
    let invoice = shop.issue(1);
    shop.world.change("DROP TRIGGER invoice_terms_are_fixed");
    let id = shop.world.id(&invoice);
    let sql = format!("UPDATE invoice SET lifetime = 1 << 40 WHERE id = {id}");
    shop.world.change(&sql);
    assert_eq!(bytes(&shop.send(&ask_read(2, &invoice.nonce))), nobodys);
    let internal = (500, r#"{"error":"internal"}"#);
    shop.send(&ask_read(1, &invoice.nonce)).is(internal);
}

#[test]
fn each_state_gives_its_own_fields_and_no_other() {
    let mut shop = shop();
    let (states, reasons) = names();
    for name in &states {
        let state =
            State::from_name(name).unwrap_or_else(|| panic!("{name} is no state of the code"));
        let (invoice, _) = shop.paid_in_part(state);
        let key: String = invoice
            .invoice_key
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let offer = json!({
            "scheme": "exact",
            "network": NETWORK,
            "asset": "ZEC",
            "amount": AMOUNT.to_string(),
            "payTo": invoice.address,
            "maxTimeoutSeconds": TESTNET.invoice.max_timeout_secs,
            "extra": { "memoBinding": { "version": 1, "nonce": invoice.nonce } }
        });
        let every_state = json!({
            "result": "invoice",
            "state": name,
            "challenge": offer,
            "closes_at_ms": invoice.closes_at_ms,
            "server_time_ms": NOW,
            "payout_amount": invoice.payout_amount,
            "payout_decimals": 18,
            "invoice_key": format!("0x{key}")
        });
        // One row for each state: a state added to the file fails here until it has its own.
        let own = match name.as_str() {
            "CREATED" | "SEEN" | "CONFIRMED" | "SETTLING" | "FAILED_PAYOUT" | "PAYOUT_MISMATCH"
            | "EXPIRED" => vec![json!({})],
            // The field `payout_tx` waits for the column that holds it.
            "SETTLED" => vec![json!({})],
            // What was mined up to E and what waits, and not what came late or is gone.
            "UNDERPAID" => vec![json!({ "received": "34" })],
            "UNDER_REVIEW" => reasons
                .iter()
                .flat_map(|reason| {
                    [0, 1, AMOUNT - 1, AMOUNT]
                        .map(|sum| json!({ "received": sum.to_string(), "reason": reason }))
                })
                .collect(),
            _ => panic!("{name} has no row here"),
        };
        for own in own {
            if let Some(reason) = own["reason"].as_str() {
                let sum = own["received"].as_str().unwrap();
                shop.world.change(&format!(
                    "UPDATE review SET reason = '{reason}', received_zat = {sum} \
                    WHERE invoice_id = {}",
                    shop.world.id(&invoice)
                ));
            }
            let mut wanted = every_state.clone();
            for (field, value) in own.as_object().unwrap() {
                wanted[field] = value.clone();
            }
            let answer = shop.answer(&ask_read(1, &invoice.nonce));
            assert_eq!(answer, wanted, "{name}");
        }
    }
}

#[test]
fn a_read_answer_holds_no_txid_digest_payee_or_list() {
    fn keys(value: &Value, into: &mut BTreeSet<String>) {
        assert!(!value.is_array(), "a list");
        for (key, inner) in value.as_object().into_iter().flatten() {
            into.insert(key.clone());
            keys(inner, into);
        }
    }
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    let may_be_shown: BTreeSet<_> = [
        "result",
        "state",
        "challenge",
        "closes_at_ms",
        "server_time_ms",
        "payout_amount",
        "payout_decimals",
        "invoice_key",
        "received",
        "reason",
        "payout_tx",
        "scheme",
        "network",
        "asset",
        "amount",
        "payTo",
        "maxTimeoutSeconds",
        "extra",
        "memoBinding",
        "version",
        "nonce",
    ]
    .map(str::to_owned)
    .into();
    let mut shop = shop();
    for state in State::ALL {
        let (invoice, payments) = shop.paid_in_part(*state);
        let answer = shop.send(&ask_read(1, &invoice.nonce));
        let mut written = BTreeSet::new();
        keys(&read_answer(&answer), &mut written);
        let more: Vec<_> = written.difference(&may_be_shown).collect();
        assert!(more.is_empty(), "{state}: {more:?}");

        let body = answer.body.to_ascii_lowercase();
        let mut hidden = vec![
            DIGEST.to_owned(),
            invoice.payee.to_ascii_lowercase(),
            invoice.deployment.to_ascii_lowercase(),
            hex(&invoice.nonce_hash),
        ];
        for mut txid in payments {
            hidden.push(hex(&txid));
            txid.reverse();
            hidden.push(hex(&txid));
        }
        for value in hidden {
            assert!(!body.contains(&value), "{state} shows {value}");
        }
    }
}

#[test]
fn the_nonce_is_in_no_target_and_no_log() {
    let mut shop = shop();
    let (invoice, _) = shop.paid_in_part(State::Underpaid);
    let call = ask_read(1, &invoice.nonce);
    assert_eq!(shop.answer(&call)["result"], "invoice");
    // There is no second way to ask, in which a log on the way would hold the nonce.
    for method in ["GET", "POST"] {
        for target in [
            format!("{READ}/{}", invoice.nonce),
            format!("{READ}?nonce={}", invoice.nonce),
            format!("/v1/invoices/{}", invoice.nonce),
        ] {
            let call = ask_with(1, NOW, method, &target, call.body.clone());
            shop.send(&call).is((404, r#"{"error":"no-such-call"}"#));
        }
    }
    shop.answer(&ask_read(2, &invoice.nonce));
    let unread = ask_with(1, NOW, "POST", READ, invoice.nonce.clone().into_bytes());
    shop.send(&unread).is((400, r#"{"error":"body"}"#));
    // A call that fails, which is what is logged.
    shop.world.change("ALTER TABLE payment RENAME TO hidden");
    let failed = shop.send(&ask_read(1, &invoice.nonce));
    failed.is((500, r#"{"error":"internal"}"#));
    let key: String = invoice
        .invoice_key
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let log = LOG.lock().unwrap().clone();
    assert!(log.contains("cause=\"database\""), "{log}");
    for secret in [invoice.nonce, key] {
        assert!(!log.contains(&secret), "the log names a payment");
    }
}

#[test]
fn a_replayed_read_is_refused() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    // Its id is used also when there was nothing to show.
    for nonce in [&invoice.nonce, NOBODYS] {
        let call = ask_read(1, nonce);
        shop.answer(&call);
        shop.send(&call).is((409, r#"{"error":"repeated"}"#));
    }
}

#[test]
fn a_read_asks_for_a_nonce_and_for_nothing_else() {
    let shop = shop();
    let send = |body: Value| {
        let body = body.to_string().into_bytes();
        shop.send(&ask_with(1, NOW, "POST", READ, body))
    };
    for body in [
        json!({}),
        json!({ "nonce": NOBODYS, "txid": DIGEST }),
        json!({ "nonce": NOBODYS, "merchant": 2 }),
        json!({ "nonce": null }),
        json!({ "nonce": [NOBODYS] }),
        json!({ "nonce": "" }),
        json!({ "nonce": "a".repeat(65) }),
        json!({ "nonce": "AAAAAAAAAAAAAAAAAAAAA=" }),
    ] {
        send(body).is((400, r#"{"error":"body"}"#));
    }
    for length in [1, 22, 64] {
        let body = json!({ "nonce": "a".repeat(length) });
        send(body).is((200, r#"{"result":"none"}"#));
    }
}

#[test]
fn a_read_after_the_lifetime_still_answers() {
    let mut shop = shop();
    let (invoice, _) = shop.paid_in_part(State::Settled);
    let before = shop.answer(&ask_read(1, &invoice.nonce));
    assert_eq!(before["state"], "SETTLED");
    shop.read_to(L + 1);
    assert_eq!(shop.verify(&invoice, None), no_valid_nonce());
    assert_eq!(shop.answer(&ask_read(1, &invoice.nonce)), before);
    // Nor does it wait for a tip, or ask for one.
    shop.chain.take_questions();
    let sql = "UPDATE scan SET tip = NULL, tip_read_at_ms = NULL";
    shop.world.change(sql);
    assert_eq!(shop.answer(&ask_read(1, &invoice.nonce)), before);
    assert_eq!(shop.chain.take_questions(), [""; 0]);
}

#[test]
fn a_read_changes_no_row() {
    let mut shop = shop();
    let invoices: Vec<_> = State::ALL
        .iter()
        .map(|state| shop.paid_in_part(*state).0)
        .collect();
    // What the call itself leaves: its id, its key, and the time of the last accepted call.
    let of_the_call = ["seen_request", "accepted", "used_key"];
    let before = shop.everything(&of_the_call);
    assert!(before.iter().any(|row| row.starts_with("payment ")));
    for invoice in &invoices {
        for n in 1..=3 {
            shop.answer(&ask_read(n, &invoice.nonce));
        }
    }
    assert_eq!(shop.everything(&of_the_call), before);
    assert_eq!(shop.chain.take_questions(), [""; 0]);
}

/// Whichever of the three routes a key is first used on, a later start knows it.
#[test]
fn an_accepted_call_of_each_route_writes_down_its_key_and_a_refused_one_does_not() {
    let shop = shop();
    let used = || {
        let sql = "SELECT merchant_id || ' ' || resets || ' ' || lower(hex(fingerprint)) \
            FROM used_key ORDER BY merchant_id";
        shop.world.texts(sql)
    };
    let fingerprint = |n| {
        let key = mac::Key::from_hex(key(n).as_bytes()).unwrap();
        hex::encode(mac::fingerprint(&key).unwrap().bytes())
    };
    let mut written = Vec::new();
    for (n, path) in [(1, INVOICES), (2, READ), (3, VERIFY)] {
        let mut wrong_key = ask_with(n, NOW, "POST", path, Vec::new());
        wrong_key.sign(n + 10);
        assert_eq!(shop.send(&wrong_key).status, 401, "{path}");
        let old = ask_with(n, NOW - 60_001, "POST", path, Vec::new());
        assert_eq!(shop.send(&old).status, 401, "{path}");
        let no_body = ask_with(n, NOW, "POST", path, Vec::new());
        assert_eq!(shop.send(&no_body).status, 400, "{path}");
        assert_eq!(used(), written, "{path}");

        let calls = [(); 2].map(|()| match n {
            1 => ask_invoice(n),
            2 => ask_read(n, NOBODYS),
            _ => proof(n, NOBODYS, None),
        });
        written.push(format!("{n} 0 {}", fingerprint(n)));
        for call in &calls {
            assert_eq!(call.target, path);
            assert_eq!(shop.send(call).status, 200, "{path}");
            assert_eq!(used(), written, "{path}");
        }
    }
}

/// The rules of the start hold for every call too: a key from before a clock reset is refused, and so is
/// one that a call of another merchant was accepted under.
#[test]
fn a_running_service_takes_no_call_under_a_key_that_it_would_not_start_with() {
    let calls = || {
        [
            ask_invoice(1),
            ask_read(2, NOBODYS),
            proof(3, NOBODYS, None),
        ]
    };
    let replaced = shop();
    for call in &calls() {
        assert_eq!(replaced.send(call).status, 200, "{}", call.target);
    }
    let by_hand = "UPDATE accepted SET latest_ms = 0, resets = resets + 1";
    replaced.world.change(by_hand);

    let of_another = shop();
    for (n, other) in [(1, 2), (2, 3), (3, 1)] {
        let key = mac::Key::from_hex(key(n).as_bytes()).unwrap();
        let fingerprint = mac::fingerprint(&key).unwrap();
        let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES (?1, ?2, 0)";
        let raw = of_another.raw();
        raw.execute(sql, (fingerprint.bytes(), other)).unwrap();
    }

    for shop in [&replaced, &of_another] {
        let before = shop.everything(&[]);
        for call in &calls() {
            shop.send(call).is((500, r#"{"error":"internal"}"#));
            assert_eq!(shop.everything(&[]), before, "{}", call.target);
        }
    }
}

/// All merchants share the questions to the chain, and a call that is refused for its key takes none of them.
#[test]
fn a_call_under_a_key_that_may_not_be_used_takes_no_question_from_the_others() {
    for is_named in [false, true] {
        let mut shop = shop_with(Timing {
            deadline: TIMING.deadline,
            per_merchant: MANY,
            named_per_merchant: MANY,
            named_per_invoice: MANY,
            ..Timing::default()
        });
        let invoices = [1, 2].map(|n| shop.issue(n));
        for invoice in &invoices {
            shop.stored(invoice, 1);
        }
        let key = mac::Key::from_hex(key(1).as_bytes()).unwrap();
        let fingerprint = mac::fingerprint(&key).unwrap();
        let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES (?1, 3, 0)";
        shop.raw().execute(sql, [fingerprint.bytes()]).unwrap();

        let named = is_named.then(|| pay(&invoices[0], 1));
        for _ in 0..62 {
            let call = proof(1, &invoices[0].nonce, named.as_ref());
            assert_eq!(shop.send(&call).status, 500);
        }
        assert!(shop.chain.take_asked().is_empty());
        for _ in 0..62 {
            shop.answer(&proof(2, &invoices[1].nonce, None));
        }
        // The half that one merchant may have, as when no other asked.
        assert_eq!(shop.chain.take_asked().len(), 60, "named: {is_named}");
    }
}

/// So the limit of a merchant's own calls holds for the calls that are refused for the key too.
#[test]
fn a_call_under_a_key_that_may_not_be_used_counts_for_its_merchant() {
    let shop = shop_with(Timing {
        per_merchant: Limit {
            burst: 2,
            every_ms: 60_000,
        },
        ..TIMING
    });
    let fingerprint = mac::fingerprint(&mac::Key::from_hex(key(1).as_bytes()).unwrap()).unwrap();
    let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES (?1, 3, 0)";
    shop.raw().execute(sql, [fingerprint.bytes()]).unwrap();
    let status = [(); 3].map(|()| shop.send(&proof(1, NOBODYS, None)).status);
    assert_eq!(status, [500, 500, 429]);
}

/// The call of merchant `n` for an invoice.
fn ask_invoice(n: u32) -> Ask {
    let body = json!({ "request_digest": DIGEST, "amount": AMOUNT.to_string() });
    ask_with(n, NOW, "POST", INVOICES, body.to_string().into_bytes())
}

const TOO_MANY: (u16, &str) = (429, r#"{"error":"too-many-calls"}"#);

#[test]
fn a_merchant_that_used_up_its_reads_still_verifies_and_gets_invoices() {
    let mut shop = shop_with(Timing {
        deadline: TIMING.deadline,
        ..Timing::default()
    });
    let invoice = shop.issue(1);
    let read = |n| shop.send(&ask_read(n, &invoice.nonce));
    let Limit { burst, every_ms } = Timing::default().reads_per_merchant;
    assert_eq!(1_000 % every_ms, 0, "the rate is a whole number a second");
    let default = format!("{burst} at once, then {} per second", 1_000 / every_ms);
    assert!(
        include_str!("../../../spec/v1.md").contains(&default),
        "{default}"
    );
    for _ in 0..burst {
        assert_eq!(read(1).status, 200);
    }
    read(1).is(TOO_MANY);
    assert_eq!(shop.send(&ask_invoice(1)).status, 200);
    assert_eq!(shop.send(&proof(1, &invoice.nonce, None)).status, 200);
    // The reads of another merchant are its own.
    assert_eq!(read(2).status, 200);

    // One more comes with time, and a read that is refused for its body takes it as well.
    shop.clock.store(NOW + every_ms - 1, Ordering::SeqCst);
    read(1).is(TOO_MANY);
    shop.clock.store(NOW + every_ms, Ordering::SeqCst);
    let unread = ask_with(1, NOW, "POST", READ, b"{}".to_vec());
    shop.send(&unread).is((400, r#"{"error":"body"}"#));
    read(1).is(TOO_MANY);
}

#[test]
fn a_merchant_that_used_up_its_other_calls_still_reads() {
    let mut shop = shop_with(Timing {
        per_merchant: TWO,
        ..TIMING
    });
    let invoice = shop.issue(1);
    assert_eq!(shop.send(&ask_invoice(1)).status, 200);
    shop.verify(&invoice, None);
    shop.send(&ask_invoice(1)).is(TOO_MANY);
    shop.send(&proof(1, &invoice.nonce, None)).is(TOO_MANY);
    shop.answer(&ask_read(1, &invoice.nonce));

    // Only the call that reads is a read. One that nobody has counts with the others.
    let query = format!("{READ}?");
    for (method, target) in [("GET", READ), ("POST", query.as_str())] {
        let call = ask_with(2, NOW, method, target, Vec::new());
        shop.send(&call).is((404, r#"{"error":"no-such-call"}"#));
    }
    shop.send(&ask_invoice(2)).is(TOO_MANY);
    shop.answer(&ask_read(2, &invoice.nonce));
}

#[test]
fn a_read_that_fails_is_logged_with_the_row_of_its_invoice_and_not_its_nonce() {
    let mut shop = shop();
    for trigger in ["invoice_state_moves_forward", "invoice_terms_are_fixed"] {
        shop.world.change(&format!("DROP TRIGGER {trigger}"));
    }
    let mut secrets = Vec::new();
    // Rows that no other test has, since they all write to one log.
    let broken = [
        (700_001, "state = 'X'", "state"),
        (700_002, "lifetime = 1 << 40", "invoice"),
        (700_003, "state = 'UNDER_REVIEW'", "review"),
        (700_004, "state = 'UNDERPAID'", "database"),
    ];
    let invoices = broken.map(|_| shop.issue(1));
    for ((id, broken, cause), invoice) in broken.into_iter().zip(invoices) {
        shop.world.change(&format!(
            "UPDATE invoice SET id = {id}, {broken} WHERE nonce = '{}'",
            invoice.nonce
        ));
        if cause == "database" {
            shop.world.change("ALTER TABLE payment RENAME TO hidden");
        }
        let failed = shop.send(&ask_read(1, &invoice.nonce));
        failed.is((500, r#"{"error":"internal"}"#));
        shop.answer(&ask_read(2, &invoice.nonce));
        let lines = logged(&format!("invoice={id}"));
        assert_eq!(lines.len(), 1, "{cause}");
        assert!(
            lines[0].contains(&format!("cause=\"{cause}\"")),
            "{lines:?}"
        );
        let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
        secrets.extend([
            hex(&invoice.invoice_key),
            hex(&invoice.nonce_hash),
            invoice.nonce,
        ]);
    }
    secrets.push(key(1));
    let log = LOG.lock().unwrap().clone();
    for secret in secrets {
        assert!(!log.contains(&secret), "the log names a payment or a key");
    }
}

#[test]
fn a_verify_of_a_row_that_cannot_be_read_is_logged_with_the_row_and_not_its_nonce() {
    let mut shop = shop();
    let nobodys = bytes(&shop.send(&proof(1, NOBODYS, None)));
    for trigger in ["invoice_state_moves_forward", "invoice_terms_are_fixed"] {
        shop.world.change(&format!("DROP TRIGGER {trigger}"));
    }
    // Rows that no other test has, since they all write to one log.
    let broken = [
        (800_001, "state = 'X'", "state"),
        (800_002, "lifetime = 1 << 40", "invoice"),
    ];
    let invoices = broken.map(|_| shop.issue(1));
    let mut secrets = vec![key(1)];
    for ((id, broken, cause), invoice) in broken.into_iter().zip(invoices) {
        shop.world.change(&format!(
            "UPDATE invoice SET id = {id}, {broken} WHERE nonce = '{}'",
            invoice.nonce
        ));
        assert_eq!(bytes(&shop.send(&proof(1, &invoice.nonce, None))), nobodys);
        let lines = logged(&format!("invoice={id}"));
        assert_eq!(lines.len(), 1, "{cause}");
        assert!(
            lines[0].contains(&format!("cause=\"{cause}\"")),
            "{lines:?}"
        );
        let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
        secrets.extend([
            hex(&invoice.invoice_key),
            hex(&invoice.nonce_hash),
            invoice.nonce,
        ]);
    }
    let log = LOG.lock().unwrap().clone();
    for secret in secrets {
        assert!(!log.contains(&secret), "the log names a payment or a key");
    }
}

#[test]
fn what_was_received_can_be_nothing_or_the_amount_while_the_state_is_underpaid() {
    const FIRST: u64 = 400_000;
    for sum in [AMOUNT, AMOUNT + 1] {
        let mut shop = shop();
        let invoice = shop.issue(1);
        let is_received = |shop: &Shop, sum: u64| {
            let answer = shop.answer(&ask_read(1, &invoice.nonce));
            assert_eq!(answer["state"], "UNDERPAID", "{sum}");
            assert_eq!(answer["received"], json!(sum.to_string()));
        };
        let first = pay(&invoice, FIRST);
        shop.world.mine(&first, HEIGHT + 1);
        wait(shop.world.step_at(HEIGHT + 2));
        is_received(&shop, FIRST);

        // The watcher finds the rest while it cannot read the first one again. Payments that were
        // not read together do not move the invoice.
        let unavailable = Err(SourceError::Unavailable);
        shop.world.source.answer(first.txid, unavailable);
        let second = pay(&invoice, sum - FIRST);
        shop.world.mine(&second, HEIGHT + 3);
        wait(shop.world.step_at(HEIGHT + 4));
        is_received(&shop, sum);

        // Both left their blocks and may still be mined in time.
        shop.world.said.listed.clear();
        for payment in [&first, &second] {
            shop.world.source.place(payment, Place::NotOnChain);
        }
        wait(shop.world.step_at(HEIGHT + 4));
        is_received(&shop, 0);
    }
}

#[test]
fn a_payment_in_the_mempool_is_received_until_the_state_says_that_the_scan_passed_e() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, 4, Place::Mempool);
    assert_eq!(result(&shop.verify(&invoice, Some(&payment))), "not-yet");
    for height in [E, E + 1] {
        shop.read_to(height);
        let answer = shop.answer(&ask_read(1, &invoice.nonce));
        assert_eq!(answer["state"], "UNDERPAID", "{height}");
        assert_eq!(answer["received"], "4", "{height}");
    }
}

/// When the restore rule ran.
const RESTORED: i64 = NOW as i64 + 1;

#[test]
fn a_restored_database_does_not_serve_what_was_served_after_the_backup() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    let (backup, to) = data_dir();
    shop.world.db.backup_to(&to).unwrap();
    assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment));

    let refused = shop.restored(Some(backup.path()), RESTORED).refused;
    assert_eq!(shop.verify(&invoice, Some(&payment)), no_valid_nonce());
    assert!(!shop.is_served(&invoice));
    assert_eq!(refused, [shop.listed(&invoice, 0)]);
}

#[test]
fn a_refused_invoice_is_answered_as_no_nonce_and_no_question_goes_to_the_chain() {
    let mut shop = shop();
    let (unpaid, paid) = (shop.issue(1), shop.issue(1));
    shop.stored(&paid, 1);
    let named = shop.paid(&unpaid, AMOUNT, Place::Mempool);
    shop.chain.take_questions();
    // Before it is refused, the payment that is stored is asked for.
    assert_eq!(result(&shop.verify(&paid, None)), "not-yet");
    assert_eq!(shop.chain.take_questions(), ["transaction"]);

    assert_eq!(shop.restored(None, RESTORED).refused_now, 2);
    let nobodys = bytes(&shop.send(&proof(1, NOBODYS, None)));
    for (invoice, txid) in [(&unpaid, None), (&unpaid, Some(&named)), (&paid, None)] {
        let answer = shop.send(&proof(1, &invoice.nonce, txid));
        assert_eq!(read_answer(&answer), no_valid_nonce());
        assert_eq!(bytes(&answer), nobodys);
    }
    assert_eq!(shop.chain.take_questions(), [""; 0]);
}

#[test]
fn a_served_invoice_is_not_refused_by_a_restore() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let payment = shop.paid(&invoice, AMOUNT, Place::Mempool);
    assert_eq!(shop.verify(&invoice, Some(&payment)), serves(&payment));
    let before = shop.everything(&[]);
    assert_eq!(shop.restored(None, RESTORED).refused, []);
    assert_eq!(shop.everything(&[]), before);
    assert_eq!(shop.verify(&invoice, Some(&payment)), already_served());
}

/// `SETTLED` and `PAYOUT_MISMATCH` are final, and the request may still be served in them.
#[test]
fn a_paid_invoice_that_was_not_served_is_refused_and_listed() {
    let mut shop = shop();
    let mut wanted = Vec::new();
    for state in [State::Confirmed, State::Settled, State::PayoutMismatch] {
        let invoice = shop.issue(1);
        shop.store(&invoice, AMOUNT, "mined", Some(E));
        shop.put(&invoice, state);
        wanted.push(shop.listed(&invoice, AMOUNT));
    }
    let before = shop.rows();
    assert_eq!(shop.restored(None, RESTORED).refused, wanted);
    // Neither the state nor the mark of a served invoice is written.
    assert_eq!(shop.rows(), before);
}

#[test]
fn the_restore_rule_run_again_changes_nothing() {
    let mut shop = shop();
    let invoice = shop.issue(1);
    let first = shop.restored(None, RESTORED);
    assert_eq!(first.refused, [shop.listed(&invoice, 0)]);
    assert_eq!(first.refused_now, 1);
    let after = shop.everything(&[]);
    let again = shop.restored(None, RESTORED + 1);
    assert_eq!(again.refused, first.refused);
    assert_eq!(again.refused_now, 0);
    assert_eq!(shop.everything(&[]), after);
}

#[test]
fn a_refused_invoice_reads_as_none() {
    let mut shop = shop();
    let invoices: Vec<_> = [State::Created, State::Underpaid, State::Settled]
        .map(|state| shop.paid_in_part(state).0)
        .into();
    let nobodys = bytes(&shop.send(&ask_read(1, NOBODYS)));
    assert_eq!(nobodys.2, r#"{"result":"none"}"#);
    shop.restored(None, RESTORED);
    for invoice in &invoices {
        let answer = shop.send(&ask_read(1, &invoice.nonce));
        assert_eq!(bytes(&answer), nobodys);
    }
}
