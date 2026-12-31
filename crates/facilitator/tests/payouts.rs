//! The payout worker: two Zcash sources that a test sets, a payout chain in memory, and a clock that
//! goes only when a test says so.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod http;
mod world;

use std::convert::Infallible;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bsc_settle::fake::{Call, FakeSettlement, Fault};
use bsc_settle::{Address, ChainId, SettleError, TokenAmount};
use facilitator::db::{Db, FILE};
use facilitator::invoice::Invoice;
use facilitator::payout::{Config, Sources, SourcesError, Worker};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::params::TESTNET;
use pay_core::settlement::{
    Attempt, Payout, PayoutOf, PayoutState, PayoutTxId, Receipt, Settled, Settlement,
};
use tokio::sync::watch;
use world::support::{blocks, data_dir, transaction, Feed, Pool, TestTransaction, HEIGHT};
use world::{pay, seed, to, world, Said, Source, World, AMOUNT, NOW_MS};
use zcash_watch::{Place, SourceError};

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const OTHER: &str = "0x0000000000000000000000000000000000000B0b";
/// The transactions of an empty block.
const NONE: &[&TestTransaction] = &[];

const FIRST_URL: &str = "https://one.example:443";
const SECOND_URL: &str = "https://two.example:443";

/// The block of every payment, and the first tip at which it is deep.
const MINED: u32 = HEIGHT + 1;
const DEEP: u32 = HEIGHT + 3;

const IN_FLIGHT: &str = "its transaction waits for a block, or for that block to be final";

const HALF_MINUTE: Duration = Duration::from_secs(30);

type Setup = Config<Between, Source, Said>;
type Paying = Worker<Between, Source, Said>;

type Event = Box<dyn FnOnce(&FakeSettlement) + Send>;

/// The fake chain, on which something can happen between two calls of the worker.
struct Between {
    chain: FakeSettlement,
    /// Happens right after the next answer of the contract.
    after_the_answer: Mutex<Option<Event>>,
}

impl Deref for Between {
    type Target = FakeSettlement;

    fn deref(&self) -> &FakeSettlement {
        &self.chain
    }
}

impl Settlement for Between {
    type Payee = Address;
    type Amount = TokenAmount;
    type Error = SettleError;

    fn deployment(&self) -> &str {
        self.chain.deployment()
    }

    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        self.chain.nonce_hash(nonce)
    }

    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32] {
        self.chain.invoice_key(nonce_hash)
    }

    async fn settle(&self, payout: &PayoutOf<Self>, earlier: Option<&Attempt>) -> Settled<Self> {
        self.chain.settle(payout, earlier).await
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, SettleError> {
        let answer = self.chain.is_settled(payout).await;
        let event = self.after_the_answer.lock().unwrap().take();
        if let Some(event) = event {
            event(&self.chain);
        }
        answer
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        self.chain.receipt(tx).await
    }
}

struct Desk {
    world: World,
    worker: Paying,
    setup: Arc<Setup>,
    now: Arc<AtomicU64>,
    /// Whether the last turn of the watcher was good.
    ready: watch::Sender<bool>,
}

fn source() -> Source {
    Source::of(feed_at(DEEP))
}

fn sources() -> Sources<Source> {
    Sources::connect(FIRST_URL, SECOND_URL, |_| Ok::<_, Infallible>(source())).unwrap()
}

fn setup(settlement: FakeSettlement, now: &Arc<AtomicU64>) -> Arc<Setup> {
    let accounts = [(0, (seed(0), HEIGHT)), (1, (seed(1), HEIGHT))];
    let now = Arc::clone(now);
    Arc::new(Config {
        params: TESTNET,
        settlement: Between {
            chain: settlement,
            after_the_answer: Mutex::default(),
        },
        sources: sources(),
        wallet: Said {
            accounts: accounts.into(),
            ..Said::default()
        },
        clock: Box::new(move || now.load(Ordering::SeqCst)),
    })
}

fn desk() -> Desk {
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    let cap = TESTNET.settlement.daily_cap;
    let chain = FakeSettlement::new(id, CONTRACT.parse().unwrap(), cap);
    chain.add_float(cap);
    let world = world();
    chain.register(MERCHANT.parse().unwrap());
    let now = Arc::new(AtomicU64::new(NOW_MS.unsigned_abs()));
    let setup = setup(chain, &now);
    let (ready, is_ready) = watch::channel(true);
    let worker = Worker::new(Arc::clone(&setup), Db::open(&world.dir).unwrap(), is_ready);
    Desk {
        world,
        worker,
        setup,
        now,
        ready,
    }
}

const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";

impl Desk {
    fn chain(&self) -> &FakeSettlement {
        &self.setup.settlement
    }

    /// This happens right after the contract answers the worker the next time.
    fn after_the_answer(&self, event: impl FnOnce(&FakeSettlement) + Send + 'static) {
        *self.setup.settlement.after_the_answer.lock().unwrap() = Some(Box::new(event));
    }

    fn first(&self) -> &Source {
        self.setup.sources.first()
    }

    fn second(&self) -> &Source {
        self.setup.sources.second()
    }

    /// Both sources and the wallet have the transaction in this block.
    fn mine(&mut self, transaction: &TestTransaction, height: u32) {
        self.world.mine(transaction, height);
        for source in [self.first(), self.second()] {
            source.place(transaction, Place::Mined(height));
        }
    }

    /// An invoice whose payment is deep, as the watcher left it.
    async fn confirmed(&mut self) -> (Invoice, TestTransaction) {
        let invoice = self.world.issue(0, HEIGHT);
        let paid = pay(&invoice, AMOUNT);
        self.mine(&paid, MINED);
        self.world.step_at(DEEP).await;
        self.watched_now();
        assert_eq!(self.world.state(&invoice), State::Confirmed);
        (invoice, paid)
    }

    async fn round(&mut self) {
        self.worker.round().await.unwrap();
    }

    /// A round in which this happens while the second source is asked for the transaction.
    async fn round_with(&mut self, txid: [u8; 32], event: impl FnOnce(&World, &Setup)) {
        *self.second().silent.lock().unwrap() = Some(txid);
        let (world, setup) = (&self.world, Arc::clone(&self.setup));
        let others = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            event(world, &setup);
            *setup.sources.second().silent.lock().unwrap() = None;
        };
        let (round, ()) = tokio::join!(self.worker.round(), others);
        round.unwrap();
    }

    /// For `SETTLING` the invoice is queued, and the agreement is too old by the next round.
    async fn queued_before(&mut self, state: State) {
        if state == State::Settling {
            self.round().await;
            self.pass(Duration::from_secs(11 * 60)).await;
        }
    }

    /// Time goes on, and the watcher stores a tip now and then.
    async fn pass(&mut self, time: Duration) {
        let ms = u64::try_from(time.as_millis()).unwrap();
        self.now.fetch_add(ms, Ordering::SeqCst);
        tokio::time::advance(time).await;
        self.watched_now();
    }

    fn watched_now(&self) {
        let now = self.now.load(Ordering::SeqCst);
        let sql = format!("UPDATE scan SET tip_read_at_ms = {now} WHERE tip IS NOT NULL");
        self.world.change(&sql);
    }

    /// Rounds with half a minute between them.
    async fn rounds(&mut self, count: usize) {
        for _ in 0..count {
            self.round().await;
            self.pass(HALF_MINUTE).await;
        }
    }

    /// The process ends, and another one starts on the same files and the same chain.
    fn restart(&mut self) {
        let settlement = self.chain().restarted();
        let next = setup(settlement, &self.now);
        for (from, to) in [
            (self.first(), next.sources.first()),
            (self.second(), next.sources.second()),
        ] {
            *to.answers.lock().unwrap() = from.answers.lock().unwrap().clone();
        }
        let db = Db::open(&self.world.dir).unwrap();
        self.setup = Arc::clone(&next);
        self.worker = Worker::new(next, db, self.ready.subscribe());
    }

    fn state(&self, invoice: &Invoice) -> State {
        self.world.state(invoice)
    }

    /// The payouts that reached the node, in order.
    fn sent(&self) -> Vec<Payout<Address, TokenAmount>> {
        let calls = self.chain().calls().into_iter();
        let sent = calls.filter_map(|call| match call {
            Call::Settle(payout) => Some(payout),
            _ => None,
        });
        sent.collect()
    }

    fn waits(&self) -> Vec<String> {
        self.world
            .texts("SELECT reason FROM payout_wait ORDER BY invoice_id")
    }

    /// The end of each signed transaction.
    fn attempts(&self) -> Vec<String> {
        self.world
            .texts("SELECT ifnull(outcome, 'open') FROM payout_attempt ORDER BY id")
    }

    async fn in_contract(&self, invoice: &Invoice) -> PayoutState {
        let payout = invoice.payout::<FakeSettlement>().unwrap();
        self.chain().is_settled(&payout).await.unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn a_confirmed_invoice_is_paid_once_through_settling() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    assert_eq!(desk.sent(), []);
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    assert_eq!(desk.sent(), []);
    desk.round().await;
    // Of the row, whatever the merchant's payee is now: the hash of the nonce, the payee, the amount
    // and the contract with its chain.
    let payout = invoice.payout::<FakeSettlement>().unwrap();
    assert_eq!(desk.sent(), std::slice::from_ref(&payout));
    assert_eq!(payout.payee.to_string(), MERCHANT);
    assert_eq!(payout.amount.to_string(), invoice.payout_amount);
    // One answer is not the end.
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
    assert_eq!(desk.waits(), Vec::<String>::new());
    desk.rounds(3).await;
    assert_eq!(desk.sent().len(), 1);
}

