//! The facilitator's view of a payout chain: the trait and its fake, with no chain crate. The payout
//! worker is tested against the same fake.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use pay_core::settlement::fake::{Call, FakeError, FakeSettlement, Fault};
use pay_core::settlement::{Payout, PayoutOf, PayoutState, Settlement};

/// Builds a payout as a stored invoice gives it: from text, for any adapter.
fn payout<S: Settlement>(chain: &S, nonce: &str, payee: &str, amount: &str) -> PayoutOf<S> {
    Payout {
        deployment: chain.deployment().to_owned(),
        nonce_hash: chain.nonce_hash(nonce),
        payee: payee.parse().unwrap(),
        amount: amount.parse().unwrap(),
    }
}

#[tokio::test]
async fn an_invoice_is_paid_once_and_says_who_was_paid() {
    let chain = FakeSettlement::new("fake:1");
    let asked = payout(&chain, "nonce", "merchant", "5");
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    let tx = chain.settle(&asked).await.unwrap();
    assert!(chain.receipt(tx).await.unwrap().unwrap().succeeded);
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
    assert_eq!(chain.settle(&asked).await, Err(FakeError::AlreadySettled));

    for (payee, amount) in [("merchant", "6"), ("other", "5")] {
        let changed = payout(&chain, "nonce", payee, amount);
        let state = chain.is_settled(&changed).await;
        assert_eq!(state, Ok(PayoutState::PaidOtherwise));
    }
    let other = payout(&chain, "nonce 2", "merchant", "5");
    assert_eq!(chain.is_settled(&other).await, Ok(PayoutState::NotPaid));
    chain.pay_directly(other.nonce_hash, "thief", 5);
    assert_eq!(
        chain.is_settled(&other).await,
        Ok(PayoutState::PaidOtherwise)
    );
}

#[tokio::test]
async fn an_error_of_settle_does_not_tell_whether_it_was_sent() {
    for (fault, state) in [
        (Fault::BeforeSending, PayoutState::NotPaid),
        (Fault::AfterSending, PayoutState::PaidAsAsked),
    ] {
        let chain = FakeSettlement::new("fake:1");
        let asked = payout(&chain, "nonce", "merchant", "5");
        chain.fail_next_settle(fault);
        assert_eq!(chain.settle(&asked).await, Err(FakeError::Connection));
        assert_eq!(chain.is_settled(&asked).await, Ok(state));
    }
}

#[tokio::test]
async fn of_two_payouts_sent_before_a_block_one_pays_and_one_reverts() {
    let chain = FakeSettlement::new("fake:1");
    chain.hold();
    let asked = payout(&chain, "nonce", "merchant", "5");
    let first = chain.settle(&asked).await.unwrap();
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    let second = chain.settle(&asked).await.unwrap();
    assert_eq!(chain.receipt(second).await, Ok(None));
    chain.mine();
    assert!(chain.receipt(first).await.unwrap().unwrap().succeeded);
    assert!(!chain.receipt(second).await.unwrap().unwrap().succeeded);
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
}

#[tokio::test]
async fn the_fake_refuses_another_deployment_before_any_call() {
    let chain = FakeSettlement::new("fake:1");
    let old = payout(&FakeSettlement::new("fake:0"), "nonce", "merchant", "5");
    assert_eq!(chain.settle(&old).await, Err(FakeError::OtherDeployment));
    assert_eq!(
        chain.is_settled(&old).await,
        Err(FakeError::OtherDeployment)
    );
    assert_eq!(chain.calls(), []);
    let own = payout(&chain, "nonce", "merchant", "5");
    chain.settle(&own).await.unwrap();
    assert_eq!(chain.calls(), [Call::Settle(own)]);
}
