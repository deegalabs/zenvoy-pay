//! The blocks of a sync: what a server is asked for, and what has to hold before the wallet sees
//! an answer.
//!
//! The hashes and the tree sizes are statements of the server. [`check`] shows that the blocks of
//! an answer are consistent with each other and with what the wallet holds. It does not show which
//! chain is the main one.

use std::convert::Infallible;
use std::future::Future;
use std::ops::RangeInclusive;

use prost::Message;
use zcash_client_backend::data_api::chain::{error::Error as ChainError, BlockSource, ChainState};
use zcash_client_backend::proto::compact_formats::CompactBlock;
use zcash_client_backend::proto::service::TreeState;
use zcash_protocol::consensus::BlockHeight;

use crate::source::{ChainSource, SourceError, TXID_BYTES};

/// The most blocks of one step: a wallet can be taken back below all of them.
pub const MAX_BLOCKS: u32 = 99;

/// The most bytes of the blocks of one step, as they are encoded on the wire: 32 MiB.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

/// The most blocks a wallet is taken back. The wallet library keeps what it needs to stop at a
/// given height for about 100 blocks; asked for a lower one, it can go back further than that.
pub const MAX_REWIND: u32 = 99;

const _: () = assert!(MAX_BLOCKS <= MAX_REWIND);

/// The length of a block hash.
pub const HASH_BYTES: usize = 32;

/// The length of a nullifier, of a note commitment and of an ephemeral key.
const FIELD_BYTES: usize = 32;

/// The length of the part of a note ciphertext that a compact block holds.
const COMPACT_CIPHERTEXT_BYTES: usize = 52;

/// The name a server gives the test network in a state of the chain.
const TEST_NETWORK_NAME: &str = "test";

/// A server asked for what a wallet scans. The answers are not checked: [`check`] and
/// [`crate::Wallet::prior`] do that. Every call ends within the deadline of the implementation.
pub trait BlockFeed: ChainSource {
    /// The blocks of these heights, lowest first. An answer of more than [`MAX_BYTES`] or of more
    /// blocks than were asked is dropped while it is read: [`SourceError::TooMuch`].
    fn blocks(
        &self,
        heights: RangeInclusive<u32>,
    ) -> impl Future<Output = Result<Vec<CompactBlock>, SourceError>> + Send;

    /// The state of the chain at the end of the block `height`.
    fn tree_state(
        &self,
        height: u32,
    ) -> impl Future<Output = Result<TreeState, SourceError>> + Send;

    /// The heights and the hashes of the blocks of these heights, lowest first. It is bounded as
    /// [`BlockFeed::blocks`] is.
    fn hashes(
        &self,
        heights: RangeInclusive<u32>,
    ) -> impl Future<Output = Result<Vec<(u32, [u8; HASH_BYTES])>, SourceError>> + Send;
}

/// The state of the chain at the end of the last block the wallet scanned. Only
/// [`crate::Wallet::prior`] makes one, after it compared the height and the hash with its own.
#[derive(Debug, Clone)]
pub struct Prior(ChainState);

impl Prior {
    pub(crate) fn new(state: ChainState) -> Self {
        Self(state)
    }
}

/// What is wrong with a block, or with the answer it is a part of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Flaw {
    #[error("there is no block")]
    Empty,
    #[error("there are more blocks than were asked")]
    Count,
    #[error("the blocks have more bytes than one step takes")]
    Bytes,
    #[error("the height is not the next one")]
    Height,
    #[error("a header is there, which no request asks for")]
    Header,
    #[error("the length of the hash")]
    HashLength,
    #[error("the length of the hash of the block before")]
    PrevHashLength,
    #[error("the block does not follow the block before")]
    Link,
    #[error("the index of a transaction")]
    Index,
    #[error("the length of a transaction id")]
    TransactionId,
    #[error("the length of a nullifier")]
    Nullifier,
    #[error("the length of a note commitment")]
    Commitment,
    #[error("the length of an ephemeral key")]
    EphemeralKey,
    #[error("the length of a ciphertext")]
    Ciphertext,
    #[error("the sizes of the note trees are missing")]
    NoTreeSizes,
    #[error("the size of a note tree is not the size before and the outputs of the block")]
    TreeSize,
}

/// Why the blocks of an answer are refused, and the height at which.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("block {height}: {flaw}")]
pub struct BlockError {
    pub height: u32,
    pub flaw: Flaw,
}

/// Blocks that follow the last block the wallet scanned. Only [`check`] makes them.
pub struct CheckedBlocks {
    prior: ChainState,
    blocks: Vec<CompactBlock>,
}

