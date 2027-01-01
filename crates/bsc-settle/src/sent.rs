//! The one place that decides whether a transaction may go out for a payout. The real adapter and the
//! fake both pay through [`settle`], each with its own [`Node`].
//!
//! The rules, while the node's answers hold together (the next part says when they do not):
//!
//! - The call that signs a transaction sends nothing. Its bytes go to the node only after a call has
//!   handed their [`Attempt`] in, so the caller has stored the attempt before it can be included.
//!   From then on any call may send them: one for their payout, or one for another payout that
//!   needs their account nonce used.
//! - A payout with a transaction that may still be included, as far as the node shows, gets those
//!   same bytes again and no second signature. They go out at most once in [`RESEND_AFTER`],
//!   except that a stored attempt handed in while nothing here waits for its invoice, as after a
//!   restart, is due at once.
//! - What became of a transaction is decided in one place, [`fate`], and only by a final block: the one
//!   the node names for the tag `finalized`. Until then the transaction may still be included, whatever
//!   a receipt or a count says.
//! - A new transaction is signed for it only in a later call, after the contract was tried again,
//!   and only when a final block shows the transaction, or shows its account nonce used by another
//!   one while the contract does not know the invoice there.
//! - A new payout takes the pending account nonce only when every transaction between the two counts
//!   is one this process recorded and was handed back.
//! - The newest [`LANDED_KEPT`] transactions of ours that were seen in a block are kept, by account
//!   nonce and with their invoice. When the node's count comes back to that nonce, the same bytes
//!   go out again and nothing is signed on it, and a call for its invoice gets that transaction as
//!   its own again, unless the invoice has a newer one that waits.
//!
//! What the rules rest on. The node's answers are taken as one true picture of the chain and of its
//! pool, within a call and from one call to the next. A few contradictions are caught and end
//! without a signature; the rest is not seen. A block can be replaced, the pool can drop a
//! transaction, another holder of the key can send, and a node can be late or wrong. Then the rules
//! on what is signed, and when bytes go out again, can fail.
//!
//! That a final block is never replaced is the chain's word, and which block is final is the node's.
//! When the chain names no new one, nothing ends and the payouts wait. The memory of the transactions
//! that were seen in a final block then serves only against a node that contradicts itself.
//!
//! What that costs. The contract refuses to pay an invoice that has a payment, so the chain never
//! holds two. Each signature can cost up to [`GAS_LIMIT`] at [`MAX_GAS_PRICE`], as the fee of a
//! transaction that reverts or as a higher fee for the one that pays: a later one is signed at the
//! node's price of that moment, raised to [`MIN_GAS_PRICE`] when it is lower. Nothing here counts
//! signatures. And payouts can wait, all of them together: they share the account nonces and one
//! lock, which is held for a whole call of [`settle`].
//!
//! What the caller must do is in the docs of [`pay_core::settlement::Settlement`]. From this side:
//!
//! - The memory is lost with the process. After a restart this module knows only the attempts that
//!   are handed in, and [`proven`] takes nothing from them on trust.
//! - An attempt that was signed and not handed in can keep its account nonce from every other payout
//!   ([`SettleError::NumberHeld`]). A restart lets go of it.
//! - The node's count can come back to an account nonce that was seen used and whose bytes are not
//!   kept here ([`SettleError::NumberLost`]). The node showing the nonce used again ends that, and
//!   so does a restart. Handing in that transaction's stored attempt can help, but not while a newer
//!   attempt of its invoice waits.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use pay_core::settlement::{Attempt, Earlier, NotSent, Payout, PayoutState, Reason, Receipt, Sent};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::rpc::FinalBlock;
use crate::tx::SignedTx;
use crate::{payout_state, Address, SettleError, TokenAmount};

