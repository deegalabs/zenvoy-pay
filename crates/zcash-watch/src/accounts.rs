//! Putting accounts into the wallet: all of them from one answer of the server, and none of them
//! before everything that can be checked was checked.

use std::future::Future;

use zcash_client_backend::data_api::AccountBirthday;

use crate::keys::ViewingKey;
use crate::lightwalletd::Lightwalletd;
use crate::source::{ChainSource, SourceError};
use crate::wallet::{AccountKeys, Wallet, WalletError};

/// How far below the tip a birthday lies at least. The chain can still replace the blocks above, and
/// with them the state an account is imported with.
pub const MIN_DEPTH: u32 = 100;

/// A chain source that also gives what an account is imported with.
pub trait BirthdaySource: ChainSource {
    /// The state of the chain before the block `height`.
    fn birthday(
        &self,
        height: u32,
    ) -> impl Future<Output = Result<AccountBirthday, SourceError>> + Send;
}

impl BirthdaySource for Lightwalletd {
    async fn birthday(&self, height: u32) -> Result<AccountBirthday, SourceError> {
        // The client's own question, which has the same name and comes first.
        Lightwalletd::birthday(self, height).await
    }
}

/// Why accounts were not imported.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error(transparent)]
    Wallet(#[from] WalletError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error("two accounts have the same viewing key")]
    SameKey,
    #[error("account {0} is in the wallet with another viewing key")]
    OtherKey(u32),
    #[error("account {account} is in the wallet with the birthday {there}, not {asked}")]
    OtherBirthday {
        account: u32,
        there: u32,
        asked: u32,
    },
    #[error("the birthday {birthday} is not at least {MIN_DEPTH} blocks below the tip {tip}")]
    TooRecent { birthday: u32, tip: u32 },
    #[error("the chain server gave the state of another block than the birthday's")]
    OtherState,
}

/// Imports `accounts`, all scanned from the height `birthday`, and gives the numbers of those that
/// were not in the wallet yet.
///
/// An account that is there with the same key and birthday is left as it is, so a run that stopped
/// between two accounts can be repeated. The server is asked only when an account is missing, and
/// once: the same answer goes to every account.
pub async fn import_accounts(
    wallet: &mut Wallet,
    source: &impl BirthdaySource,
    birthday: u32,
    accounts: &[(u32, ViewingKey)],
) -> Result<Vec<u32>, ImportError> {
    for (at, (_, key)) in accounts.iter().enumerate() {
        if accounts[..at].iter().any(|(_, other)| other.is(key)) {
            return Err(ImportError::SameKey);
        }
    }
    let mut missing = Vec::new();
    for (account, key) in accounts {
        let Some(there) = wallet.viewing_key(*account)? else {
            missing.push((*account, key));
            continue;
        };
        if !there.is(key) {
            return Err(ImportError::OtherKey(*account));
        }
        let there = wallet
            .birthday(*account)?
            .ok_or(WalletError::Library("birthday of an account"))?;
        if there != birthday {
            return Err(ImportError::OtherBirthday {
                account: *account,
                there,
                asked: birthday,
            });
        }
    }
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let tip = source.tip().await?;
    if birthday > tip.saturating_sub(MIN_DEPTH) {
        return Err(ImportError::TooRecent { birthday, tip });
    }
    let state = source.birthday(birthday).await?;
    if u32::from(state.height()) != birthday {
        return Err(ImportError::OtherState);
    }
    for (account, key) in &missing {
        wallet.import(*account, key, &state)?;
    }
    Ok(missing.into_iter().map(|(account, _)| account).collect())
}
