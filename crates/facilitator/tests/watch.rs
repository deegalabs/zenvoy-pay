//! A step of the watcher (`spec/v1.md` section 3): what the wallet found and what the source
//! answers, with the database on disk.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod world;

use std::time::Duration;

use facilitator::invoice::{self, ReadError};
use facilitator::sync::QUESTION_LIMIT;
use facilitator::verify::{CheckError, MAX_TRANSACTIONS};
use facilitator::watch::{look, step, Item, Left, RefusedPaid, Round, StepError, Why};
use pay_core::invoice::State;
use pay_core::params::{MAX_TIP_ABOVE_SCAN, TESTNET};
use rusqlite::Transaction;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use world::support::{self, blocks, transaction, Pool, HEIGHT};
use world::{pay, to, transfer, world, World, AMOUNT, NOW_MS};
use zcash_client_backend::data_api::AccountBirthday;
use zcash_watch::{Found, Place, SourceError, Wallet, WalletScan};

/// Deep in the block `mined`, and no deeper.
fn deep(mined: u32) -> u32 {
    mined + TESTNET.zcash.confirmations - 1
}

#[tokio::test]
async fn a_payment_the_wallet_found_is_read_and_confirmed() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    let first = [&paid];
    let chain = blocks(HEIGHT, &[&[], &first, &[], &[]]);
    let mut wallet = Wallet::open(&world.dir).unwrap();
    for account in [0, 1] {
        let start = AccountBirthday::from_parts(support::state_before(HEIGHT), None);
        let key = support::key(world::seed(account));
        wallet.import(account, &key, &start).unwrap();
    }
    support::scan(&mut wallet, &chain);
    assert_eq!(wallet.detected_since(0).unwrap().len(), 1);
    world.source.feed.tip = chain.last();
    world.source.place(&paid, Place::Mined(HEIGHT + 1));

    for applied in [1, 0] {
        let seen = look(&world.db, &wallet).unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        let round = Round {
            now_ms: NOW_MS,
            at_tip: true,
            listed_until: until,
            until,
            question: QUESTION_LIMIT,
        };
        let done = step(&mut world.db, &TESTNET, &world.source, &seen, round).await;
        let done = done.unwrap();
        assert_eq!(
            (done.applied, done.left.len(), done.reported),
            (applied, 0, 0)
        );
        assert_eq!(world.state(&invoice), State::Confirmed);
        // Once in each step: a payment that is applied already is read again.
        assert_eq!(world.source.take_asked(), [paid.txid]);
    }
    let last = HEIGHT + 3;
    assert_eq!(world.stored(), format!("{last} {last} {last}"));
    assert_eq!(world.payments(), [format!("mined {} {AMOUNT}", HEIGHT + 1)]);
}

#[tokio::test]
async fn a_transaction_that_was_not_read_holds_the_decided_height() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    let at = HEIGHT + 40;
    world.mine(&paid, at);
    let answer = world.source.answers.lock().unwrap()[&paid.txid].clone();
    world
        .source
        .answer(paid.txid, Err(SourceError::Unavailable));

    let past = invoice.heights.lifetime + 10;
    let done = world.step_at(past).await;
    assert_eq!((done.scanned, done.decided), (Some(past), Some(at - 1)));
    assert_eq!(done.left[0].listed, Some(at));
    assert_eq!(world.stored(), format!("{past} {} {past}", at - 1));
    assert_eq!(world.state(&invoice), State::Created);
    // One late answer is no news, and it is told once when it stays.
    assert!(world.reported().is_empty());
    for _ in 0..2 {
        world.step_at(past).await;
        assert_eq!(world.reported(), ["not_read transaction -1 - -"]);
    }

    world.source.answer(paid.txid, answer);
    let done = world.step_at(past).await;
    assert_eq!(done.decided, Some(past));
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_transaction_that_was_not_read_stays_on_the_list_however_far_the_scan_is() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let at = invoice.heights.lifetime + 1;
    world.step_at(at - 1).await;
    assert_eq!(world.state(&invoice), State::Expired);

    // No invoice is watched any more, and the scan goes on in one run.
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, at);
    let answer = world.source.answers.lock().unwrap()[&paid.txid].clone();
    world
        .source
        .answer(paid.txid, Err(SourceError::Unavailable));
    let done = world.step_at(at + 200).await;
    assert_eq!(done.decided, Some(at - 1));
    // The wallet can be scanned from the start again in between.
    for scanned in [Some(at + 200), None, Some(at + 200)] {
        world.said.scanned = scanned;
        let done = world.step().await.unwrap();
        assert_eq!(done.decided, scanned.map(|_| at - 1));
        assert_eq!(done.left.len(), 1);
    }
    world.source.answer(paid.txid, answer);
    let done = world.step().await.unwrap();
    assert_eq!((done.applied, done.decided), (1, Some(at + 200)));
    let late = format!("after_expired transaction -1 {AMOUNT} 1");
    let reported = world.reported();
    assert_eq!(reported, ["not_read transaction -1 - -", &late]);
}

#[tokio::test]
async fn an_invoice_expires_when_the_wallet_passed_l_and_not_when_the_tip_did() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let l = invoice.heights.lifetime;
    world.scan(l - 1);
    world.source.feed.tip = l + 1_000;
    world.at_tip = false;
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Created);
    world.step_at(l).await;
    assert_eq!(world.state(&invoice), State::Expired);
}

#[tokio::test]
async fn an_answer_with_another_transaction_changes_nothing() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (paid, other) = (pay(&invoice, AMOUNT), pay(&invoice, AMOUNT));
    world.list(&paid, HEIGHT + 1);
    let wrong = |place| {
        let bytes = other.bytes.clone();
        Ok(Some(Found { bytes, place }))
    };
    world
        .source
        .answer(paid.txid, wrong(Place::Mined(HEIGHT + 1)));
    let done = world.step_at(deep(HEIGHT + 1)).await;
    let refused = matches!(done.left[0].why, Why::Read(ReadError::Bytes(_)));
    assert!(refused, "{:?}", done.left);
    assert_eq!(done.decided, Some(HEIGHT));
    assert_eq!(world.state(&invoice), State::Created);
    assert!(world.payments().is_empty());
    assert_eq!(world.reported(), ["other_bytes transaction -1 - -"]);

    // The same for a payment that is stored.
    world.mine(&paid, HEIGHT + 1);
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
    let stored = world.payments();
    for place in [Place::NotOnChain, Place::Mempool, Place::Mined(HEIGHT + 3)] {
        world.source.answer(paid.txid, wrong(place));
        let done = world.step().await.unwrap();
        assert_eq!(done.left.len(), 1);
        // It was not read, so nothing says that it is deep.
        assert_eq!(world.state(&invoice), State::Seen);
        assert_eq!(world.payments(), stored);
    }
}

#[tokio::test]
async fn the_wallet_and_the_source_must_name_the_same_block() {
    for answer in [
        Some(Place::Mempool),
        Some(Place::NotOnChain),
        Some(Place::Mined(HEIGHT + 2)),
        None,
    ] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let paid = pay(&invoice, AMOUNT);
        world.list(&paid, HEIGHT + 1);
        match answer {
            Some(place) => world.source.place(&paid, place),
            None => world.source.answer(paid.txid, Ok(None)),
        }
        // The source may be a moment behind the wallet, so it is told from the second step on.
        for told in [0, 1] {
            let done = world.step_at(HEIGHT + 9).await;
            assert!(matches!(done.left[0].why, Why::OtherPlace), "{answer:?}");
            assert_eq!(done.decided, Some(HEIGHT));
            assert_eq!(world.reported().len(), told);
        }
        assert_eq!(world.state(&invoice), State::Created);
        assert!(world.payments().is_empty());
        assert_eq!(world.reported(), ["other_place transaction -1 - -"]);
    }
}

#[tokio::test]
async fn a_stored_payment_is_in_the_block_where_the_wallet_found_it() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 5);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&invoice), State::Seen);

    // A block below the one the wallet has would make it deep.
    world.source.place(&paid, Place::Mined(HEIGHT + 1));
    let done = world.step().await.unwrap();
    assert!(matches!(done.left[0].why, Why::OtherPlace));
    assert_eq!(world.state(&invoice), State::Seen);
    assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);

    // Mined again: the wallet lists the other height, so it is applied again.
    world.mine(&paid, HEIGHT + 6);
    let done = world.step_at(HEIGHT + 6).await;
    assert_eq!((done.applied, done.left.len()), (1, 0));
    assert_eq!(world.payments(), [format!("mined {} {AMOUNT}", HEIGHT + 6)]);
}

#[tokio::test]
async fn a_payment_the_wallet_lists_is_in_no_other_place() {
    for answer in [Some(Place::Mempool), Some(Place::NotOnChain), None] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let paid = pay(&invoice, AMOUNT);
        world.mine(&paid, HEIGHT + 3);
        world.step_at(HEIGHT + 5).await;
        assert_eq!(world.state(&invoice), State::Confirmed);
        let stored = world.payments();
        match answer {
            Some(place) => world.source.place(&paid, place),
            None => world.source.answer(paid.txid, Ok(None)),
        }
        let end = invoice.heights.lifetime + TESTNET.zcash.confirmations;
        for height in [HEIGHT + 6, end + 1] {
            let done = world.step_at(height).await;
            assert!(
                matches!(
                    &done.left[..],
                    [Left {
                        why: Why::OtherPlace,
                        ..
                    }]
                ),
                "{answer:?} {:?}",
                done.left
            );
            // It was not read, so it is not deep, and nothing else is said of it.
            assert_eq!(world.state(&invoice), State::Seen);
            assert_eq!(world.payments(), stored);
        }
        assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);

        world.source.place(&paid, Place::Mined(HEIGHT + 3));
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::Confirmed);
    }
}

#[tokio::test]
async fn what_the_wallet_lists_counts_for_nothing_by_itself() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    // To an account of nobody here.
    let stranger = transaction(Pool::Paid, &[to(&invoice, 6, 0, AMOUNT)]);
    world.mine(&stranger, HEIGHT + 1);
    let done = world.step_at(HEIGHT + 9).await;
    assert_eq!((done.applied, done.decided), (1, Some(HEIGHT + 9)));
    assert_eq!(world.state(&invoice), State::Created);
    assert!(world.payments().is_empty() && world.reported().is_empty());
    // It was handled at this height.
    world.source.take_asked();
    world.step().await.unwrap();
    assert!(world.source.take_asked().is_empty());
}

