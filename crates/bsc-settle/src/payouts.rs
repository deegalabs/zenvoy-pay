//! Reads what the contract paid in one transaction. It has no settler key and sends nothing, so it can
//! run where the service does not.

use std::fmt;

use pay_core::params::SettlementParams;
use pay_core::settlement::{PayoutState, PayoutTxId};

use crate::rpc::{FinalBlock, RpcClient, RECEIPT};
use crate::types::{Address, ChainId, TokenAmount};
use crate::{
    abi, invoice_key, nonce_hash, other_chain, payment_at, payout_state, published, ConnectError,
    RpcError,
};

/// The payouts of one deployed contract, as one node tells them.
#[derive(Debug)]
pub struct Payouts {
    rpc: RpcClient,
    chain: ChainId,
    contract: Address,
}

/// Why nothing can be said about a payout, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("BSC node: {0}")]
    Node(#[from] RpcError),
    #[error("the node is on chain {node}, not on chain {expected}")]
    WrongChain { expected: u64, node: u64 },
    #[error("the node has no receipt of this transaction")]
    NotFound,
    #[error("the block of this transaction is above the one the node calls final")]
    NotFinal,
    #[error("this transaction was reverted")]
    Reverted,
}

/// The payouts of one transaction, in a block that the node calls final.
pub struct PaidIn {
    pub height: u64,
    /// In the order of the transaction. Empty when the contract paid nothing in it.
    pub events: Vec<PayoutEvent>,
    /// The final block that the height was compared with.
    seen: FinalBlock,
}

/// Without the events: an invoice key names its payout (rule F8 of `spec/v1.md`).
impl fmt::Debug for PaidIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaidIn")
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// The event `Settled` of the contract.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PayoutEvent {
    pub invoice_key: [u8; 32],
    pub merchant: Address,
    pub amount: TokenAmount,
}

impl Payouts {
    /// Nothing is asked of the node. An error names no part of the URL.
    pub fn new(params: &SettlementParams, rpc_url: &str) -> Result<Self, ConnectError> {
        let (rpc, chain, contract) = published(params, rpc_url)?;
        Ok(Self {
            rpc,
            chain,
            contract,
        })
    }

    pub fn chain(&self) -> ChainId {
        self.chain
    }

    pub fn contract(&self) -> Address {
        self.contract
    }

    /// What the contract files the payout of this invoice under.
    pub fn invoice_key(&self, nonce: &str) -> [u8; 32] {
        invoice_key(&nonce_hash(nonce), self.chain)
    }

    /// What the contract paid in `tx`. The chain, the block, whether it is final and the events are the
    /// word of the node.
    pub async fn paid_in(&self, tx: PayoutTxId) -> Result<PaidIn, ReadError> {
        if let Some(node) = other_chain(&self.rpc, self.chain).await? {
            let expected = self.chain.get();
            return Err(ReadError::WrongChain { expected, node });
        }
        // Asked before the receipt. The other way round, a block that is not final can be replaced by
        // another one at its height, which is final by the time of the second question.
        let seen = self.rpc.final_block().await?;
        let found = self.rpc.receipt_and_logs(tx).await?;
        let (receipt, logs) = found.ok_or(ReadError::NotFound)?;
        if receipt.height > seen.height {
            return Err(ReadError::NotFinal);
        }
        if !receipt.succeeded {
            return Err(ReadError::Reverted);
        }
        let mut events = Vec::new();
        for log in &logs {
            let ours = log.contract == *self.contract.as_bytes();
            if ours && log.topics.first() == Some(&abi::SETTLED) {
                let event = abi::settled(&log.topics, &log.data);
                events.push(event.ok_or(RpcError::Malformed(RECEIPT))?);
            }
        }
        Ok(PaidIn {
            height: receipt.height,
            events,
            seen,
        })
    }

    /// Whether the contract holds this payout for the invoice key of `event`, in the final block that
    /// `paid` was read with. An event alone is not the contract's record of who was paid.
    pub async fn is_recorded(&self, paid: &PaidIn, event: &PayoutEvent) -> Result<bool, ReadError> {
        let key = &event.invoice_key;
        let record = payment_at(&self.rpc, self.contract, &paid.seen, key).await?;
        let record = record.ok_or(RpcError::Malformed("eth_call"))?;
        let state = payout_state(&record, &event.merchant, event.amount);
        Ok(state == PayoutState::PaidAsAsked)
    }
}

/// A transaction id as explorers of the chain show it: `0x` and 64 hexadecimal digits.
pub fn transaction_id(text: &str) -> Option<PayoutTxId> {
    let mut id = [0; 32];
    hex::decode_to_slice(text.strip_prefix("0x")?, &mut id).ok()?;
    Some(id)
}
