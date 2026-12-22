//! What the contract refuses, in which order, and what it records. The same steps run against the fake
//! (`tests/fake.rs`) and against the real contract (`tests/anvil.rs`), so the fake refuses no less.
//! Reads that fail are not part of the steps; a test of the caller makes them with `fail_next_read`.

use bsc_settle::{Address, SettleError, TokenAmount};
use pay_core::settlement::{Payout, PayoutOf, PayoutState, PayoutTxId, Settlement};

/// Two accounts that hold nothing.
pub const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";
const OTHER: &str = "0x0000000000000000000000000000000000000B0b";

/// The steps start with this daily cap, no merchant and no float.
pub const DAILY_CAP: u128 = 100;

/// One contract, and what its owner and its chain do.
pub trait Contract {
    type Adapter: Settlement<Payee = Address, Amount = TokenAmount, Error = SettleError>;

    fn adapter(&self) -> &Self::Adapter;
    fn address(&self) -> Address;
    fn register(&self, merchant: Address);
    fn remove(&self, merchant: Address);
    fn set_daily_cap(&self, cap: u128);
    fn pause(&self);
    fn unpause(&self);
    fn add_float(&self, units: u128);
    /// The first moment of the next UTC day.
    fn next_day(&self);
    /// From now on payouts wait until [`Self::mine`].
    fn hold(&self);
    /// Puts the waiting payouts in one block and stops holding.
    fn mine(&self);
}

struct Run<'a, C>(&'a C);

impl<C: Contract> Run<'_, C> {
    fn payout(&self, nonce: &str, payee: &str, amount: u128) -> PayoutOf<C::Adapter> {
        let adapter = self.0.adapter();
        Payout {
            deployment: adapter.deployment().to_owned(),
            nonce_hash: adapter.nonce_hash(nonce),
            payee: payee.parse().unwrap(),
            amount: TokenAmount::new(amount).unwrap(),
        }
    }

    async fn refused(&self, payout: &PayoutOf<C::Adapter>, why: &'static str) {
        let before = self.state(payout).await;
        let answer = self.0.adapter().settle(payout).await;
        assert_eq!(answer, Err(SettleError::Refused(why)));
        assert_eq!(self.state(payout).await, before, "{why}");
    }

    async fn state(&self, payout: &PayoutOf<C::Adapter>) -> PayoutState {
        self.0.adapter().is_settled(payout).await.unwrap()
    }

    async fn succeeded(&self, tx: PayoutTxId) -> bool {
        for _ in 0..100 {
            if let Some(receipt) = self.0.adapter().receipt(tx).await.unwrap() {
                assert_eq!(receipt.tx, tx);
                return receipt.succeeded;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("no receipt after 5 seconds");
    }

    async fn paid(&self, payout: &PayoutOf<C::Adapter>) {
        let tx = self.0.adapter().settle(payout).await.unwrap();
        assert!(self.succeeded(tx).await);
        assert_eq!(self.state(payout).await, PayoutState::PaidAsAsked);
    }

    /// Sends both before a block: the first is paid and the second reverts in the block.
    async fn only_the_first(&self, first: &PayoutOf<C::Adapter>, second: &PayoutOf<C::Adapter>) {
        self.0.hold();
        let one = self.0.adapter().settle(first).await.unwrap();
        let two = self.0.adapter().settle(second).await.unwrap();
        assert_eq!(self.0.adapter().receipt(one).await, Ok(None));
        assert_eq!(self.state(first).await, PayoutState::NotPaid);
        self.0.mine();
        assert!(self.succeeded(one).await);
        assert!(!self.succeeded(two).await);
        assert_eq!(self.state(first).await, PayoutState::PaidAsAsked);
    }
}

pub async fn run<C: Contract>(contract: &C) {
    let run = Run(contract);
    let merchant: Address = MERCHANT.parse().unwrap();
    // A whole day lies ahead, so the date does not change between two steps.
    contract.next_day();

    // Each refusal comes before the next one in the contract's order.
    let first = run.payout("first", MERCHANT, 5);
    let over = run.payout("over", MERCHANT, DAILY_CAP + 1);
    run.refused(&over, "UnknownMerchant").await;
    contract.register(merchant);
    run.refused(&over, "DailyCapExceeded").await;
    let empty = contract.adapter().settle(&first).await;
    assert_eq!(empty, Err(SettleError::FloatTooLow(contract.address())));
    assert_eq!(run.state(&first).await, PayoutState::NotPaid);

    contract.add_float(20);
    run.paid(&first).await;
    run.refused(&first, "AlreadySettled").await;
    // The invoice is used, whoever is asked for and however much.
    for (payee, amount) in [(OTHER, 5), (MERCHANT, 6), (OTHER, DAILY_CAP + 1)] {
        let changed = run.payout("first", payee, amount);
        assert_eq!(run.state(&changed).await, PayoutState::PaidOtherwise);
        run.refused(&changed, "AlreadySettled").await;
    }

    contract.pause();
    run.refused(&first, "EnforcedPause").await;
    let second = run.payout("second", MERCHANT, 6);
    run.refused(&second, "EnforcedPause").await;
    contract.unpause();

    // The cap counts what was paid on this day, also when it is lowered below that.
    contract.set_daily_cap(10);
    run.refused(&second, "DailyCapExceeded").await;
    contract.set_daily_cap(4);
    let one = run.payout("one", MERCHANT, 1);
    run.refused(&one, "DailyCapExceeded").await;
    contract.set_daily_cap(10);
    run.paid(&run.payout("rest of the cap", MERCHANT, 5)).await;
    run.refused(&one, "DailyCapExceeded").await;
    contract.next_day();
    run.paid(&second).await;

    // A payout that was let through can still be refused in its block, for each reason alone.
    contract.add_float(5);
    // Four units of the cap and nine of the float are left.
    let third = run.payout("third", MERCHANT, 2);
    run.only_the_first(&third, &third).await;
    let fourth = run.payout("fourth", MERCHANT, 2);
    let over_cap = run.payout("over the cap", MERCHANT, 1);
    run.only_the_first(&fourth, &over_cap).await;
    run.refused(&over_cap, "DailyCapExceeded").await;
    contract.next_day();
    // The whole cap of ten and five of the float are left.
    let fifth = run.payout("fifth", MERCHANT, 5);
    let too = run.payout("over the float", MERCHANT, 1);
    run.only_the_first(&fifth, &too).await;
    assert_eq!(run.state(&too).await, PayoutState::NotPaid);
    let left = contract.adapter().settle(&too).await;
    assert_eq!(left, Err(SettleError::FloatTooLow(contract.address())));

    contract.add_float(1);
    contract.remove(merchant);
    run.refused(&too, "UnknownMerchant").await;
    contract.register(merchant);
    run.paid(&too).await;
}
