//! What the caller of a settlement may expect, for any adapter: the payout worker is tested against the
//! same fake. What the contract refuses is tested beside the adapter (`crates/bsc-settle/tests/scenario`).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use bsc_settle::fake::{Call, FakeSettlement, Fault};
use bsc_settle::{ChainId, RpcError, SettleError};
use pay_core::params::TESTNET;
use pay_core::settlement::{
    Earlier, NotSent, Payout, PayoutOf, PayoutState, Reason, Sent, Settlement,
};

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";
const OTHER: &str = "0x0000000000000000000000000000000000000B0b";

/// A contract that can pay both accounts.
fn chain(contract: &str) -> FakeSettlement {
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    let chain = FakeSettlement::new(id, contract.parse().unwrap(), 100);
    chain.add_float(100);
    for merchant in [MERCHANT, OTHER] {
        chain.register(merchant.parse().unwrap());
    }
    chain
}

/// Builds a payout as a stored invoice gives it: from text, for any adapter.
fn payout<S: Settlement>(chain: &S, nonce: &str, payee: &str, amount: &str) -> PayoutOf<S> {
    Payout {
        deployment: chain.deployment().to_owned(),
        nonce_hash: chain.nonce_hash(nonce),
        payee: payee.parse().unwrap(),
        amount: amount.parse().unwrap(),
    }
}

/// What the caller does for a payout without a transaction: the first call signs and sends
/// nothing, the caller stores the attempt, and the call that hands it in sends.
async fn pay(chain: &FakeSettlement, payout: &PayoutOf<FakeSettlement>) -> Sent<SettleError> {
    let signed = chain.settle(payout, None).await.unwrap();
    assert_eq!(signed.note, None);
    let sent = chain.settle(payout, Some(&signed.attempt)).await.unwrap();
    assert_eq!(sent.attempt, signed.attempt);
    sent
}

#[tokio::test]
async fn an_invoice_is_paid_once_and_says_who_was_paid() {
    let chain = chain(CONTRACT);
    let asked = payout(&chain, "nonce", MERCHANT, "5");
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    // The transaction exists after the first call and is with the chain only after the second.
    let signed = chain.settle(&asked, None).await.unwrap();
    assert_eq!(chain.receipt(signed.attempt.tx).await, Ok(None));
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    let tx = pay(&chain, &asked).await.attempt.tx;
    assert_eq!(tx, signed.attempt.tx);
    assert!(chain.receipt(tx).await.unwrap().unwrap().succeeded);
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
    // Nothing is signed for an invoice the contract knows: its record is the answer.
    let again = chain.settle(&asked, None).await;
    let ask = NotSent {
        earlier: Earlier::None,
        reason: Reason::AskContract,
    };
    assert_eq!(again, Err(ask));

    for (payee, amount) in [(MERCHANT, "6"), (OTHER, "5")] {
        let changed = payout(&chain, "nonce", payee, amount);
        let state = chain.is_settled(&changed).await;
        assert_eq!(state, Ok(PayoutState::PaidOtherwise));
    }
    let next = payout(&chain, "nonce 2", MERCHANT, "5");
    assert_eq!(chain.is_settled(&next).await, Ok(PayoutState::NotPaid));
    let thief = payout(&chain, "nonce 2", OTHER, "5");
    let stolen = chain.pay_directly(thief.nonce_hash, thief.payee, thief.amount);
    assert_eq!(stolen, Ok(()));
    let state = chain.is_settled(&next).await;
    assert_eq!(state, Ok(PayoutState::PaidOtherwise));
}

/// Once a transaction is signed the answer is that transaction, whatever the node said about the
/// send: the caller stores it, and only the call that hands it back in sends it.
#[tokio::test]
async fn settle_tells_whether_a_transaction_exists_and_not_whether_it_arrived() {
    let down = chain(CONTRACT);
    let asked = payout(&down, "nonce", MERCHANT, "5");
    down.fail_next_settle(Fault::BeforeSending);
    let unreached = NotSent {
        earlier: Earlier::None,
        reason: Reason::NoAnswer(SettleError::Rpc(RpcError::Connect)),
    };
    assert_eq!(down.settle(&asked, None).await, Err(unreached));
    assert_eq!(down.is_settled(&asked).await, Ok(PayoutState::NotPaid));

    for (fault, state) in [
        (Fault::AfterSending, PayoutState::PaidAsAsked),
        (Fault::Refused, PayoutState::NotPaid),
        (Fault::Dropped, PayoutState::NotPaid),
    ] {
        let chain = chain(CONTRACT);
        chain.fail_next_settle(fault);
        let sent = pay(&chain, &asked).await;
        let lost = SettleError::Rpc(RpcError::Timeout);
        assert_eq!(sent.note == Some(lost), fault == Fault::AfterSending);
        assert_eq!(sent.note.is_none(), fault == Fault::Dropped);
        assert_eq!(chain.is_settled(&asked).await, Ok(state));
    }
}

/// "No answer" is not "not paid", and not "paid" either.
#[tokio::test]
async fn a_read_without_an_answer_is_an_error_and_the_next_one_answers() {
    let chain = chain(CONTRACT);
    let asked = payout(&chain, "nonce", MERCHANT, "5");
    let lost = SettleError::Rpc(RpcError::Timeout);
    let tx = pay(&chain, &asked).await.attempt.tx;
    chain.fail_next_read();
    assert_eq!(chain.is_settled(&asked).await, Err(lost.clone()));
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
    chain.fail_next_read();
    assert_eq!(chain.receipt(tx).await, Err(lost));
    assert!(chain.receipt(tx).await.unwrap().is_some());
}

#[tokio::test]
async fn the_fake_refuses_another_deployment_before_any_call() {
    let chain = chain(CONTRACT);
    let old = FakeSettlement::new(
        ChainId::new(TESTNET.settlement.chain_id).unwrap(),
        OTHER.parse().unwrap(),
        100,
    );
    let old = payout(&old, "nonce", MERCHANT, "5");
    let refused = SettleError::OtherDeployment {
        payout: old.deployment.clone(),
        adapter: chain.deployment().to_owned(),
    };
    let not_sent = NotSent {
        earlier: Earlier::None,
        reason: Reason::Refused(refused.clone()),
    };
    assert_eq!(chain.settle(&old, None).await, Err(not_sent));
    assert_eq!(chain.is_settled(&old).await, Err(refused));
    assert_eq!(chain.calls(), []);

    let own = payout(&chain, "nonce", MERCHANT, "5");
    let signed = chain.settle(&own, None).await.unwrap();
    assert_eq!(chain.calls(), []);
    // With an attempt handed in, a transaction may exist: the refusal does not say there is none.
    let unknown = chain.settle(&old, Some(&signed.attempt)).await;
    assert_eq!(unknown.unwrap_err().earlier, Earlier::Unknown);
    assert_eq!(chain.calls(), []);

    let tx = pay(&chain, &own).await.attempt.tx;
    let key = chain.invoice_key(&own.nonce_hash);
    chain.is_settled(&own).await.unwrap();
    // The adapter asks for the receipt before it sends, and again when the contract says paid.
    let calls = [
        Call::Receipt(tx),
        Call::Receipt(tx),
        Call::Settle(own),
        Call::IsSettled(key),
        Call::Receipt(tx),
    ];
    assert_eq!(chain.calls(), calls);
}
