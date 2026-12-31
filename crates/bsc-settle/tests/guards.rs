//! When a transaction may be signed for a payout, and when the same bytes go out again: the rule of
//! `src/sent.rs`, driven through the fake, whose chain counts the settler's transactions as a node
//! does. `tests/settlement.rs` checks what the real adapter signs and what it takes from a record.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Duration;

use bsc_settle::fake::{Call, FakeSettlement, Fault};
use bsc_settle::{ChainId, RpcError, SettleError};
use pay_core::params::TESTNET;
use pay_core::settlement::{
    Attempt, Earlier, NotSent, Payout, PayoutOf, PayoutState, PayoutTxId, Reason, Sent, Settlement,
};

const SHOP: &str = "0x00000000000000000000000000000000000A11cE";
const OTHER_SHOP: &str = "0x0000000000000000000000000000000000000B0b";
const WAIT: Duration = Duration::from_secs(30);

type Fake = FakeSettlement;
type Order = PayoutOf<Fake>;

/// A contract that can pay both shops.
fn chain() -> Fake {
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    let chain = Fake::new(
        id,
        "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e"
            .parse()
            .unwrap(),
        100,
    );
    chain.add_float(100);
    for shop in [SHOP, OTHER_SHOP] {
        chain.register(shop.parse().unwrap());
    }
    chain
}

fn payout(chain: &Fake, nonce: &str, payee: &str) -> Order {
    Payout {
        deployment: chain.deployment().to_owned(),
        nonce_hash: chain.nonce_hash(nonce),
        payee: payee.parse().unwrap(),
        amount: "5".parse().unwrap(),
    }
}

/// How many times the node was given a transaction for `payout` without refusing it out of hand,
/// resends of the same bytes included.
fn sends(chain: &Fake, payout: &Order) -> usize {
    let sent = Call::Settle(payout.clone());
    chain.calls().iter().filter(|call| **call == sent).count()
}

fn waits(reason: SettleError) -> Result<Sent<SettleError>, NotSent<SettleError>> {
    Err(NotSent {
        earlier: Earlier::None,
        reason: Reason::Wait(reason),
    })
}

const ASK: NotSent<SettleError> = NotSent {
    earlier: Earlier::None,
    reason: Reason::AskContract,
};

/// One call.
async fn sent(chain: &Fake, payout: &Order, earlier: Option<&Attempt>) -> Sent<SettleError> {
    chain.settle(payout, earlier).await.unwrap()
}

/// The two calls of a payout without a transaction. The first signs and gives nothing to the node;
/// the caller stores the attempt, and the call that hands it in sends. The answer of that call.
async fn stored_and_sent(chain: &Fake, payout: &Order) -> Sent<SettleError> {
    let before = sends(chain, payout);
    let signed = sent(chain, payout, None).await;
    assert_eq!((signed.note.clone(), sends(chain, payout)), (None, before));
    let sent = sent(chain, payout, Some(&signed.attempt)).await;
    assert_eq!(sent.attempt, signed.attempt);
    sent
}

const UNKNOWN: NotSent<SettleError> = NotSent {
    earlier: Earlier::Unknown,
    reason: Reason::Refused(SettleError::Record),
};

/// The contract holds a payment of the invoice, and the node shows no receipt of the transaction.
const PAID: NotSent<SettleError> = NotSent {
    earlier: Earlier::Unknown,
    reason: Reason::AskContract,
};

async fn paid(chain: &Fake, payout: &Order) -> bool {
    chain.is_settled(payout).await == Ok(PayoutState::PaidAsAsked)
}

async fn succeeded(chain: &Fake, tx: PayoutTxId) -> bool {
    chain.receipt(tx).await.unwrap().unwrap().succeeded
}

/// A second payout for the invoice would need a second signature. While the first transaction may
/// be included there is none, whoever asks and however often: with the memory, with the record
/// after a restart, and with nothing at all after a restart.
#[tokio::test(start_paused = true)]
async fn a_waiting_payout_is_never_signed_twice() {
    let chain = chain();
    let asked = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &asked).await;
    assert_eq!(first.note, None);

    for round in 0..10 {
        let again = sent(&chain, &asked, [None, Some(&first.attempt)][round % 2]).await;
        // A node that says it already has the bytes has not refused them.
        assert_eq!((again.attempt, again.note), (first.attempt.clone(), None));
        tokio::time::advance(WAIT / 3).await;
    }
    // One send, then one each time the wait was over.
    assert_eq!(sends(&chain, &asked), 4);
    assert_eq!(chain.waiting(), 1);

    let restarted = chain.restarted();
    let again = sent(&restarted, &asked, Some(&first.attempt)).await;
    assert_eq!(again.attempt, first.attempt);
    // A process that lost the record too: the transaction in the pool is not its own, so it waits.
    let blind = chain.restarted();
    let nothing = blind.settle(&asked, None).await;
    assert_eq!(nothing, waits(SettleError::OtherSender));
    assert_eq!(chain.waiting(), 1);

    chain.mine();
    assert!(succeeded(&chain, first.attempt.tx).await);
    // The adapter that still holds the transaction tells its receipt.
    let landed = restarted.settle(&asked, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
    assert!(paid(&chain, &asked).await);
    for adapter in [&chain, &restarted, &blind] {
        assert_eq!(adapter.settle(&asked, None).await, Err(ASK));
    }
    assert_eq!((chain.waiting(), sends(&chain, &asked)), (0, 5));
}

