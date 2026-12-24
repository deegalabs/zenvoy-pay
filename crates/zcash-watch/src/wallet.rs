//! The wallet database of this host: view-only accounts, how far they are scanned, and which
//! transactions pay them.
//!
//! The file belongs to the wallet library, which keeps the viewing keys in it in clear text. This
//! module opens it, in one place, under the rules of the invoice database (`pay_core::datadir`) and
//! one more: nobody but the service user may read it. Nothing here reads or writes the library's
//! tables with SQL, and no table of this service is put into the file.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pay_core::datadir::{DataDir, DataDirError};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use zcash_client_backend::data_api::chain::{
    error::Error as ChainError, scan_cached_blocks, ChainState,
};
use zcash_client_backend::data_api::{
    Account, AccountBirthday, AccountPurpose, TransactionDataRequest, WalletCommitmentTrees,
    WalletRead, WalletWrite,
};
use zcash_client_backend::proto::service::TreeState;
use zcash_client_backend::scanning::ScanError;
use zcash_client_sqlite::error::SqliteClientError;
use zcash_client_sqlite::{util::SystemClock, wallet::init::init_wallet_db, AccountUuid, WalletDb};
use zcash_protocol::consensus::{BlockHeight, TestNetwork, TEST_NETWORK};
use zcash_protocol::TxId;

use crate::blocks::{chain_state, AtHand, CheckedBlocks, Prior, HASH_BYTES, MAX_REWIND};
use crate::keys::ViewingKey;
use crate::source::TXID_BYTES;

/// The name of the wallet database in the data directory.
pub const FILE: &str = "wallet.sqlite";

/// What the database library may leave beside the file. The wallet library sets no journal mode,
/// so a stopped write leaves a rollback journal: it holds pages as they were before the write, and
/// one without its wallet is nothing to keep.
const BESIDE: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// Marks the file as the wallet database of this service (`PRAGMA application_id`). The wallet
/// library does not use the field.
const APPLICATION_ID: i32 = 0x7a77_6c74;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The first part of the name every account is imported under; the number of the account follows.
const ACCOUNT_NAME: &str = "account-";

type Library = WalletDb<Connection, TestNetwork, SystemClock, UnwrapErr<SysRng>>;

/// One wallet is opened at a time: the first connection of a new file creates it. The lock holds
/// one entry for each open wallet of this process: the address of its data directory. While a
/// directory has an entry, its wallet file is read through the library only.
static OPENING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The entry of one open wallet. It keeps the data directory held, so the address stays its own.
struct Live(Arc<DataDir>);

impl Live {
    fn of(dir: &Arc<DataDir>) -> usize {
        Arc::as_ptr(dir) as usize
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut live = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        let own = Self::of(&self.0);
        if let Some(at) = live.iter().position(|entry| *entry == own) {
            live.swap_remove(at);
        }
    }
}