/// What the second source says, and what the operator reads.
#[tokio::test(start_paused = true)]
async fn nothing_is_queued_before_a_second_source_shows_the_same_payment() {
    for (case, why) in [
        (
            "unknown",
            "the second Zcash source does not have the payment",
        ),
        (
            "not on chain",
            "the second Zcash source does not have the payment",
        ),
        (
            "mempool",
            "the second Zcash source has the payment in no block",
        ),
        (
            "height",
            "the second Zcash source has the payment in another block",
        ),
        ("error", "the second Zcash source gave no answer"),
        ("silent", "the second Zcash source gave no answer"),
        (
            "behind",
            "the payment is not deep enough at the second Zcash source",
        ),
    ] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let place = |place| desk.second().place(&paid, place);
        match case {
            "unknown" => desk.second().answer(paid.txid, Ok(None)),
            "not on chain" => place(Place::NotOnChain),
            "mempool" => place(Place::Mempool),
            "height" => place(Place::Mined(MINED - 1)),
            "error" => {
                let error = Err(SourceError::Unavailable);
                desk.second().answer(paid.txid, error);
            }
            "silent" => *desk.second().silent.lock().unwrap() = Some(paid.txid),
            _ => *desk.second().next.lock().unwrap() = Some(Arc::new(feed_at(DEEP - 1))),
        }
        for _ in 0..3 {
            desk.round().await;
            desk.watched_now();
        }
        assert_eq!(desk.state(&invoice), State::Confirmed, "{case}");
        assert_eq!(desk.waits(), [why], "{case}");
        let queued = desk.world.texts("SELECT 'queued' FROM payout");
        assert!(queued.is_empty(), "{case}");

        *desk.second().silent.lock().unwrap() = None;
        *desk.second().next.lock().unwrap() = None;
        desk.second().place(&paid, Place::Mined(MINED));
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settling, "{case}");
        assert!(desk.waits().is_empty(), "{case}");
    }
}

fn feed_at(tip: u32) -> Feed {
    let mut feed = Feed::of(&blocks(tip, &[NONE]));
    feed.tip = tip;
    feed
}

/// Two sources that only know their addresses.
fn connected(first: &str, second: &str) -> Result<Sources<String>, SourcesError<Infallible>> {
    Sources::connect(first, second, |url| Ok(url.to_owned()))
}

#[test]
fn one_server_is_never_both_sources() {
    let same = [
        ("https://one.example", "https://one.example:443"),
        ("https://one.example", "https://ONE.example/"),
        ("https://one.example.", "https://one.example"),
        ("https://[::1]:9067", "https://[0:0:0:0:0:0:0:1]:9067"),
        ("https://[::ffff:127.0.0.1]:9067", "https://127.0.0.1:9067"),
    ];
    for (first, second) in same {
        let made = connected(first, second);
        assert_eq!(made.err(), Some(SourcesError::Same), "{second}");
    }
    for second in ["https://two.example", "https://one.example:9067"] {
        // The clients are made from the addresses that were compared.
        let made = connected("https://one.example", second).unwrap();
        assert_eq!(
            (&**made.first(), &**made.second()),
            ("https://one.example", second)
        );
    }
    for none in ["", "one.example", "ftp://one.example", "https://"] {
        let made = connected("https://one.example", none);
        assert_eq!(made.err(), Some(SourcesError::Address), "{none}");
    }
}

/// The first source is read again after the second one.
#[tokio::test(start_paused = true)]
async fn a_payment_that_left_its_block_before_the_payout_was_queued_is_not_paid_out() {
    for (place, state) in [
        (Some(Place::NotOnChain), State::Seen),
        (Some(Place::Mempool), State::Seen),
        (None, State::UnderReview),
    ] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        desk.round_with(paid.txid, |world, setup| {
            // The wallet has it in no block any more.
            world.change("DELETE FROM listed");
            world.change("DELETE FROM detection");
            match place {
                Some(place) => setup.sources.first().place(&paid, place),
                None => setup.sources.first().answer(paid.txid, Ok(None)),
            }
        })
        .await;
        assert_eq!(desk.state(&invoice), state);
        desk.rounds(3).await;
        assert_eq!(desk.sent(), []);
        assert!(desk.world.texts("SELECT 'queued' FROM payout").is_empty());
        assert!(desk.waits().is_empty());
    }
}

/// A queued invoice whose payment is not where it was needs a person. Before that it can go on by itself.
fn told_a_person_when_queued(mark: &str, state: State) {
    let last = http::logged(mark).pop().unwrap();
    let check = last.contains("check the payment of the invoice on the Zcash chain");
    let is_queued = state == State::Settling;
    assert_eq!(
        (last.contains("ERROR"), check),
        (is_queued, is_queued),
        "{last}"
    );
    assert!(last.contains("do not pay by hand"), "{last}");
}

/// Both sources have the payment deep, and the first one now in another block.
#[tokio::test(start_paused = true)]
async fn a_payment_that_changed_its_block_while_the_second_source_was_asked_is_not_queued() {
    http::collect_the_log();
    for state in [State::Confirmed, State::Settling] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let mark = marked(&desk, &invoice, 444_000_002);
        desk.queued_before(state).await;
        desk.round_with(paid.txid, |world, setup| {
            world.change(&format!("UPDATE listed SET height = {HEIGHT}"));
            setup.sources.first().place(&paid, Place::Mined(HEIGHT));
        })
        .await;
        assert_eq!(desk.state(&invoice), state);
        assert_eq!(desk.waits(), [NOT_AGAIN]);
        told_a_person_when_queued(&mark, state);
        desk.second().place(&paid, Place::Mined(HEIGHT));
        desk.rounds(4).await;
        assert_eq!(desk.state(&invoice), State::Settled);
    }
}

/// The half minute counts from the first of two answers that are the same, with no other in between.
#[tokio::test(start_paused = true)]
async fn another_answer_starts_the_wait_for_the_end_again() {
    for paid_to_another in [false, true] {
        let mut desk = desk();
        let (invoice, _) = desk.confirmed().await;
        desk.round().await;
        let payout = invoice.payout::<FakeSettlement>().unwrap();
        if paid_to_another {
            let mut stolen = payout.clone();
            stolen.payee = OTHER.parse().unwrap();
            desk.chain().register(stolen.payee);
            desk.chain().send_outside(&stolen);
            desk.round().await;
            desk.chain().replace_block();
            let (hash, payee, amount) = (payout.nonce_hash, payout.payee, payout.amount);
            assert_eq!(desk.chain().pay_directly(hash, payee, amount), Ok(()));
        } else {
            desk.rounds(1).await;
            desk.round().await;
            desk.chain().replace_block();
            // Not paid, so the transaction goes out again.
            desk.round().await;
        }
        desk.pass(HALF_MINUTE).await;
        assert_eq!(desk.in_contract(&invoice).await, PayoutState::PaidAsAsked);
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settling, "{paid_to_another}");
        desk.pass(HALF_MINUTE).await;
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settled, "{paid_to_another}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_answer_of_the_watcher_queues_nothing() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let later = Duration::from_secs(60);
    let ms = u64::try_from(later.as_millis()).unwrap();
    desk.now.fetch_add(ms, Ordering::SeqCst);
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Confirmed);
    assert_eq!(
        desk.waits(),
        ["the watcher stored no chain tip a short time ago"]
    );
    desk.watched_now();
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
}

/// A payer who has paid cannot hold the payout with a further payment.
#[tokio::test(start_paused = true)]
async fn a_shallow_payment_beside_the_deep_ones_does_not_hold_the_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let more = pay(&invoice, 1);
    desk.mine(&more, DEEP);
    desk.second().answer(more.txid, Ok(None));
    desk.world.step().await.unwrap();
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
}

/// Two payments that reach the amount together are both asked for.
#[tokio::test(start_paused = true)]
async fn every_deep_payment_has_to_be_at_the_second_source() {
    let mut desk = desk();
    let invoice = desk.world.issue(0, HEIGHT);
    let parts = [pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2)];
    for part in &parts {
        desk.mine(part, MINED);
    }
    desk.world.step_at(DEEP).await;
    desk.second().answer(parts[1].txid, Ok(None));
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Confirmed);
    desk.second().place(&parts[1], Place::Mined(MINED));
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
}

#[tokio::test(start_paused = true)]
async fn a_payment_mined_at_e_is_paid_out_and_one_at_e_plus_1_is_not() {
    for (above, paid_out) in [(0, true), (1, false)] {
        let mut desk = desk();
        let invoice = desk.world.issue(0, HEIGHT);
        let paid = pay(&invoice, AMOUNT);
        let height = invoice.heights.deadline + above;
        desk.mine(&paid, height);
        let tip = height + TESTNET.zcash.confirmations - 1;
        for source in [desk.first(), desk.second()] {
            *source.next.lock().unwrap() = Some(Arc::new(feed_at(tip)));
        }
        desk.world.step_at(tip).await;
        desk.rounds(5).await;
        let settled = desk.in_contract(&invoice).await == PayoutState::PaidAsAsked;
        assert_eq!(settled, paid_out);
        assert_eq!(desk.sent().len(), usize::from(paid_out));
    }
}

