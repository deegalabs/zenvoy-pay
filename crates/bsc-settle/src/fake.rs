//! The contract and its chain in memory, for tests of the caller. It refuses what the contract refuses,
//! in the same order: `tests/scenario/mod.rs` runs the same steps against both. It can also fail at the
//! moments a real node does.
//!
//! It leaves out what the types already exclude, a zero amount and another chain, and does not check
//! whom the owner registers. Its transactions do not hold the chain and the contract, as signed ones
//! do, so it takes a record that a fake of another deployment made. It decides what may be sent with
//! the adapter's own rules (`sent.rs`), over a chain that counts the settler's transactions as a node
//! does.
//!
//! Two fakes from [`FakeSettlement::new`] do not share their payouts. A test of a restart takes
//! [`FakeSettlement::restarted`]: the same chain, and an adapter that remembers nothing.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pay_core::settlement::{
    Attempt, Payout, PayoutOf, PayoutState, PayoutTxId, Receipt, Settled, Settlement,
};

use crate::hash::keccak256;
use crate::rpc::FinalBlock;
use crate::sent::{self, Counts, Memory, Node, Terms};
use crate::tx::SignedTx;
use crate::{
    already_known, deployment, invoice_key, nonce_hash, own, payment_hash, refused, Address,
    ChainId, RpcError, SettleError, TokenAmount,
};

/// How the next [`Settlement::settle`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The node is not reached, and nothing is sent.
    BeforeSending,
    /// The transaction reaches the node and the answer is lost.
    AfterSending,
    /// The node refuses the transaction and does not keep it.
    Refused,
    /// The node answers and then loses the transaction.
    Dropped,
    /// The node never answers the send, and the transaction does not reach it.
    Stalled,
}

/// What the node says when it refuses a transaction.
const fn refuses(reason: &'static str) -> RpcError {
    RpcError::Node {
        method: "eth_sendRawTransaction",
        code: -32000,
        reason,
        selector: None,
    }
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
    chain: Arc<Mutex<Chain>>,
    sent: tokio::sync::Mutex<Memory>,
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
    /// The settler's transactions in blocks: its next account nonce there.
    latest: u64,
    /// The node's pool, by account nonce.
    pool: BTreeMap<u64, (PayoutTxId, Order)>,
    outside: u64,
    gas_price: u64,
    wrong_counts: VecDeque<Counts>,
    mine_after_count: bool,
    holding: bool,
    refusing: bool,
    fault: Option<Fault>,
    read_fault: bool,
    false_receipt: bool,
    /// The next receipts the node has and does not show.
    hidden_receipts: usize,
    /// What the newest block changed, to take it back.
    before_block: Option<Box<Block>>,
    /// The state of the final block while it is held. Without it the newest block is final.
    held_final: Option<View>,
    /// The state of each block that was named final, by its hash.
    named_final: HashMap<[u8; 32], View>,
    no_final_block: bool,
    false_final_counts: VecDeque<u64>,
    calls: Vec<Call>,
}

/// The chain's state before a block.
struct Block {
    paid_today: u128,
    float: u128,
    payment_of: HashMap<[u8; 32], [u8; 32]>,
    receipts: HashMap<PayoutTxId, Receipt>,
    latest: u64,
    /// The transactions the block took from the pool, by account nonce.
    taken: Vec<(u64, (PayoutTxId, Order))>,
}

