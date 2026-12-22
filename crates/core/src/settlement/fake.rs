//! A settlement chain in memory, for tests of the caller. It keeps the contract's rule, one payout
//! per invoice, and can fail at the moments a real one does.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{Payout, PayoutOf, PayoutState, PayoutTxId, Receipt, Settlement};

/// How the next [`Settlement::settle`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Nothing was sent.
    BeforeSending,
    /// The payout was sent and the answer was lost, as in a crash between the two.
    AfterSending,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FakeError {
    #[error("the payout belongs to another deployment")]
    OtherDeployment,
    #[error("the invoice is already paid")]
    AlreadySettled,
    #[error("the connection to the chain failed")]
    Connection,
}

/// A request that reached the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Settle(Payout<String, u64>),
    IsSettled([u8; 32]),
    Receipt(PayoutTxId),
}

pub struct FakeSettlement {
    deployment: String,
    chain: Mutex<Chain>,
}

#[derive(Default)]
struct Chain {
    height: u64,
    paid: HashMap<[u8; 32], (String, u64)>,
    receipts: HashMap<PayoutTxId, Receipt>,
    waiting: Vec<(PayoutTxId, Payout<String, u64>)>,
    sent: u64,
    holding: bool,
    fault: Option<Fault>,
    calls: Vec<Call>,
}

impl FakeSettlement {
    pub fn new(deployment: &str) -> Self {
        Self {
            deployment: deployment.to_owned(),
            chain: Mutex::default(),
        }
    }

    pub fn fail_next_settle(&self, fault: Fault) {
        self.chain().fault = Some(fault);
    }

    /// From now on payouts wait until [`Self::mine`].
    pub fn hold(&self) {
        self.chain().holding = true;
    }

    /// Puts the waiting payouts in one block, in the order they were sent.
    pub fn mine(&self) {
        self.chain().mine();
    }

    /// Records a payout this caller did not ask for, as a stolen settler key could make.
    pub fn pay_directly(&self, nonce_hash: [u8; 32], payee: &str, amount: u64) {
        let paid = (payee.to_owned(), amount);
        self.chain().paid.insert(nonce_hash, paid);
    }

    /// Every request that reached the chain, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.chain().calls.clone()
    }

    fn chain(&self) -> MutexGuard<'_, Chain> {
        self.chain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn own(&self, payout: &PayoutOf<Self>) -> Result<(), FakeError> {
        if payout.deployment == self.deployment {
            Ok(())
        } else {
            Err(FakeError::OtherDeployment)
        }
    }
}

impl Chain {
    fn mine(&mut self) {
        self.height += 1;
        for (tx, payout) in std::mem::take(&mut self.waiting) {
            let succeeded = !self.paid.contains_key(&payout.nonce_hash);
            if succeeded {
                let paid = (payout.payee, payout.amount);
                self.paid.insert(payout.nonce_hash, paid);
            }
            let height = self.height;
            let receipt = Receipt {
                tx,
                height,
                succeeded,
            };
            self.receipts.insert(tx, receipt);
        }
    }
}

impl Settlement for FakeSettlement {
    type Payee = String;
    type Amount = u64;
    type Error = FakeError;

    fn deployment(&self) -> &str {
        &self.deployment
    }

    /// Not a hash: the nonce's own bytes, which differ for every invoice nonce (22 characters).
    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        let mut out = [0; 32];
        for (i, byte) in nonce.bytes().enumerate() {
            out[i % 32] ^= byte;
        }
        out
    }

    async fn settle(&self, payout: &PayoutOf<Self>) -> Result<PayoutTxId, FakeError> {
        self.own(payout)?;
        let mut chain = self.chain();
        let fault = chain.fault.take();
        if fault == Some(Fault::BeforeSending) {
            return Err(FakeError::Connection);
        }
        chain.calls.push(Call::Settle(payout.clone()));
        if chain.paid.contains_key(&payout.nonce_hash) {
            return Err(FakeError::AlreadySettled);
        }
        chain.sent += 1;
        let mut tx = [0; 32];
        tx[24..].copy_from_slice(&chain.sent.to_be_bytes());
        chain.waiting.push((tx, payout.clone()));
        if !chain.holding {
            chain.mine();
        }
        match fault {
            Some(_) => Err(FakeError::Connection),
            None => Ok(tx),
        }
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, FakeError> {
        self.own(payout)?;
        let mut chain = self.chain();
        chain.calls.push(Call::IsSettled(payout.nonce_hash));
        Ok(match chain.paid.get(&payout.nonce_hash) {
            None => PayoutState::NotPaid,
            Some((payee, amount)) if *payee == payout.payee && *amount == payout.amount => {
                PayoutState::PaidAsAsked
            }
            Some(_) => PayoutState::PaidOtherwise,
        })
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, FakeError> {
        let mut chain = self.chain();
        chain.calls.push(Call::Receipt(tx));
        Ok(chain.receipts.get(&tx).copied())
    }
}