impl std::fmt::Debug for CheckedBlocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CheckedBlocks({:?})", self.heights())
    }
}

impl CheckedBlocks {
    /// The heights of the blocks.
    pub fn heights(&self) -> RangeInclusive<u32> {
        let before = u32::from(self.prior.block_height());
        let count = u32::try_from(self.blocks.len()).unwrap_or(u32::MAX);
        before.saturating_add(1)..=before.saturating_add(count)
    }

    pub(crate) fn prior(&self) -> &ChainState {
        &self.prior
    }

    /// The id of each transaction, with the height of its block.
    pub(crate) fn transactions(&self) -> impl Iterator<Item = (u32, &[u8])> {
        let blocks = self.heights().zip(&self.blocks);
        blocks.flat_map(|(height, block)| block.vtx.iter().map(move |t| (height, &t.txid[..])))
    }

    pub(crate) fn len(&self) -> usize {
        self.blocks.len()
    }
}

/// Checked blocks as the wallet library reads them.
pub(crate) struct AtHand<'a>(pub(crate) &'a CheckedBlocks);

impl BlockSource for AtHand<'_> {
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
        let blocks = self.0.blocks.iter().filter(|block| block.height >= from);
        for block in blocks.take(limit.unwrap_or(usize::MAX)) {
            with_block(block.clone())?;
        }
        Ok(())
    }
}

/// Takes the answer to a question for the blocks `asked`, which follow `prior`. An answer that ends
/// before the last height asked is taken as far as it goes.
pub fn check(
    asked: RangeInclusive<u32>,
    prior: &Prior,
    raw: Vec<CompactBlock>,
) -> Result<CheckedBlocks, BlockError> {
    let Prior(prior) = prior;
    let mut next = u32::from(prior.block_height()).saturating_add(1);
    let refuse = |height, flaw| Err(BlockError { height, flaw });
    let most = usize::try_from(MAX_BLOCKS).unwrap_or(usize::MAX);
    if raw.is_empty() {
        return refuse(next, Flaw::Empty);
    }
    if raw.len() > asked.clone().take(most).count() {
        return refuse(next, Flaw::Count);
    }
    let bytes = raw.iter().map(Message::encoded_len);
    if bytes.fold(0, usize::saturating_add) > MAX_BYTES {
        return refuse(next, Flaw::Bytes);
    }
    let before = prior.block_hash();
    let mut hash = before.0.as_slice();
    let mut sizes = Sizes::at(prior);
    for block in &raw {
        if block.height != u64::from(next) || !asked.contains(&next) {
            return refuse(next, Flaw::Height);
        }
        if let Err(flaw) = formed(block) {
            return refuse(next, flaw);
        }
        if block.prev_hash != hash {
            return refuse(next, Flaw::Link);
        }
        sizes = sizes.after(block);
        if Sizes::stated(block) != Some(sizes) {
            return refuse(next, Flaw::TreeSize);
        }
        hash = &block.hash;
        next = next.saturating_add(1);
    }
    Ok(CheckedBlocks {
        prior: prior.clone(),
        blocks: raw,
    })
}

/// The sizes of the three note trees. A server states them in 32 bits; they are summed in 64, so a
/// sum that does not fit is equal to no stated size.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Sizes {
    sapling: u64,
    orchard: u64,
    ironwood: u64,
}

impl Sizes {
    fn at(state: &ChainState) -> Self {
        Self {
            sapling: state.final_sapling_tree().tree_size(),
            orchard: state.final_orchard_tree().tree_size(),
            ironwood: state.final_ironwood_tree().tree_size(),
        }
    }

    fn stated(block: &CompactBlock) -> Option<Self> {
        block.chain_metadata.as_ref().map(|stated| Self {
            sapling: u64::from(stated.sapling_commitment_tree_size),
            orchard: u64::from(stated.orchard_commitment_tree_size),
            ironwood: u64::from(stated.ironwood_commitment_tree_size),
        })
    }

    fn after(self, block: &CompactBlock) -> Self {
        let sum = |size: u64, outputs: usize| {
            size.saturating_add(u64::try_from(outputs).unwrap_or(u64::MAX))
        };
        block.vtx.iter().fold(self, |sizes, transaction| Self {
            sapling: sum(sizes.sapling, transaction.outputs.len()),
            orchard: sum(sizes.orchard, transaction.actions.len()),
            ironwood: sum(sizes.ironwood, transaction.ironwood_actions.len()),
        })
    }
}