/// What a block holds, as far as the adapter reads it there.
#[derive(Clone, Default)]
struct View {
    height: u64,
    payment_of: HashMap<[u8; 32], [u8; 32]>,
    latest: u64,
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
            chain: Arc::new(Mutex::new(Chain {
                daily_cap,
                gas_price: sent::MIN_GAS_PRICE,
                ..Chain::default()
            })),
            sent: tokio::sync::Mutex::default(),
        }
    }

    /// The adapter of a new process on the same chain: it knows no transaction of this one.
    pub fn restarted(&self) -> Self {
        Self {
            chain_id: self.chain_id,
            contract: self.contract,
            deployment: self.deployment.clone(),
            chain: Arc::clone(&self.chain),
            sent: tokio::sync::Mutex::default(),
        }
    }

    /// What the node answers for its gas price, in wei.
    pub fn set_gas_price(&self, wei: u64) {
        self.chain().gas_price = wei;
    }

    /// The node answers the next `times` reads of the settler's two counts with these.
    pub fn answer_counts(&self, latest: u64, pending: u64, times: usize) {
        let wrong = Counts { latest, pending };
        self.chain().wrong_counts.extend([wrong].repeat(times));
    }

    /// The present block stays the final one until [`Self::finalize`], whatever comes after it.
    pub fn hold_finality(&self) {
        let mut chain = self.chain();
        chain.held_final = Some(chain.view());
    }

    /// Every block is final from now on.
    pub fn finalize(&self) {
        self.chain().held_final = None;
    }

    /// From now on the node names no final block, or names one again.
    pub fn name_no_final_block(&self, none: bool) {
        self.chain().no_final_block = none;
    }

    /// The node answers the next `times` reads of the settler's count in a final block with this one.
    pub fn answer_final_counts(&self, count: u64, times: usize) {
        self.chain()
            .false_final_counts
            .extend([count].repeat(times));
    }

    /// The node does not show the next `count` receipts it is asked for and has, as one that is late.
    pub fn hide_receipts(&self, count: usize) {
        self.chain().hidden_receipts = count;
    }

    /// A block arrives right after the node's next answer for the settler's counts.
    pub fn mine_after_next_count(&self) {
        self.chain().mine_after_count = true;
    }

    /// From now on the node refuses every transaction, or takes them again.
    pub fn refuse_sends(&self, refuse: bool) {
        self.chain().refusing = refuse;
    }

    /// The node answers the next question for a receipt it does not have with one that says the
    /// transaction succeeded.
    pub fn answer_a_false_receipt(&self) {
        self.chain().false_receipt = true;
    }

    /// The newest block is replaced by an empty one, and its transactions do not come back to the
    /// node's pool.
    pub fn replace_block(&self) {
        self.chain().take_block_back();
    }

    /// The newest block is replaced by an empty one, and its transactions wait in the node's pool
    /// again, as a node does with the transactions of a block it leaves. The node holds what waits
    /// until [`Self::mine`].
    pub fn reorg_block(&self) {
        let mut chain = self.chain();
        chain.holding = true;
        let taken = chain.take_block_back();
        chain.pool.extend(taken);
    }

    /// The node loses every transaction that waits.
    pub fn drop_pool(&self) {
        self.chain().pool.clear();
    }

    /// A transaction of the settler's key that no adapter made, as a second process or a hand with
    /// the key sends it. It takes the next account nonce in a block of its own, and what waited on
    /// that nonce can never be included.
    pub fn use_number(&self) {
        let mut chain = self.chain();
        let number = chain.latest;
        let mut before = Box::new(chain.block());
        let waited = chain.pool.remove(&number);
        before.taken.extend(waited.map(|waited| (number, waited)));
        chain.latest += 1;
        chain.height += 1;
        chain.before_block = Some(before);
        if !chain.holding {
            chain.mine(self.contract);
        }
    }

    /// The payout sent from outside this adapter with the settler's key, on the next free account
    /// nonce. The adapter does not know its transaction.
    pub fn send_outside(&self, payout: &Payout<Address, TokenAmount>) -> PayoutTxId {
        let mut chain = self.chain();
        chain.outside += 1;
        let tx = keccak256(&[b"outside".as_slice(), &chain.outside.to_be_bytes()].concat());
        let order = Order {
            key: invoice_key(&payout.nonce_hash, self.chain_id),
            payee: payout.payee,
            amount: payout.amount,
        };
        let number = chain.counts().pending;
        chain.pool.insert(number, (tx, order));
        if !chain.holding {
            chain.mine(self.contract);
        }
        tx
    }

    /// How many transactions wait in the node's pool.
    pub fn waiting(&self) -> usize {
        self.chain().pool.len()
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

    /// The present state, to come back to.
    fn block(&self) -> Block {
        Block {
            paid_today: self.paid_today,
            float: self.float,
            payment_of: self.payment_of.clone(),
            receipts: self.receipts.clone(),
            latest: self.latest,
            taken: Vec::new(),
        }
    }

    fn view(&self) -> View {
        View {
            height: self.height,
            payment_of: self.payment_of.clone(),
            latest: self.latest,
        }
    }

    /// Undoes the newest block. The transactions it took from the pool, by account nonce.
    fn take_block_back(&mut self) -> Vec<(u64, (PayoutTxId, Order))> {
        let Some(before) = self.before_block.take() else {
            return Vec::new();
        };
        self.paid_today = before.paid_today;
        self.float = before.float;
        self.payment_of = before.payment_of;
        self.receipts = before.receipts;
        self.latest = before.latest;
        before.taken
    }

    /// One block with every waiting transaction whose account nonce is the next one, in that order.
    fn mine(&mut self, contract: Address) {
        let mut before = Box::new(self.block());
        self.height += 1;
        while let Some((tx, order)) = self.pool.remove(&self.latest) {
            before.taken.push((self.latest, (tx, order)));
            let receipt = Receipt {
                tx,
                height: self.height,
                succeeded: self.pay(&order, contract).is_ok(),
            };
            self.receipts.insert(tx, receipt);
            self.latest += 1;
        }
        self.before_block = Some(before);
    }

    fn counts(&self) -> Counts {
        let mut pending = self.latest;
        while self.pool.contains_key(&pending) {
            pending += 1;
        }
        Counts {
            latest: self.latest,
            pending,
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

    async fn settle(&self, payout: &PayoutOf<Self>, earlier: Option<&Attempt>) -> Settled<Self> {
        if let Err(error) = own(&self.deployment, payout) {
            return Err(refused(error, earlier));
        }
        let key = self.invoice_key(&payout.nonce_hash);
        sent::settle(self, &self.sent, key, payout, earlier).await
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, SettleError> {
        own(&self.deployment, payout)?;
        let key = self.invoice_key(&payout.nonce_hash);
        self.chain().read(Call::IsSettled(key))?;
        sent::is_settled(self, &self.sent, &key, payout).await
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        let mut chain = self.chain();
        chain.read(Call::Receipt(tx))?;
        let receipt = chain.receipts.get(&tx).copied();
        if receipt.is_none() && std::mem::take(&mut chain.false_receipt) {
            let (height, succeeded) = (chain.height, true);
            return Ok(Some(Receipt {
                tx,
                height,
                succeeded,
            }));
        }
        if receipt.is_some() && chain.hidden_receipts > 0 {
            chain.hidden_receipts -= 1;
            return Ok(None);
        }
        Ok(receipt)
    }
}

/// The bytes of a fake transaction: the terms, then the payout. The real ones are signed; these only
/// have to differ whenever a term or the payout differs.
const RAW_LEN: usize = 24 + 32 + 20 + 16;

impl FakeSettlement {
    fn order(&self, raw: &[u8]) -> Option<(u64, Payout<Address, TokenAmount>)> {
        if raw.len() != RAW_LEN {
            return None;
        }
        let number = u64::from_be_bytes(raw[..8].try_into().ok()?);
        let payout = Payout {
            deployment: self.deployment.clone(),
            nonce_hash: raw[24..56].try_into().ok()?,
            payee: Address::from_bytes(raw[56..76].try_into().ok()?)?,
            amount: TokenAmount::new(u128::from_be_bytes(raw[76..].try_into().ok()?))?,
        };
        Some((number, payout))
    }
}

impl FakeSettlement {
    /// The state of a block that this node named.
    fn at<T>(&self, block: &FinalBlock, read: impl FnOnce(&View) -> T) -> Result<T, SettleError> {
        let chain = self.chain();
        let view = chain.named_final.get(&block.hash);
        Ok(read(view.ok_or(RpcError::Malformed("fake"))?))
    }
}

impl Node for FakeSettlement {
    async fn final_block(&self) -> Result<FinalBlock, SettleError> {
        let mut chain = self.chain();
        if chain.no_final_block {
            return Err(RpcError::Malformed("fake").into());
        }
        let view = chain.held_final.clone().unwrap_or_else(|| chain.view());
        let named = u64::try_from(chain.named_final.len()).unwrap_or(u64::MAX);
        let hash = keccak256(&[b"final".as_slice(), &named.to_be_bytes()].concat());
        let height = view.height;
        chain.named_final.insert(hash, view);
        Ok(FinalBlock { height, hash })
    }

    async fn used_at(&self, block: &FinalBlock) -> Result<u64, SettleError> {
        let wrong = self.chain().false_final_counts.pop_front();
        let used = self.at(block, |view| view.latest)?;
        Ok(wrong.unwrap_or(used))
    }

    async fn payment_at(
        &self,
        block: &FinalBlock,
        key: &[u8; 32],
    ) -> Result<[u8; 32], SettleError> {
        self.at(block, |view| {
            view.payment_of.get(key).copied().unwrap_or_default()
        })
    }

    async fn counts(&self) -> Result<Counts, SettleError> {
        let mut chain = self.chain();
        if chain.fault == Some(Fault::BeforeSending) {
            chain.fault = None;
            return Err(RpcError::Connect.into());
        }
        let wrong = chain.wrong_counts.pop_front();
        let counts = wrong.unwrap_or_else(|| chain.counts());
        if std::mem::take(&mut chain.mine_after_count) {
            chain.mine(self.contract);
        }
        Ok(counts)
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        Settlement::receipt(self, tx).await
    }

    async fn try_out(&self, payout: &PayoutOf<Self>) -> Result<(), SettleError> {
        let order = Order {
            key: self.invoice_key(&payout.nonce_hash),
            payee: payout.payee,
            amount: payout.amount,
        };
        self.chain().check(&order, self.contract)
    }

    async fn gas_price(&self) -> Result<u64, SettleError> {
        Ok(self.chain().gas_price)
    }

    fn sign(&self, payout: &PayoutOf<Self>, terms: Terms) -> Result<SignedTx, SettleError> {
        let mut raw = Vec::with_capacity(RAW_LEN);
        raw.extend(terms.number.to_be_bytes());
        raw.extend(terms.gas_price.to_be_bytes());
        raw.extend(terms.gas_limit.to_be_bytes());
        raw.extend(payout.nonce_hash);
        raw.extend(payout.payee.as_bytes());
        raw.extend(payout.amount.units().to_be_bytes());
        let hash = keccak256(&raw);
        Ok(SignedTx { raw, hash })
    }

    async fn send(&self, raw: &[u8]) -> Result<(), SettleError> {
        let stalled = {
            let mut chain = self.chain();
            let stalled = chain.fault == Some(Fault::Stalled);
            if stalled {
                chain.fault = None;
            }
            stalled
        };
        if stalled {
            std::future::pending::<()>().await;
        }
        // As the real adapter: the node already holding the bytes is what a resend is for.
        match self.take(raw) {
            Err(SettleError::Rpc(error)) if already_known(&error) => Ok(()),
            other => other,
        }
    }
}

impl FakeSettlement {
    /// What the node does with a transaction it is given.
    fn take(&self, raw: &[u8]) -> Result<(), SettleError> {
        let mut chain = self.chain();
        let fault = chain.fault.take();
        if chain.refusing || fault == Some(Fault::Refused) {
            return Err(refuses("underpriced").into());
        }
        let (number, payout) = self.order(raw).ok_or(RpcError::Malformed("fake"))?;
        let order = Order {
            key: self.invoice_key(&payout.nonce_hash),
            payee: payout.payee,
            amount: payout.amount,
        };
        chain.calls.push(Call::Settle(payout));
        if fault == Some(Fault::Dropped) {
            return Ok(());
        }
        let tx = keccak256(raw);
        let known = chain.pool.get(&number).map(|(known, _)| *known);
        if number < chain.latest {
            return Err(refuses("nonce too low").into());
        }
        // Another transaction waits on the account nonce. A real node takes a replacement that pays
        // enough more; the adapter never sends one, so this node refuses them all.
        if known.is_some_and(|known| known != tx) {
            return Err(refuses("underpriced").into());
        }
        if known.is_some() && fault.is_none() {
            return Err(refuses("already known").into());
        }
        chain.pool.insert(number, (tx, order));
        if !chain.holding {
            chain.mine(self.contract);
        }
        match fault {
            Some(_) => Err(RpcError::Timeout.into()),
            None => Ok(()),
        }
    }
}
