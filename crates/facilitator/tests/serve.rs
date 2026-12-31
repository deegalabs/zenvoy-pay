//! The running service over a real socket, a real wallet file and a real database. The chain and the
//! payout contract answer as a test sets.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::convert::Infallible;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::accounts;
use facilitator::api::{Keys, Timing};
use facilitator::db::{DbError, FILE};
use facilitator::invoice::IssuedAt;
use facilitator::payout::Sources;
use facilitator::serve::{Cause, Config, ServeError, Service};
use merchant_client::api::{read, InvoiceAnswer, VerifyAnswer, VERIFY};
use pay_core::datadir::DataDir;
use pay_core::memo;
use pay_core::params::TESTNET;
use rusqlite::Connection;
use tokio::sync::{oneshot, Semaphore};
use tokio::task::JoinHandle;
use zcash_client_backend::proto::compact_formats::CompactBlock;
use zcash_client_backend::proto::service::TreeState;
use zcash_watch::{BlockFeed, ChainSource, Found, Place, SourceError, Wallet};

mod http;
mod world;

use http::{ask_with, Answer, Ask, Running};
use world::support::{
    birthday, blocks, key, put, scan, transaction, Blocks, Feed, Pool, TestTransaction, HEIGHT,
};
use world::{pay, seed, transfer, world, Source, World, AMOUNT};

const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";
const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
/// The number of blocks before a test adds others.
const FIRST_BLOCKS: usize = 5;

/// One source that the watcher, the API and the worker ask, as they share a client.
#[derive(Clone)]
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

impl BlockFeed for Shared {
    async fn blocks(&self, heights: RangeInclusive<u32>) -> Result<Vec<CompactBlock>, SourceError> {
        self.0.blocks(heights).await
    }
    async fn tree_state(&self, height: u32) -> Result<TreeState, SourceError> {
        self.0.tree_state(height).await
    }
    async fn hashes(
        &self,
        heights: RangeInclusive<u32>,
    ) -> Result<Vec<(u32, [u8; 32])>, SourceError> {
        self.0.hashes(heights).await
    }
}

/// The files of the service, its two Zcash sources and its contract.
struct Shop {
    data: tempfile::TempDir,
    keys: tempfile::TempDir,
    sources: [Arc<Source>; 2],
    chain: Arc<FakeSettlement>,
    pause: Duration,
    address: SocketAddr,
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis().try_into().unwrap()
}

/// The blocks from [`HEIGHT`] on: the first ones are empty, and these come after them.
fn chain_blocks(after: &[&[&TestTransaction]]) -> Blocks {
    let mut contents: Vec<&[_]> = vec![&[]; FIRST_BLOCKS];
    contents.extend(after);
    blocks(HEIGHT, &contents)
}

/// A server with these blocks.
fn chain_with(after: &[&[&TestTransaction]]) -> Feed {
    Feed::of(&chain_blocks(after))
}

fn payout_chain() -> FakeSettlement {
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    let cap = TESTNET.settlement.daily_cap;
    let chain = FakeSettlement::new(id, CONTRACT.parse().unwrap(), cap);
    chain.add_float(cap);
    chain.register(MERCHANT.parse().unwrap());
    chain
}

/// A service whose wallet scanned the first `scanned` blocks, after `change` in the database.
fn shop(scanned: usize, change: impl FnOnce(&mut World, &FakeSettlement)) -> Shop {
    shop_with(|world, chain| {
        change(world, chain);
        (scanned > 0).then(|| blocks(HEIGHT, &vec![&[][..]; scanned]))
    })
}

/// A service whose wallet scanned what `change` gives.
fn shop_with(change: impl FnOnce(&mut World, &FakeSettlement) -> Option<Blocks>) -> Shop {
    let chain = payout_chain();
    let mut world = world();
    let scanned = change(&mut world, &chain);
    let mut wallet = Wallet::open(&world.dir).unwrap();
    for account in [0, 1] {
        let key = key(seed(account));
        wallet.import(account, &key, &birthday(HEIGHT)).unwrap();
    }
    if let Some(scanned) = scanned {
        scan(&mut wallet, &scanned);
    }
    drop(wallet);
    let World { tmp: data, .. } = world;
    let keys = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        keys.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    for n in 1..=3 {
        let path = keys.path().join(format!("shop-{n}"));
        put(&path, http::key(n).as_bytes(), 0o600);
    }
    let source = || Arc::new(Source::of(chain_with(&[])));
    Shop {
        data,
        keys,
        sources: [source(), source()],
        chain: Arc::new(chain),
        pause: Duration::from_millis(50),
        address: SocketAddr::from(([127, 0, 0, 1], 0)),
    }
}