/// #125: a start asks the contract first.
#[tokio::test(start_paused = true)]
async fn after_a_restart_an_unpaid_payout_is_sent_and_a_paid_one_is_not() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    desk.restart();
    desk.round().await;
    assert_eq!(desk.sent(), [invoice.payout::<FakeSettlement>().unwrap()]);

    desk.restart();
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.sent().len(), 1);
}

/// #148: the file is from before the payout, with the invoice `CONFIRMED`.
#[tokio::test(start_paused = true)]
async fn a_restored_database_ends_settled_without_a_second_send() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let backup = copy_of(&desk.world);
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);

    drop(std::mem::replace(
        &mut desk.worker,
        Worker::new(
            Arc::clone(&desk.setup),
            Db::open(&backup.1).unwrap(),
            desk.ready.subscribe(),
        ),
    ));
    let now = NOW_MS + 1;
    desk.world.restored(Some(backup.0.path()), now);
    assert_eq!(desk.state(&invoice), State::Confirmed);
    desk.restart();
    desk.watched_now();
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.sent().len(), 1);
    assert!(desk.attempts().is_empty());
}

/// The database as it is now, in a directory of its own.
fn copy_of(world: &World) -> (tempfile::TempDir, Arc<DataDir>) {
    let (tmp, dir) = data_dir();
    let into = tmp.path().join(FILE);
    world.change(&format!("VACUUM INTO '{}'", into.display()));
    (tmp, dir)
}

/// #307: such an invoice is never served again, and its merchant is paid as for any other.
#[tokio::test(start_paused = true)]
async fn a_refused_invoice_that_is_confirmed_is_paid_out_once() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.world
        .change("UPDATE invoice SET refused_at_ms = 5 WHERE served_at_ms IS NULL");
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    desk.restart();
    desk.rounds(3).await;
    assert_eq!(desk.sent().len(), 1);
}

/// #149
#[tokio::test(start_paused = true)]
async fn two_invoices_of_one_merchant_and_amount_are_two_payouts() {
    let mut desk = desk();
    let (one, _) = desk.confirmed().await;
    let (two, _) = desk.confirmed().await;
    desk.rounds(5).await;
    for invoice in [&one, &two] {
        assert_eq!(desk.state(invoice), State::Settled);
        assert_eq!(desk.in_contract(invoice).await, PayoutState::PaidAsAsked);
    }
    let sent = desk.sent();
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0].nonce_hash, sent[1].nonce_hash);
    assert_eq!(
        (sent[0].payee, sent[0].amount),
        (sent[1].payee, sent[1].amount)
    );
}

/// The first shop is of the hosted account and the third one of the evidence account. Both sources are
/// read with the key of the shop's own account.
#[tokio::test(start_paused = true)]
async fn a_shop_of_each_account_is_paid_out_once() {
    let mut desk = desk();
    let invoices = [(0, 0), (2, 1)].map(|(shop, account)| {
        let invoice = desk.world.issue(shop, HEIGHT);
        let paid = transaction(Pool::Paid, &[to(&invoice, account, 0, AMOUNT)]);
        desk.mine(&paid, MINED);
        invoice
    });
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.rounds(5).await;
    for invoice in &invoices {
        assert_eq!(desk.state(invoice), State::Settled);
        assert_eq!(desk.in_contract(invoice).await, PayoutState::PaidAsAsked);
    }
    assert_eq!(desk.sent().len(), 2);
    assert_eq!(desk.waits(), Vec::<String>::new());
}

/// #150: two copies of the database, two processes with the key, one chain.
#[tokio::test(start_paused = true)]
async fn two_workers_on_two_copies_pay_an_invoice_once() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    let copy = copy_of(&desk.world);
    let twin = setup(desk.chain().restarted(), &desk.now);
    for source in [twin.sources.first(), twin.sources.second()] {
        source.place(&paid, Place::Mined(MINED));
    }
    let mut other = Worker::new(twin, Db::open(&copy.1).unwrap(), desk.ready.subscribe());
    for _ in 0..5 {
        desk.round().await;
        other.round().await.unwrap();
        desk.pass(HALF_MINUTE).await;
    }
    assert_eq!(desk.state(&invoice), State::Settled);
    let copied = facilitator::invoice::by_nonce(&Db::open(&copy.1).unwrap(), &invoice.nonce);
    assert_eq!(copied.unwrap().unwrap().state, State::Settled);
    assert_eq!(desk.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refused_payout_fails_waits_longer_each_time_and_is_paid_after_all() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().pause();
    desk.round().await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    assert_eq!(desk.waits(), ["the payout is refused"]);
    let detail = desk.world.texts("SELECT detail FROM payout_wait");
    assert_eq!(detail, ["the contract refuses the payout: EnforcedPause"]);

    let setbacks = |desk: &Desk| {
        desk.world
            .texts("SELECT CAST(setbacks AS TEXT) FROM payout")
    };
    for (waited, count) in [
        (29, "1"),
        (1, "2"),
        (59, "2"),
        (1, "3"),
        (119, "3"),
        (1, "4"),
    ] {
        desk.pass(Duration::from_secs(waited)).await;
        desk.round().await;
        assert_eq!(setbacks(&desk), [count]);
        assert_eq!(desk.state(&invoice), State::FailedPayout);
    }
    desk.chain().unpause();
    desk.pass(Duration::from_secs(240)).await;
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!((desk.sent().len(), desk.attempts().len()), (1, 1));
}

/// A time that was written by a clock that ran ahead holds a payout for one whole wait and no longer.
#[tokio::test(start_paused = true)]
async fn a_clock_that_is_set_back_does_not_hold_a_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().pause();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    desk.chain().unpause();
    let year = 365_i64 * 24 * 60 * 60 * 1_000;
    let ahead = format!("UPDATE payout SET next_try_ms = next_try_ms + {year}");
    desk.world.change(&ahead);
    desk.restart();
    desk.round().await;
    desk.pass(Duration::from_secs(29)).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    desk.pass(Duration::from_secs(1)).await;
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
}

/// While its transaction waits, a payout neither fails nor gets another one, also after a restart.
#[tokio::test(start_paused = true)]
async fn a_waiting_transaction_is_the_only_one_and_never_a_failed_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(3).await;
    assert_eq!(desk.waits(), [IN_FLIGHT]);
    desk.chain().pause();
    desk.rounds(2).await;
    desk.restart();
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settling);
    assert_eq!(desk.attempts(), ["open"]);
    assert_eq!(desk.chain().waiting(), 1);
    desk.chain().unpause();
    desk.chain().mine();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// The node forgets the transaction: the same one goes out again, also from a new process.
#[tokio::test(start_paused = true)]
async fn a_dropped_transaction_is_sent_again_and_no_other_is_signed() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().drop_pool();
    desk.restart();
    desk.round().await;
    assert_eq!(desk.chain().waiting(), 1);
    desk.chain().drop_pool();
    // The adapter sends the same bytes once in half a minute at most.
    desk.round().await;
    assert_eq!(desk.chain().waiting(), 0);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.chain().waiting(), 1);
    desk.chain().mine();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// The process ends while the node has the bytes and gave no answer.
#[tokio::test(start_paused = true)]
async fn a_send_that_was_cut_off_counts_as_sent() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    desk.chain().fail_next_settle(Fault::Stalled);
    let cut = tokio::time::timeout(Duration::from_secs(1), desk.worker.round()).await;
    assert!(cut.is_err());
    let marks = "SELECT ifnull(handed_in_at_ms, 'never') || '' FROM payout_attempt";
    assert_ne!(desk.world.texts(marks), ["never"]);
    desk.chain().pause();
    desk.restart();
    desk.round().await;
    // It is out, whatever the contract would say to a new one.
    assert_eq!(desk.state(&invoice), State::Settling);
    assert_eq!(desk.attempts(), ["open"]);
}

/// A transaction that was reverted is followed by another one, after a wait and not without end.
#[tokio::test(start_paused = true)]
async fn a_reverted_payout_is_signed_again_after_a_wait_and_five_times_at_most() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    for signed in 1..=5 {
        // Tried while the contract pays, and included while it does not.
        desk.chain().unpause();
        desk.chain().hold();
        while desk.attempts().len() < signed {
            desk.round().await;
            desk.pass(HALF_MINUTE).await;
        }
        assert_eq!(desk.chain().waiting(), 1);
        desk.chain().pause();
        desk.chain().mine();
        desk.round().await;
        assert_eq!(desk.waits(), ["its transaction was reverted"]);
        assert_eq!(desk.attempts(), vec!["reverted"; signed]);
        // Not in the same round and not before the wait is over.
        desk.chain().unpause();
        desk.round().await;
        assert_eq!(desk.attempts().len(), signed);
    }
    desk.rounds(80).await;
    // What only a person can end stays the reason that the operator sees.
    for is_ready in [true, false] {
        desk.ready.send_replace(is_ready);
        desk.round().await;
        assert_eq!(desk.attempts().len(), 5);
        assert_eq!(desk.state(&invoice), State::Settling);
        assert_eq!(
            desk.waits(),
            ["as many transactions were recorded as may be: a person has to look at it"]
        );
    }
}

/// Another transaction of the settler takes the account nonce, and then the contract pays nobody.
#[tokio::test(start_paused = true)]
async fn a_payout_that_lost_its_place_fails_only_once_that_is_known() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().use_number();
    desk.chain().pause();
    desk.round().await;
    assert_eq!(desk.attempts(), ["cannot_land"]);
    let used = "its account nonce was used and the transaction can no longer be included";
    assert_eq!(desk.waits(), [used]);
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    desk.chain().unpause();
    desk.chain().mine();
    desk.pass(Duration::from_secs(60)).await;
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["cannot_land", "paid"]);
}