/// The node refuses the bytes. They are still the payout's transaction: the next call sends the
/// same ones, and until they are in the pool no other payout passes them.
#[tokio::test(start_paused = true)]
async fn refused_bytes_go_again_unchanged_and_hold_the_next_shop_until_they_are_in() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.fail_next_settle(Fault::Refused);
    let first = stored_and_sent(&chain, &one).await;
    assert!(matches!(
        first.note,
        Some(SettleError::Rpc(RpcError::Node { .. }))
    ));
    assert_eq!(chain.waiting(), 0);

    // The second shop would sign on the same account nonce: it waits instead.
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );
    assert_eq!(sends(&chain, &two), 0);

    tokio::time::advance(WAIT).await;
    let again = sent(&chain, &one, None).await;
    assert_eq!((again.attempt, again.note), (first.attempt.clone(), None));
    assert!(succeeded(&chain, first.attempt.tx).await);
    stored_and_sent(&chain, &two).await;
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 1));
}

/// The node took the transaction and lost it. The second shop's call puts the same bytes back, and
/// both are paid, each by one transaction.
#[tokio::test(start_paused = true)]
async fn a_transaction_the_node_lost_is_sent_again_by_whoever_needs_its_account_nonce() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.fail_next_settle(Fault::Dropped);
    let first = stored_and_sent(&chain, &one).await;
    assert_eq!((first.note, chain.waiting()), (None, 0));

    // Inside the wait the bytes do not go out, and nothing passes them.
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );
    assert_eq!(sends(&chain, &one), 1);
    tokio::time::advance(WAIT).await;
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );
    assert_eq!(sends(&chain, &one), 2);
    assert!(paid(&chain, &one).await);

    stored_and_sent(&chain, &two).await;
    assert!(paid(&chain, &two).await);
    assert_eq!(sends(&chain, &two), 1);
}

/// The answer to the send is lost and the transaction reverts in its block. The id was known all
/// the time, the receipt says what happened, and no second transaction follows by itself.
#[tokio::test(start_paused = true)]
async fn a_send_without_an_answer_that_reverts_is_known_by_its_id() {
    let chain = chain();
    let asked = payout(&chain, "a", SHOP);
    chain.hold();
    chain.fail_next_settle(Fault::AfterSending);
    let first = stored_and_sent(&chain, &asked).await;
    assert_eq!(first.note, Some(SettleError::Rpc(RpcError::Timeout)));
    chain.pause();
    chain.mine();
    chain.unpause();

    for adapter in [chain.restarted(), chain.restarted()] {
        let answer = adapter.settle(&asked, Some(&first.attempt)).await;
        let answer = answer.unwrap_err();
        let Earlier::Landed(receipt) = answer.earlier else {
            panic!("{answer:?}");
        };
        assert_eq!((receipt.tx, receipt.succeeded), (first.attempt.tx, false));
        assert_eq!(answer.reason, Reason::AskContract);
    }
    assert_eq!(sends(&chain, &asked), 1);
    assert!(!paid(&chain, &asked).await);
}

/// A transaction from outside takes the account nonce of ours. That call signs nothing. The next
/// signs only when the contract does not know the invoice: here the outside transaction paid it.
#[tokio::test(start_paused = true)]
async fn an_account_nonce_used_from_outside_is_not_signed_over_when_the_contract_is_paid() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.fail_next_settle(Fault::Dropped);
    let first = stored_and_sent(&chain, &one).await;
    // The same payout, sent by another hand with the key, on the same account nonce.
    let outside = chain.send_outside(&one);
    assert!(succeeded(&chain, outside).await);

    // The payment may be ours, from a node that is late with the receipt, so ours is not called displaced.
    let lost = chain.settle(&one, Some(&first.attempt)).await;
    assert_eq!(lost, Err(PAID));
    // The caller did not ask the contract, and comes straight back: the trial call stops it.
    for earlier in [None, Some(&first.attempt)] {
        let answer = chain.settle(&one, earlier).await.unwrap_err();
        assert_eq!(answer.reason, Reason::AskContract);
    }
    assert_eq!(sends(&chain, &one), 1);
    assert!(paid(&chain, &one).await);

    // The next shop is paid without a restart.
    stored_and_sent(&chain, &two).await;
    assert!(paid(&chain, &two).await);
}

/// The same, where the outside transaction did something else: the contract does not know the
/// invoice, and the payout gets its second signature, on a new account nonce.
#[tokio::test(start_paused = true)]
async fn an_account_nonce_used_from_outside_gets_a_new_signature_when_the_contract_is_not_paid() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    // The node refuses the bytes for ever.
    chain.refuse_sends(true);
    let first = stored_and_sent(&chain, &one).await;
    assert!(first.note.is_some());
    tokio::time::advance(WAIT).await;
    let again = sent(&chain, &one, None).await;
    assert_eq!(again.attempt, first.attempt);
    assert!(again.note.is_some());
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );

    chain.refuse_sends(false);
    chain.use_number();
    let lost = chain.settle(&one, Some(&first.attempt)).await;
    let cannot = NotSent {
        earlier: Earlier::CannotLand,
        reason: Reason::AskContract,
    };
    assert_eq!(lost, Err(cannot.clone()));
    assert_eq!(sends(&chain, &one), 0);
    // The stored record does not bring the dead transaction back, in this process or the next.
    assert_eq!(
        chain.settle(&one, Some(&first.attempt)).await,
        Err(cannot.clone())
    );
    let restarted = chain.restarted();
    assert_eq!(
        restarted.settle(&one, Some(&first.attempt)).await,
        Err(cannot)
    );
    assert!(!paid(&chain, &one).await);

    let second = stored_and_sent(&chain, &one).await;
    assert_ne!(second.attempt.tx, first.attempt.tx);
    assert!(succeeded(&chain, second.attempt.tx).await);
    stored_and_sent(&chain, &two).await;
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 1));
}

