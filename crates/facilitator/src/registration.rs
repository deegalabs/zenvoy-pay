//! Registering a shop: its row, its address and the file with its API key. No error of this module
//! shows a key.
//!
//! The row and the file are two things that no transaction holds together. The file is written before
//! the row is committed, so a shop that is in the database has its key, and a file without a shop opens
//! nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pay_core::datadir::{DataDir, DataDirError};
use pay_core::folders::{self, FolderError};
use pay_core::key_folder::{EVIDENCE_ACCOUNT, HOSTED_ACCOUNT};
use pay_core::params::ChainParams;
use pay_core::secrets::{self, Folder, SecretError};
use pay_core::settlement::Settlement;
use rand::TryCryptoRng;
use zcash_watch::{AccountKeys, KeyError, ViewingKey, Wallet, WalletError, WALLET_FILE};

use crate::api::Keys;
use crate::db::{Db, DbError};
use crate::merchant::{self, Merchant, MerchantError, NewMerchant};

/// Where the service keeps what a registration writes.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    /// The data directory. The service must be stopped: the directory is locked meanwhile.
    pub data_dir: &'a Path,
    /// The directory of the API keys, one file for each shop, named by its key id.
    pub keys_dir: &'a Path,
}

/// A shop as the operator names it.
#[derive(Debug, Clone)]
pub struct NewShop {
    pub key_id: String,
    pub payee: String,
    pub open_cap: u32,
    pub daily_count_cap: u32,
    pub daily_value_cap_zat: u64,
    /// The address of a shop that a restore lost, from the operator's own record. A new shop has none.
    pub address: Option<String>,
    /// Whether its payments come to the evidence account, whose incoming viewing key is meant to be
    /// published, and not to the hosted one.
    pub evidence: bool,
}

/// A shop with the file of its API key. The key itself is not here.
#[derive(Debug, PartialEq, Eq)]
pub struct Registered {
    pub shop: Merchant,
    pub key_file: PathBuf,
    /// The key ids of the other shops that are paid at the same address.
    pub same_payee: Vec<String>,
    /// What the operator has to look at before the service starts.
    pub notes: Vec<&'static str>,
}

/// The command cannot tell a first shop from a database that was lost or is in another directory.
const FIRST: &str =
    "there was no other shop in the database. If this is not the first shop of the \
    service, do not start it: restore the database first";
/// The keys prove that the address is of this service, and not which shop had it.
const COMPARE: &str = "compare the key id, the Zcash address, the payout address and the limits you \
    gave with your own record before the service starts. If one differs, do not start it: restore the database again";
const NO_OLD_KEY: &str = "there was no key file to replace: check that --merchant-keys-dir is the \
    directory the service reads. If it is not, the old key still works";

/// Why a shop was not registered, or was not given a new key.
#[derive(Debug, thiserror::Error)]
pub enum RegistrationError {
    #[error("the directory of the API keys: {0}")]
    KeysDir(SecretError),
    #[error("the file of the API key: {0}")]
    Path(#[from] FolderError),
    #[error("the file of the API key: {0}")]
    KeyFile(SecretError),
    #[error("there is an API key for {0} already, and no shop with this key id. When a restore lost the shop, run the command again with --address and the address from your record. When an earlier run was stopped before its end, remove the file. Otherwise choose another key id")]
    KeyExists(String),
    #[error(
        "the data directory has no {WALLET_FILE}: run `facilitator import-accounts` first, or \
        restore the file from its backup"
    )]
    NoWallet,
    #[error(
        "the wallet does not have the account of the shop: run `facilitator import-accounts` first"
    )]
    NoAccount,
    #[error("--address: {0}")]
    Address(KeyError),
    /// Not corrected: the option says what the operator's record holds, and the two do not agree.
    #[error("--address: this is an address of the {account} account. If your record of the shop says so too, run the command again {option} --evidence")]
    OtherAccount {
        account: &'static str,
        option: &'static str,
    },
    #[error("the system gave no random bytes")]
    Generator,
    #[error("the keys in the wallet do not give the address of the shop {0}, which is in the database: the wallet and the database do not belong together. The new shop is not registered")]
    OtherShop(String),
    #[error("{0}. The file may hold the old key or a new one: run the command again before the service starts")]
    NotReplaced(SecretError),
    #[error("no shop has this key id")]
    NoShop,
    #[error(transparent)]
    Merchant(#[from] MerchantError),
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("the wallet: {0}")]
    Wallet(#[from] WalletError),
    #[error("{error}. The shop is not registered, but the file {} is left: remove it", file.display())]
    FileLeft { error: Box<Self>, file: PathBuf },
    #[error("{error}. It is not known whether the shop is registered: `facilitator merchant new-key` says so, and gives it a new key if it is")]
    Unknown { error: Box<Self> },
    #[error(
        "{0}. The shop is registered: `facilitator merchant new-key` prints it, with a new key"
    )]
    NotRead(Box<Self>),
}

/// The file of the API key of `key_id`, in a directory that only this user can read or change.
fn key_file(keys_dir: &Path, key_id: &str) -> Result<PathBuf, RegistrationError> {
    // Before it is a part of a path.
    merchant_client::key_id(key_id).map_err(|_| MerchantError::KeyId)?;
    Folder::open(keys_dir).map_err(RegistrationError::KeysDir)?;
    Ok(folders::checked(&keys_dir.join(key_id))?)
}

