//! Test keys, test transactions and test blocks. Everything here is made in the test: no key of a
//! real wallet, and transactions that are not valid on any network (no proof, no signature).

#![allow(dead_code)]

use std::convert::Infallible;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use orchard::builder::{Builder, BundleType};
use orchard::bundle::{Authorized, BundleVersion};
use orchard::primitives::redpallas::Signature;
use orchard::value::NoteValue;
use orchard::{Anchor, Proof};
use pay_core::datadir::DataDir;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use zcash_client_backend::data_api::chain::{error::Error as ChainError, BlockSource, ChainState};
use zcash_client_backend::data_api::AccountBirthday;
use zcash_client_backend::proto::compact_formats::{
    ChainMetadata, CompactBlock, CompactOrchardAction, CompactTx,
};
use zcash_keys::keys::{UnifiedAddressRequest, UnifiedFullViewingKey, UnifiedSpendingKey};
use zcash_primitives::block::BlockHash;
use zcash_primitives::transaction::{Authorized as TxAuthorized, TransactionData};
use zcash_protocol::consensus::{BlockHeight, BranchId, TEST_NETWORK};
use zcash_protocol::value::ZatBalance;
use zcash_watch::{ViewingKey, MEMO_BYTES, RECEIVER_BYTES};

/// A height at which the testnet has the pool payments are made in.
pub const HEIGHT: u32 = 4_200_000;

/// The text of the viewing key of a wallet made from `seed` in the test.
pub fn key_text(seed: u8) -> String {
    let spending =
        UnifiedSpendingKey::from_seed(&TEST_NETWORK, &[seed; 32], zip32::AccountId::ZERO).unwrap();
    spending
        .to_unified_full_viewing_key()
        .encode(&TEST_NETWORK)
        .unwrap()
}

fn orchard_key(seed: u8) -> orchard::keys::FullViewingKey {
    let spending =
        UnifiedSpendingKey::from_seed(&TEST_NETWORK, &[seed; 32], zip32::AccountId::ZERO).unwrap();
    let full = spending.to_unified_full_viewing_key();
    full.orchard().unwrap().clone()
}

pub fn key(seed: u8) -> ViewingKey {
    ViewingKey::from_text(key_text(seed).as_bytes()).unwrap()
}

/// The first position of the wallet at which the older shielded pool has an address, and the
/// first at which it has none.
pub fn positions_with_and_without_an_older_address(seed: u8) -> (u32, u32) {
    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(seed)).unwrap();
    let has = |position: u32| {
        full.address(position.into(), UnifiedAddressRequest::AllAvailableKeys)
            .is_ok()
    };
    let with = (0u32..256).find(|position| has(*position)).unwrap();
    let without = (0u32..256).find(|position| !has(*position)).unwrap();
    (with, without)
}

pub fn memo(text: &str) -> [u8; MEMO_BYTES] {
    let mut memo = [0u8; MEMO_BYTES];
    memo[..text.len()].copy_from_slice(text.as_bytes());
    memo
}

/// Which bundle of a transaction the outputs are put in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// The pool payments are made in.
    Paid,
    /// The older pool of the same address kind.
    Older,
}

pub struct Transfer {
    /// The seed of the test wallet the receiver belongs to.
    pub owner: u8,
    /// The seed of the test wallet that can read the output as one it sent, if any.
    pub sender: Option<u8>,
    pub receiver: [u8; RECEIVER_BYTES],
    pub value_zat: u64,
    pub memo: [u8; MEMO_BYTES],
}

/// A transaction as it would be made for these outputs, without what makes one valid.
pub struct TestTransaction {
    pub txid: [u8; 32],
    pub bytes: Vec<u8>,
    compact: Vec<CompactOrchardAction>,
    pool: Pool,
}