/// An attempt that the node does not reach holds an account nonce above the pending one. Another
/// shop's payout may sign below it, but only while the contract does not answer paid for its own
/// invoice.
#[tokio::test(start_paused = true)]
async fn another_shop_signs_below_an_unreachable_attempt_only_while_its_invoice_is_not_paid() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let three = payout(&chain, "c", OTHER_SHOP);
    // The first shop's transaction was signed on account nonce 2 while two others waited, and the
    // node then lost all three: the pending count is 0 again.
    chain.hold();
    for nonce in ["x", "y"] {
        stored_and_sent(&chain, &payout(&chain, nonce, SHOP)).await;
    }
    let first = stored_and_sent(&chain, &one).await;
    chain.drop_pool();
    chain.mine();
    let restarted = chain.restarted();
    for _ in 0..2 {
        let held = sent(&restarted, &one, Some(&first.attempt)).await;
        assert_eq!(held.attempt, first.attempt);
        assert_eq!(held.note, Some(SettleError::AbovePending));
    }

    // The invoice of the second shop was paid from outside: no signature for it.
    chain.send_outside(&two);
    assert_eq!(restarted.settle(&two, None).await, Err(ASK));
    assert_eq!(sends(&chain, &two), 0);
    // The third is not paid: it signs, below the held account nonce.
    let third = stored_and_sent(&restarted, &three).await;
    assert_eq!(third.attempt.record[1..9], 1u64.to_be_bytes());
    assert!(succeeded(&chain, third.attempt.tx).await);
    assert!(paid(&chain, &three).await);
    // The held attempt was the first shop's only transaction, and it was reached in the end.
    assert!(succeeded(&chain, first.attempt.tx).await);
    assert!(paid(&chain, &one).await);
    assert_eq!(sends(&chain, &one), 2);
}

/// A node that answers a lower count than the chain has would hand out a used account nonce.
/// After one of our transactions has a receipt there, no count below it gets a signature.
#[tokio::test(start_paused = true)]
async fn a_used_account_nonce_is_never_signed_again() {
    let chain = chain();
    for nonce in 0..7 {
        let asked = payout(&chain, &nonce.to_string(), SHOP);
        let first = stored_and_sent(&chain, &asked).await;
        // The receipt is what the adapter learns the used account nonce from.
        let landed = chain.settle(&asked, None).await.unwrap_err();
        assert!(matches!(landed.earlier, Earlier::Landed(r) if r.tx == first.attempt.tx));
    }
    let next = payout(&chain, "next", OTHER_SHOP);
    // Each call reads the counts once and stops there. The same wrong answer twice would pass the
    // two readings around the trial call, so only the used account nonces stop it.
    for (latest, pending) in [(0, 0), (6, 6), (0, 6), (3, 5)] {
        chain.answer_counts(latest, pending, 2);
        for _ in 0..2 {
            let refused = chain.settle(&next, None).await;
            assert_eq!(refused, waits(SettleError::Counts), "{latest}/{pending}");
        }
    }
    assert_eq!(sends(&chain, &next), 0);
    let signed = stored_and_sent(&chain, &next).await;
    assert_eq!(signed.attempt.record[1..9], 7u64.to_be_bytes());
    assert!(paid(&chain, &next).await);
}

/// One wrong answer for the counts gets no signature: they are read twice around the trial call.
#[tokio::test(start_paused = true)]
async fn counts_that_are_wrong_once_do_not_get_a_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.hold();
    // A transaction of the key that this process did not make waits in the pool.
    chain.send_outside(&payout(&chain, "x", SHOP));
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::OtherSender)
    );
    // The node forgets it in one answer: the second read disagrees.
    chain.answer_counts(0, 0, 1);
    assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    // It answers a pending count below the one in blocks.
    chain.answer_counts(3, 1, 1);
    assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    assert_eq!(sends(&chain, &two), 0);
    chain.mine();

    // Our own waiting transaction, forgotten by the node: its account nonce is held.
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    chain.answer_counts(1, 1, 1);
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );
    assert_eq!(sends(&chain, &two), 0);
    chain.mine();
    assert!(succeeded(&chain, first.attempt.tx).await);
}

/// Both counts wrong in both reads, then honest, then a restart. The lie gets a signature on an
/// account nonce that another transaction takes; the shop is still paid once, by one transaction.
#[tokio::test(start_paused = true)]
async fn counts_that_are_wrong_twice_then_honest_then_a_restart_pay_once() {
    let chain = chain();
    let two = payout(&chain, "b", OTHER_SHOP);
    chain.hold();
    let outside = chain.send_outside(&payout(&chain, "x", SHOP));
    chain.answer_counts(0, 0, 2);
    // The node has another transaction on that account nonce and refuses ours.
    let first = stored_and_sent(&chain, &two).await;
    assert_eq!(first.attempt.record[1..9], 0u64.to_be_bytes());
    assert!(matches!(
        first.note,
        Some(SettleError::Rpc(RpcError::Node { .. }))
    ));

    // Honest again: the transaction is the payout's, and nothing new is signed while it may land.
    let again = sent(&chain, &two, None).await;
    assert_eq!(again.attempt, first.attempt);
    chain.mine();
    assert!(succeeded(&chain, outside).await);

    let restarted = chain.restarted();
    let lost = restarted
        .settle(&two, Some(&first.attempt))
        .await
        .unwrap_err();
    assert_eq!(lost.earlier, Earlier::CannotLand);
    assert!(!paid(&chain, &two).await);
    let second = stored_and_sent(&restarted, &two).await;
    assert_eq!(second.attempt.record[1..9], 1u64.to_be_bytes());
    assert!(succeeded(&chain, second.attempt.tx).await);
    assert_eq!(chain.receipt(first.attempt.tx).await, Ok(None));
    assert!(paid(&chain, &two).await);
    let landed = restarted.settle(&two, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
    assert_eq!(restarted.settle(&two, None).await, Err(ASK));
}

/// A block arrives between the two reads of the counts: the second read differs and nothing is
/// signed. The next call sees a chain at rest and pays.
#[tokio::test(start_paused = true)]
async fn a_block_between_the_two_reads_gives_no_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.hold();
    stored_and_sent(&chain, &one).await;
    chain.mine_after_next_count();
    assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    assert_eq!(sends(&chain, &two), 0);
    stored_and_sent(&chain, &two).await;
    chain.mine();
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
}