/// One answer that ends a payout, and then the block it came from is gone.
#[tokio::test(start_paused = true)]
async fn an_answer_that_does_not_hold_ends_no_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    let mut stolen = invoice.payout::<FakeSettlement>().unwrap();
    stolen.payee = OTHER.parse().unwrap();
    desk.chain().register(stolen.payee);
    desk.chain().send_outside(&stolen);
    assert_eq!(desk.in_contract(&invoice).await, PayoutState::PaidOtherwise);
    desk.round().await;
    desk.pass(Duration::from_secs(29)).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.chain().replace_block();
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.in_contract(&invoice).await, PayoutState::PaidAsAsked);
}

#[tokio::test(start_paused = true)]
async fn an_invoice_that_was_paid_to_another_ends_as_a_mismatch() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let payout = invoice.payout::<FakeSettlement>().unwrap();
    let thief: Address = OTHER.parse().unwrap();
    desk.chain().register(thief);
    let stolen = desk
        .chain()
        .pay_directly(payout.nonce_hash, thief, payout.amount);
    assert_eq!(stolen, Ok(()));
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::PayoutMismatch);
    desk.rounds(3).await;
    assert_eq!(desk.sent(), []);
}

/// A payment that is gone when the agreement is too old to sign on.
#[tokio::test(start_paused = true)]
async fn nothing_is_signed_on_an_agreement_older_than_ten_minutes() {
    for (minutes, sent) in [(9, 1), (10, 0)] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        desk.round().await;
        desk.pass(Duration::from_secs(minutes * 60)).await;
        desk.second().answer(paid.txid, Ok(None));
        desk.round().await;
        assert_eq!(desk.sent().len(), sent, "{minutes}");
        assert_eq!(desk.state(&invoice), State::Settling);
        if sent == 0 {
            let why = "the second Zcash source does not have the payment";
            assert_eq!(desk.waits(), [why]);
            desk.second().place(&paid, Place::Mined(MINED));
            desk.round().await;
            assert_eq!(desk.sent().len(), 1);
        }
    }
}

/// After a start the transactions that may be out are handed in before another one is signed.
#[tokio::test(start_paused = true)]
async fn a_new_process_signs_nothing_before_it_knows_the_transactions_that_may_be_out() {
    let mut desk = desk();
    let (one, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    let (two, _) = desk.confirmed().await;
    desk.round().await;
    assert_eq!(desk.state(&two), State::Settling);
    desk.restart();
    // The question about the first invoice gets no answer.
    desk.chain().fail_next_read();
    desk.round().await;
    assert_eq!(desk.attempts(), ["open"]);
    let waits = [
        "no answer could be read from the contract",
        "a signed transaction of another invoice goes first",
    ];
    assert_eq!(desk.waits(), waits);
    desk.round().await;
    assert_eq!(desk.attempts(), ["open", "open"]);
    desk.chain().mine();
    desk.rounds(3).await;
    for invoice in [&one, &two] {
        assert_eq!(desk.state(invoice), State::Settled);
    }
}

/// One that waits holds no other: a source that is silent about one payment, and an old contract.
#[tokio::test(start_paused = true)]
async fn an_invoice_that_waits_holds_no_other() {
    let mut desk = desk();
    let (one, paid) = desk.confirmed().await;
    let (two, _) = desk.confirmed().await;
    *desk.second().silent.lock().unwrap() = Some(paid.txid);
    for _ in 0..4 {
        desk.round().await;
        desk.pass(HALF_MINUTE).await;
    }
    assert_eq!(desk.state(&one), State::Confirmed);
    assert_eq!(desk.state(&two), State::Settled);
}

#[tokio::test(start_paused = true)]
async fn a_payout_of_another_contract_is_asked_for_nowhere() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    let other = FakeSettlement::new(id, OTHER.parse().unwrap(), 1);
    let next = setup(other, &desk.now);
    let db = Db::open(&desk.world.dir).unwrap();
    let mut worker = Worker::new(Arc::clone(&next), db, desk.ready.subscribe());
    worker.round().await.unwrap();
    assert_eq!(desk.state(&invoice), State::Confirmed);
    assert_eq!(desk.waits(), ["it was issued for another contract"]);
    assert_eq!(next.settlement.calls(), []);
    assert!(next.sources.second().take_questions().is_empty());
}

/// #146: more was paid than asked, in one transaction. What is above the amount is reported.
#[tokio::test(start_paused = true)]
async fn the_payout_is_the_amount_of_the_invoice_whatever_was_paid() {
    let mut desk = desk();
    let invoice = desk.world.issue(0, HEIGHT);
    let paid = transaction(Pool::Paid, &[to(&invoice, 0, 0, AMOUNT + 1)]);
    desk.mine(&paid, MINED);
    desk.world.step_at(DEEP).await;
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    let sent = desk.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].amount.to_string(), invoice.payout_amount);
    let merchant = desk
        .world
        .texts("SELECT id || '' FROM merchant ORDER BY id");
    let report = format!("possible_surplus transaction -1 1 {}", merchant[0]);
    assert_eq!(desk.world.reported(), [report]);
}

/// #144: a second transaction for an invoice that was served, before its payout and after it.
#[tokio::test(start_paused = true)]
async fn a_second_payment_gives_no_second_payout_and_is_reported() {
    for paid_out in [false, true] {
        let mut desk = desk();
        let (invoice, _) = desk.confirmed().await;
        desk.world.change("UPDATE invoice SET served_at_ms = 5");
        if paid_out {
            desk.rounds(4).await;
            assert_eq!(desk.state(&invoice), State::Settled);
        }
        let second = pay(&invoice, AMOUNT);
        desk.mine(&second, DEEP);
        desk.world.step_at(DEEP + 3).await;
        desk.watched_now();
        *desk.second().next.lock().unwrap() = Some(Arc::new(feed_at(DEEP + 3)));
        desk.rounds(4).await;
        assert_eq!(desk.state(&invoice), State::Settled, "{paid_out}");
        assert_eq!(desk.sent().len(), 1);
        let merchant = desk
            .world
            .texts("SELECT id || '' FROM merchant ORDER BY id");
        let report = format!("possible_surplus transaction -1 {AMOUNT} {}", merchant[0]);
        assert_eq!(desk.world.reported(), [report]);
    }
}

/// Stops between two invoices, and says nothing after that.
#[tokio::test(start_paused = true)]
async fn the_worker_runs_until_it_is_told_to_stop() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let (stop, stopped) = watch::channel(false);
    let db = Db::open(&desk.world.dir).unwrap();
    let worker = Worker::new(Arc::clone(&desk.setup), db, desk.ready.subscribe());
    let running = worker.run(stopped);
    let told = async {
        while desk.state(&invoice) != State::Settled {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        stop.send(true).unwrap();
    };
    let limit = Duration::from_secs(120);
    let both = async { tokio::join!(running, told) };
    tokio::time::timeout(limit, both).await.unwrap();
    assert_eq!(desk.sent().len(), 1);

    // Nobody is left who could tell it, and a stop that came first leaves every invoice as it is.
    let (invoice, _) = desk.confirmed().await;
    let (stop, stopped) = watch::channel(true);
    drop(stop);
    let db = Db::open(&desk.world.dir).unwrap();
    Worker::new(Arc::clone(&desk.setup), db, desk.ready.subscribe())
        .run(stopped)
        .await;
    assert_eq!(desk.state(&invoice), State::Confirmed);
}

const NO_TIP: &str = "the watcher stored no chain tip a short time ago";
const NOT_READY: &str = "the watcher's last turn did not end well, or there was none yet";

/// Before the first good turn, and when one goes wrong while the sources are asked.
#[tokio::test(start_paused = true)]
async fn nothing_is_queued_while_the_watcher_is_not_ready() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    desk.ready.send_replace(false);
    desk.rounds(2).await;
    assert_eq!(desk.waits(), [NOT_READY]);
    assert!(desk.second().take_asked().is_empty());

    desk.ready.send_replace(true);
    let ready = desk.ready.clone();
    let off = |_: &World, _: &Setup| {
        ready.send_replace(false);
    };
    desk.round_with(paid.txid, off).await;
    assert!(!desk.second().take_asked().is_empty());
    assert_eq!(desk.waits(), [NOT_READY]);
    assert_eq!(desk.state(&invoice), State::Confirmed);
    assert!(desk.world.texts("SELECT 'queued' FROM payout").is_empty());

    desk.ready.send_replace(true);
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert!(desk.waits().is_empty());
}

/// The invoice is queued. Its agreement is new enough to sign on, or both sources are asked again.
#[tokio::test(start_paused = true)]
async fn nothing_is_signed_while_the_watcher_is_not_ready() {
    for asked_again in [false, true] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        desk.round().await;
        if asked_again {
            desk.pass(Duration::from_secs(11 * 60)).await;
            let ready = desk.ready.clone();
            let off = |_: &World, _: &Setup| {
                ready.send_replace(false);
            };
            desk.round_with(paid.txid, off).await;
        } else {
            desk.ready.send_replace(false);
            desk.round().await;
        }
        assert_eq!(desk.waits(), [NOT_READY], "{asked_again}");
        assert!(desk.attempts().is_empty(), "{asked_again}");
        assert_eq!(desk.state(&invoice), State::Settling);
        // What the sources said meanwhile is not kept, and what they said before still is.
        desk.second().take_asked();
        desk.ready.send_replace(true);
        desk.round().await;
        assert_eq!(!desk.second().take_asked().is_empty(), asked_again);
        desk.rounds(4).await;
        assert_eq!(desk.state(&invoice), State::Settled, "{asked_again}");
        assert_eq!(desk.sent().len(), 1);
    }
}