/// The same bytes are not sent to the node more often than this, but for an attempt handed in anew.
pub(crate) const RESEND_AFTER: Duration = Duration::from_secs(30);
/// Above the cost of a merchant's first payout of a day, the dearest one: `tests/anvil.rs` measures it.
pub(crate) const GAS_LIMIT: u64 = 200_000;
/// 20 gwei. A node that asks for more is refused, so it cannot spend the settler's coins on fees.
pub(crate) const MAX_GAS_PRICE: u64 = 20_000_000_000;
/// 1 gwei. When the node asks for less, the transaction is signed at this price: bytes signed below
/// what the network takes can never be included, and they hold their account nonce. Ten times the
/// 0.1 gwei that the BNB Chain documentation gives as the testnet's lowest price (page of
/// 2026-03-16); at this price the dearest payout costs 0.0002 BNB.
pub(crate) const MIN_GAS_PRICE: u64 = 1_000_000_000;

/// How many transactions seen in a block are kept to be sent again. Below the oldest of them only
/// the number is known, and a count that falls below it gets no signature.
const LANDED_KEPT: usize = 256;

const RECORD_VERSION: u8 = 1;
const RECORD_HEAD: usize = 25;

type Order = Payout<Address, TokenAmount>;
type Answer = Result<Sent<SettleError>, NotSent<SettleError>>;

/// What a transaction is signed with besides the payout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Terms {
    /// The account nonce.
    pub number: u64,
    pub gas_price: u64,
    pub gas_limit: u64,
}

/// The settler's transaction counts, as the node gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    /// In blocks: every account nonce below it is used.
    pub latest: u64,
    /// In blocks and in the node's pool: the next free account nonce.
    pub pending: u64,
}

/// What [`settle`] asks of a chain.
pub(crate) trait Node: Sync {
    /// The newest block the node calls final.
    fn final_block(&self) -> impl Future<Output = Result<FinalBlock, SettleError>> + Send;
    /// The settler's count at `block`: every account nonce below it is used there.
    fn used_at(&self, block: &FinalBlock) -> impl Future<Output = Result<u64, SettleError>> + Send;
    /// What the contract stores at `block` for the invoice of `key`: zero while it is not paid.
    fn payment_at(
        &self,
        block: &FinalBlock,
        key: &[u8; 32],
    ) -> impl Future<Output = Result<[u8; 32], SettleError>> + Send;
    fn counts(&self) -> impl Future<Output = Result<Counts, SettleError>> + Send;
    fn receipt(
        &self,
        tx: [u8; 32],
    ) -> impl Future<Output = Result<Option<Receipt>, SettleError>> + Send;
    /// An error when the contract would refuse the payout now.
    fn try_out(&self, payout: &Order) -> impl Future<Output = Result<(), SettleError>> + Send;
    fn gas_price(&self) -> impl Future<Output = Result<u64, SettleError>> + Send;
    /// The same payout and terms always give the same bytes.
    fn sign(&self, payout: &Order, terms: Terms) -> Result<SignedTx, SettleError>;
    fn send(&self, raw: &[u8]) -> impl Future<Output = Result<(), SettleError>> + Send;
}

struct Entry {
    /// What the bytes pay. A call for the same invoice with another payee or amount is refused.
    payout: Order,
    terms: Terms,
    signed: SignedTx,
    /// The caller handed this attempt in, so it has stored it. Until then nothing is sent.
    stored: bool,
    /// `None` until this process sends the bytes.
    sent_at: Option<Instant>,
}

/// Whether bytes may go to the node now. Marks them as sent: the mark stays when the send fails or
/// its future is dropped.
fn due(sent_at: &mut Option<Instant>) -> bool {
    let now = Instant::now();
    let due = sent_at.is_none_or(|at| now.duration_since(at) >= RESEND_AFTER);
    if due {
        *sent_at = Some(now);
    }
    due
}

impl Entry {
    fn attempt(&self) -> Attempt {
        let mut record = vec![RECORD_VERSION];
        record.extend(self.terms.number.to_be_bytes());
        record.extend(self.terms.gas_price.to_be_bytes());
        record.extend(self.terms.gas_limit.to_be_bytes());
        record.extend(&self.signed.raw);
        Attempt {
            tx: self.signed.hash,
            record,
        }
    }
}