/// Ten rounds in which the node says the account nonce was used, falsely. The call that hears it
/// signs nothing, the honest chain then gives no signature either, and the caller's record brings
/// the same transaction back.
#[tokio::test(start_paused = true)]
async fn false_answers_that_the_account_nonce_was_used_never_pay_twice() {
    let chain = chain();
    let asked = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &asked).await;
    for _ in 0..10 {
        chain.answer_final_counts(1, 1);
        let lost = chain.settle(&asked, None).await.unwrap_err();
        assert_eq!(lost.earlier, Earlier::CannotLand);
        // The honest chain: the transaction still waits, and this process no longer knows it.
        let next = chain.settle(&asked, None).await;
        assert_eq!(next, waits(SettleError::OtherSender));
        let again = sent(&chain, &asked, Some(&first.attempt)).await;
        assert_eq!(again.attempt, first.attempt);
        tokio::time::advance(WAIT).await;
    }

    // A node that lies for as long as it takes does get a second signature. The first transaction was never withdrawn, both reach a block, and the contract pays
    // the invoice once. That last guard is not this crate's (`contracts/src/Settlement.sol`).
    chain.answer_final_counts(1, 1);
    chain.answer_counts(1, 1, 3);
    let lost = chain.settle(&asked, None).await.unwrap_err();
    assert_eq!(lost.earlier, Earlier::CannotLand);
    chain.answer_counts(1, 1, 1);
    let second = stored_and_sent(&chain, &asked).await;
    assert_ne!(second.attempt.tx, first.attempt.tx);
    chain.mine();
    assert!(succeeded(&chain, first.attempt.tx).await);
    assert!(!succeeded(&chain, second.attempt.tx).await);
    assert!(paid(&chain, &asked).await);
    assert_eq!(chain.waiting(), 0);
}

/// The price is the node's, raised to the floor; outside 0 < price <= cap nothing is signed.
#[tokio::test(start_paused = true)]
async fn a_price_below_the_floor_is_raised_and_one_above_the_cap_is_refused() {
    let chain = chain();
    chain.hold();
    let price = |record: &[u8]| u64::from_be_bytes(record[9..17].try_into().unwrap());
    let prices = [
        (1, 1_000_000_000),
        (999_999_999, 1_000_000_000),
        (5_000_000_000, 5_000_000_000),
        (20_000_000_000, 20_000_000_000),
    ];
    for (asked, signed) in prices {
        chain.set_gas_price(asked);
        let order = payout(&chain, &asked.to_string(), SHOP);
        let attempt = stored_and_sent(&chain, &order).await.attempt;
        assert_eq!(price(&attempt.record), signed);
    }
    for asked in [0, 20_000_000_001, u64::MAX] {
        chain.set_gas_price(asked);
        let refused = chain.settle(&payout(&chain, "dear", SHOP), None).await;
        let refused = refused.unwrap_err();
        assert_eq!(
            refused.reason,
            Reason::Refused(SettleError::GasPrice(asked))
        );
    }
    assert_eq!(chain.waiting(), 4);
}

/// The caller drops the call while the node holds the send. The transaction was recorded before
/// the send, and so was the moment: the next call answers with it and signs nothing, the bytes wait
/// their 30 s, and no other payout passes them.
#[tokio::test(start_paused = true)]
async fn a_dropped_call_keeps_its_transaction() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let kept = sent(&chain, &one, None).await;
    chain.fail_next_settle(Fault::Stalled);
    let dropped = chain.settle(&one, Some(&kept.attempt));
    let dropped = tokio::time::timeout(Duration::from_secs(1), dropped);
    assert!(dropped.await.is_err());
    assert_eq!((sends(&chain, &one), chain.waiting()), (0, 0));

    let again = sent(&chain, &one, None).await;
    assert_eq!((again.attempt, again.note), (kept.attempt.clone(), None));
    assert_eq!(sends(&chain, &one), 0);
    assert_eq!(
        chain.settle(&two, None).await,
        waits(SettleError::NumberHeld)
    );
    tokio::time::advance(WAIT).await;
    let again = sent(&chain, &one, None).await;
    assert_eq!(again.attempt, kept.attempt);
    assert!(succeeded(&chain, kept.attempt.tx).await);
    assert_eq!(sends(&chain, &one), 1);
}

/// The call that signs gives nothing to the node, and neither does any call after it, until the
/// caller hands the attempt in: a process that dies before it stored the attempt leaves no
/// transaction that nobody knows. Until then the account nonce is held.
#[tokio::test(start_paused = true)]
async fn nothing_reaches_the_node_before_the_caller_hands_the_attempt_in() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let signed = sent(&chain, &one, None).await;
    assert_eq!(signed.note, None);
    // A record that is not the one this process signed does not count as stored.
    let mut other = signed.attempt.clone();
    other.record.push(0);
    for earlier in [None, Some(&other), None] {
        tokio::time::advance(WAIT).await;
        let again = sent(&chain, &one, earlier).await;
        assert_eq!((again.attempt, again.note), (signed.attempt.clone(), None));
        assert_eq!(
            chain.settle(&two, None).await,
            waits(SettleError::NumberHeld)
        );
    }
    assert_eq!((sends(&chain, &one), chain.waiting()), (0, 0));
    // The process dies here: the chain has nothing of the payout.
    assert_eq!(
        chain.restarted().settle(&two, None).await.unwrap().note,
        None
    );
    assert!(!paid(&chain, &one).await);

    let sent = sent(&chain, &one, Some(&signed.attempt)).await;
    assert_eq!((sent.attempt, sent.note), (signed.attempt, None));
    assert_eq!(sends(&chain, &one), 1);
    assert!(paid(&chain, &one).await);
}