/// The invoice, and the account and the position the payment goes to instead.
#[tokio::test]
async fn a_payment_counts_only_for_the_merchant_it_was_made_to() {
    for (merchant, account, position) in [(0, 1, 0), (2, 0, 0), (0, 0, 1), (1, 0, 0)] {
        let mut world = world();
        let invoice = world.issue(merchant, HEIGHT);
        // The merchant that is paid has an invoice too.
        for other in 0..3 {
            world.issue(other, HEIGHT);
        }
        let paid = transaction(Pool::Paid, &[to(&invoice, account, position, AMOUNT)]);
        world.mine(&paid, HEIGHT + 1);
        world.step_at(HEIGHT + 9).await;
        assert_eq!(world.state(&invoice), State::Created);
        assert!(world.payments().is_empty());
        let reported = world.reported();
        assert_eq!(reported.len(), 1, "{reported:?}");
        let row = &reported[0];
        assert!(row.starts_with("other_receiver payment "), "{row}");
        let end = format!(" {AMOUNT} {}", merchant + 1);
        assert!(row.ends_with(&end), "{row}");
    }
}

#[tokio::test]
async fn one_transaction_pays_invoices_of_two_accounts() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(2, HEIGHT));
    let paid = [to(&one, 0, 0, AMOUNT), to(&two, 1, 0, AMOUNT - 1)];
    let paid = transaction(Pool::Paid, &paid);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&one), State::Confirmed);
    assert_eq!(world.state(&two), State::Underpaid);
    assert!(world.reported().is_empty());
}

#[tokio::test]
async fn an_output_to_another_account_takes_nothing_from_the_payment() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = [to(&invoice, 0, 0, AMOUNT), to(&invoice, 1, 0, 5)];
    let paid = transaction(Pool::Paid, &paid);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    let reported = world.reported();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].starts_with("other_receiver payment "));
    assert!(reported[0].ends_with(" 5 1"));
}

#[tokio::test]
async fn money_that_names_no_invoice_is_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let free = transaction(Pool::Paid, &[transfer("thank you", 0, 0, 5)]);
    let older = transaction(Pool::Older, &[to(&invoice, 0, 0, AMOUNT)]);
    world.mine(&free, HEIGHT + 1);
    world.mine(&older, HEIGHT + 2);
    let done = world.step_at(HEIGHT + 9).await;
    assert_eq!((done.applied, done.reported), (2, 2));
    assert_eq!(world.state(&invoice), State::Created);
    let reported = world.reported();
    assert!(reported[0].starts_with("no_invoice payment "));
    assert!(reported[0].ends_with(" 5 -"));
    // Only the number of outputs is known, so there is no amount.
    assert_eq!(reported[1], "other_pool other 0 - -");
}

#[tokio::test]
async fn an_output_without_an_amount_is_not_reported() {
    let mut world = world();
    let empty = transaction(Pool::Paid, &[transfer("thank you", 0, 0, 0)]);
    world.mine(&empty, HEIGHT + 1);
    let done = world.step_at(HEIGHT + 1).await;
    assert_eq!((done.applied, done.reported), (1, 0));
    assert!(world.reported().is_empty());
}

#[tokio::test]
async fn a_transaction_that_moved_is_applied_once_in_its_new_block() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    for height in [HEIGHT + 1, HEIGHT + 2] {
        world.mine(&paid, height);
        for applied in [1, 0] {
            assert_eq!(world.step_at(HEIGHT + 2).await.applied, applied);
        }
    }
}

#[tokio::test]
async fn a_payment_above_the_scan_is_in_no_block_the_wallet_knows() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 5);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    // The wallet was taken back below it, and the source still has it.
    world.said.listed.clear();
    world.said.scanned = Some(HEIGHT + 4);
    let done = world.step().await.unwrap();
    assert!(done.left.is_empty(), "{:?}", done.left);
    assert_eq!(world.state(&invoice), State::Seen);
    assert!(world.reported().is_empty());
}

#[tokio::test]
async fn the_decided_height_is_never_above_the_scan() {
    let mut world = world();
    let paid = transaction(Pool::Paid, &[transfer("thank you", 0, 0, 5)]);
    // In a block above one that the wallet did not scan yet.
    world.list(&paid, HEIGHT + 9);
    let done = world.step_at(HEIGHT + 3).await;
    assert_eq!(done.left.len(), 1);
    assert_eq!(done.decided, Some(HEIGHT + 3));
}

#[tokio::test]
async fn a_confirmed_payment_that_left_its_block_moves_the_invoice_back() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let e = one.heights.deadline;
    let (first, second) = (pay(&one, AMOUNT), pay(&two, AMOUNT));
    world.mine(&first, HEIGHT + 1);
    world.mine(&second, e);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&one), State::Confirmed);
    world.said.listed.retain(|item| item.txid != first.txid);
    for place in [Place::NotOnChain, Place::Mempool] {
        world.source.place(&first, place);
        world.step().await.unwrap();
        assert_eq!(world.state(&one), State::Seen, "{place:?}");
    }

    // The scan passed E.
    world.step_at(deep(e)).await;
    assert_eq!(world.state(&two), State::Confirmed);
    world.said.listed.clear();
    world.source.answer(second.txid, Ok(None));
    world.step().await.unwrap();
    assert_eq!(world.state(&two), State::UnderReview);
}

#[tokio::test]
async fn the_state_of_a_refused_invoice_still_moves() {
    let mut world = world();
    let (paid, unpaid) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let payment = pay(&paid, AMOUNT);
    assert_eq!(world.restored(None, NOW_MS).refused_now, 2);
    world.mine(&payment, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    assert_eq!(world.state(&paid), State::Seen);
    world.step_at(deep(HEIGHT + 1)).await;
    assert_eq!(world.state(&paid), State::Confirmed);
    world.step_at(unpaid.heights.lifetime + 1).await;
    assert_eq!(world.state(&unpaid), State::Expired);
    let refused = "SELECT 'refused' FROM invoice WHERE refused_at_ms IS NOT NULL";
    assert_eq!(world.texts(refused).len(), 2);
}

/// No call serves its payer any more, so a person has to know of it.
#[tokio::test]
async fn a_payment_to_a_refused_invoice_is_reported_once_for_each_invoice() {
    let mut world = world();
    let (first, second) = (world.issue(0, HEIGHT), world.issue(1, HEIGHT));
    let unpaid = world.issue(0, HEIGHT);
    assert_eq!(world.restored(None, NOW_MS).refused_now, 3);
    let since = world.issue(0, HEIGHT);
    world.mine(&pay(&first, AMOUNT / 2), HEIGHT + 1);
    world.mine(&pay(&since, AMOUNT), HEIGHT + 1);
    let paid = |invoice, merchant_row, state, found_zat| RefusedPaid {
        row: invoice,
        merchant_row,
        state,
        amount_zat: AMOUNT,
        found_zat,
    };
    let (one, two) = (world.id(&first), world.id(&second));

    let done = world.step_at(HEIGHT + 1).await;
    let underpaid = paid(one, 1, State::Underpaid, AMOUNT / 2);
    assert_eq!((done.refused_paid, done.reported), (vec![underpaid], 1));

    // The rest of it, and the first two payments of another invoice: the state follows both.
    world.mine(&pay(&first, AMOUNT / 2 + 1), HEIGHT + 2);
    for (value_zat, height) in [(1, HEIGHT + 2), (AMOUNT, HEIGHT + 3)] {
        let of_second = transaction(Pool::Paid, &[to(&second, 0, 1, value_zat)]);
        world.mine(&of_second, height);
    }
    let done = world.step_at(deep(HEIGHT + 3)).await;
    let confirmed = paid(two, 2, State::Confirmed, AMOUNT + 1);
    assert_eq!(done.refused_paid, [confirmed]);
    assert_eq!(world.state(&first), State::Confirmed);

    // Neither a later step nor another restore says it again.
    for refused_now in [1, 0] {
        assert_eq!(world.restored(None, NOW_MS + 1).refused_now, refused_now);
        let done = world.step_at(unpaid.heights.lifetime).await;
        assert_eq!(done.refused_paid.len(), refused_now, "{done:?}");
    }
    let of_refused = |line: &String| line.starts_with("refused_invoice ");
    let reported: Vec<_> = world.reported().into_iter().filter(of_refused).collect();
    let row =
        |value_zat, merchant| format!("refused_invoice transaction -1 {value_zat} {merchant}");
    let expected = [row(AMOUNT / 2, 1), row(1, 2), row(AMOUNT, 1)];
    assert_eq!(reported, expected);
}

/// The operator is told where the step ended, and of the payment once it can be written.
#[tokio::test]
async fn a_report_of_a_refused_invoice_that_cannot_be_written_is_made_by_a_later_step() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    world.restored(None, NOW_MS);
    world.mine(&pay(&invoice, AMOUNT), HEIGHT + 1);
    world.change(
        "CREATE TRIGGER no_report BEFORE INSERT ON reported BEGIN SELECT RAISE(ABORT, 'no'); END",
    );
    world.scan(HEIGHT + 1);
    let failed = world.step().await.unwrap_err();
    let item = match failed {
        StepError::At { item, .. } => item,
        other => panic!("{other:?}"),
    };
    assert_eq!(item, Item::Refused);
    world.change("DROP TRIGGER no_report");
    let done = world.step().await.unwrap();
    assert_eq!(done.refused_paid.len(), 1);
}

