//! What the payments read from the chain make of an invoice (`spec/v1.md` rules V3 and V4 and
//! section 3), with the database on disk and readings made by the test.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::sync::LazyLock;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::db::{Db, DbError, FILE};
use facilitator::invoice::{self, Applied, ApplyError, Invoice, IssuedAt, NewInvoice};
use facilitator::merchant::{self, MerchantId, NewMerchant};
use facilitator::verify::{
    CheckError, Output, Reading, ReadingNumber, ReportReason, MAX_TRANSACTIONS,
};
use pay_core::datadir::DataDir;
use pay_core::invoice::{Place, State};
use pay_core::memo;
use pay_core::params::TESTNET;
use rand::rngs::SysRng;
use rusqlite::{params, Connection};

mod world;

use world::EveryAccount;

const AT: IssuedAt = IssuedAt {
    height: 3_000_000,
    now_ms: 1_800_000_000_000,
};
const AMOUNT: u64 = 1_000_000;
static RECEIVER: LazyLock<[u8; 43]> = LazyLock::new(|| world::receiver(0, 1));
static OTHER_RECEIVER: LazyLock<[u8; 43]> = LazyLock::new(|| world::receiver(0, 2));

struct Shop {
    tmp: tempfile::TempDir,
    db: Db,
    merchant: MerchantId,
    other: MerchantId,
    /// The first reading of the step that the tests play.
    since: ReadingNumber,
}

/// Two merchants of one account.
fn shop() -> Shop {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let db = Db::open(&std::sync::Arc::new(DataDir::open(tmp.path()).unwrap())).unwrap();
    let register = |n: u32| {
        let new = NewMerchant {
            key_id: format!("shop-{n}"),
            account: 0,
            diversifier_index: world::FIRST + n,
            payee: "0x00000000000000000000000000000000000A11cE".to_owned(),
            open_cap: 10,
            daily_count_cap: 100,
            daily_value_cap_zat: 50_000_000,
        };
        merchant::register::<FakeSettlement>(&db, &TESTNET, &EveryAccount, &new, AT.now_ms).unwrap()
    };
    let (merchant, other) = (register(1), register(2));
    let since = invoice::begin_reading(&db).unwrap();
    Shop {
        since,
        tmp,
        db,
        merchant,
        other,
    }
}

impl Shop {
    fn issue_for(&mut self, merchant: MerchantId) -> Invoice {
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let contract = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
        let chain = FakeSettlement::new(id, contract.parse().unwrap(), 100);
        let new = NewInvoice {
            merchant,
            request_digest: [7; 32],
            amount_zat: AMOUNT,
        };
        invoice::issue(&mut self.db, &TESTNET, &chain, &mut SysRng, AT, &new).unwrap()
    }

    fn issue(&mut self) -> Invoice {
        self.issue_for(self.merchant)
    }

    fn raw(&self) -> Connection {
        Connection::open(self.tmp.path().join(FILE)).unwrap()
    }

    /// Every block up to `height` was read and applied, and `height` is the tip.
    fn scan(&self, height: u32) {
        self.scan_with(height, height, height);
    }

    fn scan_with(&self, scanned: u32, decided: u32, tip: u32) {
        let sql = "UPDATE scan SET scanned_height = ?1, decided_height = ?2, tip = ?3, \
            tip_read_at_ms = 0";
        self.raw()
            .execute(sql, params![scanned, decided, tip])
            .unwrap();
    }

    fn number(&self) -> ReadingNumber {
        invoice::begin_reading(&self.db).unwrap()
    }

    /// The wallet has the transaction where the source has it.
    fn reading(&self, tx: u8, place: Place, outputs: Vec<Output>) -> Reading {
        let raw = self.raw();
        let sql = "DELETE FROM listed WHERE txid = ?1";
        raw.execute(sql, [[tx; 32]]).unwrap();
        if let Place::Mined(height) = place {
            let sql = "INSERT INTO listed (txid, height) VALUES (?1, ?2)";
            raw.execute(sql, params![[tx; 32], height]).unwrap();
        }
        Reading {
            number: self.number(),
            txid: [tx; 32],
            place,
            outputs,
        }
    }

