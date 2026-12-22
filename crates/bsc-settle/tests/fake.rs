//! The fake against the steps that `tests/anvil.rs` runs on the real contract.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod scenario;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::{Address, ChainId};
use pay_core::params::LOCAL_CHAIN_ID;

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
}

#[tokio::test]
async fn the_fake_refuses_what_the_contract_refuses() {
    let chain = ChainId::new(LOCAL_CHAIN_ID).unwrap();
    let contract = CONTRACT.parse().unwrap();
    scenario::run(&FakeSettlement::new(chain, contract, scenario::DAILY_CAP)).await;
}