/// A transaction of ours that was seen in a block, with the invoice it pays.
struct Landed {
    key: [u8; 32],
    entry: Entry,
}

/// Whose bytes hold an account nonce.
enum Holder {
    /// A transaction that may still be included.
    Waiting,
    /// One that was seen in a block.
    Landed,
}

/// What this process knows of the settler's transactions.
#[derive(Default)]
pub(crate) struct Memory {
    /// The transactions that may still be included, by invoice key.
    entries: HashMap<[u8; 32], Entry>,
    /// Those seen in a block, by account nonce: the newest [`LANDED_KEPT`].
    landed: BTreeMap<u64, Landed>,
    /// Every account nonce below this one had a receipt for a transaction that is no longer kept.
    forgotten_below: u64,
    /// Invoices whose handed-in record was refused. Nothing is signed for them in this process.
    unknown: HashSet<[u8; 32]>,
}

/// Rule F8: the entries hold nonce hashes and transaction ids.
impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory")
            .field("entries", &self.entries.len())
            .field("landed", &self.landed.len())
            .finish_non_exhaustive()
    }
}

impl Memory {
    /// Every account nonce below this one was seen used by one of our transactions.
    fn used_below(&self) -> u64 {
        let kept = self.landed.last_key_value();
        kept.map_or(self.forgotten_below, |(number, _)| {
            self.forgotten_below.max(number.saturating_add(1))
        })
    }

    /// Keeps a transaction that the node showed in a block. It was with the node a moment ago, so
    /// its bytes are not due again before the wait is over.
    fn land(&mut self, key: [u8; 32], mut entry: Entry) {
        entry.sent_at = Some(Instant::now());
        self.landed
            .insert(entry.terms.number, Landed { key, entry });
        while self.landed.len() > LANDED_KEPT {
            if let Some((oldest, _)) = self.landed.pop_first() {
                self.forgotten_below = self.forgotten_below.max(oldest.saturating_add(1));
            }
        }
    }

    /// Whether a transaction the node shows on this account nonce can be one of this process. Bytes
    /// that were never handed back were never sent, so what the node shows there is another's.
    fn ours(&self, number: u64) -> bool {
        let landed = self.landed.get(&number).map(|landed| &landed.entry);
        let mut waiting = self.entries.values();
        landed.is_some_and(|e| e.stored) || waiting.any(|e| e.stored && e.terms.number == number)
    }

    /// The newest transaction of the invoice that was seen in a block and whose account nonce the
    /// node's count in blocks no longer covers: the block is gone, or the node is behind. It may be
    /// included again, so it is the invoice's waiting transaction once more.
    fn revive(&mut self, key: [u8; 32], latest: u64) -> bool {
        let mut left = self.landed.range(latest..).rev();
        let Some(number) = left.find(|(_, l)| l.key == key).map(|(number, _)| *number) else {
            return false;
        };
        if let Some(landed) = self.landed.remove(&number) {
            // While it waits, the entry holds its own number; the numbers below it are no longer
            // known as used until it is seen in a block again.
            self.entries.insert(key, landed.entry);
        }
        true
    }
}

/// The bytes of ours that hold account nonce `number` go to the node again when they are due, and
/// only bytes that were handed back: a process that dies leaves no transaction that nobody knows.
/// The node's answer is dropped, since the call is another payout's. Says whose bytes hold the nonce.
async fn resend<N: Node>(node: &N, memory: &mut Memory, number: u64) -> Option<Holder> {
    let waiting = memory.entries.values_mut();
    // After a restart two records can name one account nonce. The one that was handed back goes.
    let waiting = waiting
        .filter(|e| e.terms.number == number)
        .max_by_key(|e| e.stored);
    let (entry, holder) = match waiting {
        Some(entry) => (entry, Holder::Waiting),
        None => (&mut memory.landed.get_mut(&number)?.entry, Holder::Landed),
    };
    if entry.stored && due(&mut entry.sent_at) {
        let _ = node.send(&entry.signed.raw).await;
    }
    Some(holder)
}