/// The backup can hold the payment already, and one can come when the invoice is over.
#[tokio::test]
async fn a_payment_from_before_the_restore_or_after_the_lifetime_is_reported_too() {
    let mut world = world();
    let (before, late) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let gone = world.issue(0, HEIGHT);
    world.mine(&pay(&before, AMOUNT), HEIGHT + 1);
    let left = pay(&gone, AMOUNT);
    world.mine(&left, HEIGHT + 1);
    let done = world.step_at(HEIGHT + 1).await;
    assert!(done.refused_paid.is_empty());

    // One of the two leaves its block, and no payment is on the chain then.
    world.restored(None, NOW_MS);
    world.said.listed.retain(|item| item.txid != left.txid);
    world.source.place(&left, Place::NotOnChain);
    let rows = |done: &[RefusedPaid]| done.iter().map(|paid| paid.row).collect::<Vec<_>>();
    let done = world.step_at(HEIGHT + 2).await;
    assert_eq!(rows(&done.refused_paid), [world.id(&before)]);

    // It is in a block again.
    world.mine(&left, HEIGHT + 3);
    let done = world.step_at(HEIGHT + 3).await;
    assert_eq!(rows(&done.refused_paid), [world.id(&gone)]);

    let lifetime = late.heights.lifetime;
    let done = world.step_at(lifetime).await;
    assert!(done.refused_paid.is_empty());
    assert_eq!(world.state(&late), State::Expired);
    world.mine(&pay(&late, AMOUNT), lifetime + 1);
    let done = world.step_at(lifetime + 1).await;
    assert_eq!(rows(&done.refused_paid), [world.id(&late)]);
    assert_eq!(done.refused_paid[0].state, State::Expired);
}

#[tokio::test]
async fn a_tip_far_above_the_scan_is_refused_and_the_next_one_counts() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 1);
    world.scan(HEIGHT + 1);
    let before = world.stored();
    world.source.feed.tip = HEIGHT + 1 + MAX_TIP_ABOVE_SCAN + 1;
    let refused = world.step().await;
    assert!(matches!(refused, Err(StepError::TipAbove { .. })));
    assert_eq!(world.stored(), before);
    assert_eq!(world.state(&invoice), State::Created);

    // While the wallet is behind, any tip is taken, and makes no payment deep.
    world.at_tip = false;
    world.source.feed.tip = u32::MAX - 1;
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Seen);

    world.at_tip = true;
    world.step_at(deep(HEIGHT + 1)).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    let last = deep(HEIGHT + 1);
    assert_eq!(world.stored(), format!("{last} {last} {last}"));
}

#[tokio::test]
async fn a_tip_below_the_scan_writes_nothing() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    world.step_at(HEIGHT + 1).await;
    world.mine(&pay(&invoice, AMOUNT), HEIGHT + 2);
    world.scan(HEIGHT + 9);
    world.source.feed.tip = HEIGHT + 8;
    let before = world.stored();
    let refused = world.step().await;
    assert!(matches!(refused, Err(StepError::TipBelow { .. })));
    assert_eq!(world.stored(), before);
    assert!(world.texts("SELECT hex(txid) FROM listed").is_empty());
    assert_eq!(world.state(&invoice), State::Created);
}

#[tokio::test]
async fn an_invoice_issued_below_the_birthday_of_its_account_is_not_closed() {
    let mut world = world();
    let late = world.issue(2, HEIGHT);
    let covered = world.issue(0, HEIGHT);
    let none = world.issue(1, HEIGHT - 1);
    world.said.accounts.insert(1, (world::seed(1), HEIGHT + 1));
    let past = late.heights.lifetime + 10;
    let done = world.step_at(past).await;
    let ids = [&late, &none].map(|invoice| world.id(invoice));
    assert_eq!(done.not_covered, ids);
    assert_eq!(world.state(&late), State::Created);
    assert_eq!(world.state(&none), State::Created);
    assert_eq!(world.state(&covered), State::Expired);

    // It is still paid like any other.
    let paid = transaction(Pool::Paid, &[to(&late, 1, 0, AMOUNT)]);
    world.mine(&paid, HEIGHT + 5);
    world.step().await.unwrap();
    assert_eq!(world.state(&late), State::Confirmed);
}

#[tokio::test]
async fn a_review_is_read_again_in_the_step_that_ends_its_watch() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT - 1);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(invoice.heights.deadline).await;
    let review = "SELECT reason || ' ' || received_zat FROM review";
    let under = format!("underpaid {}", AMOUNT - 1);
    assert_eq!(world.texts(review), [under]);

    // The scan goes past the end of the watch in one run, and the payment left its block in between.
    world.said.listed.clear();
    world.source.place(&paid, Place::NotOnChain);
    let end = invoice.heights.lifetime + TESTNET.zcash.confirmations;
    world.source.take_asked();
    world.step_at(end + 50).await;
    assert_eq!(world.source.take_asked(), [paid.txid]);
    assert_eq!(world.state(&invoice), State::UnderReview);
    assert_eq!(world.texts(review), ["dropped 0"]);

    world.step_at(end + 51).await;
    assert!(world.source.take_asked().is_empty());
}

#[tokio::test]
async fn a_review_that_is_not_read_when_its_watch_ends_is_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT - 1);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(invoice.heights.deadline).await;
    assert_eq!(world.state(&invoice), State::UnderReview);
    let unavailable = Err(SourceError::Unavailable);
    world.source.answer(paid.txid, unavailable);
    // One late answer is no news while the invoice is read again.
    let end = invoice.heights.lifetime + TESTNET.zcash.confirmations;
    world.step_at(end - 1).await;
    assert!(world.reported().is_empty());
    world.source.place(&paid, Place::Mined(HEIGHT + 1));
    world.step().await.unwrap();

    let unavailable = Err(SourceError::Unavailable);
    world.source.answer(paid.txid, unavailable);
    world.step_at(end).await;
    assert_eq!(world.reported(), ["not_read transaction -1 - 1"]);
    world.source.take_asked();
    world.step().await.unwrap();
    assert!(world.source.take_asked().is_empty());
}

#[tokio::test]
async fn a_wallet_that_was_taken_back_closes_nothing() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let l = invoice.heights.lifetime;
    let paid = pay(&invoice, AMOUNT);
    world.step_at(l - 1).await;
    for scanned in [Some(l - 60), None] {
        world.said.scanned = scanned;
        world.source.feed.tip = l + 5;
        let done = world.step().await.unwrap();
        assert_eq!(done.decided, scanned);
        assert_eq!(world.state(&invoice), State::Created);
    }
    // The other chain has the payment in a block that was scanned before.
    world.mine(&paid, HEIGHT + 3);
    world.step_at(l + 5).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_found_payment_is_as_deep_as_the_wallet_is_now() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (small, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    world.mine(&small, HEIGHT + 2);
    world.step_at(HEIGHT + 20).await;

    // The wallet was taken back, and the other payment is not read.
    let unavailable = Err(SourceError::Unavailable);
    world.source.answer(small.txid, unavailable);
    world.mine(&paid, HEIGHT + 10);
    for _ in 0..2 {
        world.step_at(HEIGHT + 10).await;
        assert_eq!(world.state(&invoice), State::Seen);
    }
    world.source.place(&small, Place::Mined(HEIGHT + 2));
    world.step_at(deep(HEIGHT + 10)).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_confirmed_invoice_moves_back_while_another_payment_is_not_read() {
    for silent in [false, true] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (small, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
        world.mine(&small, HEIGHT + 2);
        world.mine(&paid, HEIGHT + 3);
        world.step_at(HEIGHT + 5).await;
        assert_eq!(world.state(&invoice), State::Confirmed);

        // Long enough for an answer that comes while every other test runs.
        world.question = Duration::from_millis(500);
        if silent {
            *world.source.silent.lock().unwrap() = Some(small.txid);
        } else {
            let unavailable = Err(SourceError::Unavailable);
            world.source.answer(small.txid, unavailable);
        }
        // What was read is deep and enough.
        world.step_at(HEIGHT + 6).await;
        assert_eq!(world.state(&invoice), State::Confirmed, "{silent}");

        world.said.listed.retain(|item| item.txid != paid.txid);
        world.source.answer(paid.txid, Ok(None));
        for height in [7, 8, 100] {
            world.step_at(HEIGHT + height).await;
            assert_eq!(world.state(&invoice), State::Seen, "{silent} {height}");
        }

        *world.source.silent.lock().unwrap() = None;
        world.source.place(&small, Place::Mined(HEIGHT + 2));
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::UnderReview);
    }
}

#[tokio::test]
async fn an_invoice_is_not_confirmed_while_its_payment_is_not_read() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 3);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    let unavailable = Err(SourceError::Unavailable);
    world.source.answer(paid.txid, unavailable);
    for height in [6, 400] {
        world.step_at(HEIGHT + height).await;
        assert_eq!(world.state(&invoice), State::Seen);
    }
    world.source.place(&paid, Place::Mined(HEIGHT + 3));
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn an_invoice_does_not_rise_while_a_payment_it_does_not_need_is_not_read() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (small, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    world.mine(&small, HEIGHT + 2);
    world.mine(&paid, HEIGHT + 3);
    world.step_at(HEIGHT + 4).await;
    assert_eq!(world.state(&invoice), State::Seen);

    let unavailable = Err(SourceError::Unavailable);
    world.source.answer(small.txid, unavailable);
    for height in [5, 9] {
        world.step_at(HEIGHT + height).await;
        assert_eq!(world.state(&invoice), State::Seen);
    }
    world.source.place(&small, Place::Mined(HEIGHT + 2));
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_payment_read_for_another_invoice_only_is_not_read_for_this_one() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(2, HEIGHT));
    let paid = [to(&one, 0, 0, AMOUNT), to(&two, 1, 0, 1)];
    let paid = transaction(Pool::Paid, &paid);
    world.mine(&paid, HEIGHT + 3);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&one), State::Confirmed);

    // The wallet has the account of the second invoice only, and the block is another one.
    world.said.accounts.remove(&0);
    world.mine(&paid, HEIGHT + 6);
    let done = world.step_at(HEIGHT + 7).await;
    assert_eq!(done.applied, 1);
    assert_eq!(world.state(&one), State::Seen);
    assert_eq!(world.state(&two), State::Underpaid);
    assert_eq!(done.left.len(), 1);
    world.step().await.unwrap();
    assert_eq!(world.reported(), ["not_read transaction -1 - 1"]);
}

#[tokio::test]
async fn a_step_that_stops_leaves_nothing_confirmed_that_is_not_deep() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 3);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&invoice), State::Confirmed);

    // The wallet was taken back by one block, and the step is dropped at its first question.
    world.scan(HEIGHT + 4);
    world.cut_step(paid.txid).await;
    let at = HEIGHT + 4;
    assert_eq!(world.stored(), format!("{at} {at} {at}"));
    assert_eq!(world.state(&invoice), State::Seen);
}

