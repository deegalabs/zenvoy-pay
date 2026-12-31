//! The settlement boundary (ADR-0001).
//!
//! The payout chain is an adapter. Each adapter is one crate that implements [`Settlement`] and
//! brings its own payee and amount types; the rest of the workspace handles them as text and never
//! names a type of the payout chain.

use std::fmt::{Debug, Display};
use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;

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
    /// The invoice was used to pay another payee or another amount. While that payment stands the
    /// contract refuses another one: do not retry, and report it to a person.
    PaidOtherwise,
}

/// What the payout chain recorded for a payout transaction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub tx: PayoutTxId,
    /// Height of the block that holds the transaction.
    pub height: u64,
    /// False when the transaction was included and reverted. That is not a failed payout: another
    /// transaction may have paid the invoice first. Ask [`Settlement::is_settled`].
    pub succeeded: bool,
}

/// Rule F8 of `spec/v1.md`: the transaction id leads to the nonce hash, so it is not printed.
impl Debug for Receipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receipt")
            .field("height", &self.height)
            .field("succeeded", &self.succeeded)
            .finish_non_exhaustive()
    }
}

/// One transaction that was signed for a payout, and may have been sent.
///
/// The caller stores both fields with the invoice before it does anything else, and hands the
/// newest one without an outcome back to [`Settlement::settle`]: the adapter sends the bytes only
/// after a call has handed them in. `record` is the adapter's own: no caller reads it.
#[derive(Clone, PartialEq, Eq)]
pub struct Attempt {
    pub tx: PayoutTxId,
    /// What the adapter needs to prove later that this transaction is its own, and to send the same
    /// bytes again.
    pub record: Vec<u8>,
}

/// Rule F8 of `spec/v1.md`: the record holds the nonce hash, and the transaction id leads to it.
impl Debug for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attempt").finish_non_exhaustive()
    }
}

/// [`Settlement::settle`] has a transaction for the payout. It may have been sent when the caller
/// handed this same attempt in, in this call or an earlier one; otherwise it was only signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent<E> {
    /// The payout's transaction, to store and to hand back. When it is not the one handed in, the
    /// adapter holds another one for the invoice; that alone says nothing of the one handed in. From a
    /// node that contradicts itself it can be an attempt whose outcome was [`Earlier::Landed`]: that
    /// outcome no longer counts, and it is not a new attempt.
    pub attempt: Attempt,
    /// Why the transaction may not have reached the node, or why it waits. For the operator; it
    /// changes nothing in what the caller does.
    pub note: Option<E>,
}

/// This call of [`Settlement::settle`] sent nothing new for the payout. It may have sent again the
/// bytes of an earlier transaction, handed in before, whose account nonce is in the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotSent<E> {
    pub earlier: Earlier,
    pub reason: Reason<E>,
}

/// What became of the attempt the adapter knew for this payout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Earlier {
    /// The adapter knew of no attempt.
    None,
    /// It is in a block that the chain calls final. That is not a payout: ask
    /// [`Settlement::is_settled`].
    Landed(Receipt),
    /// Its account nonce is used in a block that the chain calls final, there is no receipt of it, and
    /// the contract does not know the invoice there. The adapter signs nothing in the call that finds
    /// this.
    CannotLand,
    /// The attempt is not of this payout and this adapter, or the adapter did not look at it.
    /// Nothing is known about its transaction, and it may still be included. After a record it
    /// could not prove, the adapter signs nothing for the invoice until it is handed an attempt it
    /// can prove, with the payee and the amount that attempt was signed for, or until it is started
    /// again. A payout of another deployment, or one whose payee or amount is not the one its
    /// waiting transaction was signed for, is answered so too, and nothing is kept of that. With
    /// [`Reason::AskContract`] it is something else: a final block holds a payment of the invoice and
    /// has the account nonce used, and the node shows no receipt, so the payment may be this
    /// transaction. It cannot be included any more after that block.
    Unknown,
}

/// Why nothing was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason<E> {
    /// The contract can tell more than the adapter. Ask [`Settlement::is_settled`] before anything
    /// else.
    AskContract,
    /// Something outside this payout is in the way. It ends by itself or by another payout's next
    /// call, except where the error says what it needs: an attempt that was signed and not handed
    /// in can hold every other payout until it is.
    Wait(E),
    /// The contract or the adapter refuses this payout as it is.
    Refused(E),
    /// The node gave no answer that can be used.
    NoAnswer(E),
}