/// A node answers once that the waiting transaction has a receipt. The count in the final block does
/// not show it, so it is not believed: the transaction stays the payout's, nothing is signed, and the
/// payout is paid by it without a restart.
#[tokio::test(start_paused = true)]
async fn a_receipt_the_count_does_not_show_is_not_believed() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    chain.answer_a_false_receipt();
    let doubted = sent(&chain, &one, None).await;
    assert_eq!(doubted.attempt, first.attempt);
    assert_eq!(doubted.note, Some(SettleError::NotFinal));
    // The transaction is still known: no second signature, and the next shop signs above it.
    let again = sent(&chain, &one, None).await;
    assert_eq!((again.attempt, again.note), (first.attempt.clone(), None));
    let second = stored_and_sent(&chain, &two).await;
    assert_eq!(second.attempt.record[1..9], 1u64.to_be_bytes());
    chain.mine();
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(
        matches!(landed.earlier, Earlier::Landed(r) if r.tx == first.attempt.tx && r.succeeded)
    );
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 1));
}

/// The block of a transaction this process saw included is replaced, and the node does not put the
/// transaction back in its pool. Nothing is signed on its account nonce: whoever needs it sends
/// the same bytes again, and both shops are paid once.
#[tokio::test(start_paused = true)]
async fn a_replaced_block_gets_the_same_bytes_again_and_no_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let first = stored_and_sent(&chain, &one).await;
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
    chain.replace_block();
    assert!(!paid(&chain, &one).await);
    assert_eq!(chain.receipt(first.attempt.tx).await, Ok(None));

    // Inside the wait the bytes stay, and the account nonce gets no signature.
    assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 0));
    tokio::time::advance(WAIT).await;
    assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (2, 0));
    assert!(succeeded(&chain, first.attempt.tx).await);
    assert!(paid(&chain, &one).await);

    let second = stored_and_sent(&chain, &two).await;
    assert_eq!(second.attempt.record[1..9], 1u64.to_be_bytes());
    assert!(paid(&chain, &two).await);
}

/// The caller asks the contract before it asks for the payout again. A paid answer is enough for
/// the adapter to keep the transaction's account nonce, with no call of `settle` in between.
#[tokio::test(start_paused = true)]
async fn the_contracts_answer_alone_keeps_the_account_nonce_from_a_second_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    stored_and_sent(&chain, &one).await;
    assert!(paid(&chain, &one).await);
    // The same low count in both readings of a call: only the kept account nonce stops it.
    chain.answer_counts(0, 0, 2);
    for _ in 0..2 {
        assert_eq!(chain.settle(&two, None).await, waits(SettleError::Counts));
    }
    assert_eq!(chain.settle(&one, None).await, Err(ASK));
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 0));
}

/// The block of a transaction this process saw included is left by the chain, and the node has the
/// transaction in its pool again. The contract says the invoice is not paid. The payout still has
/// that transaction: it is answered with it and nothing is signed.
#[tokio::test(start_paused = true)]
async fn a_payout_whose_block_was_left_gets_its_transaction_back_and_no_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let first = stored_and_sent(&chain, &one).await;
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
    chain.reorg_block();
    assert!(!paid(&chain, &one).await);

    for _ in 0..3 {
        let again = sent(&chain, &one, None).await;
        assert_eq!((again.attempt, again.note), (first.attempt.clone(), None));
    }
    assert_eq!((chain.waiting(), sends(&chain, &one)), (1, 1));
    // The next shop signs above it, as above any waiting transaction of this process.
    let second = stored_and_sent(&chain, &two).await;
    assert_eq!(second.attempt.record[1..9], 1u64.to_be_bytes());
    chain.mine();
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.tx == first.attempt.tx));
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (1, 1));
}

/// A block is replaced and the node lost its transactions. A payout that waits above the hole
/// sends the lost bytes again itself: no new invoice is needed for both shops to be paid.
#[tokio::test(start_paused = true)]
async fn a_waiting_payout_above_a_replaced_block_sends_the_lost_bytes_again() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    stored_and_sent(&chain, &one).await;
    assert!(paid(&chain, &one).await);
    chain.hold();
    let second = stored_and_sent(&chain, &two).await;
    chain.replace_block();
    assert!(!paid(&chain, &one).await);

    let waits_above = sent(&chain, &two, None).await;
    assert_eq!(waits_above.note, Some(SettleError::AbovePending));
    assert_eq!(sends(&chain, &one), 1);
    tokio::time::advance(WAIT).await;
    let again = sent(&chain, &two, None).await;
    assert_eq!(again.attempt, second.attempt);
    assert_eq!((sends(&chain, &one), chain.waiting()), (2, 2));
    chain.mine();
    assert!(paid(&chain, &one).await && paid(&chain, &two).await);
}

/// A block arrives after the final block of a call was named. The receipt is above that block, so it is
/// believed in the next call and not in this one, and the bytes do not go out again.
#[tokio::test(start_paused = true)]
async fn a_block_that_arrives_in_a_call_ends_nothing_before_the_next_one() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    chain.mine_after_next_count();
    tokio::time::advance(WAIT).await;
    let not_yet = sent(&chain, &one, None).await;
    assert_eq!(not_yet.note, Some(SettleError::NotFinal));
    assert_eq!(sends(&chain, &one), 1);
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.tx == first.attempt.tx));
    assert_eq!(landed.reason, Reason::AskContract);
}