#[tokio::test]
async fn a_payment_that_cannot_be_read_again_leaves_its_invoice_as_it_was() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let (first, second) = (pay(&one, AMOUNT), pay(&two, AMOUNT));
    world.mine(&first, HEIGHT + 1);
    world.mine(&second, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    world.source.answer(first.txid, Err(SourceError::Deadline));
    let done = world.step_at(HEIGHT + 9).await;
    assert_eq!((done.left.len(), done.left[0].txid), (1, first.txid));
    // It is on no list, so it holds no height.
    assert_eq!(done.decided, Some(HEIGHT + 9));
    assert_eq!(world.state(&one), State::Seen);
    assert_eq!(world.state(&two), State::Confirmed);
    // One late answer is no news, and it is told once when it stays.
    assert!(world.reported().is_empty());
    for _ in 0..2 {
        world.step().await.unwrap();
        assert_eq!(world.reported(), ["not_read transaction -1 - 1"]);
    }
    assert_eq!(world.state(&one), State::Seen);
}

#[tokio::test]
async fn a_payment_that_was_read_between_two_failures_is_not_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 9).await;
    for _ in 0..3 {
        world.source.answer(paid.txid, Err(SourceError::Deadline));
        world.step().await.unwrap();
        world.source.place(&paid, Place::Mined(HEIGHT + 1));
        world.step().await.unwrap();
    }
    assert!(world.reported().is_empty());
}

#[tokio::test]
async fn every_payment_of_an_invoice_that_is_not_read_is_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = [1, 2, 3].map(|value| pay(&invoice, value));
    for one in &paid {
        world.mine(one, HEIGHT + 1);
    }
    world.step_at(HEIGHT + 1).await;
    for one in &paid[..2] {
        let unavailable = Err(SourceError::Unavailable);
        world.source.answer(one.txid, unavailable);
    }
    for _ in 0..2 {
        let done = world.step().await.unwrap();
        assert_eq!(done.left.len(), 2);
    }
    let twice = ["not_read transaction -1 - 1"; 2];
    assert_eq!(world.reported(), twice);
}

#[tokio::test]
async fn a_payment_that_no_step_has_time_for_is_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (silent, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT - 1));
    world.mine(&silent, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    *world.source.silent.lock().unwrap() = Some(silent.txid);
    // Long enough for the step to reach its first question while every other test runs.
    world.limit = Duration::from_secs(2);
    world.source.take_asked();
    for told in [0, 2] {
        world.step().await.unwrap();
        assert_eq!(world.source.take_asked(), [silent.txid]);
        assert_eq!(world.reported().len(), told);
    }
    assert_eq!(world.reported(), ["not_read transaction -1 - 1"; 2]);
}

#[tokio::test]
async fn an_invoice_is_paid_only_by_payments_that_were_read_in_the_step() {
    let old_block = Place::Mined(HEIGHT + 2);
    for answers in [false, true] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        world.mine(&first, HEIGHT + 2);
        world.step_at(HEIGHT + 9).await;
        assert_eq!(world.state(&invoice), State::Underpaid);

        world.said.listed.clear();
        if answers {
            world.source.place(&first, old_block);
        } else {
            let answer = Err(SourceError::Unavailable);
            world.source.answer(first.txid, answer);
        }
        world.mine(&second, HEIGHT + 8);
        let done = world.step_at(HEIGHT + 20).await;
        assert_eq!((done.applied, done.left.len()), (1, 1));
        assert_eq!(world.payments().len(), 2);
        assert_eq!(world.state(&invoice), State::Underpaid, "{answers}");

        world.source.answer(first.txid, Ok(None));
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::UnderReview);
    }
}

/// The step itself gets no answer for the payment.
#[tokio::test]
async fn a_payment_read_by_a_call_before_the_list_is_stored_is_not_read_in_the_step() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    world.mine(&first, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Underpaid);

    // What a call writes comes right before the new list is there.
    let answer = Err(SourceError::Unavailable);
    world.source.answer(first.txid, answer);
    world.mine(&second, HEIGHT + 8);
    world.change(
        "CREATE TRIGGER a_call AFTER INSERT ON listed BEGIN \
            UPDATE scan SET last_reading = last_reading + 1; \
            UPDATE payment SET reading = (SELECT last_reading FROM scan); \
        END",
    );
    let done = world.step_at(HEIGHT + 20).await;
    assert_eq!((done.applied, done.left.len()), (1, 1));
    assert_eq!(world.state(&invoice), State::Underpaid);
}

#[tokio::test]
async fn a_step_that_stops_before_it_read_every_payment_pays_nothing() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    world.mine(&first, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    world.mine(&second, HEIGHT + 8);
    world.scan(HEIGHT + 20);
    world.cut_step(first.txid).await;
    assert_eq!(world.payments().len(), 2);
    assert_eq!(world.state(&invoice), State::Underpaid);

    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_payment_found_after_the_last_reading_brings_the_others_with_it() {
    // However old the block of the first one is.
    for at in [HEIGHT + 1, HEIGHT + 100] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        world.mine(&first, at);
        let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
        world.step_at(last).await;
        assert_eq!(world.state(&invoice), State::UnderReview);
        world.source.take_asked();
        world.step().await.unwrap();
        assert!(world.source.take_asked().is_empty());

        world.mine(&second, invoice.heights.deadline);
        world.step().await.unwrap();
        assert_eq!(world.source.take_asked(), [second.txid, first.txid]);
        assert_eq!(world.state(&invoice), State::Confirmed);
        assert!(world.reported().is_empty());
    }
}

#[tokio::test]
async fn an_old_payment_is_in_the_block_where_the_wallet_found_it() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    world.mine(&first, HEIGHT + 1);
    let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
    world.step_at(last).await;
    world.step().await.unwrap();

    world.mine(&second, invoice.heights.deadline);
    world.source.place(&first, Place::Mined(HEIGHT + 2));
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::UnderReview);
    assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);
}

#[tokio::test]
async fn an_old_payment_counts_also_when_another_account_was_missing() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    let account = world.said.accounts.remove(&1).unwrap();
    world.mine(&first, HEIGHT + 1);
    let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
    world.step_at(last).await;
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::UnderReview);

    world.said.accounts.insert(1, account);
    world.mine(&second, invoice.heights.deadline);
    world.step().await.unwrap();
    assert!(world.reported().is_empty(), "{:?}", world.reported());
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_payment_that_left_its_block_is_not_in_it_again_without_the_wallet() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    world.mine(&first, HEIGHT + 1);
    world.step_at(HEIGHT + 5).await;
    world.said.listed.clear();
    world.source.answer(first.txid, Ok(None));
    world.step_at(HEIGHT + 6).await;
    let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
    world.step_at(last).await;
    assert_eq!(world.state(&invoice), State::UnderReview);

    world.source.place(&first, Place::Mined(HEIGHT + 1));
    world.mine(&second, invoice.heights.deadline);
    world.step_at(last + 1).await;
    assert_eq!(world.state(&invoice), State::UnderReview);
    assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);
}

/// The first step reads one of them from the wallet's list, so only the next one misses it.
#[tokio::test]
async fn a_payment_that_was_read_in_the_step_before_is_not_missed_twice() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, 1), pay(&invoice, 2));
    world.mine(&first, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    let unavailable = || Err(SourceError::Unavailable);
    world.source.answer(first.txid, unavailable());
    world.mine(&second, HEIGHT + 2);
    world.step_at(HEIGHT + 2).await;
    world.source.answer(second.txid, unavailable());
    for state in [State::Underpaid, State::UnderReview] {
        world.step_at(invoice.heights.lifetime).await;
        assert_eq!(world.state(&invoice), state);
    }
    let review = "SELECT reason || ' ' || received_zat FROM review";
    assert_eq!(world.texts(review), ["underpaid 3"]);
}

/// One payment is gone, which is a reason for a review at any height. The other one is not read.
#[tokio::test]
async fn an_invoice_with_a_payment_that_is_not_read_goes_to_no_review_before_l() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (gone, silent) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    world.mine(&gone, HEIGHT + 1);
    world.mine(&silent, HEIGHT + 1);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    world.said.listed.clear();
    world.source.answer(gone.txid, Ok(None));
    let unavailable = || Err(SourceError::Unavailable);
    world.source.answer(silent.txid, unavailable());
    world.step().await.unwrap();
    world.source.answer(gone.txid, unavailable());
    let lifetime = invoice.heights.lifetime;
    for height in [HEIGHT + 9, HEIGHT + 10, lifetime - 1] {
        world.step_at(height).await;
        assert_eq!(world.state(&invoice), State::Seen, "{height}");
    }
    world.step_at(lifetime).await;
    assert_eq!(world.state(&invoice), State::UnderReview);
    let review = "SELECT reason || ' ' || received_zat FROM review";
    assert_eq!(world.texts(review), [format!("dropped {}", AMOUNT / 2)]);

    // This later silent step leaves the review evidence unchanged.
    let at_tip = "SELECT cast(at_tip AS TEXT) FROM review";
    let before = world.texts(at_tip);
    world.step_at(lifetime + 1).await;
    assert_eq!(world.texts(at_tip), before);
}

/// A call reads the payment where the wallet has it, and the source then names another block to the step.
#[tokio::test]
async fn an_answer_that_the_wallet_does_not_agree_with_is_not_made_up_for_by_a_call() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    assert_eq!(world.state(&invoice), State::Seen);
    // The step takes the next number, and its question the one after that.
    let sql = "SELECT cast(last_reading AS TEXT) FROM scan";
    let last: i64 = world.texts(sql)[0].parse().unwrap();
    world.change(&format!(
        "CREATE TRIGGER a_call AFTER UPDATE OF last_reading ON scan WHEN NEW.last_reading = {} \
        BEGIN UPDATE payment SET reading = NEW.last_reading; END",
        last + 2
    ));
    world.source.place(&paid, Place::Mined(HEIGHT + 2));
    let done = world.step_at(HEIGHT + 9).await;
    assert!(matches!(
        done.left[..],
        [Left {
            why: Why::OtherPlace,
            ..
        }]
    ));
    let reading = "SELECT cast(reading AS TEXT) FROM payment";
    assert_eq!(world.texts(reading), [(last + 2).to_string()]);
    assert_eq!(world.state(&invoice), State::Seen);

    world.source.place(&paid, Place::Mined(HEIGHT + 1));
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

