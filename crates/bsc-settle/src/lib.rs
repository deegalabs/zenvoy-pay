//! Settlement adapter for BSC testnet: the one crate of the workspace that holds EVM code
//! (ADR-0001). The code is EVM-generic; `crates/README.md` says what another EVM chain needs.

// `cargo test` turns the feature on for every crate that it builds, the facilitator's binary too.
#[cfg(all(feature = "fake", not(debug_assertions)))]
compile_error!(
    "the feature `fake` is for tests: build a release without it and without test targets"
);

mod abi;
#[cfg(feature = "fake")]
pub mod fake;
mod hash;
mod key;
mod payouts;
mod rpc;
mod sent;
mod tx;
mod types;

use std::time::Duration;

use pay_core::params::SettlementParams;
use pay_core::secrets::Secret;
use pay_core::settlement::{
    Attempt, Earlier, NotSent, Payout, PayoutOf, PayoutState, PayoutTxId, Reason, Receipt, Settled,
    Settlement,
};
use tokio::sync::Mutex;

pub use abi::{invoice_key, nonce_hash, payment_hash};
pub use key::KeyError;
pub use payouts::{transaction_id, PaidIn, PayoutEvent, Payouts, ReadError};
pub use rpc::RpcError;
pub use types::{Address, AddressError, AmountError, ChainId, ChainNotAllowed, TokenAmount};

use key::SettlerKey;
use rpc::{FinalBlock, RpcClient};
use sent::{Counts, Memory, Terms, GAS_LIMIT, MAX_GAS_PRICE};
use tx::{LegacyTx, SignedTx};

/// For one whole request to the node.
const DEADLINE: Duration = Duration::from_secs(20);
/// Pays through one `Settlement` contract with one settler key. One adapter per key: the account nonce
/// is the node's count, and a payout is refused while the counts show a transaction that this adapter
/// did not record. A transaction that stays pending is not replaced with a higher gas price, and
/// those sent after it wait for it. `sent.rs` holds the rules.
#[derive(Debug)]
pub struct BscSettlement {
    rpc: RpcClient,
    key: SettlerKey,
    chain: ChainId,
    contract: Address,
    deployment: String,
    /// Held for a whole payout, so each one reads its own account nonce.
    sent: Mutex<Memory>,
}