/// Why the wallet refused. A text from the wallet library is kept out of it: such a text may
/// quote what it was given.
#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    #[error("the wallet file: {0}")]
    Io(#[from] io::Error),
    #[error("the wallet database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("`{0}` has mode {1:04o}; only its owner may read the wallet database")]
    Readable(String, u32),
    #[error("the file is not the wallet database of this service")]
    NotOurs,
    #[error("a log of the wallet database is there without its database")]
    LogAlone,
    #[error("the wallet library refused: {0}")]
    Library(&'static str),
    #[error("account {0} is in the wallet already")]
    AccountExists(u32),
    #[error("the viewing key is in the wallet already")]
    KeyExists,
    #[error("the wallet has no account to scan for")]
    NoAccount,
    #[error("the state of the chain is not one of the test network after block {0}")]
    ChainState(u32),
    #[error("block {0} has another hash than the wallet stored")]
    HashDifference(u32),
    /// The blocks the wallet scanned made other note trees than the server has under the same block
    /// hash. The wallet does not go on, and is not taken back: a new wallet file, with the accounts
    /// imported again, does.
    #[error("a note tree after block {0} is not the one the wallet holds")]
    NoteTree(u32),
    /// The first scan goes on from trees of the sizes the account with the lowest birthday was
    /// imported with, and accounts of one birthday are imported with the same sizes. When the
    /// birthday that was imported first is the wrong one, the way out is that of
    /// [`WalletError::NoteTree`].
    #[error("the note trees after block {0} do not have the sizes an account was imported with")]
    FirstState(u32),
    #[error("the blocks do not follow block {0}, the last one the wallet scanned")]
    NotNext(u32),
    /// The wallet lists a transaction of this block at another height already. The way out is that
    /// of [`WalletError::NoteTree`].
    #[error("block {0} has a transaction the wallet has at another height")]
    Repeated(u32),
    /// The database of the wallet refused the blocks because of what it keeps already, for example a
    /// note it holds that comes under another transaction id. It keeps the notes of blocks that were
    /// taken back too. The way out is that of [`WalletError::NoteTree`].
    #[error("the blocks do not agree with what the wallet keeps already")]
    Conflict,
    /// The block was not scanned, or the library cannot go back to it any more. The way out is that
    /// of [`WalletError::NoteTree`].
    #[error("the wallet cannot be taken back to block {0}")]
    Rewind(u32),
}

/// A transaction the wallet found to pay one of its accounts, and the height it was mined at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detected {
    pub txid: [u8; TXID_BYTES],
    pub height: u32,
}

/// What the wallet database says. It names transactions; it never says what they pay.
pub trait WalletScan {
    /// The height up to which every block was scanned, `None` before the first.
    fn fully_scanned(&self) -> Result<Option<u32>, WalletError>;

    /// The transactions found above the height `cursor`, lowest height first. The caller keeps the
    /// cursor.
    ///
    /// This is a list of what is true now, not a stream. A reorganisation of the chain can place a
    /// transaction at a height that was scanned before, move one that was listed to another height,
    /// or take a listed one out of the chain, and [`WalletScan::fully_scanned`] need not show it. A
    /// caller that must miss nothing asks from a cursor below every height a reorganisation can
    /// still change, keeps for each transaction id the height it last handled, and reads the
    /// transaction again whenever the listed height differs from it.
    ///
    /// Importing an account can empty this list and lower [`WalletScan::fully_scanned`] until the
    /// blocks are scanned again; the caller then starts from a cursor below the new birthday.
    fn detected_since(&self, cursor: u32) -> Result<Vec<Detected>, WalletError>;
}

/// The viewing keys of the accounts. A payment is always read with the key of the account its
/// merchant row names.
pub trait AccountKeys {
    /// The viewing key of the account `account`, `None` when there is no such account.
    fn viewing_key(&self, account: u32) -> Result<Option<ViewingKey>, WalletError>;
}

/// The open wallet database. It keeps the data directory held.
pub struct Wallet {
    // Closed before its entry is removed: fields are dropped in this order.
    library: Library,
    _live: Live,
}

impl std::fmt::Debug for Wallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wallet(..)")
    }
}

impl Wallet {
    /// Opens the wallet database of `dir`, creating it or bringing it to the schema of the wallet
    /// library in use. No seed is given to the library: a schema change that needed one fails.
    pub fn open(dir: &Arc<DataDir>) -> Result<Self, WalletError> {
        let mut live = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        dir.check_files()?;
        refuse_readable(dir)?;
        if dir.log_without_database(FILE)? {
            return Err(WalletError::LogAlone);
        }
        if !live.contains(&Live::of(dir)) {
            // No connection of this process is open on the file, so its bytes may be read.
            match dir.database_head(FILE) {
                Ok(None) => create(dir)?,
                Ok(Some(head)) if head.application_id() == APPLICATION_ID || head.is_blank() => {}
                Ok(Some(_)) | Err(DataDirError::NotADatabase(_)) => {
                    return Err(WalletError::NotOurs)
                }
                Err(e) => return Err(e.into()),
            }
        }
        let conn = open_file(dir)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        if untouched(&conn)? {
            // Into the file itself, before the library writes its schema: from its first commit on,
            // the file says whose it is.
            conn.pragma_update(None, "application_id", APPLICATION_ID)?;
        }
        if application_id(&conn)? != APPLICATION_ID {
            return Err(WalletError::NotOurs);
        }
        // The library's statements bind lists through this module; it loads it itself when it
        // opens the file.
        rusqlite::vtab::array::load_module(&conn)?;
        let mut library =
            WalletDb::from_connection(conn, TEST_NETWORK, SystemClock, UnwrapErr(SysRng));
        init_wallet_db(&mut library, None).map_err(|_| WalletError::Library("schema"))?;
        // After the last step that can fail: an entry is removed only by the wallet it is for.
        live.push(Live::of(dir));
        Ok(Self {
            library,
            _live: Live(Arc::clone(dir)),
        })
    }

