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
mod rpc;
mod tx;
mod types;

use std::time::Duration;

use pay_core::params::SettlementParams;
use pay_core::secrets::Secret;
use pay_core::settlement::{Payout, PayoutOf, PayoutState, PayoutTxId, Receipt, Settlement};
use tokio::sync::Mutex;

pub use abi::{invoice_key, nonce_hash, payment_hash};
pub use key::KeyError;
pub use rpc::RpcError;
pub use types::{Address, AddressError, AmountError, ChainId, ChainNotAllowed, TokenAmount};

use key::SettlerKey;
use rpc::RpcClient;
use tx::LegacyTx;

/// For one whole request to the node.
const DEADLINE: Duration = Duration::from_secs(20);
/// Above the cost of a merchant's first payout of a day, the dearest one: `tests/anvil.rs` measures it.
const GAS_LIMIT: u64 = 200_000;
/// 20 gwei. A node that asks for more is refused, so it cannot spend the settler's coins on fees.
const MAX_GAS_PRICE: u64 = 20_000_000_000;

/// Pays through one `Settlement` contract with one settler key. One adapter per key: the account nonce
/// is the node's count. A transaction that stays pending is not replaced with a higher gas price, and
/// those sent after it wait for it.
#[derive(Debug)]
pub struct BscSettlement {
    rpc: RpcClient,
    key: SettlerKey,
    chain: ChainId,
    contract: Address,
    deployment: String,
    /// Held from the trial until the transaction is sent, so each payout reads its own account nonce.
    sending: Mutex<()>,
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

/// Why a call failed. None of these means that nothing was sent: ask
/// [`Settlement::is_settled`].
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
        let rpc = RpcClient::new(url, DEADLINE)?;
        let chain = ChainId::new(params.chain_id)?;
        let contract = params.contract.and_then(Address::from_bytes);
        let contract = contract.ok_or(ConnectError::NoContract)?;
        let configured = params.token.and_then(Address::from_bytes);
        let configured = configured.ok_or(ConnectError::NoToken)?;

        let node = rpc.chain_id().await?;
        if node != chain.get() {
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
            sending: Mutex::new(()),
        })
    }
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

/// Reads what the contract stores for the invoice of `payout`.
fn payout_state(paid: &[u8; 32], payout: &Payout<Address, TokenAmount>) -> PayoutState {
    if *paid == [0; 32] {
        PayoutState::NotPaid
    } else if *paid == payment_hash(&payout.payee, payout.amount) {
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

    async fn settle(&self, payout: &PayoutOf<Self>) -> Result<PayoutTxId, SettleError> {
        own(&self.deployment, payout)?;
        let data = abi::settle(&payout.nonce_hash, self.chain, &payout.payee, payout.amount);
        let _sending = self.sending.lock().await;
        // A payout the contract would refuse is found here, before it costs gas.
        let settler = self.key.address();
        let tried = self.rpc.try_out(settler, self.contract, GAS_LIMIT, &data);
        tried.await.map_err(|e| refusal(e, self.contract))?;
        let gas_price = self.rpc.gas_price().await?;
        // At price 0 the transaction could wait forever, and hold those after it.
        if gas_price == 0 || gas_price > MAX_GAS_PRICE {
            return Err(SettleError::GasPrice(gas_price));
        }
        let tx = LegacyTx {
            nonce: self.rpc.next_nonce(settler).await?,
            gas_price: gas_price.into(),
            gas_limit: GAS_LIMIT,
            to: self.contract,
            value: 0,
            data,
        };
        let signed = tx.sign(self.chain, &self.key)?;
        // The id follows from the signed bytes; the node's answer is not needed for it.
        self.rpc.send_raw(&signed.raw).await?;
        Ok(signed.hash)
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, SettleError> {
        own(&self.deployment, payout)?;
        let key = self.invoice_key(&payout.nonce_hash);
        let answer = self.rpc.read(self.contract, &abi::payment_of(&key)).await?;
        let paid = abi::word(&answer).ok_or(SettleError::Answer)?;
        Ok(payout_state(&paid, payout))
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        Ok(self.rpc.receipt(tx).await?)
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