    fn apply(&mut self, invoice: &Invoice, readings: &[Reading]) -> Result<Applied, ApplyError> {
        let since = self.since;
        self.db
            .write(|tx| invoice::apply(tx, &TESTNET, &invoice.nonce, true, since, readings))
    }

    /// Reads that transaction `tx` pays `value` to the invoice, and gives the state after it.
    fn pay(&mut self, invoice: &Invoice, tx: u8, place: Place, value: u64) -> Applied {
        let reading = self.reading(tx, place, vec![pays(invoice, value)]);
        self.apply(invoice, &[reading]).unwrap()
    }

    fn state(&self, invoice: &Invoice) -> State {
        let stored = invoice::by_nonce(&self.db, &invoice.nonce).unwrap();
        stored.unwrap().state
    }

    /// The payment rows, without the row id.
    fn rows(&self) -> Vec<String> {
        self.texts(
            "SELECT hex(txid) || ' ' || value_zat || ' ' || place || ' ' || \
            ifnull(mined_height, '-') || ' ' || seen_mined || ' ' || \
            ifnull(first_seen_decided, '-') || ' ' || reading FROM payment ORDER BY id",
        )
    }

    fn texts(&self, sql: &str) -> Vec<String> {
        let raw = self.raw();
        let mut statement = raw.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Reason, amount received, and each transaction of the evidence with its height.
    fn review(&self) -> Vec<String> {
        self.texts(
            "SELECT reason || ' ' || received_zat || ' ' || substr(hex(txid), 1, 2) || ' ' || \
            ifnull(mined_height, '-') FROM review JOIN review_tx USING (invoice_id) ORDER BY txid",
        )
    }
}

fn output(memo: &str, receiver: [u8; 43], value_zat: u64) -> Output {
    let mut bytes = Box::new([0; 512]);
    bytes[..memo.len()].copy_from_slice(memo.as_bytes());
    Output {
        action: 0,
        receiver,
        value_zat,
        memo: bytes,
    }
}

fn pays(invoice: &Invoice, value: u64) -> Output {
    output(&memo::for_nonce(&invoice.nonce).unwrap(), *RECEIVER, value)
}

fn reasons(applied: &Applied) -> Vec<ReportReason> {
    applied.reports.iter().map(|report| report.reason).collect()
}

#[test]
fn only_outputs_to_the_payee_with_the_exact_memo_count() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 1);
    let place = Place::Mined(AT.height + 1);
    let memo = memo::for_nonce(&invoice.nonce).unwrap();
    let earlier = shop.issue();
    let refused = [
        output(&invoice.nonce, *RECEIVER, AMOUNT),
        output(&format!(" {memo}"), *RECEIVER, AMOUNT),
        output(&format!("{memo} "), *RECEIVER, AMOUNT),
        output(&format!("{memo}\0x"), *RECEIVER, AMOUNT),
        output(&memo.to_uppercase(), *RECEIVER, AMOUNT),
        output("", *RECEIVER, AMOUNT),
        pays(&earlier, AMOUNT),
        output(&memo, *OTHER_RECEIVER, AMOUNT),
    ];
    for (n, output) in refused.into_iter().enumerate() {
        let reading = shop.reading(n as u8, place, vec![output]);
        let applied = shop.apply(&invoice, &[reading]).unwrap();
        assert_eq!(applied.state, State::Created, "output {n}");
        assert!(!applied.may_serve, "output {n}");
    }
    assert!(shop.rows().is_empty());
    // Beside an output that counts, the others add nothing.
    let mixed = vec![
        pays(&invoice, AMOUNT - 1),
        output(&memo, *OTHER_RECEIVER, 5),
        output("", *RECEIVER, 5),
    ];
    let reading = shop.reading(50, place, mixed);
    let applied = shop.apply(&invoice, &[reading]).unwrap();
    assert_eq!(applied.state, State::Underpaid);
    assert_eq!(shop.pay(&invoice, 51, place, 1).state, State::Seen);
}