    /// Adds the account `account` with its viewing key, to be scanned from `birthday` on. The
    /// account can only be read: the wallet never holds a key that spends.
    ///
    /// The sizes of the note trees before `birthday` are kept with the account, for
    /// [`Wallet::prior`].
    ///
    /// Refused, with the wallet as it was: a birthday whose state differs from the block the wallet
    /// holds there, by its hash or its note trees, and one with other sizes than an account of the
    /// same birthday was imported with. A state before a block the wallet does not hold, with no
    /// account of that birthday, is compared with nothing.
    pub fn import(
        &mut self,
        account: u32,
        key: &ViewingKey,
        birthday: &AccountBirthday,
    ) -> Result<(), WalletError> {
        if self.find(account)?.is_some() {
            return Err(WalletError::AccountExists(account));
        }
        let known = self
            .library
            .get_account_for_ufvk(key.inner())
            .map_err(|_| WalletError::Library("account of a key"))?;
        if known.is_some() {
            return Err(WalletError::KeyExists);
        }
        let before = birthday.prior_chain_state();
        self.refuse_replaced(before)?;
        self.refuse_other_sizes(before)?;
        self.refuse_other_trees(before)?;
        self.library
            .import_account_ufvk(
                &format!("{ACCOUNT_NAME}{account}"),
                key.inner(),
                birthday,
                AccountPurpose::ViewOnly,
                Some(&tree_sizes(before)),
            )
            .map_err(|_| WalletError::Library("import"))?;
        Ok(())
    }

    /// The height the account `account` is scanned from, `None` when the wallet has no such
    /// account. A payment mined below it is never found.
    pub fn birthday(&self, account: u32) -> Result<Option<u32>, WalletError> {
        let Some((id, _)) = self.find(account)? else {
            return Ok(None);
        };
        let height = self
            .library
            .get_account_birthday(id)
            .map_err(|_| WalletError::Library("birthday of an account"))?;
        Ok(Some(u32::from(height)))
    }

    fn find(
        &self,
        account: u32,
    ) -> Result<Option<(AccountUuid, zcash_keys::keys::UnifiedFullViewingKey)>, WalletError> {
        let name = format!("{ACCOUNT_NAME}{account}");
        let ids = self
            .library
            .get_account_ids()
            .map_err(|_| WalletError::Library("accounts"))?;
        for id in ids {
            let found = self
                .library
                .get_account(id)
                .map_err(|_| WalletError::Library("account"))?;
            let Some(found) = found else { continue };
            if found.name() == Some(name.as_str()) {
                let key = found
                    .ufvk()
                    .ok_or(WalletError::Library("key of an account"))?;
                return Ok(Some((id, key.clone())));
            }
        }
        Ok(None)
    }

    /// The height the next scan goes on from: the last one scanned, or the one before the lowest
    /// birthday when nothing was scanned from there.
    pub fn base(&self) -> Result<u32, WalletError> {
        if let Some(scanned) = self.fully_scanned()? {
            return Ok(scanned);
        }
        let birthday = self
            .library
            .get_wallet_birthday()
            .map_err(|_| WalletError::Library("birthday of the wallet"))?
            .ok_or(WalletError::NoAccount)?;
        Ok(u32::from(birthday).saturating_sub(1))
    }