/// A server with one block more than this, which gives no block.
fn broken(mut feed: Feed) -> Arc<Feed> {
    feed.blocks = Some(Err(SourceError::Unavailable));
    feed.tip += 1;
    Arc::new(feed)
}

impl Shop {
    /// What both sources say from now on. `None` is the chain they began with.
    fn say(&self, feed: Option<&Arc<Feed>>) {
        for source in &self.sources {
            *source.next.lock().unwrap() = feed.cloned();
        }
    }

    fn place(&self, transaction: &TestTransaction, height: u32) {
        for source in &self.sources {
            source.place(transaction, Place::Mined(height));
        }
    }

    fn service(&self) -> Service<FakeSettlement, Shared> {
        http::collect_the_log();
        let opened = accounts::open(self.data.path()).unwrap();
        let keys = Keys::load(&opened.db, self.keys.path()).unwrap();
        let sources = Sources::connect("https://one.example", "https://two.example", |url| {
            let at = usize::from(url.contains("two"));
            Ok::<_, Infallible>(Shared(Arc::clone(&self.sources[at])))
        });
        let config = Config {
            params: TESTNET,
            settlement: Arc::clone(&self.chain),
            sources: sources.unwrap(),
            keys,
            clock: now_ms,
            timing: Timing::default(),
            pause: self.pause,
        };
        Service::bind(opened, self.address, config).unwrap()
    }

    async fn start(&self) -> Live {
        let service = self.service();
        let address = service.address().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let (tell, answers) = oneshot::channel::<()>();
        let run = service.run(async move { drop(stopped.await) }, move || {
            let _ = tell.send(());
        });
        Live {
            address,
            stop,
            answers,
            task: tokio::spawn(run),
        }
    }

    fn raw(&self) -> Connection {
        let raw = Connection::open(self.data.path().join(FILE)).unwrap();
        raw.busy_timeout(Duration::from_secs(5)).unwrap();
        raw
    }

    fn change(&self, sql: &str) {
        self.raw().execute_batch(sql).unwrap();
    }

