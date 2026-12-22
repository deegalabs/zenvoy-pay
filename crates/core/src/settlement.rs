//! The settlement boundary (ADR-0001).
//!
//! The payout chain is an adapter. Each adapter is one crate that implements [`Settlement`]; the
//! rest of the workspace sees bytes and integers, never a type of the payout chain.

use std::future::Future;

/// Transaction id on the payout chain.
pub type PayoutTxId = [u8; 32];

/// One payout, for one invoice. No `Debug`: it would print the nonce.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Payout<'a> {
    /// The invoice's nonce. The adapter derives its on-chain key from it; the nonce itself is
    /// never put on the payout chain.
    pub nonce: &'a str,
    /// The merchant's account on the payout chain, from the merchant's own record.
    pub merchant: [u8; 20],
    /// Amount in the smallest unit of the payout token.
    pub amount: u128,
}

/// What the payout chain recorded for a payout transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub tx: PayoutTxId,
    /// Height of the block that holds the transaction.
    pub height: u64,
    /// False when the transaction was included and reverted.
    pub succeeded: bool,
}

/// Pays merchants through one deployed contract on one chain.
///
/// An implementation must make `settle` safe to repeat: the contract, not the caller's database,
/// refuses a second payout for the same nonce. Another contract starts with no record, so the
/// caller stores the chain id and the contract with each invoice, and never sends or repeats a
/// payout through an adapter of another contract.
pub trait Settlement: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Sends the payout and returns its transaction id. Returning does not mean it was included.
    fn settle(
        &self,
        payout: Payout<'_>,
    ) -> impl Future<Output = Result<PayoutTxId, Self::Error>> + Send;

    /// Whether the contract records a payout for this nonce, in the latest block. That block can
    /// still be replaced.
    fn is_settled(&self, nonce: &str) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// The receipt of a payout transaction, or `None` while it is not in a block. `None` is no
    /// reason to pay again: ask `is_settled`, also when a crash lost the transaction id.
    fn receipt(
        &self,
        tx: PayoutTxId,
    ) -> impl Future<Output = Result<Option<Receipt>, Self::Error>> + Send;
}