    /// The hash of the block the wallet scanned at `height`, `None` when it scanned none there.
    pub fn hash_at(&self, height: u32) -> Result<Option<[u8; HASH_BYTES]>, WalletError> {
        let hash = self
            .library
            .get_block_hash(BlockHeight::from_u32(height))
            .map_err(|_| WalletError::Library("hash of a block"))?;
        Ok(hash.map(|hash| hash.0))
    }

    /// The state the next scan goes on from ([`Wallet::base`]), made of the answer of a server. It
    /// has to be the state the wallet holds there: the hash of the block, and the three note trees.
    ///
    /// Before the first scan the wallet library shows neither a hash nor a tree. The sizes of the
    /// trees then have to be the ones the account with the lowest birthday was imported with. What
    /// else the state holds, its hash included, is the word of the server, as the birthday was; the
    /// first block has to follow it ([`check`](crate::check)).
    pub fn prior(&mut self, raw: &TreeState) -> Result<Prior, WalletError> {
        let base = self.base()?;
        let state = chain_state(raw, base).map_err(|_| WalletError::ChainState(base))?;
        self.refuse_replaced(&state)?;
        if self.fully_scanned()?.is_none() {
            self.refuse_other_sizes(&state)?;
        }
        self.refuse_other_trees(&state)?;
        Ok(Prior::new(state))
    }

    /// Refuses a state with another hash than the wallet stored at that height, when it has one.
    fn refuse_replaced(&self, state: &ChainState) -> Result<(), WalletError> {
        let at = u32::from(state.block_height());
        match self.hash_at(at)? {
            Some(hash) if hash != state.block_hash().0 => Err(WalletError::HashDifference(at)),
            _ => Ok(()),
        }
    }

    /// Refuses a state with note trees of other sizes than an account was imported with whose
    /// birthday is the block after it.
    fn refuse_other_sizes(&self, state: &ChainState) -> Result<(), WalletError> {
        let first = state.block_height() + 1;
        let sizes = tree_sizes(state);
        let unread = |_: SqliteClientError| WalletError::Library("birthday of an account");
        for id in self.library.get_account_ids().map_err(unread)? {
            if self.library.get_account_birthday(id).map_err(unread)? != first {
                continue;
            }
            let account = self.library.get_account(id).map_err(unread)?;
            let account = account.ok_or(WalletError::Library("account"))?;
            if account.source().key_source() != Some(sizes.as_str()) {
                return Err(WalletError::FirstState(u32::from(state.block_height())));
            }
        }
        Ok(())
    }

    /// Refuses a state with other note trees than the wallet holds at its height: other sizes than
    /// it stored with the block, or other roots. What it does not hold there differs from nothing.
    fn refuse_other_trees(&mut self, state: &ChainState) -> Result<(), WalletError> {
        let at = state.block_height();
        let trees = [
            state.final_sapling_tree().tree_size(),
            state.final_orchard_tree().tree_size(),
            state.final_ironwood_tree().tree_size(),
        ];
        let block = self
            .library
            .block_metadata(at)
            .map_err(|_| WalletError::Library("note tree sizes"))?;
        let sizes = block.map_or([None; 3], |block| {
            [
                block.sapling_tree_size(),
                block.orchard_tree_size(),
                block.ironwood_tree_size(),
            ]
        });
        let roots = [
            state.final_sapling_tree().root().to_bytes(),
            state.final_orchard_tree().root().to_bytes(),
            state.final_ironwood_tree().root().to_bytes(),
        ];
        if differs(sizes.map(|size| size.map(u64::from)), trees)
            || differs(self.roots_at(at)?, roots)
        {
            return Err(WalletError::NoteTree(u32::from(at)));
        }
        Ok(())
    }

