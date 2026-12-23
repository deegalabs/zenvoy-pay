//! The settlement boundary (ADR-0001).
//!
//! The payout chain is an adapter. Each adapter is one crate that implements [`Settlement`] and
//! brings its own payee and amount types; the rest of the workspace handles them as text and never
//! names a type of the payout chain.

use std::fmt::{Debug, Display};
use std::future::Future;
use std::str::FromStr;

/// Transaction id on the payout chain.
pub type PayoutTxId = [u8; 32];

/// One payout, for one invoice. The caller stores every field with the invoice.
#[derive(Clone, PartialEq, Eq)]
pub struct Payout<P, A> {
    /// [`Settlement::deployment`] of the adapter when the invoice was issued.
    pub deployment: String,
    /// [`Settlement::nonce_hash`] of the invoice's nonce. The nonce itself is never put on the
    /// payout chain.
    pub nonce_hash: [u8; 32],
    /// The merchant's account, from the merchant's own record.
    pub payee: P,
    pub amount: A,
}

/// Rule F8 of `spec/v1.md`: the nonce hash is not printed.
impl<P: Debug, A: Debug> Debug for Payout<P, A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Payout")
            .field("deployment", &self.deployment)
            .field("payee", &self.payee)
            .field("amount", &self.amount)
            .finish_non_exhaustive()
    }
}

/// The payout that adapter `S` takes.
pub type PayoutOf<S> = Payout<<S as Settlement>::Payee, <S as Settlement>::Amount>;

/// What the contract records for the invoice of a payout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutState {
    /// Nothing in the latest block. A payout that was sent may still be waiting for a block.
    NotPaid,
    /// This payee was paid this amount.
    PaidAsAsked,
    /// The invoice was used to pay another payee or another amount. The contract never pays it
    /// again: do not retry, and report it to a person.
    PaidOtherwise,
}

/// What the payout chain recorded for a payout transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub tx: PayoutTxId,
    /// Height of the block that holds the transaction.
    pub height: u64,
    /// False when the transaction was included and reverted. That is not a failed payout: another
    /// transaction may have paid the invoice first. Ask [`Settlement::is_settled`].
    pub succeeded: bool,
}

/// Pays merchants through one deployed contract on one chain.
///
/// The contract, not the caller's database, refuses a second payout of an invoice. It knows only its
/// own payouts, so an implementation refuses a payout whose `deployment` is not its own before it
/// contacts the chain.
///
/// What the caller must do:
///
/// - Ask `is_settled` before every `settle` of an invoice that may have been sent before: after a
///   restart, after an error, after a restored database.
/// - After `settle` returned `Ok`, do not call it again for that invoice while its transaction may
///   still wait for a block, and never from two tasks at once. Such calls can all return `Ok`: one
///   pays, and the others revert and cost gas.
/// - Expect a payout that was sent to be included at any later time: it has no expiry.
/// - Treat no error, and no dropped future, as proof that nothing was sent or nothing was paid.
/// - After an error of `settle` with `NotPaid`, wait at least one block before sending again. Each
///   extra transaction is refused by the contract, but it costs gas.
pub trait Settlement: Send + Sync {
    /// An account that can be paid. `Display` and `FromStr` give back an equal value, so the text
    /// is what a database stores.
    type Payee: Text;
    /// An amount in the smallest unit of the payout token, with the same rule for its text.
    type Amount: Text;
    type Error: std::error::Error + Send + Sync + 'static;

    /// Names the chain and the contract. Two adapters with the same text share their payouts.
    fn deployment(&self) -> &str;

    /// The form of an invoice nonce that goes on the payout chain.
    fn nonce_hash(&self, nonce: &str) -> [u8; 32];

    /// What the contract files the payout of an invoice under, from its [`Self::nonce_hash`]. This is
    /// the public name of the invoice's payout; no caller derives it on its own.
    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32];

    /// Sends the payout and returns its transaction id. Returning does not mean it was included.
    fn settle(
        &self,
        payout: &PayoutOf<Self>,
    ) -> impl Future<Output = Result<PayoutTxId, Self::Error>> + Send;

    /// What the contract records for this payout's invoice, in the latest block. That block can
    /// still be replaced, which is accepted for a testnet.
    fn is_settled(
        &self,
        payout: &PayoutOf<Self>,
    ) -> impl Future<Output = Result<PayoutState, Self::Error>> + Send;

    /// The receipt of a payout transaction, or `None` while it is not in a block. `None` is no
    /// reason to pay again: ask `is_settled`, also when a crash lost the transaction id.
    fn receipt(
        &self,
        tx: PayoutTxId,
    ) -> impl Future<Output = Result<Option<Receipt>, Self::Error>> + Send;
}

/// A value of an adapter that the rest of the workspace stores and shows as text.
pub trait Text:
    Clone
    + Debug
    + Display
    + Eq
    + FromStr<Err: std::error::Error + Send + Sync + 'static>
    + Send
    + Sync
    + 'static
{
}

impl<T> Text for T where
    T: Clone
        + Debug
        + Display
        + Eq
        + FromStr<Err: std::error::Error + Send + Sync + 'static>
        + Send
        + Sync
        + 'static
{
}
