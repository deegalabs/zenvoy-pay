//! Test keys, test transactions and test blocks. Everything here is made in the test: no key of a
//! real wallet, and transactions that are not valid on any network (no proof, no signature).

#![allow(dead_code)]

use std::convert::Infallible;
use std::ops::RangeInclusive;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use orchard::builder::{Builder, BundleType};
use orchard::bundle::{Authorized, BundleVersion};
use orchard::primitives::redpallas::Signature;
use orchard::tree::MerkleHashOrchard;
use orchard::value::NoteValue;
use orchard::{Anchor, Proof};
use pay_core::datadir::DataDir;
use prost::Message;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use zcash_client_backend::data_api::chain::{error::Error as ChainError, BlockSource, ChainState};
use zcash_client_backend::data_api::AccountBirthday;
use zcash_client_backend::proto::compact_formats::{
    CompactBlock, CompactOrchardAction, CompactSaplingOutput, CompactTx,
};
use zcash_client_backend::proto::service::TreeState;
use zcash_keys::keys::{UnifiedAddressRequest, UnifiedFullViewingKey, UnifiedSpendingKey};
use zcash_primitives::block::BlockHash;
use zcash_primitives::merkle_tree::{write_commitment_tree, HashSer};
use zcash_primitives::transaction::{Authorized as TxAuthorized, TransactionData};
use zcash_protocol::consensus::{BlockHeight, BranchId, TEST_NETWORK};
use zcash_protocol::value::ZatBalance;
use zcash_watch::{
    check, BlockFeed, ChainSource, CheckedBlocks, Found, IncomingKey, SourceError, ViewingKey,
    Wallet, MAX_BYTES, MEMO_BYTES, RECEIVER_BYTES,
};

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

/// The text of the incoming viewing key of the same wallet.
pub fn incoming_text(seed: u8) -> String {
    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(seed)).unwrap();
    let incoming = full.to_unified_incoming_viewing_key();
    incoming.encode(&TEST_NETWORK).unwrap()
}

pub fn incoming(seed: u8) -> IncomingKey {
    IncomingKey::from_text(incoming_text(seed).as_bytes()).unwrap()
}

/// The receiver of the change of the wallet, which its incoming viewing key does not open.
pub fn change_receiver(seed: u8) -> [u8; RECEIVER_BYTES] {
    orchard_key(seed)
        .address_at(0u32, orchard::keys::Scope::Internal)
        .to_raw_address_bytes()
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
    let (bundle, _) = builder.build::<i64>(UnwrapErr(SysRng)).unwrap().unwrap();
    // The outputs of a test can add up to more than a balance holds. It then says zero.
    let in_range = |balance| {
        let balance = ZatBalance::from_i64(balance);
        Ok::<_, Infallible>(balance.unwrap_or(ZatBalance::zero()))
    };
    let bundle = bundle.try_map_value_balance(in_range).unwrap();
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

/// The hash of the block at `height` of the chain `branch`. No two are equal, and none reads the
/// same from its end.
pub fn block_hash(branch: u8, height: u32) -> [u8; 32] {
    let mut hash: [u8; 32] = std::array::from_fn(|at| u8::try_from(at).unwrap());
    hash[0] = 0xb0;
    hash[1] = branch;
    hash[2..6].copy_from_slice(&height.to_le_bytes());
    hash
}

/// The state of an empty chain at the end of the block before `height`.
pub fn state_before(height: u32) -> ChainState {
    let before = height - 1;
    ChainState::empty(
        BlockHeight::from_u32(before),
        BlockHash(block_hash(0, before)),
    )
}

pub fn birthday(height: u32) -> AccountBirthday {
    AccountBirthday::from_parts(state_before(height), None)
}

/// Blocks of a chain that follow each other. The note trees are empty before the first.
#[derive(Clone)]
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
    let mut made = Blocks(Vec::new());
    made.extend(0, first, contents);
    made
}

impl Blocks {
    pub fn first(&self) -> u32 {
        u32::try_from(self.0[0].height).unwrap()
    }

    pub fn last(&self) -> u32 {
        u32::try_from(self.0.last().unwrap().height).unwrap()
    }

    /// Another chain: the blocks below `height` are these, and the ones from it on are of the
    /// chain `branch`, one for each list of transactions.
    pub fn fork(&self, branch: u8, height: u32, contents: &[&[&TestTransaction]]) -> Self {
        let mut made = self.clone();
        made.0.retain(|block| block.height < u64::from(height));
        made.extend(branch, height, contents);
        made
    }

    /// The same blocks with one of them changed.
    pub fn edited(&self, height: u32, edit: impl FnOnce(&mut CompactBlock)) -> Self {
        let mut made = self.clone();
        let block = made.0.iter_mut().find(|b| b.height == u64::from(height));
        edit(block.unwrap());
        made
    }

