//! The contract and its chain in memory, for tests of the caller. It refuses what the contract refuses,
//! in the same order: `tests/scenario/mod.rs` runs the same steps against both. It can also fail at the
//! moments a real node does.
//!
//! It leaves out what the types already exclude, a zero amount and another chain, and does not check
//! whom the owner registers. Unlike two adapters of one deployment, two fakes do not share their payouts:
//! a test of a restart keeps the same one.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use pay_core::settlement::{Payout, PayoutOf, PayoutState, PayoutTxId, Receipt, Settlement};

use crate::{
    deployment, invoice_key, nonce_hash, own, payment_hash, payout_state, Address, ChainId,
    RpcError, SettleError, TokenAmount,
};

/// How the next [`Settlement::settle`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Nothing was sent.
    BeforeSending,
    /// The payout was sent and the answer was lost, as in a crash between the two.
    AfterSending,
}

/// A request that reached the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Settle(Payout<Address, TokenAmount>),
    /// The invoice key that was read.
    IsSettled([u8; 32]),
    Receipt(PayoutTxId),
}

pub struct FakeSettlement {
    chain_id: ChainId,
    contract: Address,
    deployment: String,
    chain: Mutex<Chain>,
}

#[derive(Default)]
struct Chain {
    registered: HashSet<Address>,
    daily_cap: u128,
    paid_today: u128,
    float: u128,
    paused: bool,
    /// Payment hash by invoice key, as in the contract.
    payment_of: HashMap<[u8; 32], [u8; 32]>,
    height: u64,
    receipts: HashMap<PayoutTxId, Receipt>,
    waiting: Vec<(PayoutTxId, Order)>,
    sent: u64,
    holding: bool,
    fault: Option<Fault>,
    read_fault: bool,
    calls: Vec<Call>,
}

/// What a call of the contract's `settle` asks for.
#[derive(Clone, Copy)]
struct Order {
    key: [u8; 32],
    payee: Address,
    amount: TokenAmount,
}

impl FakeSettlement {
    /// A new contract: no merchant is registered and it holds no tokens.
    pub fn new(chain: ChainId, contract: Address, daily_cap: u128) -> Self {
        Self {
            chain_id: chain,
            contract,
            deployment: deployment(chain, contract),
            chain: Mutex::new(Chain {
                daily_cap,
                ..Chain::default()
            }),
        }
    }

    pub fn register(&self, merchant: Address) {
        self.chain().registered.insert(merchant);
    }

    pub fn remove(&self, merchant: Address) {
        self.chain().registered.remove(&merchant);
    }

    pub fn set_daily_cap(&self, cap: u128) {
        self.chain().daily_cap = cap;
    }

    pub fn pause(&self) {
        self.chain().paused = true;
    }

    pub fn unpause(&self) {
        self.chain().paused = false;
    }

    pub fn add_float(&self, units: u128) {
        self.chain().float += units;
    }

    pub fn next_day(&self) {
        self.chain().paid_today = 0;
    }

    pub fn fail_next_settle(&self, fault: Fault) {
        self.chain().fault = Some(fault);
    }

    /// The next [`Settlement::is_settled`] or [`Settlement::receipt`] gets no answer, which says nothing
    /// about the payout.
    pub fn fail_next_read(&self) {
        self.chain().read_fault = true;
    }

    /// From now on payouts wait until [`Self::mine`].
    pub fn hold(&self) {
        self.chain().holding = true;
    }

    /// Puts the waiting payouts in one block, in the order they were sent, and stops holding.
    pub fn mine(&self) {
        let mut chain = self.chain();
        chain.holding = false;
        chain.mine(self.contract);
    }

    /// A payout this caller did not ask for, as a stolen settler key could make. The contract refuses it
    /// like any other.
    pub fn pay_directly(
        &self,
        nonce_hash: [u8; 32],
        payee: Address,
        amount: TokenAmount,
    ) -> Result<(), SettleError> {
        let order = Order {
            key: invoice_key(&nonce_hash, self.chain_id),
            payee,
            amount,
        };
        self.chain().pay(&order, self.contract)
    }