/// The contract says the invoice is paid, and the node's count is late in that moment. The
/// transaction is not forgotten: its account nonce gets no second signature from a count that is
/// low in both readings.
#[tokio::test(start_paused = true)]
async fn a_late_count_beside_the_contracts_answer_keeps_the_account_nonce() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    stored_and_sent(&chain, &one).await;
    chain.answer_final_counts(0, 1);
    assert!(paid(&chain, &one).await);
    chain.answer_counts(0, 0, 2);
    let held = chain.settle(&two, None).await;
    assert_eq!(held, waits(SettleError::NumberHeld));
    assert_eq!(sends(&chain, &two), 0);
}

/// The invoice was paid by another transaction while ours waits, and the node answers once that
/// ours has a receipt. The count does not show it, so it is not believed: the transaction stays a
/// waiting one, and is sent again when the node loses it.
#[tokio::test(start_paused = true)]
async fn a_false_receipt_beside_the_contracts_answer_is_not_believed() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.hold();
    stored_and_sent(&chain, &one).await;
    let other = OTHER_SHOP.parse().unwrap();
    assert_eq!(
        chain.pay_directly(one.nonce_hash, other, one.amount),
        Ok(())
    );
    chain.answer_a_false_receipt();
    assert_eq!(chain.is_settled(&one).await, Ok(PayoutState::PaidOtherwise));
    chain.drop_pool();
    tokio::time::advance(WAIT).await;
    let held = chain.settle(&two, None).await;
    assert_eq!(held, waits(SettleError::NumberHeld));
    assert_eq!((sends(&chain, &one), sends(&chain, &two)), (2, 0));
}

/// Bytes the caller never handed in do not reach the node by another way: a node that answers
/// falsely that they are in a block does not get them sent when its count comes back.
#[tokio::test(start_paused = true)]
async fn bytes_that_were_not_handed_in_are_not_sent_after_a_false_receipt() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    let signed = sent(&chain, &one, None).await;
    chain.answer_a_false_receipt();
    chain.answer_final_counts(1, 1);
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.tx == signed.attempt.tx));
    for _ in 0..2 {
        tokio::time::advance(WAIT).await;
        assert!(chain.settle(&two, None).await.is_err());
    }
    assert_eq!((sends(&chain, &one), chain.waiting()), (0, 0));
}

/// A transaction that was only signed is not one this process sent. When the node shows a
/// transaction on its account nonce, that one is somebody else's, and nothing is signed above it.
#[tokio::test(start_paused = true)]
async fn a_signed_and_unsent_transaction_does_not_make_a_strangers_one_ours() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.hold();
    sent(&chain, &one, None).await;
    chain.send_outside(&payout(&chain, "outside", SHOP));
    let refused = chain.settle(&two, None).await;
    assert_eq!(refused, waits(SettleError::OtherSender));
    assert_eq!(sends(&chain, &two), 0);
}

/// Every transaction that waits has to be one of ours, not only some of them. The adapter knows as
/// many transactions here as wait, so counting them is not enough to see the stranger's.
#[tokio::test(start_paused = true)]
async fn a_strangers_transaction_behind_one_of_ours_stops_new_signatures() {
    let chain = chain();
    let [one, two, three] = ["a", "b", "c"].map(|nonce| payout(&chain, nonce, SHOP));
    stored_and_sent(&chain, &one).await;
    assert!(paid(&chain, &one).await);
    chain.hold();
    stored_and_sent(&chain, &two).await;
    chain.send_outside(&payout(&chain, "outside", SHOP));
    assert_eq!(chain.waiting(), 2);
    let refused = chain.settle(&three, None).await;
    assert_eq!(refused, waits(SettleError::OtherSender));

    // In a block, the stranger's transaction no longer matters.
    chain.mine();
    assert!(paid(&chain, &two).await);
    stored_and_sent(&chain, &three).await;
    assert!(paid(&chain, &three).await);
}

/// The same for each place among those that wait: a new process was handed the attempts of the
/// others and not that one, so it cannot tell whose it is.
#[tokio::test(start_paused = true)]
async fn an_unknown_transaction_at_any_place_among_ours_stops_new_signatures() {
    for missing in 0..3 {
        let chain = chain();
        let [one, new] = ["one", "new"].map(|nonce| payout(&chain, nonce, SHOP));
        let waiting = ["a", "b", "c"].map(|nonce| payout(&chain, nonce, SHOP));
        let landed = stored_and_sent(&chain, &one).await.attempt;
        chain.hold();
        let mut attempts = Vec::new();
        for payout in &waiting {
            attempts.push(stored_and_sent(&chain, payout).await.attempt);
        }

        // With the one in a block, the new process knows as many as wait.
        let restarted = chain.restarted();
        let known = restarted.settle(&one, Some(&landed)).await.unwrap_err();
        assert!(matches!(known.earlier, Earlier::Landed(_)));
        for at in (0..3).filter(|at| *at != missing) {
            sent(&restarted, &waiting[at], Some(&attempts[at])).await;
        }
        let refused = restarted.settle(&new, None).await;
        assert_eq!(refused, waits(SettleError::OtherSender), "{missing}");

        // Its attempt handed in, it is one of ours.
        sent(&restarted, &waiting[missing], Some(&attempts[missing])).await;
        stored_and_sent(&restarted, &new).await;
        assert_eq!(chain.waiting(), 4);
    }
}

/// The contract answers that the invoice was paid to someone else while our transaction waits.
/// The transaction goes on holding its account nonce until its end is final, and nothing is signed.
#[tokio::test(start_paused = true)]
async fn an_invoice_paid_otherwise_keeps_the_waiting_transaction_and_signs_nothing() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    let other = OTHER_SHOP.parse().unwrap();
    assert_eq!(
        chain.pay_directly(one.nonce_hash, other, one.amount),
        Ok(())
    );
    assert_eq!(chain.is_settled(&one).await, Ok(PayoutState::PaidOtherwise));
    let waiting = sent(&chain, &one, Some(&first.attempt)).await;
    assert_eq!(
        (waiting.attempt, waiting.note),
        (first.attempt.clone(), None)
    );
    chain.mine();
    let landed = chain.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if !r.succeeded));
    assert_eq!(chain.settle(&one, None).await, Err(ASK));
    assert_eq!(sends(&chain, &one), 1);
}