/// The position of an address that a shop had. The keys tell which account it is of.
fn position_of(
    address: &str,
    wallet: &impl AccountKeys,
    key: &ViewingKey,
    evidence: bool,
) -> Result<u32, RegistrationError> {
    let error = match key.position_of(address) {
        Ok(position) => return Ok(position),
        Err(error) => error,
    };
    let (other, account, option) = if evidence {
        (HOSTED_ACCOUNT, "hosted", "without")
    } else {
        (EVIDENCE_ACCOUNT, "evidence", "with")
    };
    let other = wallet.viewing_key(other)?;
    if other.is_some_and(|key| key.position_of(address).is_ok()) {
        return Err(RegistrationError::OtherAccount { account, option });
    }
    Err(RegistrationError::Address(error))
}

/// Registers `new` in its account and writes its API key to a new file. The address is a new one at a
/// random position, so one that a restore lost is not given out twice, unless `new` names the address
/// the shop had.
pub fn register<S: Settlement>(
    place: Place<'_>,
    params: &ChainParams,
    rng: &mut impl TryCryptoRng,
    new: &NewShop,
    now_ms: u64,
) -> Result<Registered, RegistrationError> {
    let file = key_file(place.keys_dir, &new.key_id)?;
    let dir = Arc::new(DataDir::open(place.data_dir)?);
    // Asked before the wallet and the database are opened, which makes their files.
    if dir.database_head(WALLET_FILE)?.is_none() {
        return Err(RegistrationError::NoWallet);
    }
    let wallet = Wallet::open(&dir)?;
    let account = if new.evidence {
        EVIDENCE_ACCOUNT
    } else {
        HOSTED_ACCOUNT
    };
    let key_of_account = wallet
        .viewing_key(account)?
        .ok_or(RegistrationError::NoAccount)?;
    let position = match &new.address {
        Some(address) => position_of(address, &wallet, &key_of_account, new.evidence)?,
        None => rng
            .try_next_u32()
            .map_err(|_| RegistrationError::Generator)?,
    };
    let key = Keys::new_text(rng).ok_or(RegistrationError::Generator)?;
    let row = NewMerchant {
        key_id: new.key_id.clone(),
        account,
        diversifier_index: position,
        payee: new.payee.clone(),
        open_cap: new.open_cap,
        daily_count_cap: new.daily_count_cap,
        daily_value_cap_zat: new.daily_value_cap_zat,
    };
    let mut db = Db::open(&dir)?;
    let shops = merchant::all(&db)?;
    if let Some(shop) = merchant::not_given(&shops, &wallet)? {
        return Err(RegistrationError::OtherShop(shop));
    }
    let mut notes = Vec::new();
    if new.address.is_some() {
        notes.push(COMPARE);
        notes.extend(no_old_key(&file));
    }
    if shops.is_empty() {
        notes.push(FIRST);
    }
    let mut written = false;
    let done = db.write(|tx| {
        merchant::register_in::<S>(tx, params, &wallet, &row, now_ms)?;
        // The key of a shop that a restore lost may still be there. It is replaced, never used again.
        let write = match new.address {
            Some(_) => secrets::replace,
            None => secrets::create,
        };
        write(&file, &key[..]).map_err(|e| match e {
            SecretError::Exists => RegistrationError::KeyExists(new.key_id.clone()),
            e => RegistrationError::KeyFile(e),
        })?;
        written = true;
        Ok(())
    });
    let stored = merchant::by_key_id(&db, &new.key_id);
    if let Err(error) = done {
        if !written {
            return Err(error);
        }
        // Only the end of the transaction can have failed, and that says not what is on disk.
        let error = Box::new(error);
        return Err(match stored {
            Ok(None) if std::fs::remove_file(&file).is_ok() => *error,
            Ok(None) => RegistrationError::FileLeft { error, file },
            _ => RegistrationError::Unknown { error },
        });
    }
    // The shop is there: an error from here on is not that it was refused.
    let read = stored.map_err(RegistrationError::from);
    let read = read.and_then(|shop| registered(&db, shop, file, notes));
    read.map_err(|e| RegistrationError::NotRead(Box::new(e)))
}

/// Gives the shop `key_id` a new API key in the place of the one it has. The service knows the old one
/// until it starts again.
pub fn new_key(
    place: Place<'_>,
    rng: &mut impl TryCryptoRng,
    key_id: &str,
) -> Result<Registered, RegistrationError> {
    let file = key_file(place.keys_dir, key_id)?;
    let db = Db::open_existing(&Arc::new(DataDir::open(place.data_dir)?))?;
    let notes = no_old_key(&file).into_iter().collect();
    let shop = registered(&db, merchant::by_key_id(&db, key_id)?, file, notes)?;
    let key = Keys::new_text(rng).ok_or(RegistrationError::Generator)?;
    secrets::replace(&shop.key_file, &key[..]).map_err(RegistrationError::NotReplaced)?;
    Ok(shop)
}

fn no_old_key(file: &Path) -> Option<&'static str> {
    matches!(file.try_exists(), Ok(false)).then_some(NO_OLD_KEY)
}

fn registered(
    db: &Db,
    shop: Option<Merchant>,
    key_file: PathBuf,
    notes: Vec<&'static str>,
) -> Result<Registered, RegistrationError> {
    let shop = shop.ok_or(RegistrationError::NoShop)?;
    Ok(Registered {
        same_payee: merchant::with_the_payee_of(db, &shop)?,
        shop,
        key_file,
        notes,
    })
}