    /// The roots of the Sapling, the Orchard and the Ironwood tree at the end of the block `at`,
    /// `None` for one the wallet library does not have there. It keeps them for about 100 blocks.
    fn roots_at(&mut self, at: BlockHeight) -> Result<[Option<[u8; 32]>; 3], WalletError> {
        let unread = |_: SqliteClientError| WalletError::Library("note tree");
        let sapling = self
            .library
            .with_sapling_tree_mut(|tree| Ok(tree.root_at_checkpoint_id(&at)?))
            .map_err(unread)?;
        let orchard = self
            .library
            .with_orchard_tree_mut(|tree| Ok(tree.root_at_checkpoint_id(&at)?))
            .map_err(unread)?;
        let ironwood = self
            .library
            .with_ironwood_tree_mut(|tree| Ok(tree.root_at_checkpoint_id(&at)?))
            .map_err(unread)?
            .flatten();
        Ok([
            sapling.map(|root| root.to_bytes()),
            orchard.map(|root| root.to_bytes()),
            ironwood.map(|root| root.to_bytes()),
        ])
    }

    /// Scans blocks that follow the last one scanned. They are stored together or not at all.
    ///
    /// A block whose hash is not the one the wallet stored is [`WalletError::HashDifference`]. That
    /// is found here when the last block scanned was replaced after these were checked, and when an
    /// account was imported below blocks that were scanned before and replaced since. The wallet
    /// does not scan past the latter, and a new wallet file does. [`WalletError::Conflict`] is the
    /// refusal of the database for blocks that do not agree with what it keeps.
    ///
    /// A block with a transaction the wallet lists at another height is [`WalletError::Repeated`].
    /// One it lists at the height of that block is scanned: this is so when an account was imported
    /// below it. This takes one query by transaction id for each transaction of the blocks.
    pub fn scan(&mut self, blocks: &CheckedBlocks) -> Result<(), WalletError> {
        let prior = blocks.prior();
        let base = self.base()?;
        if u32::from(prior.block_height()) != base {
            return Err(WalletError::NotNext(base));
        }
        self.refuse_replaced(prior)?;
        self.refuse_repeated(blocks)?;
        scan_cached_blocks(
            &TEST_NETWORK,
            &AtHand(blocks),
            &mut self.library,
            prior.block_height() + 1,
            prior,
            blocks.len(),
        )
        .map_err(|error| match error {
            ChainError::Scan(
                ScanError::PrevHashMismatch { at_height }
                | ScanError::BlockHashMismatch { at_height, .. },
            ) => WalletError::HashDifference(u32::from(at_height)),
            ChainError::Wallet(SqliteClientError::DbError(rusqlite::Error::SqliteFailure(
                e,
                _,
            ))) if e.code == ErrorCode::ConstraintViolation => WalletError::Conflict,
            _ => WalletError::Library("scan"),
        })?;
        Ok(())
    }

    fn refuse_repeated(&self, blocks: &CheckedBlocks) -> Result<(), WalletError> {
        let unread = |_: SqliteClientError| WalletError::Library("height of a transaction");
        if self.library.chain_height().map_err(unread)?.is_none() {
            // No transaction has a height yet, and the library refuses to look one up.
            return Ok(());
        }
        for (height, id) in blocks.transactions() {
            let id = <[u8; TXID_BYTES]>::try_from(id)
                .map_err(|_| WalletError::Library("transaction id"))?;
            let mined = self.library.get_tx_height(TxId::from_bytes(id));
            if mined
                .map_err(unread)?
                .is_some_and(|at| u32::from(at) != height)
            {
                return Err(WalletError::Repeated(height));
            }
        }
        Ok(())
    }

    /// Takes back every block above `to`, a block the wallet scanned, and returns the height
    /// reached, which is `to`. What was found in those blocks is not listed any more until it is
    /// found again.
    ///
    /// Refused, with the wallet as it was: a height more than [`MAX_REWIND`] blocks below the
    /// highest one scanned, and one at which the library does not hold all three note trees any
    /// more. It holds them for about 100 blocks, so what is left after a rewind goes back less far
    /// than the first one did, until as many blocks are scanned again.
    pub fn rewind(&mut self, to: u32) -> Result<u32, WalletError> {
        let highest = self
            .library
            .block_max_scanned()
            .map_err(|_| WalletError::Library("highest block"))?
            .map_or(0, |block| u32::from(block.block_height()));
        if self.hash_at(to)?.is_none() || highest.saturating_sub(to) > MAX_REWIND {
            return Err(WalletError::Rewind(to));
        }
        let target = BlockHeight::from_u32(to);
        if self.roots_at(target)?.contains(&None) {
            return Err(WalletError::Rewind(to));
        }
        // The library goes to the highest block at or below the target that has the three trees or
        // can do without them. This is the target itself, since it has them.
        let reached = self.library.truncate_to_height(target);
        let reached = reached.map_err(|_| WalletError::Rewind(to))?;
        Ok(u32::from(reached))
    }
}