/// The wallet lists it one block later for a while. The step reads it there with the other payments, and
/// not from the list.
#[tokio::test]
async fn a_payment_that_is_back_in_its_block_is_applied_again_before_a_review() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (small, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    let (deadline, lifetime) = (invoice.heights.deadline, invoice.heights.lifetime);
    world.mine(&small, HEIGHT + 1);
    world.mine(&paid, deadline);
    world.step_at(deadline).await;
    assert_eq!(world.state(&invoice), State::Seen);

    let unavailable = || Err(SourceError::Unavailable);
    world.source.answer(small.txid, unavailable());
    world.mine(&paid, deadline + 1);
    *world.source.slow.lock().unwrap() = Some((paid.txid, Duration::from_millis(1500)));
    world.listed = Some(Duration::from_millis(1000));
    world.step_at(deadline + 1).await;
    let late = format!("mined {} {AMOUNT}", deadline + 1);
    assert_eq!(world.payments()[1], late);

    *world.source.slow.lock().unwrap() = None;
    world.mine(&paid, deadline);
    world.source.answer(paid.txid, unavailable());
    for _ in 0..3 {
        world.step_at(lifetime).await;
        assert_eq!(world.state(&invoice), State::Seen);
    }
    world.source.place(&small, Place::Mined(HEIGHT + 1));
    world.source.place(&paid, Place::Mined(deadline));
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

/// The wallet scans the account only from a block above the one the invoice was issued at.
#[tokio::test]
async fn an_invoice_of_an_account_that_is_not_covered_goes_to_no_review() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, 1);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    world.said.accounts.get_mut(&0).unwrap().1 = HEIGHT + 1;
    world
        .source
        .answer(paid.txid, Err(SourceError::Unavailable));
    for _ in 0..3 {
        world.step_at(invoice.heights.lifetime).await;
        assert_eq!(world.state(&invoice), State::Underpaid);
    }
}

/// The source goes on to say the block in which the wallet does not have it any more.
#[tokio::test]
async fn an_invoice_that_was_paid_in_time_by_what_was_read_last_goes_to_no_review() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    world.mine(&pay(&invoice, AMOUNT), HEIGHT + 1);
    world.step_at(HEIGHT + 9).await;
    world.said.listed.clear();
    let lifetime = invoice.heights.lifetime;
    for height in [lifetime, lifetime, lifetime + 50, lifetime + 50] {
        world.step_at(height).await;
        assert_eq!(world.state(&invoice), State::Seen);
    }
    assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);
}

#[tokio::test]
async fn an_old_payment_that_the_source_does_not_have_is_reported() {
    for answer in [Some(Place::Mempool), Some(Place::NotOnChain), None] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        world.mine(&first, HEIGHT + 1);
        let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
        world.step_at(last).await;
        match answer {
            Some(place) => world.source.place(&first, place),
            None => world.source.answer(first.txid, Ok(None)),
        }
        world.mine(&second, invoice.heights.deadline);
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::UnderReview);
        let reported = world.reported();
        assert_eq!(reported, ["other_place transaction -1 - 1"], "{answer:?}");
    }
}

/// However old the block is, and also while the account of another merchant is missing.
#[tokio::test]
async fn a_payment_the_wallet_does_not_list_any_more_is_in_no_block_it_scanned() {
    for (mined, another_is_missing) in [(1, false), (1, true), (56, false), (57, false)] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        world.mine(&first, HEIGHT + mined);
        let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
        for _ in 0..2 {
            world.step_at(last).await;
        }
        assert_eq!(world.state(&invoice), State::UnderReview);

        // Another wallet file, on a chain without the payment, and a source that repeats its old block.
        world.said.listed.clear();
        if another_is_missing {
            world.said.accounts.remove(&1);
        }
        world.mine(&second, invoice.heights.deadline);
        for _ in 0..2 {
            world.step().await.unwrap();
            let state = world.state(&invoice);
            assert_eq!(state, State::UnderReview, "{mined} {another_is_missing}");
        }
        assert_eq!(world.reported(), ["other_place transaction -1 - 1"]);
    }
}

/// The wallet lists nothing for an account it does not have, and all of it when the account is back.
#[tokio::test]
async fn a_payment_counts_again_when_its_account_is_back() {
    for mined in [1, 56, 57] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        world.mine(&first, HEIGHT + mined);
        let (deadline, last) = (invoice.heights.deadline, invoice.heights.lifetime + 3);
        world.step_at(deadline + 1).await;
        let account = world.said.accounts.remove(&0).unwrap();
        let listed = std::mem::take(&mut world.said.listed);
        for tip in [deadline + 2, last, last + 1] {
            world.step_at(tip).await;
        }

        world.said.accounts.insert(0, account);
        world.said.listed = listed;
        world.mine(&second, invoice.heights.deadline);
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::Confirmed, "{mined}");
    }
}

/// Its invoice is not read again by itself any more, so the list has to bring it.
#[tokio::test]
async fn an_old_payment_that_left_its_block_and_is_in_it_again_is_applied_again() {
    for another_is_listed in [true, false] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let paid = pay(&invoice, AMOUNT);
        world.mine(&paid, HEIGHT + 1);
        world.step_at(HEIGHT + 5).await;
        assert_eq!(world.state(&invoice), State::Confirmed);

        // It leaves the list when its block is far below that of the last one that was applied.
        let last = invoice.heights.lifetime + TESTNET.zcash.confirmations;
        let other = transaction(Pool::Paid, &[transfer("no invoice", 0, 0, 1)]);
        if another_is_listed {
            world.mine(&other, last);
        }
        world.step_at(last).await;
        world.said.listed.retain(|item| item.txid != paid.txid);
        world.source.answer(paid.txid, Ok(None));
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::UnderReview);

        world.mine(&paid, HEIGHT + 1);
        assert_eq!(world.step().await.unwrap().applied, 1);
        let state = world.state(&invoice);
        assert_eq!(state, State::Confirmed, "{another_is_listed}");
    }
}

/// The place of a payment is not known then, so the source does not contradict the wallet.
#[tokio::test]
async fn nothing_is_reported_of_a_payment_while_the_wallet_scanned_no_block() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    let listed = std::mem::take(&mut world.said.listed);
    world.said.scanned = None;
    world.at_tip = false;
    for _ in 0..2 {
        world.step().await.unwrap();
        assert_eq!(world.state(&invoice), State::Seen);
    }
    assert!(world.reported().is_empty(), "{:?}", world.reported());

    world.said.listed = listed;
    world.at_tip = true;
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_step_that_stops_has_taken_back_an_invoice_whose_payment_left_the_list() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (paid, new) = (pay(&invoice, AMOUNT), pay(&invoice, 1));
    world.mine(&paid, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&invoice), State::Confirmed);

    world.said.listed.clear();
    world.mine(&new, HEIGHT + 10);
    world.scan(HEIGHT + 20);
    world.cut_step(new.txid).await;
    assert_eq!(world.state(&invoice), State::Seen);
}

/// The first write of a step never raises this height.
#[tokio::test]
async fn an_error_of_the_second_write_of_the_heights_says_so_too() {
    let mut world = world();
    world.step_at(HEIGHT + 1).await;
    world.scan(HEIGHT + 3);
    world.change(
        "CREATE TRIGGER no_decided BEFORE UPDATE OF decided_height ON scan \
        WHEN NEW.decided_height > OLD.decided_height \
        BEGIN SELECT RAISE(ABORT, 'no decided'); END",
    );
    let error = world.step().await.unwrap_err().to_string();
    let at = format!("the list and the heights at the chain tip {}: ", HEIGHT + 3);
    assert!(error.starts_with(&at), "{error}");
    let heights = "SELECT scanned_height || ' ' || decided_height FROM scan";
    let stored = format!("{} {}", HEIGHT + 3, HEIGHT + 1);
    assert_eq!(world.texts(heights), [stored]);
}

#[tokio::test]
async fn the_list_is_not_stored_without_the_heights() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    world.step_at(HEIGHT + 1).await;
    world.mine(&pay(&invoice, AMOUNT), HEIGHT + 2);
    world.scan(HEIGHT + 3);
    world.change(
        "CREATE TRIGGER no_heights BEFORE UPDATE OF scanned_height ON scan \
        BEGIN SELECT RAISE(ABORT, 'no heights'); END",
    );
    let error = world.step().await.unwrap_err().to_string();
    let at = format!("the list and the heights at the chain tip {}: ", HEIGHT + 3);
    assert!(error.starts_with(&at), "{error}");
    assert!(world.texts("SELECT hex(txid) FROM listed").is_empty());
    world.change("DROP TRIGGER no_heights");
    world.step().await.unwrap();
    assert_eq!(world.texts("SELECT hex(txid) FROM listed").len(), 1);
}

/// So the blocks are decided again when the step after a stop does not come before other ones.
#[tokio::test]
async fn a_step_that_stops_has_not_decided_a_block_the_wallet_lists_anew() {
    let stored = |decided: u32| {
        let at = HEIGHT + 9;
        format!("{at} {} {at}", HEIGHT + decided)
    };
    for moved in [false, true] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let [known, new, later] = [1; 3].map(|value_zat| pay(&invoice, value_zat));
        world.mine(&known, HEIGHT + 2);
        world.step_at(HEIGHT + 9).await;
        assert_eq!(world.stored(), stored(9));
        // Another wallet file, with one more of them or with the known one in another block. One that
        // was applied in its block holds nothing back.
        let listed = if moved { &known } else { &new };
        world.mine(listed, HEIGHT + 4);
        world.mine(&later, HEIGHT + 6);
        world.cut_step(listed.txid).await;
        assert_eq!(world.stored(), stored(3), "{moved}");
        world.step().await.unwrap();
        assert_eq!(world.stored(), stored(9));
    }
}

#[tokio::test]
async fn a_step_that_stops_at_a_new_transaction_has_written_the_heights() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (paid, new) = (pay(&invoice, AMOUNT), pay(&invoice, 1));
    world.mine(&paid, HEIGHT + 3);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&invoice), State::Confirmed);

    // The wallet was taken back by one block.
    world.mine(&new, HEIGHT + 4);
    world.scan(HEIGHT + 4);
    world.cut_step(new.txid).await;
    let at = HEIGHT + 4;
    // The new transaction was not applied, so its block is not decided.
    assert_eq!(world.stored(), format!("{at} {} {at}", at - 1));
    assert_eq!(world.state(&invoice), State::Seen);
}