/// The invoice key covers the nonce hash and the chain. A call for the same invoice with another
/// payee or amount gets no transaction: not the waiting one, and not a new one.
#[tokio::test(start_paused = true)]
async fn the_same_invoice_with_another_payee_or_amount_is_refused() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    let other_payee = payout(&chain, "a", OTHER_SHOP);
    let mut other_amount = one.clone();
    other_amount.amount = "6".parse().unwrap();
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    for changed in [&other_payee, &other_amount] {
        for earlier in [None, Some(&first.attempt)] {
            assert_eq!(chain.settle(changed, earlier).await, Err(UNKNOWN));
        }
        assert_eq!(sends(&chain, changed), 0);
    }

    // A new process is given the record with the changed payout. It refuses it, and from then on
    // signs nothing for the invoice until it is handed a record it can prove.
    let restarted = chain.restarted();
    let refused = restarted.settle(&other_payee, Some(&first.attempt)).await;
    assert_eq!(refused, Err(UNKNOWN));
    for asked in [&other_payee, &one] {
        assert_eq!(restarted.settle(asked, None).await, Err(UNKNOWN));
    }
    let again = sent(&restarted, &one, Some(&first.attempt)).await;
    assert_eq!(again.attempt, first.attempt);
    chain.mine();
    // The proven record lifted the refusal for good: with the transaction in a block and out of
    // the memory, the answer is the contract's and not the refusal.
    let landed = restarted.settle(&one, None).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
    assert_eq!(restarted.settle(&one, None).await, Err(ASK));
    assert!(paid(&chain, &one).await);
    assert_eq!((chain.waiting(), sends(&chain, &one)), (0, 2));
}

/// The node does not answer for the counts or for the receipt of a waiting transaction. The answer
/// is still that transaction, with what went wrong, and nothing goes out in that call.
#[tokio::test(start_paused = true)]
async fn a_read_that_fails_for_a_waiting_payout_answers_its_transaction_and_sends_nothing() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    tokio::time::advance(WAIT).await;

    chain.fail_next_settle(Fault::BeforeSending);
    let no_counts = sent(&chain, &one, None).await;
    assert_eq!(no_counts.attempt, first.attempt);
    assert_eq!(no_counts.note, Some(SettleError::Rpc(RpcError::Connect)));
    chain.fail_next_read();
    let no_receipt = sent(&chain, &one, Some(&first.attempt)).await;
    assert_eq!(no_receipt.attempt, first.attempt);
    assert_eq!(no_receipt.note, Some(SettleError::Rpc(RpcError::Timeout)));
    // Counts that do not fit each other are no counts.
    chain.answer_counts(2, 1, 1);
    let misfit = sent(&chain, &one, None).await;
    assert_eq!(misfit.note, Some(SettleError::Counts));
    assert_eq!((sends(&chain, &one), chain.waiting()), (1, 1));

    // The wait was over all the time: the next call with answers sends.
    let again = sent(&chain, &one, None).await;
    assert_eq!((again.note, sends(&chain, &one)), (None, 2));
}

/// Between the two counts every account nonce must be one this process recorded. It is checked
/// by the number of transactions and then nonce by nonce.
#[tokio::test(start_paused = true)]
async fn a_pending_transaction_this_process_did_not_record_stops_new_signatures() {
    let chain = chain();
    let shops = ["a", "b", "c", "d"].map(|nonce| payout(&chain, nonce, SHOP));
    chain.hold();
    let mut attempts = Vec::new();
    for shop in &shops {
        attempts.push(stored_and_sent(&chain, shop).await.attempt);
    }
    let next = payout(&chain, "next", OTHER_SHOP);
    // A new process that was handed two of the four: fewer than the node has waiting.
    let restarted = chain.restarted();
    for at in [0, 1] {
        sent(&restarted, &shops[at], Some(&attempts[at])).await;
    }
    assert_eq!(
        restarted.settle(&next, None).await,
        waits(SettleError::OtherSender)
    );

    // The node loses all four, and one transaction from outside waits on account nonce 0. A new
    // process knows the two highest, which the node refuses: as many as wait, and not the one.
    chain.drop_pool();
    chain.send_outside(&payout(&chain, "x", SHOP));
    let restarted = chain.restarted();
    chain.refuse_sends(true);
    for at in [2, 3] {
        let held = sent(&restarted, &shops[at], Some(&attempts[at])).await;
        assert!(held.note.is_some());
    }
    chain.refuse_sends(false);
    assert_eq!(
        restarted.settle(&next, None).await,
        waits(SettleError::OtherSender)
    );
    assert_eq!(sends(&chain, &next), 0);
}

/// Rule F8: the answer that tells of a receipt prints no transaction id.
#[tokio::test(start_paused = true)]
async fn the_answer_with_a_receipt_prints_no_transaction_id() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    let first = stored_and_sent(&chain, &one).await;
    let landed = chain.settle(&one, None).await.unwrap_err();
    let Earlier::Landed(receipt) = landed.earlier else {
        panic!("{landed:?}");
    };
    assert_eq!(receipt.tx, first.attempt.tx);
    let printed = format!("{landed:?} {receipt:?}");
    let listed = format!("{:?}", &receipt.tx[..8]);
    assert!(
        !printed.contains(listed.trim_matches(['[', ']'])),
        "{printed}"
    );
    assert!(
        !printed.contains(&hex::encode(receipt.tx)[..16]),
        "{printed}"
    );
    assert!(printed.contains("succeeded: true"), "{printed}");
}