/// The last turn was good, and since then no tip was read for a while.
#[tokio::test(start_paused = true)]
async fn nothing_is_signed_when_the_watcher_read_no_tip_for_a_while() {
    let mut desk = desk();
    let (_, _) = desk.confirmed().await;
    desk.round().await;
    desk.now.fetch_add(51_000, Ordering::SeqCst);
    desk.round().await;
    assert!(desk.attempts().is_empty());
    assert_eq!(desk.waits(), [NO_TIP]);
    desk.watched_now();
    desk.round().await;
    assert_eq!(desk.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_payout_is_not_tried_again_while_the_watcher_is_not_ready() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().pause();
    desk.rounds(1).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    desk.chain().unpause();
    let setback = desk.waits();
    desk.ready.send_replace(false);
    desk.round().await;
    // Until it is due the operator sees why it failed.
    assert_eq!(desk.waits(), setback);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    assert_eq!(desk.waits(), [NOT_READY]);
    desk.ready.send_replace(true);
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
}

/// The reason of a setback stays until the next transaction is due.
#[tokio::test(start_paused = true)]
async fn a_reverted_payout_is_not_signed_again_while_the_watcher_is_not_ready() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().pause();
    desk.chain().mine();
    desk.round().await;
    desk.chain().unpause();
    desk.ready.send_replace(false);
    desk.round().await;
    assert_eq!(desk.waits(), ["its transaction was reverted"]);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.waits(), [NOT_READY]);
    assert_eq!(desk.attempts(), ["reverted"]);
    assert_eq!(desk.state(&invoice), State::Settling);
}

/// The process ended between the signature and the send. What was never sent is as new as what is not
/// signed, and what may be out is followed.
#[tokio::test(start_paused = true)]
async fn only_a_transaction_that_was_handed_in_is_followed_while_the_watcher_is_not_ready() {
    let marks = "SELECT 'marked' FROM payout_attempt WHERE handed_in_at_ms IS NOT NULL";
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    desk.after_the_answer(|chain| chain.name_no_final_block(true));
    desk.round().await;
    assert_eq!(desk.attempts(), ["open"]);
    desk.chain().name_no_final_block(false);
    desk.ready.send_replace(false);
    desk.restart();
    desk.rounds(3).await;
    assert!(desk.sent().is_empty() && desk.world.texts(marks).is_empty());
    assert_eq!(desk.waits(), [NOT_READY]);

    // The last turn was good, and since then no tip was read for a while.
    desk.ready.send_replace(true);
    desk.now.fetch_add(51_000, Ordering::SeqCst);
    desk.round().await;
    assert!(desk.sent().is_empty() && desk.world.texts(marks).is_empty());
    assert_eq!(desk.waits(), [NO_TIP]);
    desk.watched_now();

    desk.chain().hold();
    desk.round().await;
    assert_eq!((desk.sent().len(), desk.chain().waiting()), (1, 1));
    desk.chain().drop_pool();
    desk.ready.send_replace(false);
    // Nor does it need a tip that was read a short while ago.
    desk.now.fetch_add(51_000, Ordering::SeqCst);
    desk.restart();
    desk.round().await;
    assert_eq!(desk.chain().waiting(), 1);
    desk.chain().mine();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// A watcher that is gone says nothing any more, and its last word was that it is ready.
#[tokio::test(start_paused = true)]
async fn nothing_is_queued_when_nobody_can_say_that_the_watcher_is_ready() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.ready = watch::channel(false).0;
    desk.rounds(2).await;
    assert_eq!(desk.waits(), [NOT_READY]);
    assert_eq!(desk.state(&invoice), State::Confirmed);
}

/// Rule F8, over a payout that is refused, waits, is reverted and is paid.
#[tokio::test(start_paused = true)]
async fn no_line_of_the_log_names_the_nonce_a_hash_a_key_or_a_transaction() {
    http::collect_the_log();
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    // A time of its own finds the lines of this test among those of the others.
    let row = desk.world.id(&invoice);
    let marked = NOW_MS + 987_654_321;
    let sql = format!("UPDATE invoice SET issued_at_ms = {marked} WHERE id = {row}");
    desk.world.change("DROP TRIGGER invoice_terms_are_fixed");
    desk.world.change(&sql);
    desk.second().answer(paid.txid, Ok(None));
    desk.round().await;
    desk.second().place(&paid, Place::Mined(MINED));
    desk.chain().pause();
    desk.rounds(2).await;
    desk.chain().unpause();
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().pause();
    desk.chain().mine();
    desk.rounds(1).await;
    desk.chain().unpause();
    desk.pass(Duration::from_secs(600)).await;
    desk.rounds(6).await;
    assert_eq!(desk.state(&invoice), State::Settled);

    let lines = http::logged(&format!("issued_at_ms={marked}"));
    assert!(lines.len() > 6, "{lines:#?}");
    for line in &lines {
        let is_paid = line.contains("a payout ended");
        assert_ne!(is_paid, line.contains("do not pay by hand"), "{line}");
    }
    let said = |text: &str| lines.iter().any(|line| line.contains(text));
    assert!(said("may_be_out=true") && said("may_be_out=false"));
    assert!(said("a payout is queued") && said("a payout is tried again"));
    assert!(said("state=FAILED_PAYOUT"));
    // The words of the adapter are in the database only.
    assert!(!said("EnforcedPause"));

    let mut secrets = vec![invoice.nonce.clone(), invoice.address.clone()];
    let mut bytes = [
        invoice.nonce_hash,
        invoice.invoice_key,
        invoice.request_digest,
        paid.txid,
    ];
    let signed = desk
        .world
        .texts("SELECT lower(hex(txid)) FROM payout_attempt");
    assert_eq!(signed.len(), 2);
    secrets.extend(signed);
    secrets.extend(bytes.iter().map(hex::encode));
    bytes.iter_mut().for_each(|b| b.reverse());
    secrets.extend(bytes.iter().map(hex::encode));
    let log = http::LOG.lock().unwrap().to_lowercase();
    for secret in secrets {
        assert!(!log.contains(&secret.to_lowercase()));
    }
}

/// The watcher read the payment while the second source was asked, or while the first one was silent.
/// Neither stands for an answer of the first source after the second one.
#[tokio::test(start_paused = true)]
async fn a_first_source_that_is_silent_after_the_second_one_queues_nothing() {
    for read_late in [false, true] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        *desk.second().silent.lock().unwrap() = Some(paid.txid);
        *desk.first().silent.lock().unwrap() = Some(paid.txid);
        let setup = Arc::clone(&desk.setup);
        let world = &desk.world;
        let read = || {
            world.change("UPDATE scan SET last_reading = last_reading + 1");
            world.change("UPDATE payment SET reading = (SELECT last_reading FROM scan)");
        };
        let watcher = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if !read_late {
                read();
            }
            *setup.sources.second().silent.lock().unwrap() = None;
            tokio::time::sleep(Duration::from_millis(500)).await;
            if read_late {
                read();
            }
        };
        let (round, ()) = tokio::join!(desk.worker.round(), watcher);
        round.unwrap();
        assert_ne!(desk.state(&invoice), State::Settling, "{read_late}");
        assert!(desk.world.texts("SELECT 'queued' FROM payout").is_empty());
        if read_late {
            let silent = "the first Zcash source gave no answer after the second one";
            assert_eq!(desk.waits(), [silent]);
        }
        assert_eq!(desk.sent(), []);
    }
}

/// Another server in place of the one with this feed.
type Answers<'a> = &'a dyn Fn(&Feed) -> Feed;

/// Both sources have the payment deep at one height, in the blocks of two chains.
#[tokio::test(start_paused = true)]
async fn the_same_height_in_another_block_is_no_agreement() {
    let other = "the second Zcash source has the payment in another block";
    let mute = |_: &Feed| {
        let mut feed = feed_at(DEEP);
        feed.blocks = Some(Err(SourceError::Unavailable));
        feed
    };
    let fork = |feed: &Feed| {
        let mut other = Feed::of(&feed.chain.fork(1, MINED, &[NONE; 4]));
        other.tip = DEEP;
        other
    };
    let cases: [(bool, Answers<'_>, &str); 3] = [
        (false, &fork, other),
        (false, &mute, "the second Zcash source gave no answer"),
        (
            true,
            &mute,
            "the first Zcash source gave no answer after the second one",
        ),
    ];
    for (at_first, answers, why) in cases {
        let mut desk = desk();
        let (invoice, _) = desk.confirmed().await;
        let source = [desk.second(), desk.first()][usize::from(at_first)];
        *source.next.lock().unwrap() = Some(Arc::new(answers(&source.feed)));
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Confirmed, "{why}");
        assert_eq!(desk.waits(), [why]);
        let source = [desk.second(), desk.first()][usize::from(at_first)];
        *source.next.lock().unwrap() = None;
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settling, "{why}");
    }
}

