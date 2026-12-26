//! What the database keeps of accepted calls after their ids are let go: the latest time at which one
//! was accepted, and the keys they were signed with (`0009.sql`). No other file writes either table.

use merchant_client::mac::Fingerprint;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::db::DbError;
use crate::merchant::MerchantId;

/// The latest time of the clock at which a call was accepted.
pub(crate) fn latest(conn: &Connection) -> Result<u64, DbError> {
    Ok(conn.query_row("SELECT latest_ms FROM accepted", [], |row| row.get(0))?)
}

/// Writes the time and the key of a call that is accepted. The time is not before [`latest`].
pub(crate) fn note(
    tx: &Transaction<'_>,
    latest_ms: i64,
    merchant: MerchantId,
    fingerprint: &Fingerprint,
) -> Result<(), DbError> {
    tx.execute("UPDATE accepted SET latest_ms = ?1", [latest_ms])?;
    // Read first: every call but the first one of a key finds its row.
    if used_after(tx, fingerprint)?.is_none() {
        let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) \
            SELECT ?1, ?2, resets FROM accepted";
        tx.execute(sql, params![fingerprint.bytes(), merchant.row_id()])?;
    }
    Ok(())
}

/// How many resets there had been when the first call was accepted under this key. `None` for a key
/// that was never used.
fn used_after(conn: &Connection, fingerprint: &Fingerprint) -> Result<Option<i64>, DbError> {
    let sql = "SELECT resets FROM used_key WHERE fingerprint = ?1";
    let found = conn.query_row(sql, [fingerprint.bytes()], |row| row.get(0));
    Ok(found.optional()?)
}