#[tokio::test]
async fn a_step_that_stops_has_not_decided_the_blocks_it_did_not_apply() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.step_at(HEIGHT + 5).await;
    world.mine(&paid, HEIGHT + 7);
    let past = invoice.heights.lifetime + 1;
    world.scan(past);
    world.cut_step(paid.txid).await;
    assert_eq!(world.stored(), format!("{past} {} {past}", HEIGHT + 5));

    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_confirmed_invoice_moves_back_when_its_reading_is_refused() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&invoice), State::Confirmed);
    // What is stored is still enough, and what is read is another amount.
    world.change("UPDATE payment SET value_zat = value_zat + 1");
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Seen);
    assert_eq!(world.reported(), ["other_amount transaction -1 - 1"]);
}

#[tokio::test]
async fn a_step_ends_when_its_time_is_over() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (paid, later) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    world.mine(&paid, HEIGHT + 1);
    world.mine(&later, HEIGHT + 2);
    *world.source.silent.lock().unwrap() = Some(paid.txid);
    // Long enough for the step to reach its first question while every other test runs.
    world.limit = Duration::from_secs(2);
    let begun = Instant::now();
    let done = world.step_at(HEIGHT + 9).await;
    // One question may take longer than this step has.
    assert!(begun.elapsed() < QUESTION_LIMIT);
    assert_eq!(world.source.take_asked(), [paid.txid]);
    let whys = done.left.iter();
    assert!(whys
        .map(|left| &left.why)
        .all(|why| matches!(why, Why::OutOfTime | Why::NotAsked)));
    assert_eq!((done.left.len(), done.decided), (2, Some(HEIGHT)));

    *world.source.silent.lock().unwrap() = None;
    world.limit = Duration::from_secs(60);
    world.step().await.unwrap();
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn an_answer_that_never_comes_takes_no_time_from_the_others() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let (silent, paid) = (pay(&one, AMOUNT), pay(&two, AMOUNT));
    world.mine(&silent, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    *world.source.silent.lock().unwrap() = Some(silent.txid);
    // The step has all its time: only the question that gets no answer ends early.
    world.question = Duration::from_millis(500);
    let done = world.step_at(HEIGHT + 4).await;
    assert_eq!(world.source.take_asked(), [silent.txid, paid.txid]);
    assert!(matches!(
        &done.left[..],
        [Left {
            why: Why::Read(ReadError::Source(SourceError::Deadline)),
            ..
        }]
    ));
    assert_eq!((done.applied, done.decided), (1, Some(HEIGHT)));
    assert_eq!(world.state(&two), State::Confirmed);
}

#[tokio::test]
async fn an_invoice_that_used_the_time_of_a_step_goes_behind_the_others() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let (silent, paid) = (pay(&one, AMOUNT), pay(&two, AMOUNT));
    world.mine(&silent, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    world.step_at(HEIGHT + 4).await;
    *world.source.silent.lock().unwrap() = Some(silent.txid);
    // Long enough for the step to reach its first question while every other test runs.
    world.limit = Duration::from_secs(2);
    world.source.take_asked();
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [silent.txid]);
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [paid.txid, silent.txid]);
}

/// Three invoices, each with a payment that is confirmed. The first two get no answer any more, and the
/// answer for the third comes too late for what they leave of a step. With `more` it has another payment
/// too, for which the answer comes at once.
async fn a_third_invoice_is_cut_short(more: bool) {
    let mut world = world();
    let invoices = [(); 3].map(|()| world.issue(0, HEIGHT));
    if more {
        world.mine(&pay(&invoices[2], 1), HEIGHT + 1);
        world.step_at(HEIGHT + 1).await;
    }
    let paid = [0, 1, 2].map(|n| pay(&invoices[n], AMOUNT));
    for (n, one) in (2..).zip(&paid) {
        world.mine(one, HEIGHT + n);
    }
    world.step_at(HEIGHT + 9).await;
    let silent = paid[..2].iter().map(|one| one.txid);
    world.source.mute.lock().unwrap().extend(silent);
    let late = (paid[2].txid, Duration::from_millis(1500));
    *world.source.slow.lock().unwrap() = Some(late);
    world.question = Duration::from_secs(2);
    world.listed = Some(Duration::from_secs(1));
    world.limit = Duration::from_secs(5);
    world.step().await.unwrap();
    assert_eq!(world.state(&invoices[2]), State::Seen, "{more}");
    world.step().await.unwrap();
    assert_eq!(world.state(&invoices[2]), State::Confirmed, "{more}");
}

#[tokio::test]
async fn an_invoice_whose_reading_is_cut_short_is_the_first_of_the_next_step() {
    a_third_invoice_is_cut_short(false).await;
}

#[tokio::test]
async fn an_invoice_with_one_answer_of_two_is_the_first_of_the_next_step() {
    a_third_invoice_is_cut_short(true).await;
}

#[tokio::test]
async fn an_invoice_that_needs_more_than_a_step_does_not_keep_out_the_others() {
    let mut world = world();
    let (long, other) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let silent = [1, 2, 3, 4].map(|value| pay(&long, value));
    for one in &silent {
        world.mine(one, HEIGHT + 1);
    }
    let paid = pay(&other, AMOUNT);
    world.mine(&paid, HEIGHT + 2);
    world.step_at(HEIGHT + 9).await;
    let silent = silent.iter().map(|one| one.txid);
    world.source.mute.lock().unwrap().extend(silent);
    world.question = Duration::from_secs(1);
    world.limit = Duration::from_secs(3);
    world.source.take_asked();
    world.step().await.unwrap();
    assert!(!world.source.take_asked().contains(&paid.txid));
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked()[0], paid.txid);
}

#[tokio::test]
async fn an_invoice_that_a_step_had_no_time_for_keeps_its_turn() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let paid = [pay(&one, AMOUNT), pay(&two, AMOUNT)];
    for (n, payment) in (1..).zip(&paid) {
        world.mine(payment, HEIGHT + n);
    }
    world.step_at(HEIGHT + 9).await;
    // A new transaction uses all the time of the step.
    let silent = pay(&one, 1);
    world.mine(&silent, HEIGHT + 9);
    world.source.mute.lock().unwrap().insert(silent.txid);
    world.limit = Duration::from_secs(2);
    world.source.take_asked();
    let turns = "SELECT cast(tried AS TEXT) FROM payment ORDER BY id";
    let before = world.texts(turns);
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [silent.txid]);
    assert_eq!(world.texts(turns), before);

    world.source.mute.lock().unwrap().clear();
    world.limit = Duration::from_secs(60);
    world.step().await.unwrap();
    let order = [silent.txid, paid[0].txid, paid[1].txid];
    assert_eq!(world.source.take_asked(), order);
}

/// Of new invoices, of old ones on which nothing was paid before, and of the one that waits.
#[tokio::test]
async fn new_payments_do_not_go_before_an_invoice_that_waits() {
    let mut world = world();
    let old = world.issue(0, HEIGHT);
    let invoices = [(); 3].map(|()| world.issue(0, HEIGHT));
    let paid = [0, 1, 2].map(|n| pay(&invoices[n], AMOUNT));
    for (n, one) in (1..).zip(&paid) {
        world.mine(one, HEIGHT + n);
    }
    world.step_at(HEIGHT + 9).await;
    let [first, second, waits] = paid.map(|one| one.txid);
    world.source.mute.lock().unwrap().extend([first, second]);
    // One invoice uses all the time that a step has for the known payments.
    world.listed = Some(Duration::from_secs(1));
    world.limit = Duration::from_secs(2);
    world.source.take_asked();
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [first]);
    let new = world.issue(0, HEIGHT);
    let (on_new, on_old) = (pay(&new, AMOUNT), pay(&old, AMOUNT));
    world.mine(&on_new, HEIGHT + 4);
    world.mine(&on_old, HEIGHT + 5);
    let more = pay(&invoices[2], 1);
    world.mine(&more, HEIGHT + 6);
    world.step().await.unwrap();
    let asked = world.source.take_asked();
    assert_eq!(asked, [on_new.txid, on_old.txid, more.txid, second]);

    world.source.mute.lock().unwrap().clear();
    world.limit = Duration::from_secs(60);
    world.step().await.unwrap();
    let asked = world.source.take_asked();
    let order = [waits, more.txid, first, on_new.txid, on_old.txid, second];
    assert_eq!(asked, order);
}

#[tokio::test]
async fn a_call_does_not_change_the_order_of_the_invoices() {
    let mut world = world();
    let old = invoice::begin_reading(&world.db).unwrap();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let paid = [pay(&one, AMOUNT), pay(&two, AMOUNT)];
    for (n, payment) in (1..).zip(&paid) {
        world.mine(payment, HEIGHT + n);
    }
    world.step_at(HEIGHT + 9).await;
    let order = paid.each_ref().map(|payment| payment.txid);
    // The step after it asks for both, and gets no answer about the second.
    world.source.answer(order[1], Err(SourceError::Unavailable));
    world.step().await.unwrap();
    world.source.place(&paid[1], Place::Mined(HEIGHT + 2));

    // One call reads the first payment now. Another one read the second long ago and is late, and with it
    // a payment that is new.
    let new = invoice::begin_reading(&world.db).unwrap();
    let named = pay(&two, 1);
    world.source.place(&named, Place::Mempool);
    let turns = "SELECT cast(tried AS TEXT) FROM payment ORDER BY id LIMIT 2";
    let before = world.texts(turns);
    for (invoice, txid, number) in [
        (&one, order[0], new),
        (&two, order[1], old),
        (&two, named.txid, old),
    ] {
        let tip = HEIGHT + 9;
        let read = invoice::read_transaction(&world.source, &world.said, 0, &txid, number, tip);
        let reading = read.await.unwrap();
        let apply = |tx: &Transaction<'_>| {
            invoice::apply(tx, &TESTNET, &invoice.nonce, true, number, &[reading])
        };
        world.db.write(apply).unwrap();
    }
    assert_eq!(world.texts(turns), before);
    world.source.take_asked();
    world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [order[0], order[1], named.txid]);
}