/// The time that passed decides, not a clock that somebody set.
#[tokio::test(start_paused = true)]
async fn a_clock_that_is_set_makes_no_agreement_younger_and_no_wait_shorter() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    desk.round().await;
    desk.pass(Duration::from_secs(11 * 60)).await;
    desk.now.fetch_sub(5 * 60 * 1_000, Ordering::SeqCst);
    desk.watched_now();
    desk.second().answer(paid.txid, Ok(None));
    desk.round().await;
    assert!(desk.attempts().is_empty());

    desk.second().place(&paid, Place::Mined(MINED));
    desk.chain().pause();
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    for hours in [1, -3] {
        let ms: i64 = hours * 60 * 60 * 1_000;
        desk.now.fetch_add(ms.cast_unsigned(), Ordering::SeqCst);
        desk.watched_now();
        desk.round().await;
        let setbacks = "SELECT setbacks || '' FROM payout";
        assert_eq!(desk.world.texts(setbacks), ["1"], "{hours}");
    }
    desk.chain().unpause();
    desk.pass(HALF_MINUTE).await;
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
}

/// A payment in a block that is not final ends nothing. When the block is replaced the same transaction
/// goes out again.
#[tokio::test(start_paused = true)]
async fn an_invoice_is_settled_only_in_a_final_block() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold_finality();
    desk.rounds(6).await;
    assert_eq!(desk.state(&invoice), State::Settling);
    assert_eq!(desk.attempts(), ["open"]);
    assert_eq!(desk.waits(), [IN_FLIGHT]);
    desk.chain().replace_block();
    desk.rounds(2).await;
    assert_eq!((desk.sent().len(), desk.attempts().len()), (2, 1));
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.chain().finalize();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// Another transaction takes the account nonce, the contract is paused, and then the block of that other
/// one is replaced. The payout never failed, and its first transaction pays it.
#[tokio::test(start_paused = true)]
async fn a_payout_that_lost_its_place_for_a_while_does_not_fail() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().hold_finality();
    desk.chain().use_number();
    desk.chain().pause();
    for _ in 0..4 {
        desk.rounds(1).await;
        assert_eq!(desk.state(&invoice), State::Settling);
        assert_eq!(desk.attempts(), ["open"]);
    }
    desk.chain().replace_block();
    desk.chain().unpause();
    desk.rounds(2).await;
    desk.chain().mine();
    desk.chain().finalize();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// The contract holds a payment that another transaction made, while the one of the worker is still out.
/// The invoice waits for the end of that one, also in a new process, and the next invoice comes after it.
#[tokio::test(start_paused = true)]
async fn a_paid_invoice_waits_for_the_end_of_its_own_transaction() {
    let mut desk = desk();
    let (one, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    let (two, _) = desk.confirmed().await;
    desk.round().await;
    let payout = one.payout::<FakeSettlement>().unwrap();
    let (hash, payee, amount) = (payout.nonce_hash, payout.payee, payout.amount);
    assert_eq!(desk.chain().pay_directly(hash, payee, amount), Ok(()));
    desk.chain().drop_pool();
    desk.restart();
    desk.rounds(2).await;
    let paid = "the merchant is paid, and another transaction of the invoice may still be included";
    assert_eq!(desk.waits()[0], paid);
    assert_eq!(desk.state(&one), State::Settling);
    assert_eq!(desk.attempts()[0], "open");
    // The bytes are with the node again, and the contract refuses them in their block.
    assert!(desk.chain().waiting() > 0);
    desk.chain().mine();
    desk.rounds(5).await;
    assert_eq!(desk.state(&one), State::Settled);
    assert_eq!(desk.state(&two), State::Settled);
    assert_eq!(desk.attempts(), ["reverted", "paid"]);
}

/// The payment is in a final block, the node is late with its receipt, and the contract is paused. That
/// is no failed payout and no lost place.
#[tokio::test(start_paused = true)]
async fn a_hidden_receipt_of_a_paid_invoice_fails_no_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.after_the_answer(|chain| {
        chain.mine();
        chain.pause();
        chain.hide_receipts(1);
    });
    desk.round().await;
    assert_eq!(desk.attempts(), ["open"]);
    let asked = "the contract holds a payment and is asked once more";
    assert_eq!(desk.waits(), [asked]);
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
    let setbacks = desk.world.texts("SELECT setbacks || '' FROM payout");
    assert_eq!(setbacks, ["0"]);
}

/// The transaction got into a final block after the contract said that the invoice is not paid.
#[tokio::test(start_paused = true)]
async fn a_payment_that_lands_after_the_answer_is_not_a_reverted_one() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.after_the_answer(FakeSettlement::mine);
    desk.round().await;
    let not_yet = "its transaction is in a block and the contract does not know it";
    assert_eq!(desk.waits(), [not_yet]);
    assert_eq!(desk.attempts(), ["open"]);
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// The payout is refused, and the invoice was paid from outside since the contract was asked.
#[tokio::test(start_paused = true)]
async fn a_refused_payout_of_an_invoice_that_was_paid_since_does_not_fail() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.round().await;
    let payout = invoice.payout::<FakeSettlement>().unwrap();
    desk.after_the_answer(move |chain| {
        let paid = chain.pay_directly(payout.nonce_hash, payout.payee, payout.amount);
        assert_eq!(paid, Ok(()));
        chain.pause();
    });
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    let asked = "the contract holds a payment and is asked once more";
    assert_eq!(desk.waits(), [asked]);
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert!(desk.attempts().is_empty());
}

/// A node that takes back a block it called final. The end that was written is taken back too.
#[tokio::test(start_paused = true)]
async fn an_end_that_the_node_takes_back_opens_the_transaction_again() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().pause();
    desk.chain().mine();
    desk.round().await;
    assert_eq!(desk.attempts(), ["reverted"]);
    desk.chain().unpause();
    desk.chain().reorg_block();
    desk.pass(HALF_MINUTE).await;
    desk.round().await;
    assert_eq!(desk.attempts(), ["open"]);
    desk.chain().mine();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["paid"]);
}

/// The node takes no transaction. The one that is first holds the next invoice, with a line and without a
/// failed payout, and both are paid when the node takes it.
#[tokio::test(start_paused = true)]
async fn a_transaction_that_the_node_declines_holds_the_later_ones_until_it_is_taken() {
    let mut desk = desk();
    let (one, _) = desk.confirmed().await;
    let (two, _) = desk.confirmed().await;
    desk.chain().refuse_sends(true);
    desk.rounds(5).await;
    let held = "the settlement adapter is waiting";
    assert_eq!(desk.waits(), [IN_FLIGHT, held]);
    assert_eq!(desk.attempts(), ["open"]);
    desk.chain().refuse_sends(false);
    desk.rounds(6).await;
    for invoice in [&one, &two] {
        assert_eq!(desk.state(invoice), State::Settled);
    }
    assert_eq!(desk.attempts(), ["paid", "paid"]);
}

/// Marks the invoice, so that its lines are found among those of the other tests.
fn marked(desk: &Desk, invoice: &Invoice, ms: i64) -> String {
    let (row, at) = (desk.world.id(invoice), NOW_MS + ms);
    desk.world.change("DROP TRIGGER invoice_terms_are_fixed");
    let sql = format!("UPDATE invoice SET issued_at_ms = {at} WHERE id = {row}");
    desk.world.change(&sql);
    format!("issued_at_ms={at}")
}

/// One line when an invoice starts to wait, none while nothing changes, and an error after an hour.
#[tokio::test(start_paused = true)]
async fn a_long_wait_is_told_once_and_again_after_an_hour() {
    http::collect_the_log();
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    let mark = marked(&desk, &invoice, 123_456_789);
    desk.second().answer(paid.txid, Ok(None));
    for (minutes, lines) in [(0, 1), (1, 1), (58, 1), (1, 2), (1, 2), (59, 3)] {
        desk.pass(Duration::from_secs(minutes * 60)).await;
        desk.round().await;
        assert_eq!(http::logged(&mark).len(), lines, "{minutes}");
    }
    let levels = http::logged(&mark);
    let is_error = |line: &String| line.contains("ERROR");
    assert_eq!(
        levels.iter().map(is_error).collect::<Vec<_>>(),
        [false, true, true]
    );
}

/// An operator who sees one line after another, each with another reason, still has to be told that the payout
/// does not come.
#[tokio::test(start_paused = true)]
async fn a_long_wait_is_an_error_also_when_its_reason_changes() {
    http::collect_the_log();
    for goes_back in [false, true] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let mark = marked(&desk, &invoice, 666_000_001 + i64::from(goes_back));
        desk.second().answer(paid.txid, Ok(None));
        let errors = || {
            let lines = http::logged(&mark).into_iter();
            lines.filter(|line| line.contains("ERROR")).count()
        };
        let id = desk.world.id(&invoice);
        for (minutes, expected) in [(59, 0), (62, 1), (119, 1), (123, 2)] {
            while desk.now.load(Ordering::SeqCst) < NOW_MS as u64 + minutes * 60_000 {
                if goes_back {
                    // As when a step had no time for its payment.
                    for state in ["SEEN", "CONFIRMED"] {
                        let sql = format!("UPDATE invoice SET state = '{state}' WHERE id = {id}");
                        desk.world.change(&sql);
                        desk.round().await;
                    }
                } else {
                    desk.ready.send_modify(|ready| *ready = !*ready);
                    desk.round().await;
                }
                desk.pass(HALF_MINUTE).await;
            }
            assert_eq!(errors(), expected, "{goes_back} {minutes}");
        }
    }
}

