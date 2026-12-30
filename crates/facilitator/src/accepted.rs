//! What the database keeps of accepted calls after their ids are let go: the latest time at which one
//! was accepted, and the keys they were signed with (`0009.sql`). No other file writes either table.

use merchant_client::mac::Fingerprint;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::api::KeysError;
use crate::db::DbError;
use crate::merchant::MerchantId;

/// The version of the database that writes down which keys were used (`0009.sql`).
pub(crate) const KEYS_SINCE: usize = 9;

/// Why the latest time at which a call was accepted was not set back. No text holds a key or a
/// fingerprint.
#[derive(Debug, thiserror::Error)]
pub enum ResetError {
    #[error(
        "the clock is not behind; nothing to reset: \
        it is at {now_ms}, and the last call was accepted at {accepted_ms}"
    )]
    NotBehind { accepted_ms: u64, now_ms: i64 },
    /// No call was accepted yet, as far as the time says.
    #[error("the time of the last accepted call is 0 and was never set back; nothing to reset")]
    NothingAccepted,
    /// A file from before [`KEYS_SINCE`], or one that was brought to it with calls accepted before.
    #[error("the database does not hold which keys its accepted calls were signed with")]
    KeysUnknown,
    /// The key ids, in the order of the merchants.
    #[error("every key must be a new one, and these were used before: {}", .0.join(", "))]
    Used(Vec<String>),
    #[error(transparent)]
    Keys(#[from] KeysError),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for ResetError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// The latest time of the clock at which a call was accepted.
pub(crate) fn latest(conn: &Connection) -> Result<u64, DbError> {
    Ok(conn.query_row("SELECT latest_ms FROM accepted", [], |row| row.get(0))?)
}

/// Fails for a key that is [`Unusable`]. The caller then accepts nothing and writes nothing.
pub(crate) fn may_use(
    tx: &Transaction<'_>,
    merchant: MerchantId,
    fingerprint: &Fingerprint,
) -> Result<(), DbError> {
    match unusable(tx, merchant, fingerprint)? {
        None => Ok(()),
        Some(Unusable::Replaced) => Err(DbError::Corrupt("clock reset")),
        Some(Unusable::OfAnother) => Err(DbError::Corrupt("used key")),
    }
}

/// Writes the time and the key of a call that is accepted, under a key that [`may_use`] let through in
/// this transaction. The time is not before [`latest`].
pub(crate) fn note(
    tx: &Transaction<'_>,
    latest_ms: i64,
    merchant: MerchantId,
    fingerprint: &Fingerprint,
) -> Result<(), DbError> {
    tx.execute("UPDATE accepted SET latest_ms = ?1", [latest_ms])?;
    // Read first: every call but the first one of a key finds its row.
    if first_use(tx, fingerprint)?.is_some() {
        return Ok(());
    }
    let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) \
        SELECT ?1, ?2, resets FROM accepted";
    tx.execute(sql, params![fingerprint.bytes(), merchant.row_id()])?;
    Ok(())
}

/// Why the service does not start with a key, and accepts no call under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unusable {
    /// A call was accepted under it before the time was last set back, whoever had the key then. The
    /// ids of such calls were let go, so with the key they could be accepted again.
    #[error("replaced after a clock reset")]
    Replaced,
    /// A call was accepted under it when another merchant had it.
    #[error("used by another merchant")]
    OfAnother,
}

/// Why `merchant` may not use this key, if it may not. A key that is both is told as replaced.
pub(crate) fn unusable(
    conn: &Connection,
    merchant: MerchantId,
    fingerprint: &Fingerprint,
) -> Result<Option<Unusable>, DbError> {
    match first_use(conn, fingerprint)? {
        Some(first) => first.unusable(conn, merchant),
        None => Ok(None),
    }
}

/// Sets the time back to 0 and gives the one from before, 0 when it is set back already. `keys`
/// are all that the service would start with, by key id. None of them may have been used, by whichever
/// merchant.
pub(crate) fn set_back(
    tx: &Transaction<'_>,
    keys: &[(&str, Fingerprint)],
    now_ms: i64,
) -> Result<u64, ResetError> {
    let sql = "SELECT latest_ms, resets, \
        keys_unknown OR NOT EXISTS (SELECT 1 FROM used_key) FROM accepted";
    let (accepted_ms, resets, keys_unknown): (u64, i64, bool) =
        tx.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    match (accepted_ms, resets) {
        (0, 0) => return Err(ResetError::NothingAccepted),
        (0, _) => return Ok(0),
        _ => {}
    }
    if u64::try_from(now_ms).is_ok_and(|now| now >= accepted_ms) {
        return Err(ResetError::NotBehind {
            accepted_ms,
            now_ms,
        });
    }
    if keys_unknown {
        return Err(ResetError::KeysUnknown);
    }
    let mut used = Vec::new();
    for (key_id, fingerprint) in keys {
        if first_use(tx, fingerprint)?.is_some() {
            used.push((*key_id).to_owned());
        }
    }
    if !used.is_empty() {
        return Err(ResetError::Used(used));
    }
    tx.execute("UPDATE accepted SET latest_ms = 0, resets = resets + 1", [])?;
    Ok(accepted_ms)
}

/// The first call that was accepted under a key.
struct FirstUse {
    merchant_row: i64,
    /// How many times the time had been set back then.
    resets: i64,
}

impl FirstUse {
    fn unusable(
        &self,
        conn: &Connection,
        merchant: MerchantId,
    ) -> Result<Option<Unusable>, DbError> {
        let resets: i64 = conn.query_row("SELECT resets FROM accepted", [], |row| row.get(0))?;
        if self.resets < resets {
            return Ok(Some(Unusable::Replaced));
        }
        Ok((self.merchant_row != merchant.row_id()).then_some(Unusable::OfAnother))
    }
}

/// `None` for a key that was never used.
fn first_use(conn: &Connection, fingerprint: &Fingerprint) -> Result<Option<FirstUse>, DbError> {
    let sql = "SELECT merchant_id, resets FROM used_key WHERE fingerprint = ?1";
    let found = conn.query_row(sql, [fingerprint.bytes()], |row| {
        Ok(FirstUse {
            merchant_row: row.get(0)?,
            resets: row.get(1)?,
        })
    });
    Ok(found.optional()?)
}