/// The record's terms and bytes, when they are those of `payout` signed by this node's key. The
/// transaction is built and signed again and compared whole, which covers the signer, the chain, the
/// contract, the payee, the amount and the account nonce at once. What was built is dropped. The gas
/// limit has no bound of its own on purpose: only bytes this key signed pass, and a later version
/// with another limit must still know its old records.
fn proven<N: Node>(node: &N, payout: &Order, attempt: &Attempt) -> Option<Entry> {
    let (head, raw) = attempt.record.split_at_checked(RECORD_HEAD)?;
    let word = |at: usize| Some(u64::from_be_bytes(head.get(at..at + 8)?.try_into().ok()?));
    let terms = Terms {
        number: word(1)?,
        gas_price: word(9)?,
        gas_limit: word(17)?,
    };
    if head[0] != RECORD_VERSION || !priced(terms.gas_price) {
        return None;
    }
    let built = node.sign(payout, terms).ok()?;
    if built.raw != raw || built.hash != attempt.tx {
        return None;
    }
    Some(Entry {
        payout: payout.clone(),
        terms,
        signed: SignedTx {
            raw: raw.to_vec(),
            hash: attempt.tx,
        },
        stored: true,
        sent_at: None,
    })
}

/// A price this module signs at, or sends bytes signed at.
const fn priced(gas_price: u64) -> bool {
    gas_price != 0 && gas_price <= MAX_GAS_PRICE
}

/// Both counts, or [`SettleError::Counts`] when they do not fit each other.
async fn counts<N: Node>(node: &N) -> Result<Counts, SettleError> {
    let counts = node.counts().await?;
    if counts.pending < counts.latest {
        return Err(SettleError::Counts);
    }
    Ok(counts)
}

/// What a final block says of one of our transactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// It may still be included.
    Open,
    /// The node shows it in a block that is not final.
    NotFinal,
    /// It is in a final block.
    Landed(Receipt),
    /// Its account nonce is used in a final block, and the node shows no receipt of it. The contract
    /// does not know the invoice there, so this one did not pay it.
    Displaced,
    /// The same, but the contract holds a payment of the invoice there. The payment may be this
    /// transaction, from a node that is late with its receipt, so it is not called displaced.
    Paid,
}

/// The one place that says what became of the transaction `tx` of ours, with the account nonce `number`,
/// for the invoice of `key`. Every read of the state is at `block`.
async fn fate<N: Node>(
    node: &N,
    block: &FinalBlock,
    key: &[u8; 32],
    number: u64,
    tx: [u8; 32],
) -> Result<Fate, SettleError> {
    let used = node.used_at(block).await?;
    let receipt = node.receipt(tx).await?;
    if number >= used {
        return Ok(receipt.map_or(Fate::Open, |_| Fate::NotFinal));
    }
    match receipt {
        Some(receipt) if receipt.height <= block.height => Ok(Fate::Landed(receipt)),
        // The node contradicts itself: the account nonce is used below, by this one or not.
        Some(_) => Ok(Fate::NotFinal),
        None if node.payment_at(block, key).await? == [0; 32] => Ok(Fate::Displaced),
        None => Ok(Fate::Paid),
    }
}

/// Counts that do not fit are a wait; no counts are no answer.
fn unread(error: SettleError) -> Reason<SettleError> {
    match error {
        SettleError::Counts => Reason::Wait(error),
        _ => Reason::NoAnswer(error),
    }
}

const fn unknown() -> NotSent<SettleError> {
    NotSent {
        earlier: Earlier::Unknown,
        reason: Reason::Refused(SettleError::Record),
    }
}

