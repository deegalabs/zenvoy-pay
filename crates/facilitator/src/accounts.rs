//! Putting the two accounts of the service into its wallet, from the folder of viewing keys that the
//! operator made on another machine. No error of this module shows a key.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use pay_core::datadir::{DataDir, DataDirError};
use pay_core::key_folder::{self, EVIDENCE_ACCOUNT, HOSTED_ACCOUNT};
use pay_core::secrets::{Folder, SecretError};
use zcash_watch::{
    import_accounts, AccountKeys, BirthdaySource, ImportError, KeyError, SourceError, ViewingKey,
    Wallet, WalletError, WalletScan, WALLET_FILE,
};

use crate::db::{followed, Db, DbError, Followed};
use crate::merchant::{self, Merchant};

/// The position of the check address in its account. No shop is given it.
const CHECK_POSITION: u32 = 0;

/// What the operator brought apart from the folder: the check addresses, and the birthday. As they
/// were typed: they are compared, and never printed.
pub struct Checks {
    pub hosted: OsString,
    pub evidence: OsString,
    pub birthday: OsString,
}

/// Why the accounts were not put into the wallet.
#[derive(Debug, thiserror::Error)]
pub enum AccountsError {
    #[error("the folder of viewing keys: {0}")]
    Folder(SecretError),
    #[error("the folder of viewing keys must hold {names} and nothing else; if the seed was in it, the seed is no longer secret: make another", names = key_folder::FILES.join(", "))]
    Files,
    #[error("the file {0}: {1}")]
    File(&'static str, SecretError),
    #[error("the file {0}: {1}")]
    Key(&'static str, KeyError),
    #[error(
        "the file {} does not hold a block height above 0",
        key_folder::BIRTHDAY
    )]
    Birthday,
    #[error("the key in {0} does not give the check address; nothing was written")]
    Check(&'static str),
    #[error("the birthday in the folder is not the one of the check; nothing was written")]
    OtherBirthday,
    #[error("the keys do not give the address of the shop {0}, which is in the database: they are not the keys this service had; nothing was written")]
    OtherShop(String),
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("the birthday {birthday} is above {invoice}, where the oldest invoice was issued; a payment to it could be missed")]
    AboveInvoice { birthday: u32, invoice: u32 },
    /// A wallet that starts again says nothing about what the database already took from the lost one.
    #[error("the database has followed a wallet already, and this wallet has not followed the chain with both accounts: restore the wallet file from its backup, and leave the database where it is")]
    WalletLost,
    #[error("{0}. When the service never ran on this wallet, move the files that start with {WALLET_FILE} away and run the command again")]
    Started(ImportError),
    #[error(transparent)]
    Import(ImportError),
    #[error("the wallet: {0}")]
    Wallet(#[from] WalletError),
    #[error(transparent)]
    Source(#[from] SourceError),
}

/// The accounts of one folder, whose keys gave the check addresses.
pub struct Accounts {
    birthday: u32,
    keys: [(u32, ViewingKey); 2],
}

impl Accounts {
    /// Reads the folder at `path`, which only this user may read, and compares its keys with `checks`.
    pub fn read(path: &Path, checks: &Checks) -> Result<Self, AccountsError> {
        let folder = Folder::open(path).map_err(AccountsError::Folder)?;
        let mut names = folder.names().map_err(AccountsError::Folder)?;
        let mut expected = key_folder::FILES.map(OsString::from);
        names.sort();
        expected.sort();
        if names != expected {
            return Err(AccountsError::Files);
        }
        let load = |name| folder.load(name).map_err(|e| AccountsError::File(name, e));
        let key = |name, check: &OsString| {
            let refused = |e| AccountsError::Key(name, e);
            let key = ViewingKey::from_text(load(name)?.expose()).map_err(refused)?;
            let address = key.address(CHECK_POSITION).map_err(refused)?;
            if *check != *address.text {
                return Err(AccountsError::Check(name));
            }
            Ok(key)
        };
        let hosted = key(key_folder::HOSTED, &checks.hosted)?;
        let evidence = key(key_folder::EVIDENCE, &checks.evidence)?;
        let birthday = key_folder::birthday(load(key_folder::BIRTHDAY)?.expose())
            .ok_or(AccountsError::Birthday)?;
        if *checks.birthday != *birthday.to_string() {
            return Err(AccountsError::OtherBirthday);
        }
        Ok(Self {
            birthday,
            keys: [(HOSTED_ACCOUNT, hosted), (EVIDENCE_ACCOUNT, evidence)],
        })
    }

    /// The height the accounts are scanned from.
    pub fn birthday(&self) -> u32 {
        self.birthday
    }

    /// Whether the key of the shop's account gives the address its payers were told.
    fn give(&self, shop: &Merchant) -> bool {
        let key = self.keys.iter().find(|(n, _)| *n == shop.account);
        let address = key.and_then(|(_, key)| key.address(shop.diversifier_index).ok());
        address.is_some_and(|a| a.text == shop.address && a.receiver == shop.receiver)
    }
}

/// Puts `accounts` into the wallet in `data_dir`, and gives the numbers of those that were not there.
/// The service must be stopped: the directory is locked meanwhile.
pub async fn import(
    data_dir: &Path,
    accounts: &Accounts,
    source: &impl BirthdaySource,
) -> Result<Vec<u32>, AccountsError> {
    let dir = Arc::new(DataDir::open(data_dir)?);
    let (database, shops) = match Db::open_existing(&dir) {
        Ok(db) => (followed(&db)?, merchant::all(&db)?),
        // Before the first shop there is none.
        Err(DbError::NoDatabase) => {
            let nothing = Followed {
                oldest_invoice: None,
                a_wallet: false,
            };
            (nothing, Vec::new())
        }
        Err(e) => return Err(e.into()),
    };
    let birthday = accounts.birthday;
    if let Some(invoice) = database.oldest_invoice.filter(|height| birthday > *height) {
        return Err(AccountsError::AboveInvoice { birthday, invoice });
    }
    // The wallet alone decides which payments are seen: with other keys, none of these shops' are.
    for shop in shops {
        if !accounts.give(&shop) {
            return Err(AccountsError::OtherShop(shop.key_id));
        }
    }
    // Asked before the wallet is opened, which makes the file.
    if database.a_wallet && dir.database_head(WALLET_FILE)?.is_none() {
        return Err(AccountsError::WalletLost);
    }
    let mut wallet = Wallet::open(&dir)?;
    if database.a_wallet {
        // A new account sends the whole wallet back to its birthday, so a missing one is no better
        // than a wallet that never followed the chain.
        let mut the_same = wallet.fully_scanned()?.is_some();
        for (account, _) in &accounts.keys {
            the_same &= wallet.viewing_key(*account)?.is_some();
        }
        if !the_same {
            return Err(AccountsError::WalletLost);
        }
    }
    let imported = import_accounts(&mut wallet, source, birthday, &accounts.keys).await;
    imported.map_err(|e| match e {
        ImportError::OtherKey(_)
        | ImportError::OtherBirthday { .. }
        | ImportError::Wallet(
            WalletError::KeyExists | WalletError::FirstState(_) | WalletError::NoteTree(_),
        ) => AccountsError::Started(e),
        e => AccountsError::Import(e),
    })
}