/// The payment of a queued invoice left the chain. No state leads back, so the operator is told at once.
#[tokio::test(start_paused = true)]
async fn a_queued_invoice_whose_payment_left_the_chain_is_an_error_at_once() {
    http::collect_the_log();
    for (place, ms) in [
        (None, 1),
        (Some(Place::Mempool), 2),
        (Some(Place::NotOnChain), 3),
    ] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let mark = marked(&desk, &invoice, 555_000_000 + ms);
        desk.round().await;
        desk.pass(Duration::from_secs(11 * 60)).await;
        match place {
            Some(place) => desk.second().place(&paid, place),
            None => desk.second().answer(paid.txid, Ok(None)),
        }
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settling);
        assert_eq!(desk.sent(), []);
        let last = http::logged(&mark).pop().unwrap();
        assert!(
            last.contains("ERROR") && last.contains("do not pay by hand"),
            "{last}"
        );
        let check = "check the payment of the invoice on the Zcash chain";
        assert!(last.contains(check) && last.contains("signed=0"), "{last}");
    }
}

/// Only what is mined in time counts for the invoice, so a later payment is not reported as above it.
#[tokio::test(start_paused = true)]
async fn a_payment_after_the_deadline_is_no_surplus() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let late = pay(&invoice, AMOUNT);
    let height = invoice.heights.deadline + 1;
    desk.mine(&late, height);
    desk.world.step_at(height + 3).await;
    desk.watched_now();
    for source in [desk.first(), desk.second()] {
        *source.next.lock().unwrap() = Some(Arc::new(feed_at(height + 3)));
    }
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    let is_surplus = |report: &String| report.contains("surplus");
    assert!(!desk.world.reported().iter().any(is_surplus));
}

/// The wallet has the payment in another block now, and the sources do not. A queued invoice stays queued.
#[tokio::test(start_paused = true)]
async fn a_payment_that_the_wallet_has_elsewhere_now_queues_and_signs_nothing() {
    http::collect_the_log();
    for (is_queued, state) in [(false, State::Seen), (true, State::Settling)] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let mark = marked(&desk, &invoice, 444_000_003);
        desk.queued_before(state).await;
        desk.round_with(paid.txid, |world, _| {
            world.change("UPDATE listed SET height = height + 1");
        })
        .await;
        assert_eq!(desk.state(&invoice), state);
        let waits: &[&str] = if is_queued { &[DISAGREE] } else { &[] };
        assert_eq!(desk.waits(), waits);
        assert!(desk.attempts().is_empty());
        if is_queued {
            told_a_person_when_queued(&mark, state);
        }
    }
}

/// The invoice is paid without the second payment, so it stays `CONFIRMED`. The wallet has that one elsewhere.
#[tokio::test(start_paused = true)]
async fn nothing_is_queued_while_the_wallet_has_any_payment_elsewhere() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let extra = pay(&invoice, AMOUNT);
    desk.mine(&extra, MINED);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    let txid = hex::encode(extra.txid);
    desk.round_with(extra.txid, |world, _| {
        world.change(&format!(
            "UPDATE listed SET height = height + 1 WHERE txid = X'{txid}'"
        ));
    })
    .await;
    assert_eq!(desk.state(&invoice), State::Confirmed);
    assert_eq!(desk.waits(), [DISAGREE]);
}

/// Two payments reach the amount together, and the wallet has one of them no more.
#[tokio::test(start_paused = true)]
async fn a_part_of_the_payments_that_the_wallet_still_has_is_not_enough() {
    let mut desk = desk();
    let invoice = desk.world.issue(0, HEIGHT);
    let parts = [
        pay(&invoice, AMOUNT / 2),
        pay(&invoice, AMOUNT - AMOUNT / 2),
    ];
    for part in &parts {
        desk.mine(part, MINED);
    }
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.world.said.listed.pop();
    desk.world.step_at(DEEP).await;
    desk.pass(Duration::from_secs(11 * 60)).await;
    desk.second().take_questions();
    desk.round().await;
    let gone = "the wallet's deep payments no longer confirm the invoice";
    assert_eq!(desk.waits(), [gone]);
    // No answer of a source would help.
    assert!(desk.second().take_questions().is_empty());
    assert!(desk.attempts().is_empty());
}

/// One payment of the invoice cannot be what the source says now. So nothing of that look counts, and the
/// deep payment is not taken as it was read before.
#[tokio::test(start_paused = true)]
async fn a_payment_that_cannot_be_true_leaves_no_older_reading_to_count() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let more = pay(&invoice, AMOUNT / 2);
    desk.mine(&more, DEEP);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    assert_eq!(desk.state(&invoice), State::Confirmed);
    let txid = hex::encode(more.txid);
    let sql = format!("UPDATE payment SET value_zat = value_zat + 1 WHERE txid = x'{txid}'");
    desk.world.change(&sql);
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Seen);
    assert_eq!(desk.sent(), []);
}

/// A source that has the payment in one chain and answers for its block from another one.
#[tokio::test(start_paused = true)]
async fn a_source_that_changes_its_chain_between_two_answers_agrees_with_nothing() {
    for (of_second, why) in [(true, NO_FIT), (false, NOT_AGAIN)] {
        let mut desk = desk();
        let (invoice, _) = desk.confirmed().await;
        let mut other = Feed::of(&desk.first().feed.chain.fork(1, MINED, &[NONE; 4]));
        other.tip = DEEP;
        let other = Arc::new(other);
        // What the one says of the block is what the other one says too.
        if of_second {
            *desk.second().then.lock().unwrap() = Some(Arc::clone(&other));
        } else {
            *desk.second().next.lock().unwrap() = Some(Arc::clone(&other));
        }
        *desk.first().then.lock().unwrap() = Some(other);
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Confirmed, "{why}");
        assert_eq!(desk.waits(), [why]);
    }
}

const NO_FIT: &str = "the answers of the second Zcash source do not fit each other";
const NOT_AGAIN: &str = "the first Zcash source did not show the same payments again";
const DISAGREE: &str = "the first Zcash answers disagree with the wallet";

/// Several servers can stand behind one address: one names the block, and another one, on another chain,
/// says that the payment is at that height. Another payment is in the block.
#[tokio::test(start_paused = true)]
async fn a_block_that_does_not_hold_the_payment_is_no_agreement() {
    for (at_first, why) in [(false, NO_FIT), (true, NOT_AGAIN)] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        desk.mine(&pay(&invoice, AMOUNT), MINED);
        desk.world.step_at(DEEP).await;
        desk.watched_now();
        let source = [desk.second(), desk.first()][usize::from(at_first)];
        *source.blockless.lock().unwrap() = Some(paid.txid);
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Confirmed, "{why}");
        assert_eq!(desk.waits(), [why]);
        let source = [desk.second(), desk.first()][usize::from(at_first)];
        *source.blockless.lock().unwrap() = None;
        desk.rounds(4).await;
        assert_eq!(desk.state(&invoice), State::Settled, "{why}");
    }
}

/// Two payments in one block: it is one question before the payments and one after them.
#[tokio::test(start_paused = true)]
async fn a_block_is_asked_for_once_before_its_payments_and_once_after_them() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.mine(&pay(&invoice, AMOUNT), MINED);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    let first = ["blocks", "transaction", "transaction", "blocks"];
    assert_eq!(desk.first().take_questions(), first);
    let second = [
        "tip",
        "blocks",
        "transaction",
        "transaction",
        "blocks",
        "tip",
    ];
    assert_eq!(desk.second().take_questions(), second);
}

/// The payment is deep at one of the two tips that the second source names, and not at the other one.
#[tokio::test(start_paused = true)]
async fn the_lower_tip_of_the_second_source_decides_how_deep_a_payment_is() {
    for (before, after) in [(DEEP, DEEP - 1), (DEEP - 1, DEEP)] {
        let mut desk = desk();
        let (invoice, _) = desk.confirmed().await;
        *desk.second().next.lock().unwrap() = Some(Arc::new(feed_at(before)));
        *desk.second().then.lock().unwrap() = Some(Arc::new(feed_at(after)));
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Confirmed, "{before}");
        let shallow = "the payment is not deep enough at the second Zcash source";
        assert_eq!(desk.waits(), [shallow]);
        *desk.second().next.lock().unwrap() = Some(Arc::new(feed_at(DEEP)));
        desk.round().await;
        assert_eq!(desk.state(&invoice), State::Settling, "{before}");
    }
}

/// Both sources agreed on a payment. Another one, or the same one in another block, is what confirms the
/// invoice when the payout is to be signed.
#[tokio::test(start_paused = true)]
async fn nothing_is_signed_for_a_payment_that_no_source_was_asked_for() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.world.said.listed.clear();
    let other = pay(&invoice, AMOUNT);
    desk.world.mine(&other, MINED);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.second().take_asked();
    desk.round().await;
    // The first payment is in no block of the wallet, so nobody has to confirm it.
    assert_eq!(desk.second().take_asked(), [other.txid]);
    let unknown = "the second Zcash source does not have the payment";
    assert_eq!(desk.waits(), [unknown]);
    // The agreement of before does not count again when its payment is back.
    desk.world.list(&paid, MINED);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.round().await;
    assert!(desk.attempts().is_empty());
    // It leaves the chain for good, and both sources have the other one.
    desk.world.said.listed.retain(|item| item.txid != paid.txid);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    for source in [desk.first(), desk.second()] {
        source.place(&paid, Place::NotOnChain);
        source.place(&other, Place::Mined(MINED));
    }
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_payment_in_another_block_since_the_agreement_is_asked_for_again() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.world.mine(&paid, HEIGHT);
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    desk.round().await;
    assert!(desk.attempts().is_empty());
    let elsewhere = "the second Zcash source has the payment in another block";
    assert_eq!(desk.waits(), [elsewhere]);
    desk.mine(&paid, HEIGHT);
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.sent().len(), 1);
}