/// The database fails in the reading of the first payment, and then where that reading is stored.
#[tokio::test]
async fn an_invoice_that_ends_the_step_is_not_the_first_of_the_next_one() {
    for in_the_question in [true, false] {
        let mut world = world();
        let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
        let paid = [pay(&one, AMOUNT), pay(&two, AMOUNT)];
        for (n, payment) in (1..).zip(&paid) {
            world.mine(payment, HEIGHT + n);
        }
        // The first of these steps reads them from the wallet's list, the other one by their invoices.
        world.step_at(HEIGHT + 9).await;
        world.step().await.unwrap();
        let [first, second] = paid.map(|payment| payment.txid);
        if in_the_question {
            // The step takes the next number, and its first question the one after that. From then on the
            // height is one that no block has.
            world.change(
                "CREATE TRIGGER broken AFTER UPDATE OF last_reading ON scan \
                WHEN NEW.last_reading = (SELECT max(tried) FROM payment) + 2 \
                BEGIN UPDATE scan SET scanned_height = 5000000000; END",
            );
        } else {
            let hex: String = first.iter().map(|byte| format!("{byte:02x}")).collect();
            world.change(&format!(
                "CREATE TRIGGER broken BEFORE INSERT ON payment WHEN NEW.txid = x'{hex}' \
                BEGIN SELECT RAISE(ABORT, 'broken'); END"
            ));
        }
        world.source.take_asked();
        let error = world.step().await.unwrap_err();
        // The operator is told at which invoice it was.
        let id = world.id(&one);
        assert!(
            error.to_string().starts_with(&format!("invoice {id}: ")),
            "{error}"
        );
        assert_eq!(world.source.take_asked(), [first], "{in_the_question}");
        world.change("DROP TRIGGER broken");
        let height = HEIGHT + 9;
        world.change(&format!("UPDATE scan SET scanned_height = {height}"));
        world.step().await.unwrap();
        let asked = world.source.take_asked();
        assert_eq!(asked, [second, first], "{in_the_question}");
    }
}

/// The number at which each transaction of the list was last asked for, in the order of the heights.
fn tried(world: &World) -> Vec<String> {
    world.texts("SELECT cast(tried AS TEXT) FROM listed ORDER BY height, txid")
}

#[tokio::test]
async fn a_source_that_is_silent_about_new_payments_still_shows_one_that_left_the_chain() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
    let first = pay(&one, AMOUNT);
    world.mine(&first, HEIGHT + 1);
    world.step_at(HEIGHT + 5).await;
    assert_eq!(world.state(&one), State::Confirmed);

    world.said.listed.clear();
    world.source.place(&first, Place::NotOnChain);
    for n in 1..=3 {
        let new = pay(&two, n);
        world.mine(&new, HEIGHT + 6);
        world.source.mute.lock().unwrap().insert(new.txid);
    }
    world.limit = Duration::from_secs(20);
    world.question = world.limit;
    world.listed = Some(Duration::from_secs(1));
    world.source.take_asked();
    world.step_at(HEIGHT + 7).await;
    assert_eq!(world.source.take_asked().last(), Some(&first.txid));
    assert_eq!(world.payments(), [format!("not_on_chain - {AMOUNT}")]);
    assert_eq!(world.state(&one), State::Seen);
}

#[tokio::test]
async fn a_listed_transaction_that_used_the_time_goes_behind_the_others() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (silent, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    world.mine(&silent, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    world.source.mute.lock().unwrap().insert(silent.txid);
    // Long enough for the step to reach its first question while every other test runs.
    world.listed = Some(Duration::from_secs(2));
    world.step_at(HEIGHT + 4).await;
    assert_eq!(world.source.take_asked(), [silent.txid]);

    world.listed = None;
    world.question = Duration::from_secs(2);
    let done = world.step().await.unwrap();
    assert_eq!(world.source.take_asked()[..2], [paid.txid, silent.txid]);
    assert_eq!(done.applied, 1);
}

#[tokio::test]
async fn every_listed_transaction_is_asked_for_before_one_is_asked_for_again() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let mut listed = Vec::new();
    for n in 1..=5 {
        let new = pay(&invoice, n);
        world.mine(&new, HEIGHT + 1);
        world.source.mute.lock().unwrap().insert(new.txid);
        listed.push(new.txid);
    }
    listed.sort_unstable();
    // One question in each step. A busy machine can have a step without one.
    world.listed = Some(Duration::from_millis(500));
    let mut asked = Vec::new();
    for _ in 0..40 {
        world.step_at(HEIGHT + 2).await;
        asked.extend(world.source.take_asked());
        if asked.len() >= 10 {
            break;
        }
    }
    assert_eq!(asked[..5], listed);
    assert_eq!(asked[5..10], listed);
}

/// The one the end of the time cut short was not given the time of a whole question.
#[tokio::test]
async fn a_question_that_is_cut_short_is_the_first_of_the_next_step() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (silent, cut) = (pay(&invoice, 1), pay(&invoice, 2));
    for (n, new) in (1..).zip([&silent, &cut]) {
        world.mine(new, HEIGHT + n);
        world.source.mute.lock().unwrap().insert(new.txid);
    }
    world.question = Duration::from_secs(3);
    world.listed = Some(Duration::from_secs(5));
    for order in [[silent.txid, cut.txid], [cut.txid, silent.txid]] {
        world.step_at(HEIGHT + 4).await;
        assert_eq!(world.source.take_asked(), order);
    }
}

#[tokio::test]
async fn a_listed_transaction_that_was_not_asked_for_keeps_its_turn_and_holds_the_decided_height() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let all = [pay(&invoice, 1), pay(&invoice, 2), pay(&invoice, 3)];
    for (n, new) in (1..).zip(&all) {
        world.mine(new, HEIGHT + n);
        world.source.mute.lock().unwrap().insert(new.txid);
    }
    let [first, second, third] = all.map(|new| new.txid);
    world.listed = Some(Duration::from_secs(2));
    let done = world.step_at(HEIGHT + 5).await;
    assert_eq!(world.source.take_asked(), [first]);
    let left: Vec<_> = done
        .left
        .iter()
        .map(|left| (left.txid, &left.why))
        .collect();
    assert!(matches!(
        &left[..],
        [(a, Why::OutOfTime), (b, Why::NotAsked), (c, Why::NotAsked)]
            if (a, b, c) == (&first, &second, &third)
    ));
    assert_eq!((done.applied, done.decided), (0, Some(HEIGHT)));
    // Nothing is told the first time.
    assert!(world.reported().is_empty());
    // All came on the list before the first number was taken, and only one has used its turn.
    let numbers = tried(&world);
    assert_eq!(numbers[1..], ["1", "1"]);
    assert_ne!(numbers[0], "1");

    // The lowest one is not asked for now, and it is not applied.
    let taken = |world: &World| -> i64 {
        let texts = world.texts("SELECT cast(last_reading AS TEXT) FROM scan");
        texts[0].parse().unwrap()
    };
    let before = taken(&world);
    let done = world.step().await.unwrap();
    assert_eq!(world.source.take_asked(), [second]);
    // One for the step, one for the question and one for the turn it used: none for those that wait.
    assert_eq!(taken(&world), before + 3);
    // Both of the others were listed in the step before too, and only the one that was asked for is told.
    let told = world.texts("SELECT reason || ' ' || lower(hex(txid)) FROM reported");
    let hex: String = second.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(told, [format!("not_read {hex}")]);
    assert_eq!((done.left.len(), done.decided), (3, Some(HEIGHT)));
    let after = tried(&world);
    assert_eq!((&after[0], &after[2]), (&numbers[0], &numbers[2]));
    assert_ne!(after[1], numbers[1]);
}

#[tokio::test]
async fn new_transactions_do_not_go_before_one_that_waits() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let old = pay(&invoice, AMOUNT);
    world.mine(&old, HEIGHT + 2);
    world.source.mute.lock().unwrap().insert(old.txid);
    world.listed = Some(Duration::from_secs(2));
    world.step_at(HEIGHT + 2).await;

    // As many as are taken for one invoice whatever they pay, and in a lower block.
    let most = u64::try_from(MAX_TRANSACTIONS).unwrap();
    for n in 1..=most {
        world.mine(&pay(&invoice, n), HEIGHT + 1);
    }
    world.source.mute.lock().unwrap().clear();
    world.source.take_asked();
    world.listed = None;
    world.step_at(HEIGHT + 2).await;
    assert_eq!(world.source.take_asked()[0], old.txid);
    assert_eq!(
        world.payments()[0],
        format!("mined {} {AMOUNT}", HEIGHT + 2)
    );
}

#[tokio::test]
async fn one_that_waits_is_asked_for_while_new_ones_arrive_in_every_step() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    world.listed = Some(Duration::from_millis(500));
    let mut first = None;
    let mut asked = Vec::new();
    for n in 1..=12 {
        let new = pay(&invoice, n);
        world.mine(&new, HEIGHT + 1);
        world.source.mute.lock().unwrap().insert(new.txid);
        first.get_or_insert(new.txid);
        world.step_at(HEIGHT + 2).await;
        asked.extend(world.source.take_asked());
    }
    let times = asked.iter().filter(|txid| Some(**txid) == first).count();
    assert!(times > 1, "asked {times} times in 12 steps");
}

#[tokio::test]
async fn the_time_the_listed_transactions_do_not_use_is_for_the_known_payments() {
    for listed in [59, 1].map(Duration::from_secs) {
        let mut world = world();
        let (one, two) = (world.issue(0, HEIGHT), world.issue(0, HEIGHT));
        let (silent, paid) = (pay(&one, AMOUNT), pay(&two, AMOUNT));
        world.mine(&silent, HEIGHT + 1);
        world.mine(&paid, HEIGHT + 2);
        world.step_at(HEIGHT + 5).await;
        world.source.mute.lock().unwrap().insert(silent.txid);
        // Longer than `listed` is in one case, and than what it leaves of the step in the other.
        world.question = Duration::from_millis(1500);
        world.listed = Some(listed);
        world.source.take_asked();
        world.step().await.unwrap();
        assert_eq!(world.source.take_asked(), [silent.txid, paid.txid]);
    }
}

