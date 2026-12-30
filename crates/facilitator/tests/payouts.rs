//! The payout worker: two Zcash sources that a test sets, a payout chain in memory, and a clock that
//! goes only when a test says so.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod http;
mod world;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bsc_settle::fake::{Call, FakeSettlement, Fault};
use bsc_settle::{Address, ChainId, TokenAmount};
use facilitator::db::{Db, FILE};
use facilitator::invoice::Invoice;
use facilitator::payout::{Config, SecondSource, SecondSourceError, Worker};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::params::TESTNET;
use pay_core::settlement::{Payout, PayoutState, Settlement};
use world::support::{blocks, data_dir, transaction, Feed, Pool, TestTransaction, HEIGHT};
use world::{pay, seed, to, world, Said, Source, World, AMOUNT, NOW_MS};
use zcash_watch::{Place, SourceError};

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const OTHER: &str = "0x0000000000000000000000000000000000000B0b";
const FIRST_URL: &str = "https://one.example:443";
const SECOND_URL: &str = "https://two.example:443";

/// The block of every payment, and the first tip at which it is deep.
const MINED: u32 = HEIGHT + 1;
const DEEP: u32 = HEIGHT + 3;

const HALF_MINUTE: Duration = Duration::from_secs(30);

type Setup = Config<FakeSettlement, Source, Source, Said>;
type Paying = Worker<FakeSettlement, Source, Source, Said>;

struct Desk {
    world: World,
    worker: Paying,
    setup: Arc<Setup>,
    now: Arc<AtomicU64>,
}

fn source() -> Source {
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[]])));
    source.feed.tip = DEEP;
    source
}