    fn extend(&mut self, branch: u8, first: u32, contents: &[&[&TestTransaction]]) {
        let last = self.0.last();
        let mut before = last.map_or(block_hash(0, first - 1).to_vec(), |b| b.hash.clone());
        let mut sizes = last.and_then(|b| b.chain_metadata).unwrap_or_default();
        for (height, transactions) in (first..).zip(contents) {
            let mut vtx = Vec::new();
            for (index, transaction) in (1..).zip(*transactions) {
                let actions = transaction.compact.clone();
                let count = u32::try_from(actions.len()).unwrap();
                let mut compact = CompactTx {
                    index,
                    txid: transaction.txid.to_vec(),
                    ..Default::default()
                };
                match transaction.pool {
                    Pool::Paid => {
                        compact.ironwood_actions = actions;
                        sizes.ironwood_commitment_tree_size += count;
                    }
                    Pool::Older => {
                        compact.actions = actions;
                        sizes.orchard_commitment_tree_size += count;
                    }
                }
                vtx.push(compact);
            }
            let hash = block_hash(branch, height).to_vec();
            self.0.push(CompactBlock {
                height: u64::from(height),
                hash: hash.clone(),
                prev_hash: std::mem::replace(&mut before, hash),
                vtx,
                chain_metadata: Some(sizes),
                ..Default::default()
            });
        }
    }

    /// The same chain, where a transaction that was put in many blocks is another one in each: no
    /// transaction and no nullifier is on a chain twice. Only its first copy can be decrypted.
    pub fn apart(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        for block in &mut self.0 {
            let height = block.height.to_le_bytes();
            for transaction in &mut block.vtx {
                if seen.insert(transaction.txid.clone()) {
                    continue;
                }
                transaction.txid[..8].copy_from_slice(&height);
                let actions = transaction.ironwood_actions.iter_mut();
                for action in actions.chain(&mut transaction.actions) {
                    action.nullifier[..8].copy_from_slice(&height);
                }
            }
        }
        self
    }

    /// The same chain, with one more output of the oldest shielded pool in each block. No key reads
    /// one, and the chains of two marks have other notes.
    pub fn with_oldest(mut self, mark: u8) -> Self {
        for (count, block) in (1..).zip(&mut self.0) {
            let height = u32::try_from(block.height).unwrap();
            let mut commitment = [0u8; 32];
            commitment[0] = mark;
            commitment[1..5].copy_from_slice(&height.to_le_bytes());
            let index = block.vtx.last().map_or(1, |last| last.index + 1);
            let mut txid = block_hash(mark, height);
            txid[0] = 0xc0;
            block.vtx.push(CompactTx {
                index,
                txid: txid.to_vec(),
                outputs: vec![CompactSaplingOutput {
                    cmu: commitment.to_vec(),
                    ephemeral_key: vec![0; 32],
                    ciphertext: vec![0; 52],
                }],
                ..Default::default()
            });
            let sizes = block.chain_metadata.as_mut().unwrap();
            sizes.sapling_commitment_tree_size = count;
        }
        self
    }

    /// The state at the end of the block `height`, or at the end of the block before the first.
    pub fn state_at(&self, height: u32) -> TreeState {
        let upto = self.0.iter().filter(|b| b.height <= u64::from(height));
        let upto: Vec<CompactBlock> = upto.cloned().collect();
        if upto.is_empty() {
            return TreeState {
                network: "test".to_owned(),
                height: u64::from(height),
                hash: BlockHash(block_hash(0, height)).to_string(),
                ..Default::default()
            };
        }
        state_after(&upto)
    }
}

/// The state a server gives at the end of the last of `blocks`, which start on an empty chain.
pub fn state_after(blocks: &[CompactBlock]) -> TreeState {
    let last = blocks.last().unwrap();
    let transactions = || blocks.iter().flat_map(|block| &block.vtx);
    TreeState {
        network: "test".to_owned(),
        height: last.height,
        hash: BlockHash(last.hash.clone().try_into().unwrap()).to_string(),
        sapling_tree: oldest_tree_of(transactions().flat_map(|t| &t.outputs)),
        orchard_tree: tree_of(transactions().flat_map(|t| &t.actions)),
        ironwood_tree: tree_of(transactions().flat_map(|t| &t.ironwood_actions)),
        ..Default::default()
    }
}