/// Pays `payout`, whose invoice key is `key`, under the rules at the top of this file. The lock is
/// held for the whole call, so each payout reads its own account nonce.
pub(crate) async fn settle<N: Node>(
    node: &N,
    memory: &Mutex<Memory>,
    key: [u8; 32],
    payout: &Order,
    earlier: Option<&Attempt>,
) -> Answer {
    let mut memory = memory.lock().await;
    // The memory wins: it is newer than anything the caller stored.
    if !memory.entries.contains_key(&key) {
        match earlier.map(|attempt| proven(node, payout, attempt)) {
            Some(Some(entry)) => {
                memory.unknown.remove(&key);
                memory.entries.insert(key, entry);
            }
            Some(None) => {
                memory.unknown.insert(key);
                return Err(unknown());
            }
            None if memory.unknown.contains(&key) => return Err(unknown()),
            None => return first(node, &mut memory, key, payout).await,
        }
    }
    again(node, &mut memory, key, payout, earlier).await
}

/// The payout has a transaction. While it may be included, every answer is that transaction.
async fn again<N: Node>(
    node: &N,
    memory: &mut Memory,
    key: [u8; 32],
    payout: &Order,
    handed_in: Option<&Attempt>,
) -> Answer {
    let Some(entry) = memory.entries.get_mut(&key) else {
        return Err(unknown());
    };
    // The key covers the nonce hash and the chain, not the payee or the amount.
    if entry.payout != *payout {
        return Err(unknown());
    }
    let attempt = entry.attempt();
    if handed_in == Some(&attempt) {
        entry.stored = true;
    }
    let number = entry.terms.number;
    let hash = entry.signed.hash;
    let live = |note| {
        let (attempt, note) = (attempt.clone(), Some(note));
        Ok(Sent { attempt, note })
    };
    let block = match node.final_block().await {
        Ok(block) => block,
        Err(error) => return live(error),
    };
    let counts = match self::counts(node).await {
        Ok(counts) => counts,
        Err(error) => return live(error),
    };
    // Nothing is signed in a call that finds an end: the caller asks the contract and comes back after
    // its wait.
    let ended = |earlier| {
        Err(NotSent {
            earlier,
            reason: Reason::AskContract,
        })
    };
    match fate(node, &block, &key, number, hash).await {
        Err(error) => return live(error),
        Ok(Fate::Landed(receipt)) => {
            if let Some(entry) = memory.entries.remove(&key) {
                memory.land(key, entry);
            }
            return ended(Earlier::Landed(receipt));
        }
        Ok(Fate::Displaced) => {
            memory.entries.remove(&key);
            return ended(Earlier::CannotLand);
        }
        Ok(Fate::Paid) => {
            memory.entries.remove(&key);
            return ended(Earlier::Unknown);
        }
        Ok(Fate::NotFinal) => return live(SettleError::NotFinal),
        // Another transaction has the account nonce for now. Its block can still be replaced.
        Ok(Fate::Open) if number < counts.latest => return live(SettleError::NotFinal),
        Ok(Fate::Open) => {}
    }
    let mut note = None;
    if number > counts.pending {
        // An account nonce below this one is free again. What this process has for it goes out,
        // or this transaction would wait for a new payout to do that.
        resend(node, memory, counts.pending).await;
        note = Some(SettleError::AbovePending);
    }
    let Some(entry) = memory.entries.get_mut(&key) else {
        return Ok(Sent { attempt, note });
    };
    // Bytes the caller has not stored stay here: a process that dies now leaves no transaction
    // that nobody knows.
    if entry.stored && due(&mut entry.sent_at) {
        if let Err(error) = node.send(&entry.signed.raw).await {
            note = Some(error);
        }
    }
    Ok(Sent { attempt, note })
}