    /// Every request that reached the chain, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.chain().calls.clone()
    }

    fn chain(&self) -> MutexGuard<'_, Chain> {
        self.chain.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Chain {
    /// Every read asks here first.
    fn read(&mut self, call: Call) -> Result<(), SettleError> {
        self.calls.push(call);
        if std::mem::take(&mut self.read_fault) {
            return Err(RpcError::Timeout.into());
        }
        Ok(())
    }

    /// The checks of the contract's `settle`, in its order. The transfer comes last there, so the
    /// float does here.
    fn check(&self, order: &Order, contract: Address) -> Result<(), SettleError> {
        let units = order.amount.units();
        if self.paused {
            Err(SettleError::Refused("EnforcedPause"))
        } else if self.payment_of.contains_key(&order.key) {
            Err(SettleError::Refused("AlreadySettled"))
        } else if !self.registered.contains(&order.payee) {
            Err(SettleError::Refused("UnknownMerchant"))
        } else if units > self.daily_cap.saturating_sub(self.paid_today) {
            Err(SettleError::Refused("DailyCapExceeded"))
        } else if units > self.float {
            Err(SettleError::FloatTooLow(contract))
        } else {
            Ok(())
        }
    }

    fn pay(&mut self, order: &Order, contract: Address) -> Result<(), SettleError> {
        self.check(order, contract)?;
        self.paid_today += order.amount.units();
        self.float -= order.amount.units();
        let paid = payment_hash(&order.payee, order.amount);
        self.payment_of.insert(order.key, paid);
        Ok(())
    }

    fn mine(&mut self, contract: Address) {
        self.height += 1;
        for (tx, order) in std::mem::take(&mut self.waiting) {
            let receipt = Receipt {
                tx,
                height: self.height,
                succeeded: self.pay(&order, contract).is_ok(),
            };
            self.receipts.insert(tx, receipt);
        }
    }
}

impl Settlement for FakeSettlement {
    type Payee = Address;
    type Amount = TokenAmount;
    type Error = SettleError;

    fn deployment(&self) -> &str {
        &self.deployment
    }

    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        nonce_hash(nonce)
    }

    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32] {
        invoice_key(nonce_hash, self.chain_id)
    }

    async fn settle(&self, payout: &PayoutOf<Self>) -> Result<PayoutTxId, SettleError> {
        own(&self.deployment, payout)?;
        let mut chain = self.chain();
        let fault = chain.fault.take();
        if fault == Some(Fault::BeforeSending) {
            return Err(RpcError::Connect.into());
        }
        chain.calls.push(Call::Settle(payout.clone()));
        let order = Order {
            key: self.invoice_key(&payout.nonce_hash),
            payee: payout.payee,
            amount: payout.amount,
        };
        // The adapter tries a payout out before it sends it.
        chain.check(&order, self.contract)?;
        chain.sent += 1;
        let mut tx = [0; 32];
        tx[24..].copy_from_slice(&chain.sent.to_be_bytes());
        chain.waiting.push((tx, order));
        if !chain.holding {
            chain.mine(self.contract);
        }
        match fault {
            Some(_) => Err(RpcError::Timeout.into()),
            None => Ok(tx),
        }
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, SettleError> {
        own(&self.deployment, payout)?;
        let key = self.invoice_key(&payout.nonce_hash);
        let mut chain = self.chain();
        chain.read(Call::IsSettled(key))?;
        let paid = chain.payment_of.get(&key).copied().unwrap_or_default();
        Ok(payout_state(&paid, payout))
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        let mut chain = self.chain();
        chain.read(Call::Receipt(tx))?;
        Ok(chain.receipts.get(&tx).copied())
    }
}