/// The rest of the step is for the known payments, and none is read without a tip.
#[tokio::test]
async fn a_source_that_is_silent_about_the_tip_uses_the_first_part_of_a_step_only() {
    let mut world = world();
    world.source.open = Semaphore::new(0);
    world.limit = Duration::from_secs(20);
    world.question = world.limit;
    world.listed = Some(Duration::from_secs(1));
    let begun = Instant::now();
    assert!(matches!(world.step().await, Err(StepError::OutOfTime)));
    assert!(begun.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn a_transaction_that_ends_the_step_is_not_the_first_of_the_next_one() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (broken, paid) = (pay(&invoice, 1), pay(&invoice, AMOUNT));
    world.mine(&broken, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    world.scan(HEIGHT + 5);
    world.change(&format!(
        "CREATE TRIGGER broken BEFORE INSERT ON detection WHEN NEW.height = {} \
        BEGIN SELECT RAISE(ABORT, 'broken'); END",
        HEIGHT + 1
    ));
    for asked in [vec![broken.txid], vec![paid.txid, broken.txid]] {
        let error = world.step().await.unwrap_err().to_string();
        // The operator is told where it was, and not by the id of the transaction.
        let at = format!(
            "a transaction that the wallet has in block {}: ",
            HEIGHT + 1
        );
        assert!(error.starts_with(&at), "{error}");
        assert_eq!(world.source.take_asked(), asked);
    }
}

#[tokio::test]
async fn another_amount_for_a_known_transaction_is_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    world.mine(&paid, HEIGHT + 1);
    world.step_at(HEIGHT + 1).await;
    // Bytes with this id cannot pay another amount, so the row is what differs.
    world.change("UPDATE payment SET value_zat = value_zat - 1");
    let done = world.step_at(HEIGHT + 9).await;
    assert!(matches!(
        &done.left[..],
        [Left {
            why: Why::Check(CheckError::OtherAmount { .. }),
            listed: None,
            ..
        }]
    ));
    assert_eq!(world.state(&invoice), State::Seen);
    assert_eq!(world.reported(), ["other_amount transaction -1 - 1"]);
}

#[tokio::test]
async fn another_amount_is_reported_for_the_transaction_that_has_it() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = [pay(&invoice, 1), pay(&invoice, 2), pay(&invoice, 3)];
    for one in &paid {
        world.mine(one, HEIGHT + 1);
    }
    world.step_at(HEIGHT + 1).await;
    world.change("UPDATE payment SET value_zat = 9 WHERE value_zat = 2");
    world.mine(&pay(&invoice, 4), HEIGHT + 1);
    let done = world.step().await.unwrap();
    let left: Vec<_> = done.left.iter().map(|left| left.txid).collect();
    assert_eq!(left, [paid[1].txid]);
    assert_eq!(world.reported(), ["other_amount transaction -1 - 1"]);
    let missed = "SELECT value_zat || ' ' || missed FROM payment ORDER BY value_zat";
    // Only the reading from the wallet's list is stored, so the others were missed.
    assert_eq!(world.texts(missed), ["1 1", "3 1", "4 0", "9 1"]);
}

#[tokio::test]
async fn payments_that_add_up_to_more_than_a_number_holds_are_reported() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    for n in 1..=3 {
        world.mine(&pay(&invoice, n), HEIGHT + 1);
    }
    world.step_at(HEIGHT + 1).await;
    // Three of the largest amount that a row holds.
    world.change("UPDATE payment SET value_zat = 9223372036854775807");
    let more = pay(&invoice, AMOUNT);
    world.mine(&more, HEIGHT + 2);
    let done = world.step_at(HEIGHT + 9).await;
    let listed = done.left.iter().find(|left| left.listed.is_some());
    let Some(Left { txid, why, .. }) = listed else {
        panic!("{:?}", done.left);
    };
    assert_eq!(*txid, more.txid);
    assert!(matches!(why, Why::Check(CheckError::Sum(_))));
    // It is not lost: the decided height waits below it.
    assert_eq!(done.decided, Some(HEIGHT + 1));
    assert_eq!(world.state(&invoice), State::Underpaid);
    let reported = world.reported();
    assert!(reported.contains(&"sum transaction -1 - -".to_owned()));
}

#[tokio::test]
async fn an_amount_that_no_row_holds_is_reported_and_the_others_go_on() {
    let mut world = world();
    let (invoice, other) = (world.issue(0, HEIGHT), world.issue(1, HEIGHT));
    // Together one over the largest amount that a row holds.
    let half = || to(&invoice, 0, 0, 1 << 62);
    let large = transaction(Pool::Paid, &[half(), half()]);
    let paid = transaction(Pool::Paid, &[to(&other, 0, 1, AMOUNT)]);
    world.mine(&large, HEIGHT + 1);
    world.mine(&paid, HEIGHT + 2);
    world.scan(HEIGHT + 10);
    for _ in 0..2 {
        let done = world.step().await.map_err(|error| error.to_string());
        assert_eq!(done.map(|done| done.decided), Ok(Some(HEIGHT)));
        assert_eq!(world.state(&other), State::Confirmed);
        assert_eq!(world.state(&invoice), State::Created);
        assert_eq!(world.reported(), ["sum transaction -1 - -"]);
    }
}

/// The chain dropped the payment and has another one of the same amount in its place. Nothing was paid
/// above the amount, so the operator must not read that. It is a surplus when the wallet has both again.
#[tokio::test]
async fn a_payment_in_the_place_of_a_dropped_one_is_no_surplus() {
    for height in [HEIGHT + 1, HEIGHT + 2] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (dropped, other) = (pay(&invoice, AMOUNT), pay(&invoice, AMOUNT));
        world.mine(&dropped, HEIGHT + 1);
        world.step_at(HEIGHT + 2).await;
        assert_eq!(world.state(&invoice), State::Seen);

        world.said.listed.clear();
        world.source.place(&dropped, Place::NotOnChain);
        world.mine(&other, height);
        world.step_at(deep(height)).await;
        assert_eq!(world.state(&invoice), State::Confirmed);
        assert!(world.reported().is_empty(), "{:?}", world.reported());

        world.mine(&dropped, height);
        world.step_at(deep(height)).await;
        let surplus = format!("possible_surplus transaction -1 {AMOUNT} 1");
        assert_eq!(world.reported(), [surplus]);
    }
}

#[tokio::test]
async fn many_small_payments_do_not_keep_out_one_that_reaches_the_amount() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let most = u64::try_from(MAX_TRANSACTIONS).unwrap();
    for n in 1..=most {
        world.mine(&pay(&invoice, n), HEIGHT + 1);
    }
    world.step_at(HEIGHT + 1).await;
    assert_eq!(world.payments().len(), MAX_TRANSACTIONS);
    assert_eq!(world.state(&invoice), State::Underpaid);
    let reported = world.reported();
    assert!(matches!(&reported[..], [one] if one.starts_with("bound_reached transaction -1 ")));

    world.mine(&pay(&invoice, most + 1), HEIGHT + 2);
    world.mine(&pay(&invoice, AMOUNT), HEIGHT + 3);
    let done = world.step_at(deep(HEIGHT + 3)).await;
    assert!(done.left.is_empty());
    assert_eq!(world.state(&invoice), State::Confirmed);
    assert_eq!(world.payments().len(), MAX_TRANSACTIONS + 1);
    let over = format!("over_bound transaction -1 {} 1", most + 1);
    // The small ones count too, so all of them together are above the amount.
    let surplus = format!(
        "possible_surplus transaction -1 {} 1",
        most * (most + 1) / 2
    );
    assert_eq!(world.reported()[1..], [over, surplus]);
}

#[tokio::test]
async fn a_transaction_is_read_again_when_the_wallet_gets_a_missing_account() {
    let mut world = world();
    let (one, two) = (world.issue(0, HEIGHT), world.issue(2, HEIGHT));
    let paid = [to(&one, 0, 0, AMOUNT), to(&two, 1, 0, AMOUNT)];
    let paid = transaction(Pool::Paid, &paid);
    world.mine(&paid, HEIGHT + 1);
    let account = world.said.accounts.remove(&1).unwrap();
    world.step_at(HEIGHT + 9).await;
    assert_eq!(world.state(&one), State::Confirmed);
    assert_eq!(world.state(&two), State::Created);
    world.said.accounts.insert(1, account);
    for applied in [1, 0] {
        assert_eq!(world.step().await.unwrap().applied, applied);
        assert_eq!(world.state(&two), State::Confirmed);
    }
}

/// A transaction mined after L has the memo of the invoice and pays another address of the same account. The
/// step before could not read the payment that is stored, and this one reads it in a block above the scan.
#[tokio::test]
async fn a_listed_transaction_that_pays_the_invoice_nothing_does_not_close_it() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (deadline, lifetime) = (invoice.heights.deadline, invoice.heights.lifetime);
    world.step_at(deadline).await;
    let named = pay(&invoice, AMOUNT);
    world.source.place(&named, Place::Mempool);
    let number = invoice::begin_reading(&world.db).unwrap();
    let read =
        invoice::read_transaction(&world.source, &world.said, 0, &named.txid, number, deadline);
    let reading = read.await.unwrap();
    let apply = |tx: &Transaction<'_>| {
        invoice::apply(tx, &TESTNET, &invoice.nonce, true, number, &[reading])
    };
    world.db.write(apply).unwrap();
    assert_eq!(world.state(&invoice), State::Created);

    world
        .source
        .answer(named.txid, Err(SourceError::Unavailable));
    world.step_at(lifetime).await;
    assert_eq!(world.state(&invoice), State::Created);

    let stray = transaction(Pool::Paid, &[to(&invoice, 0, 1, AMOUNT)]);
    world.mine(&stray, lifetime + 1);
    world.said.scanned = Some(lifetime + 1);
    world.source.feed.tip = lifetime + 2;
    world.source.place(&named, Place::Mined(lifetime + 2));
    world.step().await.unwrap();
    assert_eq!(world.payments().len(), 1);
    assert_eq!(world.state(&invoice), State::UnderReview);
}

/// The service runs a step in a task.
#[test]
fn a_step_can_run_in_a_task() {
    fn moves<T: Send>(_: &T) {}
    let mut world: World = world();
    let seen = look(&world.db, &world.said).unwrap();
    let round = Round {
        now_ms: NOW_MS,
        at_tip: true,
        listed_until: Instant::now(),
        until: Instant::now(),
        question: QUESTION_LIMIT,
    };
    moves(&step(&mut world.db, &TESTNET, &world.source, &seen, round));
}