/// The payout has no transaction that may be included. Signs one and sends nothing.
async fn first<N: Node>(node: &N, memory: &mut Memory, key: [u8; 32], payout: &Order) -> Answer {
    let not = |reason| {
        Err(NotSent {
            earlier: Earlier::None,
            reason,
        })
    };
    let before = match counts(node).await {
        Ok(counts) => counts,
        Err(error) => return not(unread(error)),
    };
    // The block of this invoice's transaction is gone, or the node is behind. Either way it may be
    // included, and a second signature would stand beside it.
    if memory.revive(key, before.latest) {
        return again(node, memory, key, payout, None).await;
    }
    match resend(node, memory, before.pending).await {
        // The node has lost a transaction of ours, or has not been given it yet. Nothing
        // is signed past it.
        Some(Holder::Waiting) => return not(Reason::Wait(SettleError::NumberHeld)),
        // The node is behind, or the block of one of our transactions was replaced. In the second
        // case the same bytes put it back; in the first the node refuses them.
        Some(Holder::Landed) => return not(Reason::Wait(SettleError::Counts)),
        None if before.pending < memory.used_below() => {
            return not(Reason::Wait(SettleError::NumberLost));
        }
        None => {}
    }
    let between = before.pending - before.latest;
    let known = memory.entries.len().saturating_add(memory.landed.len());
    let all_ours = usize::try_from(between).is_ok_and(|n| n <= known)
        && (before.latest..before.pending).all(|number| memory.ours(number));
    if !all_ours {
        return not(Reason::Wait(SettleError::OtherSender));
    }
    // A payout the contract would refuse is found here, before it costs gas.
    if let Err(error) = node.try_out(payout).await {
        return not(match error {
            SettleError::Refused("AlreadySettled") => Reason::AskContract,
            SettleError::Refused(_) | SettleError::FloatTooLow(_) => Reason::Refused(error),
            SettleError::Rpc(ref rpc) if rpc.is_revert() => Reason::Refused(error),
            _ => Reason::NoAnswer(error),
        });
    }
    let asked = match node.gas_price().await {
        Ok(price) => price,
        Err(error) => return not(Reason::NoAnswer(error)),
    };
    // At price 0 the node is not one to follow at all.
    if !priced(asked) {
        return not(Reason::Refused(SettleError::GasPrice(asked)));
    }
    // One wrong answer does not get a signature: both counts are read again and must not have
    // moved. This stops a slip of the node, not a node that repeats it.
    match counts(node).await {
        Ok(after) if after == before => {}
        Ok(_) => return not(Reason::Wait(SettleError::Counts)),
        Err(error) => return not(unread(error)),
    }
    let terms = Terms {
        number: before.pending,
        gas_price: asked.max(MIN_GAS_PRICE),
        gas_limit: GAS_LIMIT,
    };
    let signed = match node.sign(payout, terms) {
        Ok(signed) => signed,
        Err(error) => return not(Reason::Refused(error)),
    };
    // Recorded and not sent: the bytes go out in the call that hands this attempt back.
    let entry = Entry {
        payout: payout.clone(),
        terms,
        signed,
        stored: false,
        sent_at: None,
    };
    let attempt = entry.attempt();
    memory.entries.insert(key, entry);
    Ok(Sent {
        attempt,
        note: None,
    })
}

/// What the contract stores for the invoice of `payout`, whose invoice key is `key`, in the newest final
/// block. "Not paid" changes nothing here: the transaction may still be included. When the invoice is
/// paid, to whomever, its transaction is let go once [`fate`] says the same block has its end, or when
/// the caller never handed it in, since then nobody has its bytes. Until then it goes on holding its
/// account nonce. The node is asked without the lock, so a slow node does not hold the payouts for an
/// answer that is already known.
pub(crate) async fn is_settled<N: Node>(
    node: &N,
    memory: &Mutex<Memory>,
    key: &[u8; 32],
    payout: &Order,
) -> Result<PayoutState, SettleError> {
    let block = node.final_block().await?;
    let paid = node.payment_at(&block, key).await?;
    let state = payout_state(&paid, &payout.payee, payout.amount);
    if state == PayoutState::NotPaid {
        return Ok(state);
    }
    let known = |memory: &Memory| {
        let entry = memory.entries.get(key);
        entry.map(|e| (e.terms.number, e.signed.hash))
    };
    let Some((number, hash)) = known(&*memory.lock().await) else {
        return Ok(state);
    };
    let fate = fate(node, &block, key, number, hash).await;
    let mut memory = memory.lock().await;
    // A call of `settle` may have dealt with the entry in between.
    let Some(entry) = memory.entries.get(key).filter(|e| e.signed.hash == hash) else {
        return Ok(state);
    };
    let is_over = matches!(fate, Ok(Fate::Displaced | Fate::Paid)) || !entry.stored;
    let landed = matches!(fate, Ok(Fate::Landed(_)));
    if landed || is_over {
        if let Some(entry) = memory.entries.remove(key) {
            if landed {
                memory.land(*key, entry);
            }
        }
    }
    Ok(state)
}