fn setup(settlement: FakeSettlement, now: &Arc<AtomicU64>) -> Arc<Setup> {
    let accounts = [(0, (seed(0), HEIGHT)), (1, (seed(1), HEIGHT))];
    let now = Arc::clone(now);
    Arc::new(Config {
        params: TESTNET,
        settlement,
        chain: source(),
        second: SecondSource::new(FIRST_URL, SECOND_URL, source()).unwrap(),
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
    let worker = Worker::new(Arc::clone(&setup), Db::open(&world.dir).unwrap());
    Desk {
        world,
        worker,
        setup,
        now,
    }
}

const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";

impl Desk {
    fn chain(&self) -> &FakeSettlement {
        &self.setup.settlement
    }

    fn second(&self) -> &Source {
        self.setup.second.client()
    }

    /// Both sources and the wallet have the transaction in this block.
    fn mine(&mut self, transaction: &TestTransaction, height: u32) {
        self.world.mine(transaction, height);
        for source in [&self.setup.chain, self.second()] {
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
        let old = [(&self.setup.chain, &next.chain)];
        for (from, to) in old
            .into_iter()
            .chain([(self.second(), next.second.client())])
        {
            *to.answers.lock().unwrap() = from.answers.lock().unwrap().clone();
        }
        let db = Db::open(&self.world.dir).unwrap();
        self.setup = Arc::clone(&next);
        self.worker = Worker::new(next, db);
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
    let mut feed = Feed::of(&blocks(HEIGHT, &[&[]]));
    feed.tip = tip;
    feed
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
        let made = SecondSource::new(first, second, ());
        assert_eq!(made.err(), Some(SecondSourceError::Same), "{second}");
    }
    for second in ["https://two.example", "https://one.example:9067"] {
        assert!(SecondSource::new("https://one.example", second, ()).is_ok());
    }
    for none in ["", "one.example", "ftp://one.example", "https://"] {
        let made = SecondSource::new("https://one.example", none, ());
        assert_eq!(made.err(), Some(SecondSourceError::Address), "{none}");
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
        // The wallet has it in no block any more.
        desk.world.change("DELETE FROM listed");
        desk.world.change("DELETE FROM detection");
        desk.world
            .change("UPDATE scan SET scanned_height = scanned_height");
        match place {
            Some(place) => desk.setup.chain.place(&paid, place),
            None => desk.setup.chain.answer(paid.txid, Ok(None)),
        }
        desk.round().await;
        assert_eq!(desk.state(&invoice), state);
        desk.rounds(3).await;
        assert_eq!(desk.sent(), []);
        assert!(desk.world.texts("SELECT 'queued' FROM payout").is_empty());
        assert!(desk.waits().is_empty());
    }
}

/// Both sources have the payment deep, and the first one now in another block.
#[tokio::test(start_paused = true)]
async fn a_payment_that_changed_its_block_while_the_second_source_was_asked_is_not_queued() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    desk.world
        .change(&format!("UPDATE listed SET height = {HEIGHT}"));
    desk.setup.chain.place(&paid, Place::Mined(HEIGHT));
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Confirmed);
    let changed = "the first Zcash source did not show the same payments again";
    assert_eq!(desk.waits(), [changed]);
    desk.second().place(&paid, Place::Mined(HEIGHT));
    desk.round().await;
    assert_eq!(desk.state(&invoice), State::Settling);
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
        *desk.second().next.lock().unwrap() = Some(Arc::new(feed_at(tip)));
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
        Worker::new(Arc::clone(&desk.setup), Db::open(&backup.1).unwrap()),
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

/// #150: two copies of the database, two processes with the key, one chain.
#[tokio::test(start_paused = true)]
async fn two_workers_on_two_copies_pay_an_invoice_once() {
    let mut desk = desk();
    let (invoice, paid) = desk.confirmed().await;
    let copy = copy_of(&desk.world);
    let twin = setup(desk.chain().restarted(), &desk.now);
    for source in [&twin.chain, twin.second.client()] {
        source.place(&paid, Place::Mined(MINED));
    }
    let mut other = Worker::new(twin, Db::open(&copy.1).unwrap());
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

/// A time that was written by a clock that ran ahead holds nothing.
#[tokio::test(start_paused = true)]
async fn a_clock_that_is_set_back_does_not_hold_a_payout() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    desk.chain().pause();
    desk.rounds(2).await;
    assert_eq!(desk.state(&invoice), State::FailedPayout);
    desk.chain().unpause();
    let year = 365_i64 * 24 * 60 * 60 * 1_000;
    let ahead = format!(
        "UPDATE payout SET next_try_ms = next_try_ms + {year}, agreed_at_ms = agreed_at_ms + {year}"
    );
    desk.world.change(&ahead);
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
    assert_eq!(desk.waits(), ["its transaction waits for a block"]);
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
    assert_eq!(desk.attempts().len(), 5);
    assert_eq!(desk.state(&invoice), State::Settling);
    assert_eq!(desk.waits(), ["as many transactions were signed as may be"]);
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
        "the contract was asked and gave no answer",
        "the transactions of other invoices go first after a start",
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
    let mut worker = Worker::new(Arc::clone(&next), db);
    worker.round().await.unwrap();
    assert_eq!(desk.state(&invoice), State::Confirmed);
    assert_eq!(desk.waits(), ["it was issued for another contract"]);
    assert_eq!(next.settlement.calls(), []);
    assert!(next.second.client().take_questions().is_empty());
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
    let report = format!("surplus transaction -1 1 {}", merchant[0]);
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
        let report = format!("surplus transaction -1 {AMOUNT} {}", merchant[0]);
        assert_eq!(desk.world.reported(), [report]);
    }
}

/// Stops between two invoices, and says nothing after that.
#[tokio::test(start_paused = true)]
async fn the_worker_runs_until_it_is_told_to_stop() {
    let mut desk = desk();
    let (invoice, _) = desk.confirmed().await;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = Worker::new(Arc::clone(&desk.setup), Db::open(&desk.world.dir).unwrap());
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
    let (stop, stopped) = tokio::sync::watch::channel(true);
    drop(stop);
    let db = Db::open(&desk.world.dir).unwrap();
    Worker::new(Arc::clone(&desk.setup), db).run(stopped).await;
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
        let waits = line.contains("a payout waits") || line.contains("a payout failed");
        assert_eq!(waits, line.contains("do not pay by hand"), "{line}");
    }
    let said = |text: &str| lines.iter().any(|line| line.contains(text));
    assert!(said("may_be_out=true") && said("may_be_out=false"));
    assert!(said("EnforcedPause") && said("state=FAILED_PAYOUT"));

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