/// Whether each part of a block has the length and the range its type has. The wallet library
/// panics on some of what is refused here.
pub(crate) fn formed(block: &CompactBlock) -> Result<(), Flaw> {
    let must = |holds: bool, flaw: Flaw| if holds { Ok(()) } else { Err(flaw) };
    must(block.header.is_empty(), Flaw::Header)?;
    must(block.hash.len() == HASH_BYTES, Flaw::HashLength)?;
    must(block.prev_hash.len() == HASH_BYTES, Flaw::PrevHashLength)?;
    must(block.chain_metadata.is_some(), Flaw::NoTreeSizes)?;
    for transaction in &block.vtx {
        must(u16::try_from(transaction.index).is_ok(), Flaw::Index)?;
        must(transaction.txid.len() == TXID_BYTES, Flaw::TransactionId)?;
        for spend in &transaction.spends {
            must(spend.nf.len() == FIELD_BYTES, Flaw::Nullifier)?;
        }
        let sapling = transaction
            .outputs
            .iter()
            .map(|output| (&output.cmu, &output.ephemeral_key, &output.ciphertext));
        let actions = || {
            transaction
                .actions
                .iter()
                .chain(&transaction.ironwood_actions)
        };
        for action in actions() {
            must(action.nullifier.len() == FIELD_BYTES, Flaw::Nullifier)?;
        }
        let actions =
            actions().map(|action| (&action.cmx, &action.ephemeral_key, &action.ciphertext));
        for (commitment, key, ciphertext) in sapling.chain(actions) {
            must(commitment.len() == FIELD_BYTES, Flaw::Commitment)?;
            must(key.len() == FIELD_BYTES, Flaw::EphemeralKey)?;
            must(
                ciphertext.len() == COMPACT_CIPHERTEXT_BYTES,
                Flaw::Ciphertext,
            )?;
        }
    }
    Ok(())
}

/// The state of the chain a server gives, when it is the state that was asked: of the test
/// network, at the end of the block `asked`.
///
/// Each tree is read before the library takes the state, which expects the trees of a chain: one
/// with a right leaf or a parent has its left leaf. What the trees and the hash hold is the word of
/// this server; nothing here compares it with anything.
pub(crate) fn chain_state(state: &TreeState, asked: u32) -> Result<ChainState, SourceError> {
    if state.network != TEST_NETWORK_NAME || state.height != u64::from(asked) {
        return Err(SourceError::Answer("tree state"));
    }
    let whole = state.sapling_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    }) && state.orchard_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    }) && state.ironwood_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    });
    if !whole {
        return Err(SourceError::Answer("tree state"));
    }
    state
        .to_chain_state()
        .map_err(|_| SourceError::Answer("tree state"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zcash_client_backend::proto::compact_formats::{
        ChainMetadata, CompactOrchardAction, CompactTx,
    };

    /// A sum above 32 bits is not the small number its low bits are.
    #[test]
    fn a_tree_size_does_not_wrap() {
        let (height, hash) = (4_200_000, "00".repeat(HASH_BYTES));
        // One leaf and all 31 parents: 2^32 - 1 notes.
        let leaf = format!("01{hash}");
        let state = TreeState {
            network: TEST_NETWORK_NAME.to_owned(),
            height: u64::from(height),
            hash,
            ironwood_tree: format!("{leaf}001f{}", leaf.repeat(31)),
            ..Default::default()
        };
        let prior = Prior::new(chain_state(&state, height).unwrap());
        let checked = |outputs: usize, stated: u32| {
            let action = CompactOrchardAction {
                nullifier: vec![1; FIELD_BYTES],
                cmx: vec![2; FIELD_BYTES],
                ephemeral_key: vec![3; FIELD_BYTES],
                ciphertext: vec![4; COMPACT_CIPHERTEXT_BYTES],
            };
            let block = CompactBlock {
                height: u64::from(height + 1),
                hash: vec![5; HASH_BYTES],
                prev_hash: vec![0; HASH_BYTES],
                vtx: vec![CompactTx {
                    txid: vec![6; TXID_BYTES],
                    ironwood_actions: vec![action; outputs],
                    ..Default::default()
                }],
                chain_metadata: Some(ChainMetadata {
                    ironwood_commitment_tree_size: stated,
                    ..Default::default()
                }),
                ..Default::default()
            };
            check(height + 1..=height + 1, &prior, vec![block]).map_err(|error| error.flaw)
        };
        assert!(checked(0, u32::MAX).is_ok());
        for stated in [0, u32::MAX] {
            assert_eq!(checked(1, stated).err(), Some(Flaw::TreeSize), "{stated}");
        }
    }
}