/// The note tree with the commitments of these actions, as a server writes it.
fn tree_of<'a>(actions: impl Iterator<Item = &'a CompactOrchardAction>) -> String {
    let mut tree = TreeState::default().orchard_tree().unwrap();
    for action in actions {
        let commitment = action.cmx.clone().try_into().unwrap();
        tree.append(MerkleHashOrchard::from_bytes(&commitment).unwrap())
            .unwrap();
    }
    let mut bytes = Vec::new();
    write_commitment_tree(&tree, &mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn oldest_tree_of<'a>(outputs: impl Iterator<Item = &'a CompactSaplingOutput>) -> String {
    let mut tree = TreeState::default().sapling_tree().unwrap();
    for output in outputs {
        tree.append(HashSer::read(&output.cmu[..]).unwrap())
            .unwrap();
    }
    let mut bytes = Vec::new();
    write_commitment_tree(&tree, &mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

/// Asks `chain` for what follows the last block the wallet scanned, at most `most` blocks, and
/// checks it as a sync does.
pub fn next(wallet: &mut Wallet, chain: &Blocks, most: usize) -> CheckedBlocks {
    let base = wallet.base().unwrap();
    let prior = wallet.prior(&chain.state_at(base)).unwrap();
    let raw = chain.0.iter().filter(|b| b.height > u64::from(base));
    let raw: Vec<CompactBlock> = raw.take(most).cloned().collect();
    let last = base + u32::try_from(raw.len()).unwrap();
    check(base + 1..=last, &prior, raw).unwrap()
}

/// Checks and scans every block of `chain` the wallet has not scanned, 99 at a time.
pub fn scan(wallet: &mut Wallet, chain: &Blocks) {
    while wallet.base().unwrap() < chain.last() {
        let blocks = next(wallet, chain, 99);
        wallet.scan(&blocks).unwrap();
    }
}

/// What a feed was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Tip,
    State(u32),
    Blocks(RangeInclusive<u32>),
    Hashes(RangeInclusive<u32>),
}

/// Heights, each with the hash of its block.
pub type Hashes = Vec<(u32, [u8; 32])>;

/// A server that gives `chain`, but for the answers a test sets.
pub struct Feed {
    pub chain: Blocks,
    pub tip: u32,
    /// The answer to every question for a state.
    pub state: Option<TreeState>,
    /// The answer to every question for blocks.
    pub blocks: Option<Result<Vec<CompactBlock>, SourceError>>,
    /// The answer to every question for hashes.
    pub hashes: Option<Result<Hashes, SourceError>>,
    /// The most hashes of one answer, and the error of a question for more.
    pub most_hashes: Option<(usize, SourceError)>,
    /// Whether a question for hashes is never answered.
    pub silent: bool,
    /// The most bytes of one answer.
    pub most_bytes: usize,
    /// How many questions are answered before the server is gone.
    pub answers: usize,
    asked: Mutex<Vec<Asked>>,
}

impl Feed {
    pub fn of(chain: &Blocks) -> Self {
        Self {
            chain: chain.clone(),
            tip: chain.last(),
            state: None,
            blocks: None,
            hashes: None,
            most_hashes: None,
            silent: false,
            most_bytes: MAX_BYTES,
            answers: usize::MAX,
            asked: Mutex::new(Vec::new()),
        }
    }

    pub fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    fn ask(&self, question: Asked) -> Result<(), SourceError> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(question);
        if asked.len() > self.answers {
            return Err(SourceError::Unavailable);
        }
        Ok(())
    }
}

impl ChainSource for Feed {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.ask(Asked::Tip)?;
        Ok(self.tip)
    }

    async fn transaction(&self, _: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        Ok(None)
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Ok(Vec::new())
    }
}

impl BlockFeed for Feed {
    async fn blocks(&self, heights: RangeInclusive<u32>) -> Result<Vec<CompactBlock>, SourceError> {
        self.ask(Asked::Blocks(heights.clone()))?;
        if let Some(blocks) = &self.blocks {
            return blocks.clone();
        }
        let (first, last) = (u64::from(*heights.start()), u64::from(*heights.end()));
        let given = self.chain.0.iter();
        let given: Vec<CompactBlock> = given
            .filter(|b| (first..=last).contains(&b.height))
            .cloned()
            .collect();
        if given.iter().map(Message::encoded_len).sum::<usize>() > self.most_bytes {
            return Err(SourceError::TooMuch);
        }
        Ok(given)
    }

    async fn tree_state(&self, height: u32) -> Result<TreeState, SourceError> {
        self.ask(Asked::State(height))?;
        let state = self.state.clone();
        Ok(state.unwrap_or_else(|| self.chain.state_at(height)))
    }

    async fn hashes(&self, heights: RangeInclusive<u32>) -> Result<Hashes, SourceError> {
        self.ask(Asked::Hashes(heights.clone()))?;
        if self.silent {
            std::future::pending::<()>().await;
        }
        if let Some(hashes) = &self.hashes {
            return hashes.clone();
        }
        if let Some((most, error)) = &self.most_hashes {
            if heights.clone().count() > *most {
                return Err(error.clone());
            }
        }
        let held = self.chain.0.iter().map(|b| {
            let hash = b.hash.clone().try_into().unwrap();
            (u32::try_from(b.height).unwrap(), hash)
        });
        // The blocks before the first of the chain are there too, on every server.
        let first = u32::try_from(self.chain.0[0].height).unwrap();
        let before = (*heights.start()..first).map(|at| (at, block_hash(0, at)));
        let all = before.chain(held);
        Ok(all.filter(|(at, _)| heights.contains(at)).collect())
    }
}