#[test]
fn an_output_with_the_memo_to_another_receiver_is_reported() {
    let mut shop = shop();
    let invoice = shop.issue();
    let memo = memo::for_nonce(&invoice.nonce).unwrap();
    let place = Place::Mined(AT.height + 1);
    let mut wrong = output(&memo, *OTHER_RECEIVER, 7);
    wrong.action = 3;
    let nothing = output(&memo, *OTHER_RECEIVER, 0);
    let reading = shop.reading(9, place, vec![nothing, wrong]);
    let applied = shop.apply(&invoice, &[reading]).unwrap();
    let [report] = applied.reports[..] else {
        panic!("one report: {:?}", applied.reports)
    };
    assert_eq!(report.reason, ReportReason::OtherReceiver);
    assert_eq!((report.txid, report.action), ([9; 32], Some(3)));
    assert_eq!(report.value_zat, 7);
    assert_eq!(report.mined_height, Some(AT.height + 1));
    // `apply` gives the reports back and stores none.
    assert!(shop.texts("SELECT reason FROM reported").is_empty());
}

#[test]
fn one_zatoshi_under_the_amount_is_not_paid() {
    let mut shop = shop();
    let place = Place::Mined(AT.height + 1);
    shop.scan(AT.height + 1);
    let short = shop.issue();
    let applied = shop.pay(&short, 1, place, AMOUNT - 1);
    assert_eq!(
        (applied.state, applied.may_serve),
        (State::Underpaid, false)
    );

    let exact = shop.issue();
    let applied = shop.pay(&exact, 2, place, AMOUNT);
    assert_eq!((applied.state, applied.may_serve), (State::Seen, true));

    // Outputs of one transaction, and of two, add up.
    let split = shop.issue();
    let parts = vec![pays(&split, AMOUNT - 2), pays(&split, 1)];
    let reading = shop.reading(3, place, parts);
    let applied = shop.apply(&split, &[reading]).unwrap();
    assert_eq!(applied.state, State::Underpaid);
    assert_eq!(shop.pay(&split, 4, place, 1).state, State::Seen);
}

#[test]
fn an_output_without_a_value_is_no_payment() {
    let mut shop = shop();
    let invoice = shop.issue();
    let applied = shop.pay(&invoice, 1, Place::Mempool, 0);
    assert_eq!(applied.state, State::Created);
    assert!(shop.rows().is_empty());
}

#[test]
fn a_transaction_read_twice_counts_once() {
    let mut shop = shop();
    let invoice = shop.issue();
    let place = Place::Mined(AT.height + 1);
    for _ in 0..2 {
        let applied = shop.pay(&invoice, 1, place, AMOUNT - 1);
        assert_eq!(applied.state, State::Underpaid);
    }
    assert_eq!(shop.rows().len(), 1);
}

#[test]
fn a_payment_is_confirmed_through_seen_and_returns_to_seen() {
    let mut shop = shop();
    let invoice = shop.issue();
    let mined = AT.height + 10;
    // The state passes SEEN in one step: the database refuses the move from CREATED to CONFIRMED.
    shop.scan(mined + 2);
    let applied = shop.pay(&invoice, 1, Place::Mined(mined), AMOUNT);
    assert_eq!(applied.state, State::Confirmed);
    assert_eq!(shop.state(&invoice), State::Confirmed);
    // Mined again in a higher block.
    let applied = shop.pay(&invoice, 1, Place::Mined(mined + 1), AMOUNT);
    assert_eq!(applied.state, State::Seen);
    // Deep again without a new reading.
    shop.scan(mined + 3);
    assert_eq!(shop.apply(&invoice, &[]).unwrap().state, State::Confirmed);
    // In no block any more, and E is not passed.
    for place in [Place::NotOnChain, Place::Mempool] {
        shop.pay(&invoice, 1, Place::Mined(mined), AMOUNT);
        assert_eq!(shop.state(&invoice), State::Confirmed);
        shop.pay(&invoice, 1, place, AMOUNT);
        assert_eq!(shop.state(&invoice), State::Seen, "{place:?}");
    }
}