impl AccountKeys for Wallet {
    fn viewing_key(&self, account: u32) -> Result<Option<ViewingKey>, WalletError> {
        Ok(self
            .find(account)?
            .map(|(_, key)| ViewingKey::from_inner(key)))
    }
}

impl WalletScan for Wallet {
    fn fully_scanned(&self) -> Result<Option<u32>, WalletError> {
        let scanned = self
            .library
            .block_fully_scanned()
            .map_err(|_| WalletError::Library("scanned height"))?;
        Ok(scanned.map(|block| u32::from(block.block_height())))
    }

    fn detected_since(&self, cursor: u32) -> Result<Vec<Detected>, WalletError> {
        let asked = self
            .library
            .transaction_data_requests()
            .map_err(|_| WalletError::Library("detected transactions"))?;
        let mut detected = Vec::new();
        for request in asked {
            // What the wallet asks to be given in full is what it found to pay an account.
            let TransactionDataRequest::Enhancement(txid) = request else {
                continue;
            };
            let mined = self
                .library
                .get_tx_height(txid)
                .map_err(|_| WalletError::Library("height of a transaction"))?;
            let Some(height) = mined.map(u32::from) else {
                continue;
            };
            if height > cursor {
                detected.push(Detected {
                    txid: *txid.as_ref(),
                    height,
                });
            }
        }
        detected.sort_by_key(|found| (found.height, found.txid));
        Ok(detected)
    }
}

/// Whether one of the three values that are held is another than the one given.
fn differs<T: PartialEq>(held: [Option<T>; 3], given: [T; 3]) -> bool {
    held.iter()
        .zip(&given)
        .any(|(held, given)| held.as_ref().is_some_and(|held| held != given))
}

/// The sizes of the three note trees as they are kept with an account, in the field the wallet
/// library leaves to the application (`key_source`). The library has a column for two of the three
/// and shows neither.
fn tree_sizes(state: &ChainState) -> String {
    format!(
        "birthday trees: sapling {}, orchard {}, ironwood {}",
        state.final_sapling_tree().tree_size(),
        state.final_orchard_tree().tree_size(),
        state.final_ironwood_tree().tree_size(),
    )
}

/// Refuses a wallet file, or a file the library left beside it, that anyone but its owner may read.
fn refuse_readable(dir: &DataDir) -> Result<(), WalletError> {
    for beside in BESIDE {
        let name = format!("{FILE}{beside}");
        let meta = match dir.file(&name)?.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mode = meta.mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Err(WalletError::Readable(name, mode));
        }
    }
    Ok(())
}

/// Makes the empty wallet file for its owner alone, before the library opens it: the library would
/// make it with the mode the process's umask leaves, and gives the files beside it the same mode.
fn create(dir: &DataDir) -> Result<(), WalletError> {
    let made = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.file(FILE)?);
    match made {
        Ok(_) => Ok(dir.sync()?),
        // An empty file is there: its mode was checked.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The one call that opens the wallet file.
fn open_file(dir: &DataDir) -> Result<Connection, WalletError> {
    // As for the invoice database: an absolute path, and no part of it a link.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    Ok(Connection::open_with_flags(dir.file(FILE)?, flags)?)
}

fn application_id(conn: &Connection) -> Result<i32, WalletError> {
    Ok(conn.pragma_query_value(None, "application_id", |row| row.get(0))?)
}

/// Whether the database is as the library makes it: no id, no version, nothing in it.
fn untouched(conn: &Connection) -> Result<bool, WalletError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let objects: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    Ok(application_id(conn)? == 0 && version == 0 && objects == 0)
}