#[cfg(test)]
#[cfg(feature = "fake")]
mod tests {
    use pay_core::settlement::Settlement;

    use super::*;
    use crate::fake::FakeSettlement;
    use crate::ChainId;

    fn node() -> (FakeSettlement, Order) {
        let chain = ChainId::new(pay_core::params::LOCAL_CHAIN_ID).unwrap();
        let contract = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
        let node = FakeSettlement::new(chain, contract.parse().unwrap(), 1);
        let payout = Payout {
            deployment: node.deployment().to_owned(),
            nonce_hash: node.nonce_hash("nonce"),
            payee: "0x00000000000000000000000000000000000A11cE"
                .parse()
                .unwrap(),
            amount: "1".parse().unwrap(),
        };
        (node, payout)
    }

    /// A record whose bytes agree with its head, as this module would write it at that price.
    fn record(node: &FakeSettlement, payout: &Order, gas_price: u64) -> Attempt {
        let terms = Terms {
            number: 3,
            gas_price,
            gas_limit: GAS_LIMIT,
        };
        let entry = Entry {
            payout: payout.clone(),
            terms,
            signed: node.sign(payout, terms).unwrap(),
            stored: false,
            sent_at: None,
        };
        entry.attempt()
    }

    /// The price bound of a record is its own check: the bytes of these records are the ones the
    /// key signs for their head, so only the price can refuse them.
    #[test]
    fn a_record_is_proven_only_at_a_price_this_module_signs_at() {
        let (node, payout) = node();
        let prices = [
            (0, false),
            (1, true),
            (MAX_GAS_PRICE, true),
            (MAX_GAS_PRICE + 1, false),
            (u64::MAX, false),
        ];
        for (price, known) in prices {
            let attempt = record(&node, &payout, price);
            let proven = proven(&node, &payout, &attempt);
            assert_eq!(proven.is_some(), known, "{price}");
            // A record the caller handed in is one it has stored.
            assert!(proven.is_none_or(|entry| entry.stored && entry.terms.number == 3));
        }
    }

    /// Only the newest transactions seen in a block are kept; of the older ones the number stays.
    #[test]
    fn the_used_account_nonces_never_go_down_when_old_transactions_are_dropped() {
        let (node, payout) = node();
        let mut memory = Memory::default();
        assert_eq!(memory.used_below(), 0);
        let terms = |number| Terms {
            number,
            gas_price: MIN_GAS_PRICE,
            gas_limit: GAS_LIMIT,
        };
        let entry = |number| Entry {
            payout: payout.clone(),
            terms: terms(number),
            signed: node.sign(&payout, terms(number)).unwrap(),
            stored: true,
            sent_at: None,
        };
        for number in 0..300 {
            memory.land([0; 32], entry(number));
            assert_eq!(memory.used_below(), number + 1);
        }
        assert_eq!((memory.landed.len(), memory.forgotten_below), (256, 44));
        assert!(!memory.ours(43) && memory.ours(44) && memory.ours(299) && !memory.ours(300));
        // One that is seen late does not lower the count.
        memory.land([0; 32], entry(7));
        assert_eq!((memory.used_below(), memory.landed.len()), (300, 256));
        assert!(memory.forgotten_below >= 44);

        // Rule F8: the memory prints how much it holds and nothing of it.
        let printed = format!("{memory:?}");
        assert!(printed.contains("landed: 256"), "{printed}");
        assert!(
            !printed.contains("signed") && !printed.contains("raw"),
            "{printed}"
        );
    }
}