#[test]
fn an_invoice_is_paid_and_served_only_by_present_readings() {
    let mut shop = shop();
    let invoice = shop.issue();
    let place = Place::Mined(AT.height + 1);
    shop.scan(AT.height + 10);
    shop.pay(&invoice, 1, place, AMOUNT / 2);
    let says = |applied: &Applied| (applied.state, applied.may_serve);

    shop.since = shop.number();
    let applied = shop.pay(&invoice, 2, place, AMOUNT / 2);
    assert_eq!(says(&applied), (State::Underpaid, false));
    assert_eq!(shop.rows().len(), 2);
    let applied = shop.pay(&invoice, 1, place, AMOUNT / 2);
    assert_eq!(says(&applied), (State::Confirmed, true));

    // A state that was reached stays, and says nothing of serving.
    shop.since = shop.number();
    let applied = shop.apply(&invoice, &[]).unwrap();
    assert_eq!(says(&applied), (State::Confirmed, false));

    // One that reaches the amount alone needs no other.
    let invoice = shop.issue();
    shop.pay(&invoice, 3, place, 1);
    shop.since = shop.number();
    let applied = shop.pay(&invoice, 4, place, AMOUNT);
    assert_eq!(says(&applied), (State::Confirmed, true));
}

#[test]
fn a_confirmed_invoice_moves_back_before_every_payment_is_read() {
    let mut shop = shop();
    let invoice = shop.issue();
    let place = Place::Mined(AT.height + 1);
    shop.scan(AT.height + 10);
    shop.pay(&invoice, 1, place, AMOUNT / 2);
    let applied = shop.pay(&invoice, 2, place, AMOUNT / 2);
    assert_eq!(applied.state, State::Confirmed);

    shop.since = shop.number();
    let applied = shop.pay(&invoice, 1, Place::Mined(AT.height + 9), AMOUNT / 2);
    assert_eq!(applied.state, State::Seen);
}

#[test]
fn an_invoice_that_is_not_confirmed_does_not_move_by_a_part_of_its_payments() {
    let mut shop = shop();
    let mined = Place::Mined(AT.height + 1);
    for before in [State::Created, State::Underpaid, State::UnderReview] {
        let invoice = shop.issue();
        shop.scan(AT.height + 1);
        if before != State::Created {
            shop.pay(&invoice, 1, mined, 1);
        }
        if before == State::UnderReview {
            shop.scan(invoice.heights.deadline);
            shop.pay(&invoice, 1, mined, 1);
        }
        assert_eq!(shop.state(&invoice), before);

        // Enough, and not deep.
        let place = Place::Mined(invoice.heights.deadline);
        let reading = shop.reading(2, place, vec![pays(&invoice, AMOUNT)]);
        let since = shop.since;
        let back = |tx: &rusqlite::Transaction<'_>| {
            invoice::step_back(tx, &TESTNET, &invoice.nonce, since, &[reading])
        };
        assert_eq!(shop.db.write(back).unwrap().state, before);
        assert_eq!(shop.apply(&invoice, &[]).unwrap().state, State::Seen);
    }
}

/// The wallet does not list the payment any more, so what is stored does not count. It is still the
/// newer answer of the two.
#[test]
fn an_older_answer_does_not_replace_a_newer_one_that_does_not_count() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 5);
    let older = shop.reading(1, Place::Gone, Vec::new());
    let mined = Place::Mined(AT.height + 2);
    let applied = shop.pay(&invoice, 1, mined, AMOUNT / 2);
    assert_eq!(applied.state, State::Underpaid);
    shop.raw().execute("DELETE FROM listed", []).unwrap();

    let before = shop.rows();
    let applied = shop.apply(&invoice, &[older]).unwrap();
    assert_eq!(applied.state, State::Underpaid);
    assert_eq!(shop.rows(), before);
    // A newer one does.
    let applied = shop.pay(&invoice, 1, Place::Gone, 0);
    assert_eq!(applied.state, State::UnderReview);
}

#[test]
fn a_payment_in_the_mempool_is_not_confirmed() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 50);
    let applied = shop.pay(&invoice, 1, Place::Mempool, AMOUNT);
    assert_eq!((applied.state, applied.may_serve), (State::Seen, true));
}

#[test]
fn a_small_payment_beside_a_deep_one_changes_nothing() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 10);
    shop.pay(&invoice, 1, Place::Mined(AT.height + 1), AMOUNT);
    let applied = shop.pay(&invoice, 2, Place::Mempool, 1);
    assert_eq!(applied.state, State::Confirmed);
    assert!(applied.reports.is_empty());
}