/// Another payment is stored while the sources are asked, with a number from before they were.
#[tokio::test(start_paused = true)]
async fn a_payment_that_was_stored_since_is_asked_for_first() {
    http::collect_the_log();
    for state in [State::Confirmed, State::Settling] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        let mark = marked(&desk, &invoice, 444_000_004);
        desk.queued_before(state).await;
        desk.round_with(paid.txid, |world, _| {
            world.change(
                "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, seen_mined, \
                first_seen_decided, reading, tried) SELECT invoice_id, randomblob(32), value_zat, \
                place, mined_height, seen_mined, first_seen_decided, 1, 1 FROM payment",
            );
            world.change(
                "INSERT INTO listed (txid, height) SELECT txid, mined_height FROM payment \
                WHERE txid NOT IN (SELECT txid FROM listed)",
            );
        })
        .await;
        assert_eq!(desk.state(&invoice), state);
        let changed = "the deep payments changed while the sources were asked";
        assert_eq!(desk.waits(), [changed]);
        assert!(desk.attempts().is_empty());
        told_a_person_when_queued(&mark, state);
    }
}

/// The payment is gone. The worker reads that and does not know of another one, or another one reads it and
/// the worker gets no answer.
#[tokio::test(start_paused = true)]
async fn a_worker_that_did_not_read_every_payment_brings_no_invoice_to_a_review() {
    for reads_it in [true, false] {
        let mut desk = desk();
        let (invoice, paid) = desk.confirmed().await;
        desk.round_with(paid.txid, |world, setup| {
            world.change("DELETE FROM listed");
            let (answer, change) = if reads_it {
                let other = "INSERT INTO payment (invoice_id, txid, value_zat, place, seen_mined, \
                    first_seen_decided, reading, tried) SELECT invoice_id, randomblob(32), 1, \
                    'not_on_chain', 0, first_seen_decided, 1, 1 FROM payment";
                (Ok(None), other)
            } else {
                let gone = "UPDATE payment SET place = 'gone', mined_height = NULL, \
                    reading = 1000000";
                (Err(SourceError::Unavailable), gone)
            };
            setup.sources.first().answer(paid.txid, answer);
            world.change(change);
        })
        .await;
        assert_eq!(desk.state(&invoice), State::Seen, "{reads_it}");
        assert!(desk.world.texts("SELECT 'queued' FROM payout").is_empty());
    }
}

/// The invoice is queued, and the wallet has the payment elsewhere before anything is signed.
#[tokio::test(start_paused = true)]
async fn nothing_is_signed_for_a_payment_that_the_wallet_does_not_have() {
    http::collect_the_log();
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let mark = marked(&desk, &invoice, 444_000_001);
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.world.change("UPDATE listed SET height = height + 1");
    desk.first().take_questions();
    desk.second().take_questions();
    desk.round().await;
    assert!(desk.attempts().is_empty());
    let gone = "the wallet's deep payments no longer confirm the invoice";
    assert_eq!(desk.waits(), [gone]);
    let last = http::logged(&mark).pop().unwrap();
    let check = "check the payment of the invoice on the Zcash chain";
    for part in ["ERROR", "signed=0", check, "do not pay by hand"] {
        assert!(last.contains(part), "{last}");
    }
    // That is known without a question.
    assert!(desk.first().take_questions().is_empty());
    assert!(desk.second().take_questions().is_empty());
    desk.world.change("UPDATE listed SET height = height - 1");
    desk.rounds(4).await;
    assert_eq!(desk.state(&invoice), State::Settled);
}

/// As many partial payments as are kept, and then one of the whole amount.
#[tokio::test(start_paused = true)]
async fn the_order_of_the_payments_is_the_same_at_both_sources() {
    let mut desk = desk();
    let invoice = desk.world.issue(0, HEIGHT);
    let parts: Vec<_> = (0..16).map(|_| pay(&invoice, AMOUNT / 32)).collect();
    for part in &parts {
        desk.mine(part, MINED);
    }
    desk.world.step_at(DEEP).await;
    let whole = loop {
        let whole = pay(&invoice, AMOUNT);
        if parts.iter().any(|part| part.txid > whole.txid) {
            break whole;
        }
    };
    desk.mine(&whole, MINED + 1);
    desk.world.step_at(DEEP + 1).await;
    desk.watched_now();
    assert_eq!(desk.state(&invoice), State::Confirmed);
    for source in [desk.first(), desk.second()] {
        *source.next.lock().unwrap() = Some(Arc::new(feed_at(DEEP + 1)));
    }
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling, "{:?}", desk.waits());
}

/// Every answer comes in time, and all of them together take longer than an agreement lasts.
#[tokio::test(start_paused = true)]
async fn sources_that_are_too_slow_for_an_agreement_are_a_reason_to_wait() {
    let mut desk = desk();
    let invoice = desk.world.issue(0, HEIGHT);
    for _ in 0..30 {
        let paid = pay(&invoice, AMOUNT);
        desk.mine(&paid, MINED);
    }
    desk.world.step_at(DEEP).await;
    desk.watched_now();
    for source in [desk.first(), desk.second()] {
        *source.delay.lock().unwrap() = Duration::from_millis(9_900);
    }
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
    desk.round().await;
    assert!(desk.attempts().is_empty());
    let slow = "no agreement of the Zcash sources held until the payout was to be signed";
    assert_eq!(desk.waits(), [slow]);
}

/// The process ends between the end of a transaction and the wait after it: both are written, or none.
#[tokio::test(start_paused = true)]
async fn the_end_of_a_transaction_and_the_wait_after_it_are_one_write() {
    let mut desk = desk();
    desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().pause();
    desk.chain().mine();
    desk.world.change(
        "CREATE TRIGGER stopped BEFORE UPDATE ON payout BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    );
    desk.round().await;
    assert_eq!(desk.attempts(), ["open"]);
    desk.world.change("DROP TRIGGER stopped");
    desk.round().await;
    assert_eq!(desk.attempts(), ["reverted"]);
    let now = desk.now.load(Ordering::SeqCst);
    let sql = format!("SELECT setbacks || ' ' || (next_try_ms - {now}) FROM payout");
    assert_eq!(desk.world.texts(&sql), ["1 30000"]);
}

/// A transaction was signed and stored, and the invoice was paid from outside before it was handed in.
#[tokio::test(start_paused = true)]
async fn a_transaction_that_was_never_handed_in_ends_as_never_sent() {
    let mut desk = desk();
    let (one, _) = desk.confirmed().await;
    desk.round().await;
    desk.after_the_answer(|chain| chain.name_no_final_block(true));
    desk.round().await;
    assert_eq!(
        (desk.attempts(), desk.sent().len()),
        (vec!["open".to_owned()], 0)
    );
    desk.chain().name_no_final_block(false);
    let payout = one.payout::<FakeSettlement>().unwrap();
    let (hash, payee, amount) = (payout.nonce_hash, payout.payee, payout.amount);
    assert_eq!(desk.chain().pay_directly(hash, payee, amount), Ok(()));
    desk.restart();
    desk.rounds(3).await;
    assert_eq!(desk.state(&one), State::Settled);
    assert_eq!(desk.attempts(), ["never_sent"]);
    // Its account nonce is free, so the next payout is signed and paid.
    let (two, _) = desk.confirmed().await;
    desk.rounds(6).await;
    assert_eq!(desk.state(&two), State::Settled);
    assert_eq!(desk.attempts(), ["never_sent", "paid"]);
}

/// The invoice is paid, and the adapter cannot account for what was stored. The record says just that.
#[tokio::test(start_paused = true)]
async fn a_stored_transaction_that_cannot_be_proven_is_not_called_the_paying_one() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    let payout = invoice.payout::<FakeSettlement>().unwrap();
    let (hash, payee, amount) = (payout.nonce_hash, payout.payee, payout.amount);
    assert_eq!(desk.chain().pay_directly(hash, payee, amount), Ok(()));
    desk.world.change("DROP TRIGGER payout_attempt_is_fixed");
    desk.world
        .change("UPDATE payout_attempt SET record = x'00'");
    desk.restart();
    desk.rounds(3).await;
    assert_eq!(desk.state(&invoice), State::Settled);
    assert_eq!(desk.attempts(), ["not_proven"]);
}

/// The node shows a receipt of a payment that the contract does not hold in the final block. Only the
/// answer of the contract ends a payout.
#[tokio::test(start_paused = true)]
async fn a_receipt_alone_settles_no_invoice() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().hold();
    desk.rounds(2).await;
    desk.chain().use_number();
    for _ in 0..3 {
        desk.chain().answer_a_false_receipt();
        desk.rounds(1).await;
        assert_eq!(desk.in_contract(&invoice).await, PayoutState::NotPaid);
        assert_eq!(desk.state(&invoice), State::Settling);
        let unknown = "its transaction is in a block and the contract does not know it";
        assert_eq!(desk.waits(), [unknown]);
        assert_eq!(desk.attempts(), ["open"]);
    }
}