/// The node's count falls to an account nonce that was used from outside, below a payout this
/// process saw in a block. Nobody here has bytes for that nonce, so nothing is signed on it.
#[tokio::test(start_paused = true)]
async fn a_count_at_a_used_account_nonce_without_bytes_gets_no_signature() {
    let chain = chain();
    let (one, two) = (payout(&chain, "a", SHOP), payout(&chain, "b", OTHER_SHOP));
    chain.use_number();
    stored_and_sent(&chain, &one).await;
    assert!(chain.settle(&one, None).await.is_err());
    chain.answer_counts(0, 0, 4);
    for _ in 0..2 {
        let lost = chain.settle(&two, None).await;
        assert_eq!(lost, waits(SettleError::NumberLost));
    }
    assert_eq!(sends(&chain, &two), 0);
}

/// Our transaction is in the newest block, which is not final. That ends nothing: when the block is
/// replaced the same bytes go out again, and nothing else was signed.
#[tokio::test(start_paused = true)]
async fn a_payout_ends_only_in_a_final_block() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold_finality();
    let first = stored_and_sent(&chain, &one).await;
    assert!(succeeded(&chain, first.attempt.tx).await);
    assert!(!paid(&chain, &one).await);
    for earlier in [None, Some(&first.attempt)] {
        let waiting = sent(&chain, &one, earlier).await;
        assert_eq!(waiting.attempt, first.attempt);
        assert_eq!(waiting.note, Some(SettleError::NotFinal));
    }

    chain.replace_block();
    tokio::time::advance(WAIT).await;
    let again = sent(&chain, &one, None).await;
    assert_eq!(again.attempt, first.attempt);
    assert_eq!(sends(&chain, &one), 2);
    assert!(!paid(&chain, &one).await);
    chain.finalize();
    assert!(paid(&chain, &one).await);
    let landed = chain.settle(&one, Some(&first.attempt)).await.unwrap_err();
    assert!(matches!(landed.earlier, Earlier::Landed(r) if r.succeeded));
}

/// A revert and a lost account nonce are ends too: before a final block shows them nothing is signed,
/// and the same bytes are the payout's once the block is replaced.
#[tokio::test(start_paused = true)]
async fn a_transaction_that_reverted_or_lost_its_place_is_open_until_that_is_final() {
    for reverted in [true, false] {
        let chain = chain();
        let one = payout(&chain, "a", SHOP);
        chain.hold();
        let first = stored_and_sent(&chain, &one).await;
        chain.hold_finality();
        if reverted {
            chain.pause();
            chain.mine();
            assert!(!succeeded(&chain, first.attempt.tx).await);
            chain.unpause();
        } else {
            chain.use_number();
        }
        for _ in 0..3 {
            tokio::time::advance(WAIT).await;
            let waiting = sent(&chain, &one, Some(&first.attempt)).await;
            assert_eq!(waiting.attempt, first.attempt, "{reverted}");
            assert_eq!(waiting.note, Some(SettleError::NotFinal), "{reverted}");
        }
        assert_eq!(sends(&chain, &one), 1, "{reverted}");

        chain.finalize();
        let ended = chain.settle(&one, Some(&first.attempt)).await.unwrap_err();
        match ended.earlier {
            Earlier::Landed(receipt) => assert!(reverted && !receipt.succeeded),
            earlier => assert_eq!((earlier, reverted), (Earlier::CannotLand, false)),
        }
        let second = stored_and_sent(&chain, &one).await;
        assert_ne!(second.attempt.tx, first.attempt.tx, "{reverted}");
    }
}

/// The node is late with the receipt of a payout that is in the final block. The contract is paid in
/// that same block, so the transaction is not called displaced, also when the contract is paused.
#[tokio::test(start_paused = true)]
async fn a_hidden_receipt_of_a_paid_invoice_does_not_make_its_transaction_displaced() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    let first = stored_and_sent(&chain, &one).await;
    chain.pause();
    for adapter in [&chain, &chain.restarted()] {
        chain.hide_receipts(1);
        let answer = adapter.settle(&one, Some(&first.attempt)).await;
        assert_eq!(answer, Err(PAID));
    }
    assert!(paid(&chain, &one).await);
    assert_eq!(sends(&chain, &one), 1);
}

/// A receipt above the final block is not one of it, whatever the count there says.
#[tokio::test(start_paused = true)]
async fn a_receipt_above_the_final_block_ends_nothing() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold_finality();
    let first = stored_and_sent(&chain, &one).await;
    chain.answer_final_counts(1, 1);
    let waiting = sent(&chain, &one, None).await;
    assert_eq!(waiting.attempt, first.attempt);
    assert_eq!(waiting.note, Some(SettleError::NotFinal));
}

/// A node that names no final block ends nothing and gets no signature and no bytes.
#[tokio::test(start_paused = true)]
async fn without_a_final_block_nothing_ends_and_nothing_goes_out() {
    let chain = chain();
    let one = payout(&chain, "a", SHOP);
    chain.hold();
    let first = stored_and_sent(&chain, &one).await;
    chain.drop_pool();
    chain.name_no_final_block(true);
    tokio::time::advance(WAIT).await;
    assert!(chain.is_settled(&one).await.is_err());
    let waiting = sent(&chain, &one, Some(&first.attempt)).await;
    assert_eq!(waiting.attempt, first.attempt);
    assert!(matches!(waiting.note, Some(SettleError::Rpc(_))));
    assert_eq!(sends(&chain, &one), 1);
    chain.name_no_final_block(false);
    sent(&chain, &one, Some(&first.attempt)).await;
    assert_eq!(sends(&chain, &one), 2);
}