#[test]
fn a_tip_above_the_blocks_read_makes_nothing_deep() {
    let mut shop = shop();
    let invoice = shop.issue();
    let mined = AT.height + 10;
    for tip in [mined + 2, u32::MAX] {
        shop.scan_with(mined, mined, tip);
        let applied = shop.pay(&invoice, 1, Place::Mined(mined), AMOUNT);
        assert_eq!(applied.state, State::Seen, "tip {tip}");
    }
    // The next honest answer is used as any other.
    shop.scan(mined + 2);
    let applied = shop.pay(&invoice, 1, Place::Mined(mined), AMOUNT);
    assert_eq!(applied.state, State::Confirmed);
}

#[test]
fn an_earlier_reading_never_replaces_a_later_one() {
    let mut seen = Vec::new();
    for later_first in [false, true] {
        let mut shop = shop();
        let invoice = shop.issue();
        shop.scan(AT.height + 5);
        let mined = Place::Mined(AT.height + 5);
        let earlier = shop.reading(1, mined, vec![pays(&invoice, AMOUNT)]);
        let later = shop.reading(1, Place::Mempool, vec![pays(&invoice, AMOUNT)]);
        let mut readings = [earlier, later];
        if later_first {
            readings.reverse();
        }
        for reading in readings {
            shop.apply(&invoice, &[reading]).unwrap();
        }
        assert_eq!(shop.state(&invoice), State::Seen);
        seen.push(shop.rows());
    }
    assert_eq!(seen[0], seen[1]);
    let row = format!("mempool - 1 {} 3", AT.height + 5);
    assert!(seen[0][0].ends_with(&row), "{:?}", seen[0]);
}

#[test]
fn the_number_of_a_reading_rises_after_a_restart() {
    let shop = shop();
    let before = shop.number();
    let Shop { tmp, db, .. } = shop;
    drop(db);
    let dir = std::sync::Arc::new(DataDir::open(tmp.path()).unwrap());
    let db = Db::open(&dir).unwrap();
    assert!(invoice::begin_reading(&db).unwrap() > before);
}

#[test]
fn a_transaction_that_pays_another_amount_than_before_is_an_error() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.pay(&invoice, 1, Place::Mempool, AMOUNT - 1);
    let before = shop.rows();
    for value in [AMOUNT, 0] {
        let reading = shop.reading(1, Place::Mempool, vec![pays(&invoice, value)]);
        let refused = shop.apply(&invoice, &[reading]);
        assert!(
            matches!(
                refused,
                Err(ApplyError::Check(CheckError::OtherAmount { .. }))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(shop.rows(), before);
    assert_eq!(shop.state(&invoice), State::Underpaid);
    // A transaction that is gone has no outputs to compare.
    let gone = shop.reading(1, Place::Gone, Vec::new());
    assert_eq!(
        shop.apply(&invoice, &[gone]).unwrap().state,
        State::UnderReview
    );
}

#[test]
fn a_sum_over_the_largest_number_is_an_error_and_writes_nothing() {
    let mut shop = shop();
    let invoice = shop.issue();
    let outputs = vec![pays(&invoice, u64::MAX), pays(&invoice, 1)];
    let reading = shop.reading(1, Place::Mempool, outputs);
    let refused = shop.apply(&invoice, &[reading]);
    assert!(
        matches!(refused, Err(ApplyError::Check(CheckError::Sum(_)))),
        "{refused:?}"
    );
    assert!(shop.rows().is_empty());
    assert_eq!(shop.state(&invoice), State::Created);
}

#[test]
fn one_transaction_pays_the_invoices_of_two_merchants_together_or_not_at_all() {
    let mut shop = shop();
    let (one, two) = (shop.issue(), shop.issue_for(shop.other));
    let memo = |invoice: &Invoice| memo::for_nonce(&invoice.nonce).unwrap();
    let outputs = vec![
        output(&memo(&one), *RECEIVER, AMOUNT),
        output(&memo(&two), *OTHER_RECEIVER, AMOUNT),
    ];
    let reading = [shop.reading(1, Place::Mempool, outputs)];

    let since = shop.since;
    let stopped: Result<(), ApplyError> = shop.db.write(|tx| {
        for invoice in [&one, &two] {
            let applied = invoice::apply(tx, &TESTNET, &invoice.nonce, true, since, &reading)?;
            assert_eq!(applied.state, State::Seen);
        }
        Err(DbError::Corrupt("a stop before the commit").into())
    });
    assert!(stopped.is_err());
    assert!(shop.rows().is_empty());
    assert_eq!(shop.state(&one), State::Created);

    let done: Result<(), ApplyError> = shop.db.write(|tx| {
        for invoice in [&one, &two] {
            let applied = invoice::apply(tx, &TESTNET, &invoice.nonce, true, since, &reading)?;
            assert!(applied.reports.is_empty(), "{:?}", applied.reports);
        }
        Ok(())
    });
    done.unwrap();
    assert_eq!(shop.rows().len(), 2);
    for invoice in [&one, &two] {
        assert_eq!(shop.state(invoice), State::Seen);
    }
}

#[test]
fn the_write_lock_is_held_before_the_first_row_is_read() {
    let mut shop = shop();
    let other = shop.raw();
    other.busy_timeout(std::time::Duration::ZERO).unwrap();
    let held: Result<(), DbError> = shop.db.write(|_| {
        let refused = other.execute_batch("BEGIN IMMEDIATE");
        assert!(refused.is_err());
        Ok(())
    });
    held.unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
}

#[test]
fn sixteen_transactions_count_and_then_only_one_that_reaches_the_amount() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 1);
    let most = u8::try_from(MAX_TRANSACTIONS).unwrap();
    assert_eq!(most, 16);
    for tx in 1..=most {
        let applied = shop.pay(&invoice, tx, Place::Mempool, 1);
        let full = [ReportReason::BoundReached];
        let expected = if tx == most { &full[..] } else { &[] };
        assert_eq!(reasons(&applied), expected, "transaction {tx}");
    }
    let applied = shop.pay(&invoice, most + 1, Place::Mempool, AMOUNT - 1);
    assert_eq!(reasons(&applied), [ReportReason::OverBound]);
    assert_eq!(applied.state, State::Underpaid);
    assert_eq!(shop.rows().len(), MAX_TRANSACTIONS);
    // One that is stored is still followed.
    let applied = shop.pay(&invoice, 1, Place::Mined(AT.height + 1), 1);
    assert!(applied.reports.is_empty());

    let applied = shop.pay(&invoice, most + 2, Place::Mempool, AMOUNT);
    assert_eq!((applied.state, applied.may_serve), (State::Seen, true));
    assert!(applied.reports.is_empty());
}