impl<E> NotSent<E> {
    /// The error to show, when the reason has one.
    pub fn error(&self) -> Option<&E> {
        match &self.reason {
            Reason::AskContract => None,
            Reason::Wait(error) | Reason::Refused(error) | Reason::NoAnswer(error) => Some(error),
        }
    }
}

/// The answer of [`Settlement::settle`] of adapter `S`.
pub type Settled<S> = Result<Sent<<S as Settlement>::Error>, NotSent<<S as Settlement>::Error>>;

/// Pays merchants through one deployed contract on one chain.
///
/// The contract, not the caller's database, refuses a second payout of an invoice. It knows only its
/// own payouts, so an implementation refuses a payout whose `deployment` is not its own before it
/// contacts the chain.
///
/// The adapter, not the caller, decides whether a transaction may go out. For an invoice that has a
/// transaction which may still be included, as far as its node shows, the only bytes it sends are
/// those same bytes. It signs a new transaction only when its node shows that the earlier one can no
/// longer be included, or shows it in a block while the contract does not know the invoice, both as of
/// a block that the chain calls final. A node that answers wrongly can get a second signature; the contract then refuses the second payout.
///
/// What the caller must do:
///
/// - Ask `is_settled` before every `settle` of an invoice.
/// - Store the [`Attempt`] of every `Ok` before anything else, and hand the newest attempt without an
///   outcome to the next `settle` of that invoice: a new process knows nothing else of it. The call
///   that signs a transaction sends nothing; the bytes go out once a call has handed the attempt
///   in, so call again when it is stored. Handing an attempt in lets it be sent and included.
///   Every signed attempt must be handed in, also that of an invoice the caller has stopped, and
///   that invoice may then be paid: until then it can hold every other payout. Another way
///   out is to start the adapter again, for an attempt that no call ever handed in.
/// - After a start, hand in the attempts of all open invoices before asking for a payout that has
///   none: until then the adapter does not know which account nonces they hold.
/// - Take "not paid" as an answer for a block that is a little old: a payment may be in a newer one.
///   A paid answer stays, as far as the chain keeps its word on final blocks.
/// - Hand in the open attempts of an invoice that is paid too, until they have an outcome: one that
///   was sent holds its account nonce until then.
/// - Keep the payee and the amount of an invoice as they were when its first attempt was signed.
/// - Count the attempts of an invoice and stop for a person after a few: the adapter does not.
/// - Call `settle` for one invoice from one task at a time.
/// - Expect a payout that was sent to be included at any later time: it has no expiry.
/// - Treat a dropped future as "may have been sent". An `Err` says that this call sent nothing new
///   for the payout; it says nothing about an earlier call except what [`Earlier`] tells.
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

    /// Sends the payout, or the transaction it already has, and returns that transaction.
    /// Returning does not mean it was included, or that the node took it. `earlier` is the stored
    /// attempt of this invoice that has no outcome yet, if there is one.
    fn settle(
        &self,
        payout: &PayoutOf<Self>,
        earlier: Option<&Attempt>,
    ) -> impl Future<Output = Settled<Self>> + Send;

    /// What the contract records for this payout's invoice in the newest block that the chain calls
    /// final. While the chain names none, this is an error.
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

/// One adapter for all parts of a process: it knows what it sent, and holds the key once.
impl<S: Settlement> Settlement for Arc<S> {
    type Payee = S::Payee;
    type Amount = S::Amount;
    type Error = S::Error;

    fn deployment(&self) -> &str {
        S::deployment(self)
    }

    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        S::nonce_hash(self, nonce)
    }

    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32] {
        S::invoice_key(self, nonce_hash)
    }

    fn settle(
        &self,
        payout: &PayoutOf<Self>,
        earlier: Option<&Attempt>,
    ) -> impl Future<Output = Settled<Self>> + Send {
        S::settle(self, payout, earlier)
    }

    fn is_settled(
        &self,
        payout: &PayoutOf<Self>,
    ) -> impl Future<Output = Result<PayoutState, Self::Error>> + Send {
        S::is_settled(self, payout)
    }

    fn receipt(
        &self,
        tx: PayoutTxId,
    ) -> impl Future<Output = Result<Option<Receipt>, Self::Error>> + Send {
        S::receipt(self, tx)
    }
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
