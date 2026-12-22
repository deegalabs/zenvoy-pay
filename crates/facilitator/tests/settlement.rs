//! What the caller of a settlement may expect, for any adapter: the payout worker is tested against the
//! same fake. What the contract refuses is tested beside the adapter (`crates/bsc-settle/tests/scenario`).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use bsc_settle::fake::{Call, FakeSettlement, Fault};
use bsc_settle::{ChainId, RpcError, SettleError};
use pay_core::params::TESTNET;
use pay_core::settlement::{Payout, PayoutOf, PayoutState, Settlement};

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

#[tokio::test]
async fn an_invoice_is_paid_once_and_says_who_was_paid() {
    let chain = chain(CONTRACT);
    let asked = payout(&chain, "nonce", MERCHANT, "5");
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    let tx = chain.settle(&asked).await.unwrap();
    assert!(chain.receipt(tx).await.unwrap().unwrap().succeeded);
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
    let again = chain.settle(&asked).await;
    assert_eq!(again, Err(SettleError::Refused("AlreadySettled")));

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

#[tokio::test]
async fn an_error_of_settle_does_not_tell_whether_it_was_sent() {
    for (fault, error, state) in [
        (
            Fault::BeforeSending,
            RpcError::Connect,
            PayoutState::NotPaid,
        ),
        (
            Fault::AfterSending,
            RpcError::Timeout,
            PayoutState::PaidAsAsked,
        ),
    ] {
        let chain = chain(CONTRACT);
        let asked = payout(&chain, "nonce", MERCHANT, "5");
        chain.fail_next_settle(fault);
        assert_eq!(chain.settle(&asked).await, Err(SettleError::Rpc(error)));
        assert_eq!(chain.is_settled(&asked).await, Ok(state));
    }
}

/// "No answer" is not "not paid", and not "paid" either.
#[tokio::test]
async fn a_read_without_an_answer_is_an_error_and_the_next_one_answers() {
    let chain = chain(CONTRACT);
    let asked = payout(&chain, "nonce", MERCHANT, "5");
    let lost = SettleError::Rpc(RpcError::Timeout);
    chain.fail_next_read();
    let tx = chain.settle(&asked).await.unwrap();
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
    assert_eq!(chain.settle(&old).await, Err(refused.clone()));
    assert_eq!(chain.is_settled(&old).await, Err(refused));
    assert_eq!(chain.calls(), []);

    let own = payout(&chain, "nonce", MERCHANT, "5");
    chain.settle(&own).await.unwrap();
    let key = chain.invoice_key(&own.nonce_hash);
    chain.is_settled(&own).await.unwrap();
    assert_eq!(chain.calls(), [Call::Settle(own), Call::IsSettled(key)]);
}
