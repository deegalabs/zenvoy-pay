//! The fake against the steps that `tests/anvil.rs` runs on the real contract.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod scenario;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::{Address, ChainId, SettleError, TokenAmount};
use pay_core::params::LOCAL_CHAIN_ID;
use pay_core::settlement::{Payout, PayoutOf, PayoutState, PayoutTxId, Settlement};

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

impl scenario::Contract for FakeSettlement {
    type Adapter = Self;

    fn adapter(&self) -> &Self {
        self
    }

    fn address(&self) -> Address {
        CONTRACT.parse().unwrap()
    }

    fn register(&self, merchant: Address) {
        self.register(merchant);
    }

    fn remove(&self, merchant: Address) {
        self.remove(merchant);
    }

    fn set_daily_cap(&self, cap: u128) {
        self.set_daily_cap(cap);
    }

    fn pause(&self) {
        self.pause();
    }

    fn unpause(&self) {
        self.unpause();
    }

    fn add_float(&self, units: u128) {
        self.add_float(units);
    }

    fn next_day(&self) {
        self.next_day();
    }

    fn hold(&self) {
        self.hold();
    }

    fn mine(&self) {
        self.mine();
    }

    fn finalize(&self) {
        self.finalize();
    }

    fn send_outside(&self, payout: &PayoutOf<Self>) -> PayoutTxId {
        self.send_outside(payout)
    }
}

fn fake() -> FakeSettlement {
    let chain = ChainId::new(LOCAL_CHAIN_ID).unwrap();
    FakeSettlement::new(chain, CONTRACT.parse().unwrap(), scenario::DAILY_CAP)
}

/// The fake ready to pay `scenario::MERCHANT`, and a payout of 5 it has not made.
fn ready() -> (FakeSettlement, PayoutOf<FakeSettlement>) {
    let fake = fake();
    let payee = scenario::MERCHANT.parse().unwrap();
    fake.register(payee);
    fake.add_float(50);
    let payout = Payout {
        deployment: fake.deployment().to_owned(),
        nonce_hash: fake.nonce_hash("nonce"),
        payee,
        amount: TokenAmount::new(5).unwrap(),
    };
    (fake, payout)
}

#[tokio::test]
async fn the_fake_refuses_what_the_contract_refuses() {
    scenario::run(&fake()).await;
}

/// Not in the shared steps: there the owner's own transaction would wait for the same block.
#[tokio::test]
async fn a_pause_or_a_removal_stops_a_payout_that_waits() {
    let stops: [fn(&FakeSettlement, Address); 2] = [|fake, _| fake.pause(), FakeSettlement::remove];
    for stop in stops {
        let (fake, payout) = ready();
        fake.hold();
        let tx = scenario::pay(&fake, &payout).await.attempt.tx;
        stop(&fake, payout.payee);
        fake.mine();
        assert!(!fake.receipt(tx).await.unwrap().unwrap().succeeded);
        assert_eq!(fake.is_settled(&payout).await, Ok(PayoutState::NotPaid));
    }
}

#[tokio::test]
async fn a_direct_payout_is_refused_like_any_other() {
    let (fake, payout) = ready();
    let pay = || fake.pay_directly(payout.nonce_hash, payout.payee, payout.amount);
    fake.pause();
    assert_eq!(pay(), Err(SettleError::Refused("EnforcedPause")));
    fake.unpause();
    assert_eq!(pay(), Ok(()));
    assert_eq!(pay(), Err(SettleError::Refused("AlreadySettled")));
    assert_eq!(fake.is_settled(&payout).await, Ok(PayoutState::PaidAsAsked));
}