#[test]
fn an_invoice_never_holds_more_than_thirty_two_transactions() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 1);
    for tx in 1..=32 {
        shop.pay(&invoice, tx, Place::Mempool, AMOUNT);
    }
    assert_eq!(shop.rows().len(), 32);

    let applied = shop.pay(&invoice, 33, Place::Mempool, AMOUNT);
    assert_eq!(reasons(&applied), [ReportReason::OverBound]);
    assert_eq!(applied.reports[0].value_zat, AMOUNT);
    assert_eq!(applied.state, State::Seen);
    assert_eq!(shop.rows().len(), 32);
    // One that is stored is still followed.
    let applied = shop.pay(&invoice, 32, Place::Mined(AT.height + 1), AMOUNT);
    assert!(applied.reports.is_empty());
}

#[test]
fn an_invoice_expires_only_when_the_blocks_up_to_l_were_applied() {
    let mut shop = shop();
    let invoice = shop.issue();
    let l = invoice.heights.lifetime;
    // As after the migration: nothing says that a block was applied.
    assert_eq!(shop.apply(&invoice, &[]).unwrap().state, State::Created);
    shop.scan_with(l + 1_000, l - 1, l + 1_000);
    assert_eq!(shop.apply(&invoice, &[]).unwrap().state, State::Created);
    shop.scan_with(l + 1_000, l, l + 1_000);
    assert_eq!(shop.apply(&invoice, &[]).unwrap().state, State::Expired);

    let applied = shop.pay(&invoice, 1, Place::Mined(l), AMOUNT);
    assert_eq!(applied.state, State::Expired);
    assert_eq!(reasons(&applied), [ReportReason::AfterExpired]);
    assert_eq!(applied.reports[0].value_zat, AMOUNT);
    assert_eq!(applied.reports[0].action, None);
    assert_eq!(shop.state(&invoice), State::Expired);
}