pub fn transaction(pool: Pool, transfers: &[Transfer]) -> TestTransaction {
    let version = match pool {
        Pool::Paid => BundleVersion::ironwood_v3(),
        Pool::Older => BundleVersion::orchard_v3(),
    };
    let mut builder = Builder::new(
        BundleType::DEFAULT,
        version,
        version.default_flags(),
        Anchor::empty_tree(),
    )
    .unwrap();
    for transfer in transfers {
        let recipient = orchard::Address::from_raw_address_bytes(&transfer.receiver).unwrap();
        let value = NoteValue::from_raw(transfer.value_zat);
        match pool {
            Pool::Paid => {
                let sender = transfer
                    .sender
                    .map(|seed| orchard_key(seed).to_ovk(orchard::keys::Scope::External));
                builder
                    .add_output(sender, recipient, value, transfer.memo)
                    .unwrap();
            }
            // The older pool takes an output only from the owner of its address.
            Pool::Older => builder
                .add_change_output(
                    orchard_key(transfer.owner),
                    None,
                    recipient,
                    value,
                    transfer.memo,
                )
                .unwrap(),
        }
    }
    let (bundle, _) = builder
        .build::<ZatBalance>(UnwrapErr(SysRng))
        .unwrap()
        .unwrap();
    let actions = bundle.actions().len();
    let bundle = bundle.map_authorization(
        &mut (),
        |_, _, _| Signature::from([0u8; 64]),
        |_, _| {
            Authorized::from_parts(
                Proof::new(vec![0u8; Proof::expected_proof_size(actions)]),
                Signature::from([0u8; 64]),
            )
        },
    );
    let compact = bundle.actions().iter().map(Into::into).collect();
    let (older, paid) = match pool {
        Pool::Paid => (None, Some(bundle)),
        Pool::Older => (Some(bundle), None),
    };
    let data: TransactionData<TxAuthorized> = TransactionData::from_parts_v6(
        BranchId::Nu6_3,
        0,
        BlockHeight::from_u32(0),
        None,
        None,
        older,
        paid,
    );
    let made = data.freeze().unwrap();
    let mut bytes = Vec::new();
    made.write(&mut bytes).unwrap();
    TestTransaction {
        txid: *made.txid().as_ref(),
        bytes,
        compact,
        pool,
    }
}

/// The state of an empty chain at the end of the block before `height`.
pub fn state_before(height: u32) -> ChainState {
    ChainState::empty(BlockHeight::from_u32(height - 1), BlockHash([1u8; 32]))
}

pub fn birthday(height: u32) -> AccountBirthday {
    AccountBirthday::from_parts(state_before(height), None)
}

pub struct Blocks(pub Vec<CompactBlock>);

impl BlockSource for Blocks {
    type Error = Infallible;

    fn with_blocks<F, W>(
        &self,
        from: Option<BlockHeight>,
        limit: Option<usize>,
        mut with_block: F,
    ) -> Result<(), ChainError<W, Infallible>>
    where
        F: FnMut(CompactBlock) -> Result<(), ChainError<W, Infallible>>,
    {
        let from = from.map_or(0, u64::from);
        for block in self
            .0
            .iter()
            .filter(|b| b.height >= from)
            .take(limit.unwrap_or(usize::MAX))
        {
            with_block(block.clone())?;
        }
        Ok(())
    }
}

/// The blocks from `first` on, one for each list of transactions, on an empty chain.
pub fn blocks(first: u32, contents: &[&[&TestTransaction]]) -> Blocks {
    let mut made = Vec::new();
    let (mut paid, mut older) = (0u32, 0u32);
    for (at, transactions) in contents.iter().enumerate() {
        let height = first + u32::try_from(at).unwrap();
        let mut vtx = Vec::new();
        for (index, transaction) in transactions.iter().enumerate() {
            let actions = transaction.compact.clone();
            let count = u32::try_from(actions.len()).unwrap();
            let mut compact = CompactTx {
                index: u64::try_from(index).unwrap() + 1,
                txid: transaction.txid.to_vec(),
                ..Default::default()
            };
            match transaction.pool {
                Pool::Paid => {
                    compact.ironwood_actions = actions;
                    paid += count;
                }
                Pool::Older => {
                    compact.actions = actions;
                    older += count;
                }
            }
            vtx.push(compact);
        }
        made.push(CompactBlock {
            height: u64::from(height),
            // The block before the first has the hash `state_before` gives it.
            hash: vec![u8::try_from(at).unwrap() + 2; 32],
            prev_hash: vec![u8::try_from(at).unwrap() + 1; 32],
            vtx,
            chain_metadata: Some(ChainMetadata {
                ironwood_commitment_tree_size: paid,
                orchard_commitment_tree_size: older,
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    Blocks(made)
}

/// A data directory as the service makes it.
pub fn data_dir() -> (tempfile::TempDir, Arc<DataDir>) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
    (tmp, dir)
}

pub fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

pub fn put(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