    fn texts(&self, sql: &str) -> Vec<String> {
        let raw = self.raw();
        let mut statement = raw.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Makes the rate of every invoice one that this program would not have written.
    fn break_the_rows(&self) {
        let sql = "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'invoice'";
        for name in self.texts(sql) {
            self.change(&format!("DROP TRIGGER {name}"));
        }
        let sql = "PRAGMA ignore_check_constraints = ON; UPDATE invoice SET rate = 'nothing'";
        self.change(sql);
    }

    /// Waits until the source was asked something, for at most half a minute.
    async fn asked(&self, source: usize) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.sources[source].take_questions().is_empty() {
            assert!(Instant::now() < end);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until this gives `expected`, for at most a minute and a half.
    async fn until(&self, sql: &str, expected: &str) {
        let end = Instant::now() + Duration::from_secs(90);
        loop {
            let found = self.texts(sql);
            if found == [expected] {
                return;
            }
            assert!(Instant::now() < end, "{sql}: {found:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the watcher asked its source `times` more questions for a tip.
    async fn turns(&self, times: usize) {
        let end = Instant::now() + Duration::from_secs(30);
        let mut tips = 0;
        while tips < times {
            let asked = self.sources[0].take_questions();
            tips += asked.iter().filter(|kind| **kind == "tip").count();
            assert!(Instant::now() < end, "{tips}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

const INVOICES: &str = "SELECT count(*) || '' FROM invoice";
const STATE: &str = "SELECT state FROM invoice";
const WAITS: &str = "SELECT reason FROM payout_wait";
const NOT_READY: &str = "the watcher's last turn did not end well, or there was none yet";
/// A write that every step makes fails.
const FAILS: &str = "CREATE TRIGGER fails BEFORE UPDATE OF scanned_height ON scan \
    BEGIN SELECT RAISE(ABORT, 'no heights'); END";

/// A service that runs.
struct Live {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    answers: oneshot::Receiver<()>,
    task: JoinHandle<Result<(), ServeError>>,
}

impl Live {
    async fn answers(&mut self) {
        let answers = tokio::time::timeout(Duration::from_secs(30), &mut self.answers);
        answers.await.unwrap().unwrap();
    }

    async fn ends(self) -> Result<(), ServeError> {
        drop(self.stop);
        ended(self.task).await
    }

    /// Asks it to stop, which it does not do yet.
    async fn waits(self) -> JoinHandle<Result<(), ServeError>> {
        drop(self.stop);
        let mut task = self.task;
        let early = tokio::time::timeout(Duration::from_millis(500), &mut task).await;
        assert!(early.is_err(), "what was under way was cut off");
        task
    }
}

async fn ended(task: JoinHandle<Result<(), ServeError>>) -> Result<(), ServeError> {
    let ended = tokio::time::timeout(Duration::from_secs(60), task).await;
    ended.unwrap().unwrap()
}

/// A call for an invoice of the first merchant.
fn ask() -> Ask {
    let digest = "07".repeat(32);
    let body = format!(r#"{{"request_digest":"{digest}","amount":"{AMOUNT}"}}"#);
    ask_with(1, now_ms(), "POST", "/v1/invoices", body.into_bytes())
}

async fn call(address: SocketAddr) -> Answer {
    let call = move || {
        let (stream, ask) = (TcpStream::connect(address).unwrap(), ask());
        Running::talk(stream, &ask.head(), &ask.body)
    };
    tokio::task::spawn_blocking(call).await.unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn nonce_of(answer: &Answer) -> String {
    let answer: InvoiceAnswer = read(answer.body.as_bytes()).unwrap();
    answer.challenge.extra.memo_binding.nonce.into()
}

/// Asks whether the request of this invoice may be served.
async fn verify(address: SocketAddr, nonce: &str) -> VerifyAnswer {
    let digest = "07".repeat(32);
    let body = format!(r#"{{"nonce":"{nonce}","request_digest":"{digest}"}}"#);
    let call = move || {
        let ask = ask_with(1, now_ms(), "POST", VERIFY, body.into_bytes());
        Running::talk(TcpStream::connect(address).unwrap(), &ask.head(), &ask.body)
    };
    let answer = tokio::task::spawn_blocking(call).await.unwrap();
    assert_eq!(answer.status, 200, "{}", answer.body);
    read(answer.body.as_bytes()).unwrap()
}

/// The payment of the invoice that this answer holds.
fn payment_for(answer: &Answer) -> TestTransaction {
    assert_eq!(answer.status, 200, "{}", answer.body);
    let text = memo::for_nonce(&nonce_of(answer)).unwrap();
    transaction(Pool::Paid, &[transfer(&text, 0, 0, AMOUNT)])
}

/// Whether nobody can connect yet.
fn is_closed(address: SocketAddr) -> bool {
    TcpStream::connect(address).is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused)
}

/// The wallet of the second case is behind the database, as one is that comes back from its backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn no_call_is_answered_before_the_first_good_turn() {
    for scanned in [FIRST_BLOCKS, 2] {
        let shop = shop(scanned, |world, _| {
            world.change(&format!(
                "UPDATE scan SET scanned_height = {0}, decided_height = {0}, tip = {0}, \
                tip_read_at_ms = {1}",
                HEIGHT + 4,
                now_ms()
            ));
        });
        shop.say(Some(&broken(chain_with(&[]))));
        let mut live = shop.start().await;
        for _ in 0..3 {
            shop.turns(2).await;
            assert!(is_closed(live.address));
        }
        assert!(live.answers.try_recv().is_err());

        shop.say(None);
        live.answers().await;
        let answer = call(live.address).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert_eq!(
            shop.texts(INVOICES),
            ["1"],
            "only the call that was answered"
        );

        // It stays open while the source fails: the tip is young enough for a while.
        shop.say(Some(&broken(chain_with(&[]))));
        shop.turns(4).await;
        assert_eq!(call(live.address).await.status, 200);
        live.ends().await.unwrap();
    }
}

/// The database has a `CONFIRMED` invoice from before the start, and the wallet has its payment.
fn confirmed() -> (Shop, TestTransaction) {
    let mut paid = None;
    let shop = shop_with(|world, chain| {
        let at = IssuedAt {
            height: HEIGHT,
            now_ms: now_ms(),
        };
        let payment = pay(&world.issue_on(chain, 0, at), AMOUNT);
        // As a service left it that had this wallet at the tip.
        for state in ["SEEN", "CONFIRMED"] {
            world.change(&format!("UPDATE invoice SET state = '{state}'"));
        }
        let scanned = chain_blocks(&[&[&payment], &[], &[], &[], &[], &[]]);
        paid = Some(payment);
        Some(scanned)
    });
    let payment = paid.unwrap();
    shop.place(&payment, HEIGHT + 5);
    shop.say(Some(&Arc::new(with_payment(&payment))));
    (shop, payment)
}

fn with_payment(payment: &TestTransaction) -> Feed {
    chain_with(&[&[payment], &[], &[], &[], &[], &[]])
}

/// A replacement source with the old transaction answers. Its answers about the tip wait until the test lets
/// them go.
fn held(source: &Source, payment: Option<&TestTransaction>) -> Arc<Source> {
    let mut held = Source::of(payment.map_or_else(|| chain_with(&[]), with_payment));
    held.open = Semaphore::new(0);
    held.answers = std::mem::take(&mut *source.answers.lock().unwrap()).into();
    Arc::new(held)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn no_payout_is_begun_before_the_first_good_turn() {
    let (mut shop, payment) = confirmed();
    shop.sources[0] = held(&shop.sources[0], Some(&payment));
    let live = shop.start().await;
    // There is no turn yet.
    shop.until(WAITS, NOT_READY).await;

    // The turns do not end well: the source gives no block, and then the database takes no write.
    shop.say(Some(&broken(with_payment(&payment))));
    shop.sources[0].open.add_permits(1_000_000);
    for fails in [false, true] {
        if fails {
            shop.change(FAILS);
            shop.say(Some(&Arc::new(with_payment(&payment))));
        }
        shop.turns(4).await;
        shop.until(STATE, "CONFIRMED").await;
        // Only another round of the worker puts this back.
        shop.change("DELETE FROM payout_wait");
        shop.until(WAITS, NOT_READY).await;
        assert_eq!(shop.texts(STATE), ["CONFIRMED"]);
        assert!(shop.chain.calls().is_empty());
    }

    shop.change("DROP TRIGGER fails");
    let attempts = "SELECT count(*) || '' FROM payout_attempt";
    shop.until(attempts, "1").await;
    live.ends().await.unwrap();
}

/// No row is wrong, so the service goes on and tries again. A new start has to wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_write_that_fails_ends_nothing_and_keeps_a_new_start_closed() {
    let shop = shop(FIRST_BLOCKS, |_, _| {});
    let mut live = shop.start().await;
    live.answers().await;
    shop.change(FAILS);
    shop.turns(6).await;
    assert_eq!(call(live.address).await.status, 200);
    live.ends().await.unwrap();

    let before = http::LOG.lock().unwrap().len();
    let mut live = shop.start().await;
    shop.turns(6).await;
    assert!(is_closed(live.address));
    assert!(live.answers.try_recv().is_err());
    // A person is told where to read what to do.
    let log = http::LOG.lock().unwrap()[before..].to_owned();
    let told = |line: &str| {
        let parts = [
            "the list and the heights at the chain tip",
            "Running the service",
        ];
        line.starts_with("ERROR") && parts.iter().all(|part| line.contains(part))
    };
    assert!(log.lines().any(told));
    shop.change("DROP TRIGGER fails");
    live.answers().await;
    live.ends().await.unwrap();
}

/// From a call for an invoice to its payout, with a new start after the payout was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn an_invoice_is_paid_out_once_also_over_a_new_start() {
    let mut shop = shop(0, |_, _| {});
    let mut live = shop.start().await;
    live.answers().await;
    let answer = call(live.address).await;
    let payment = payment_for(&answer);
    let nonce = nonce_of(&answer);
    let here = [&payment];
    shop.place(&payment, HEIGHT + 5);
    shop.chain.hold();
    shop.say(Some(&Arc::new(chain_with(&[&here, &[], &[], &[], &[]]))));
    let sent = "SELECT count(*) || '' FROM payout_attempt WHERE handed_in_at_ms IS NOT NULL";
    shop.until(sent, "1").await;
    let first = verify(live.address, &nonce).await;
    assert!(matches!(first, VerifyAnswer::Serve { .. }), "{first:?}");
    live.ends().await.unwrap();

    // A new process has a new adapter, which knows no transaction.
    shop.chain = Arc::new(shop.chain.restarted());
    let mut live = shop.start().await;
    live.answers().await;
    shop.chain.mine();
    shop.until(STATE, "SETTLED").await;
    let again = verify(live.address, &nonce).await;
    assert!(!matches!(again, VerifyAnswer::Serve { .. }), "{again:?}");
    live.ends().await.unwrap();
    // What the command writes to its log, over all of this and the tests beside it.
    let log = http::LOG.lock().unwrap().clone();
    let is_written = |line: &&str| {
        ["INFO", "WARN", "ERROR"]
            .iter()
            .any(|l| line.starts_with(l))
    };
    let written: Vec<_> = log.lines().filter(is_written).collect();
    assert!(!written.is_empty());
    let mut backwards = payment.txid;
    backwards.reverse();
    let (txid, shown) = (hex(&payment.txid), hex(&backwards));
    for secret in [nonce.as_str(), &txid, &shown, &http::key(1), "one.example"] {
        assert!(!written.iter().any(|line| line.contains(secret)));
    }
    assert_eq!(shop.texts("SELECT outcome FROM payout_attempt"), ["paid"]);
    assert_eq!(shop.texts(INVOICES), ["1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_stop_waits_for_the_turn_and_then_ends_well() {
    let mut shop = shop(0, |_, _| {});
    shop.sources[0] = held(&shop.sources[0], None);
    let live = shop.start().await;
    shop.asked(0).await;
    let task = live.waits().await;
    // The service holds its files until then.
    assert!(DataDir::open(shop.data.path()).is_err());
    shop.sources[0].open.add_permits(100);
    ended(task).await.unwrap();
    DataDir::open(shop.data.path()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_service_that_is_stopped_before_it_runs_begins_nothing() {
    let shop = shop(0, |_, _| {});
    let service = shop.service();
    let run = service.run(std::future::ready(()), || panic!("it answers"));
    ended(tokio::spawn(run)).await.unwrap();
    // The parts look at the stop too, so what was asked does not show that none was started.
    let log = http::LOG.lock().unwrap().clone();
    assert!(log.contains("the service was stopped before it began"));
    assert!(shop.sources[0].take_questions().is_empty());
}

/// The scan before that can take hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn no_other_program_can_listen_at_the_address_before_the_first_good_turn() {
    let mut shop = shop(0, |_, _| {});
    shop.sources[0] = held(&shop.sources[0], None);
    let mut live = shop.start().await;
    let other = tokio::net::TcpSocket::new_v4().unwrap();
    other.set_reuseaddr(true).unwrap();
    let taken = other.bind(live.address).and_then(|()| other.listen(1));
    assert!(taken.is_err());
    shop.sources[0].open.add_permits(1_000_000);
    live.answers().await;
    live.ends().await.unwrap();
}

/// The operator has to find out which program has the address.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_service_that_cannot_listen_after_the_good_turn_ends_with_an_error() {
    let other = tokio::net::TcpSocket::new_v4().unwrap();
    other.set_reuseaddr(true).unwrap();
    other.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut shop = shop(0, |_, _| {});
    shop.address = other.local_addr().unwrap();
    shop.sources[0] = held(&shop.sources[0], None);
    let live = shop.start().await;
    other.set_reuseaddr(false).unwrap();
    shop.sources[0].open.add_permits(1_000_000);
    let end = ended(live.task).await;
    assert!(
        matches!(end, Err(ServeError::Ended("API", Cause::Listen(_)))),
        "{end:?}"
    );
}

/// The worker asks the second source in its step. In the second case it panics there after the stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_stop_waits_for_the_step_of_the_worker_and_says_when_that_failed() {
    for panics in [false, true] {
        let (mut shop, payment) = confirmed();
        shop.sources[1] = held(&shop.sources[1], Some(&payment));
        let live = shop.start().await;
        shop.asked(1).await;
        let task = live.waits().await;
        *shop.sources[1].panics.lock().unwrap() = panics;
        shop.sources[1].open.add_permits(100);
        let ended = ended(task).await;
        let failed = matches!(ended, Err(ServeError::Ended("payout worker", Cause::Panic)));
        assert_eq!(failed, panics, "{ended:?}");
        assert!(failed || ended.is_ok(), "{ended:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_stop_waits_for_a_call_that_is_under_way() {
    let shop = shop(0, |_, _| {});
    let mut live = shop.start().await;
    live.answers().await;
    let (mut stream, ask) = (TcpStream::connect(live.address).unwrap(), ask());
    let (first, rest) = ask.body.split_at(5);
    stream
        .write_all(&[ask.head().as_bytes(), first].concat())
        .unwrap();
    // The server takes the connection.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let task = live.waits().await;
    stream.write_all(rest).unwrap();
    let answer = tokio::task::spawn_blocking(move || {
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        text
    });
    let answer = answer.await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    ended(task).await.unwrap();
}

/// A turn that was not good is not followed by the next one at once, and a stop does not wait for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn the_next_turn_comes_after_the_pause_also_after_a_bad_one() {
    let mut shop = shop(FIRST_BLOCKS, |_, _| {});
    shop.pause = Duration::from_secs(60 * 60);
    shop.say(Some(&broken(chain_with(&[]))));
    let live = shop.start().await;
    shop.turns(1).await;
    // The rest of that turn.
    tokio::time::sleep(Duration::from_millis(500)).await;
    shop.sources[0].take_questions();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(shop.sources[0].take_questions().is_empty());
    live.ends().await.unwrap();
}

/// A row that this program cannot read is there at every later turn too.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn the_service_stops_when_the_watcher_finds_a_row_that_it_cannot_read() {
    let is_it = |ended: &Result<(), ServeError>| {
        matches!(
            ended,
            Err(ServeError::Ended(
                "watcher",
                Cause::Db(DbError::Corrupt("rate"))
            ))
        )
    };
    let shop = shop(0, |_, _| {});
    let mut live = shop.start().await;
    live.answers().await;
    let payment = payment_for(&call(live.address).await);
    shop.place(&payment, HEIGHT + 5);
    shop.break_the_rows();
    shop.say(Some(&Arc::new(chain_with(&[&[&payment]]))));
    // Nobody asked it to stop.
    let end = ended(live.task).await;
    assert!(is_it(&end), "{end:?}");
    assert!(TcpStream::connect(live.address).is_err());

    // Also in the first turn of a new start, and then no call was answered.
    let live = shop.start().await;
    let end = ended(live.task).await;
    assert!(is_it(&end), "{end:?}");
    assert!(live.answers.await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn the_service_stops_when_the_worker_panics() {
    let (shop, _payment) = confirmed();
    *shop.sources[1].panics.lock().unwrap() = true;
    let live = shop.start().await;
    let end = ended(live.task).await;
    assert!(
        matches!(end, Err(ServeError::Ended("payout worker", Cause::Panic))),
        "{end:?}"
    );
}

/// The product code, without its tests.
fn sources_of(dir: &Path, text: &mut String) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources_of(&path, text);
        } else {
            let file = std::fs::read_to_string(&path).unwrap();
            text.push_str(file.split("#[cfg(test)]\nmod tests").next().unwrap());
        }
    }
}

/// The lock on the data directory keeps out other processes only.
#[test]
fn a_process_has_one_watcher_one_server_and_one_worker() {
    let mut text = String::new();
    sources_of(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(),
        &mut text,
    );
    for made in [
        "WalletSync::new(",
        "Server::bind(",
        "Worker::new(",
        "Service::bind(",
    ] {
        assert_eq!(text.matches(made).count(), 1, "{made}");
    }
}