#[test]
fn a_review_is_written_with_its_evidence_and_follows_what_is_read() {
    let mut shop = shop();
    let invoice = shop.issue();
    let e = invoice.heights.deadline;
    shop.scan(e - 2);
    shop.pay(&invoice, 1, Place::Mined(e - 2), 5);
    shop.pay(&invoice, 2, Place::Mempool, AMOUNT);
    assert_eq!(shop.state(&invoice), State::Seen);

    let gone = shop.reading(2, Place::Gone, Vec::new());
    let applied = shop.apply(&invoice, &[gone]).unwrap();
    assert_eq!(
        (applied.state, applied.may_serve),
        (State::UnderReview, false)
    );
    let first = format!("5 01 {}", e - 2);
    assert_eq!(
        shop.review(),
        [format!("dropped {first}"), "dropped 5 02 -".to_owned()]
    );

    // Mined above E: another reason, the same state.
    shop.scan(e + 1);
    let applied = shop.pay(&invoice, 2, Place::Mined(e + 1), AMOUNT);
    assert_eq!(applied.state, State::UnderReview);
    assert_eq!(
        shop.review(),
        [format!("late {first}"), format!("late 5 02 {}", e + 1)]
    );

    // What counts now, not what counted when the review began.
    shop.pay(&invoice, 3, Place::Mined(e - 1), 1);
    assert_eq!(shop.review()[0], format!("late 6 01 {}", e - 2));
    assert_eq!(shop.review().len(), 3);

    // Mined in time after all.
    let applied = shop.pay(&invoice, 2, Place::Mined(e), AMOUNT);
    assert_eq!(applied.state, State::Seen);
    assert!(applied.may_serve);
}

#[test]
fn a_reason_of_an_earlier_review_is_not_used_again() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 10);
    shop.pay(&invoice, 1, Place::Mempool, AMOUNT);
    let gone = shop.reading(1, Place::Gone, Vec::new());
    shop.apply(&invoice, &[gone]).unwrap();
    assert_eq!(shop.state(&invoice), State::UnderReview);
    // While it is under review the last reason stays when none is true.
    let applied = shop.pay(&invoice, 1, Place::NotOnChain, AMOUNT);
    assert_eq!(applied.state, State::UnderReview);
    shop.pay(&invoice, 1, Place::Mempool, AMOUNT);
    assert_eq!(shop.state(&invoice), State::Seen);
    // Back in SEEN, the stored row says nothing of now.
    let applied = shop.pay(&invoice, 1, Place::NotOnChain, AMOUNT);
    assert_eq!((applied.state, applied.may_serve), (State::Seen, false));
}

#[test]
fn a_payment_never_moves_an_invoice_whose_payout_is_queued() {
    let mut shop = shop();
    let invoice = shop.issue();
    shop.scan(AT.height + 10);
    shop.pay(&invoice, 1, Place::Mined(AT.height + 1), AMOUNT);
    let settling = "UPDATE invoice SET state = 'SETTLING'";
    shop.raw().execute(settling, []).unwrap();
    assert!(shop.apply(&invoice, &[]).unwrap().reports.is_empty());
    let gone = shop.reading(1, Place::Gone, Vec::new());
    let applied = shop.apply(&invoice, &[gone]).unwrap();
    assert_eq!(applied.state, State::Settling);
    assert_eq!(reasons(&applied), [ReportReason::NoMove]);
    assert!(shop.review().is_empty());
    assert_eq!(shop.state(&invoice), State::Settling);
}

#[test]
fn an_unknown_nonce_and_a_review_without_a_reason_are_errors() {
    let mut shop = shop();
    let since = shop.since;
    let unknown = shop
        .db
        .write(|tx| invoice::apply(tx, &TESTNET, "unknown", true, since, &[]));
    assert!(matches!(unknown, Err(ApplyError::NoInvoice)), "{unknown:?}");
    let invoice = shop.issue();
    let review = "UPDATE invoice SET state = 'UNDER_REVIEW'";
    shop.raw().execute(review, []).unwrap();
    let refused = shop.apply(&invoice, &[]);
    assert!(
        matches!(refused, Err(ApplyError::Db(DbError::Corrupt("review")))),
        "{refused:?}"
    );
}

#[test]
fn the_text_of_an_output_hides_its_memo_and_receiver() {
    let text = format!("{:?}", output("x402:v1:nonce=abc", [77; 43], 5));
    assert_eq!(text, "Output { action: 0, value_zat: 5, .. }");
}