/// Why the adapter did not start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error("settler key: {0}")]
    Key(#[from] KeyError),
    #[error(transparent)]
    ChainNotAllowed(#[from] ChainNotAllowed),
    #[error("no settlement contract is configured for this network")]
    NoContract,
    #[error("no payout token is configured for this network")]
    NoToken,
    #[error("BSC node: {0}")]
    Rpc(#[from] RpcError),
    #[error("the node is on chain {node}, not on chain {expected}")]
    WrongChain { expected: u64, node: u64 },
    #[error("{0} does not answer as the settlement contract")]
    NotTheContract(Address),
    #[error("the settler key is the key of the contract's owner, {0}; they must be two keys")]
    SettlerIsOwner(Address),
    #[error("the settler key is for {key}, but the contract's settler is {contract}")]
    NotTheSettler { key: Address, contract: Address },
    #[error("the configured token is {configured}, but the contract pays in {contract}")]
    WrongToken {
        configured: Address,
        contract: Address,
    },
}

/// Why a call failed, or why a transaction waits. None of these says that an earlier call sent
/// nothing: ask [`Settlement::is_settled`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettleError {
    #[error("the payout belongs to {payout}, and this adapter pays through {adapter}")]
    OtherDeployment { payout: String, adapter: String },
    #[error("the contract refuses the payout: {0}")]
    Refused(&'static str),
    /// Tokens sent to the contract cannot be taken back, and the node alone says that they are needed.
    #[error("the contract {0} holds too few tokens for this payout: check its balance, then send it more")]
    FloatTooLow(Address),
    #[error("the node asks for a gas price of {0} wei, which is not from 1 to {MAX_GAS_PRICE}")]
    GasPrice(u64),
    #[error("signing: {0}")]
    Key(#[from] KeyError),
    #[error("BSC node: {0}")]
    Rpc(#[from] RpcError),
    #[error("the contract's answer is not one 32-byte word")]
    Answer,
    #[error("the node's transaction counts for the settler do not fit each other or what was read before")]
    Counts,
    #[error("the settler has a transaction that this process did not send: another process uses the key, or the node is wrong")]
    OtherSender,
    #[error("the next account nonce is held by an earlier payout's transaction that the node does not have: it was not handed back yet, or it is sent again at most once in 30 s")]
    NumberHeld,
    #[error("the node's count is at an account nonce this process saw used, and it does not have that transaction; nothing is signed there. Handing in the stored attempt of that transaction may end this; if that does not help and the node does not catch up, a restart does")]
    NumberLost,
    #[error("the transaction's account nonce is above the node's count; it cannot be included before the nonces below it are used")]
    AbovePending,
    #[error("the transaction's account nonce is used in a block that is not final yet, so nothing is sent or signed")]
    NotFinal,
    #[error("the stored record of the earlier transaction is not of this payout and this key")]
    Record,
}

impl BscSettlement {
    /// The only way to get an adapter, so its checks cannot be skipped: the node is on the
    /// configured chain, the key is the contract's settler and not its owner, and the contract pays in
    /// the configured token.
    pub async fn connect(
        params: &SettlementParams,
        rpc_url: &Secret,
        settler_key: &Secret,
    ) -> Result<Self, ConnectError> {
        let key = SettlerKey::from_secret(settler_key)?;
        let url = std::str::from_utf8(rpc_url.expose()).map_err(|_| RpcError::Url)?;
        let (rpc, chain, contract) = published(params, url)?;
        let configured = params.token.and_then(Address::from_bytes);
        let configured = configured.ok_or(ConnectError::NoToken)?;

        if let Some(node) = other_chain(&rpc, chain).await? {
            let expected = chain.get();
            return Err(ConnectError::WrongChain { expected, node });
        }
        let owner = address_at(&rpc, contract, &abi::OWNER).await?;
        let settler = address_at(&rpc, contract, &abi::SETTLER).await?;
        if owner == key.address() {
            return Err(ConnectError::SettlerIsOwner(owner));
        }
        if settler != key.address() {
            return Err(ConnectError::NotTheSettler {
                key: key.address(),
                contract: settler,
            });
        }
        let token = address_at(&rpc, contract, &abi::TOKEN).await?;
        if token != configured {
            return Err(ConnectError::WrongToken {
                configured,
                contract: token,
            });
        }
        Ok(Self {
            rpc,
            key,
            chain,
            contract,
            deployment: deployment(chain, contract),
            sent: Mutex::new(Memory::default()),
        })
    }
}

/// A client of the node at `url`, and the chain and the contract that `params` names. Nothing is asked.
fn published(
    params: &SettlementParams,
    url: &str,
) -> Result<(RpcClient, ChainId, Address), ConnectError> {
    let rpc = RpcClient::new(url, DEADLINE)?;
    let chain = ChainId::new(params.chain_id)?;
    let contract = params.contract.and_then(Address::from_bytes);
    Ok((rpc, chain, contract.ok_or(ConnectError::NoContract)?))
}

/// The chain that the node is on, when it is not `expected`.
async fn other_chain(rpc: &RpcClient, expected: ChainId) -> Result<Option<u64>, RpcError> {
    let node = rpc.chain_id().await?;
    Ok((node != expected.get()).then_some(node))
}

/// What the contract stores for an invoice key in `block`. `None` when the answer is not one word.
async fn payment_at(
    rpc: &RpcClient,
    contract: Address,
    block: &FinalBlock,
    key: &[u8; 32],
) -> Result<Option<[u8; 32]>, RpcError> {
    let answer = rpc.read_at(contract, &abi::payment_of(key), block).await?;
    Ok(abi::word(&answer))
}

/// The account form of CAIP-10.
fn deployment(chain: ChainId, contract: Address) -> String {
    format!("eip155:{chain}:{contract}")
}

fn own(adapter: &str, payout: &Payout<Address, TokenAmount>) -> Result<(), SettleError> {
    if payout.deployment == adapter {
        return Ok(());
    }
    Err(SettleError::OtherDeployment {
        payout: payout.deployment.clone(),
        adapter: adapter.to_owned(),
    })
}

/// Reads what the contract stores for an invoice that asks for `amount` to `payee`.
fn payout_state(paid: &[u8; 32], payee: &Address, amount: TokenAmount) -> PayoutState {
    if *paid == [0; 32] {
        PayoutState::NotPaid
    } else if *paid == payment_hash(payee, amount) {
        PayoutState::PaidAsAsked
    } else {
        PayoutState::PaidOtherwise
    }
}

async fn address_at(
    rpc: &RpcClient,
    contract: Address,
    call: &[u8],
) -> Result<Address, ConnectError> {
    let answer = rpc.read(contract, call).await.map_err(|error| {
        if error.is_revert() {
            ConnectError::NotTheContract(contract)
        } else {
            error.into()
        }
    })?;
    abi::word(&answer)
        .and_then(|word| abi::word_address(&word))
        .ok_or(ConnectError::NotTheContract(contract))
}

impl Settlement for BscSettlement {
    type Payee = Address;
    type Amount = TokenAmount;
    type Error = SettleError;

    /// `eip155:<chain id>:<contract>`
    fn deployment(&self) -> &str {
        &self.deployment
    }

    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        nonce_hash(nonce)
    }

    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32] {
        invoice_key(nonce_hash, self.chain)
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
        sent::is_settled(self, &self.sent, &key, payout).await
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        Ok(self.rpc.receipt(tx).await?)
    }
}

/// Nothing was asked of the node. An attempt that was handed in was not looked at, so nothing is
/// known of it: it may still be included where it was sent.
fn refused(error: SettleError, earlier: Option<&Attempt>) -> NotSent<SettleError> {
    NotSent {
        earlier: earlier.map_or(Earlier::None, |_| Earlier::Unknown),
        reason: Reason::Refused(error),
    }
}

/// The node's answer to bytes it already holds, which is what a resend is for.
fn already_known(error: &RpcError) -> bool {
    matches!(error, RpcError::Node { reason, .. } if *reason == "already known")
}

impl sent::Node for BscSettlement {
    async fn final_block(&self) -> Result<FinalBlock, SettleError> {
        Ok(self.rpc.final_block().await?)
    }

    async fn used_at(&self, block: &FinalBlock) -> Result<u64, SettleError> {
        Ok(self.rpc.nonce_at(self.key.address(), block).await?)
    }

    async fn payment_at(
        &self,
        block: &FinalBlock,
        key: &[u8; 32],
    ) -> Result<[u8; 32], SettleError> {
        let paid = payment_at(&self.rpc, self.contract, block, key).await?;
        paid.ok_or(SettleError::Answer)
    }

    async fn counts(&self) -> Result<Counts, SettleError> {
        let settler = self.key.address();
        Ok(Counts {
            latest: self.rpc.latest_nonce(settler).await?,
            pending: self.rpc.next_nonce(settler).await?,
        })
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        Ok(self.rpc.receipt(tx).await?)
    }

    /// The trial runs as the settler, or the contract would refuse it.
    async fn try_out(&self, payout: &PayoutOf<Self>) -> Result<(), SettleError> {
        let data = abi::settle(&payout.nonce_hash, self.chain, &payout.payee, payout.amount);
        let tried = self
            .rpc
            .try_out(self.key.address(), self.contract, GAS_LIMIT, &data);
        tried.await.map_err(|e| refusal(e, self.contract))
    }

    async fn gas_price(&self) -> Result<u64, SettleError> {
        Ok(self.rpc.gas_price().await?)
    }

    fn sign(&self, payout: &PayoutOf<Self>, terms: Terms) -> Result<SignedTx, SettleError> {
        let tx = LegacyTx {
            nonce: terms.number,
            gas_price: terms.gas_price.into(),
            gas_limit: terms.gas_limit,
            to: self.contract,
            value: 0,
            data: abi::settle(&payout.nonce_hash, self.chain, &payout.payee, payout.amount),
        };
        Ok(tx.sign(self.chain, &self.key)?)
    }

    /// The id follows from the signed bytes; the node's answer is not needed for it.
    async fn send(&self, raw: &[u8]) -> Result<(), SettleError> {
        match self.rpc.send_raw(raw).await {
            Err(error) if !already_known(&error) => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// Names the error a payout reverted with, when this crate knows it.
fn refusal(error: RpcError, contract: Address) -> SettleError {
    let selector = match &error {
        RpcError::Node { selector, .. } => *selector,
        _ => None,
    };
    if selector == Some(abi::INSUFFICIENT_BALANCE) {
        return SettleError::FloatTooLow(contract);
    }
    match selector.and_then(abi::revert_name) {
        Some(name) => SettleError::Refused(name),
        None => error.into(),
    }
}
