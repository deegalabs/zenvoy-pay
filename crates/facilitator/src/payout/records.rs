//! The rows of the payouts (`migrations/0011.sql`). Nothing here decides anything.

use pay_core::invoice::State;
use pay_core::settlement::{Attempt, PayoutTxId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::db::DbError;

/// The states in which an invoice waits for its payout or for the end of it.
const OPEN: [State; 3] = [State::Settling, State::FailedPayout, State::Confirmed];

/// An invoice that a payout may follow.
pub(super) struct Open {
    pub id: i64,
    pub nonce: String,
    /// The account the merchant is paid in on the Zcash chain.
    pub account: u32,
}

/// The invoices that a payout may follow. Those with a signed transaction come first: after a start the
/// adapter has to know their transactions before it signs another one.
pub(super) fn open(conn: &Connection) -> Result<Vec<Open>, DbError> {
    let sql =
        "SELECT i.id, i.nonce, m.account FROM invoice i JOIN merchant m ON m.id = i.merchant_id \
        WHERE i.state IN (?1, ?2, ?3) \
        ORDER BY NOT EXISTS (SELECT 1 FROM payout_attempt WHERE invoice_id = i.id), \
        i.state = ?3, i.id";
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(OPEN.map(State::name), |row| {
        Ok(Open {
            id: row.get(0)?,
            nonce: row.get(1)?,
            account: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The row of `payout`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Queued {
    pub setbacks: u32,
    pub next_try_ms: i64,
}

pub(super) fn queue(tx: &Transaction<'_>, id: i64, now_ms: i64) -> Result<(), DbError> {
    let sql = "INSERT INTO payout (invoice_id, queued_at_ms) VALUES (?1, ?2)";
    tx.execute(sql, params![id, now_ms])?;
    Ok(())
}

pub(super) fn queued(conn: &Connection, id: i64) -> Result<Queued, DbError> {
    let sql = "SELECT setbacks, next_try_ms FROM payout WHERE invoice_id = ?1";
    let found = conn.query_row(sql, [id], |row| {
        Ok(Queued {
            setbacks: row.get(0)?,
            next_try_ms: row.get(1)?,
        })
    });
    found.optional()?.ok_or(DbError::Corrupt("payout"))
}

pub(super) fn set_back(
    tx: &Transaction<'_>,
    id: i64,
    setbacks: u32,
    next_try_ms: i64,
) -> Result<(), DbError> {
    let sql = "UPDATE payout SET setbacks = ?2, next_try_ms = ?3 WHERE invoice_id = ?1";
    tx.execute(sql, params![id, setbacks, next_try_ms])?;
    Ok(())
}

/// What became of a signed transaction, for the record. While it is not known the transaction may be
/// included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// It was in a block, and it paid nothing.
    Reverted,
    /// Its account nonce was used by another transaction.
    CannotLand,
    /// The contract holds a payment of the invoice, which may be by this transaction.
    Paid,
    /// It was not handed to the adapter before the contract held a payment of the invoice.
    NeverSent,
    /// The same as [`Outcome::Paid`], but the adapter cannot account for this transaction.
    NotProven,
}

impl Outcome {
    const fn name(self) -> &'static str {
        match self {
            Self::Reverted => "reverted",
            Self::CannotLand => "cannot_land",
            Self::Paid => "paid",
            Self::NeverSent => "never_sent",
            Self::NotProven => "not_proven",
        }
    }
}

/// A row of `payout_attempt`.
pub(super) struct Stored {
    pub id: i64,
    pub attempt: Attempt,
    pub handed_in: bool,
    /// Whether nothing is known of its end.
    pub is_open: bool,
}

/// The signed transactions of an invoice, oldest first.
pub(super) fn attempts(conn: &Connection, id: i64) -> Result<Vec<Stored>, DbError> {
    let sql = "SELECT id, txid, record, handed_in_at_ms IS NOT NULL, outcome IS NULL \
        FROM payout_attempt WHERE invoice_id = ?1 ORDER BY id";
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([id], |row| {
        Ok(Stored {
            id: row.get(0)?,
            attempt: Attempt {
                tx: row.get(1)?,
                record: row.get(2)?,
            },
            handed_in: row.get(3)?,
            is_open: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The id of each signed transaction of an invoice and the name of its [`Outcome`], oldest first.
pub(crate) fn signed(
    conn: &Connection,
    id: i64,
) -> Result<Vec<(PayoutTxId, Option<String>)>, DbError> {
    let sql = "SELECT txid, outcome FROM payout_attempt WHERE invoice_id = ?1 ORDER BY id";
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(super) fn store(
    tx: &Transaction<'_>,
    id: i64,
    attempt: &Attempt,
    now_ms: i64,
) -> Result<(), DbError> {
    let sql = "INSERT INTO payout_attempt (invoice_id, txid, record, signed_at_ms) \
        VALUES (?1, ?2, ?3, ?4)";
    tx.execute(sql, params![id, attempt.tx, attempt.record, now_ms])?;
    Ok(())
}

/// Writes that the attempt is handed in from now on. The first time stays.
pub(super) fn hand_in(tx: &Transaction<'_>, attempt: i64, now_ms: i64) -> Result<(), DbError> {
    let sql = "UPDATE payout_attempt SET handed_in_at_ms = ?2 \
        WHERE id = ?1 AND handed_in_at_ms IS NULL";
    tx.execute(sql, params![attempt, now_ms])?;
    Ok(())
}

/// Writes what became of an attempt, or with `None` that it may be included again after all.
pub(super) fn end(
    tx: &Transaction<'_>,
    attempt: i64,
    outcome: Option<Outcome>,
) -> Result<(), DbError> {
    let sql = "UPDATE payout_attempt SET outcome = ?2 WHERE id = ?1";
    tx.execute(sql, params![attempt, outcome.map(Outcome::name)])?;
    Ok(())
}

/// Ends the attempts of an invoice that were never handed in. Nobody hands them in after that.
pub(super) fn never_sent(tx: &Transaction<'_>, id: i64) -> Result<(), DbError> {
    let sql = "UPDATE payout_attempt SET outcome = ?2 \
        WHERE invoice_id = ?1 AND outcome IS NULL AND handed_in_at_ms IS NULL";
    tx.execute(sql, params![id, Outcome::NeverSent.name()])?;
    Ok(())
}

/// The transactions of a deployment whose end is not known, of every invoice.
pub(super) fn unended(conn: &Connection, deployment: &str) -> Result<Vec<PayoutTxId>, DbError> {
    let sql = "SELECT a.txid FROM payout_attempt a JOIN invoice i ON i.id = a.invoice_id \
        WHERE a.outcome IS NULL AND i.deployment = ?1";
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([deployment], |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Writes why an invoice waits, and says whether that is another reason than before.
pub(super) fn wait(
    tx: &Transaction<'_>,
    id: i64,
    reason: &str,
    detail: Option<&str>,
    now_ms: i64,
) -> Result<bool, DbError> {
    let sql =
        "INSERT INTO payout_wait (invoice_id, reason, detail, since_ms) VALUES (?1, ?2, ?3, ?4) \
        ON CONFLICT (invoice_id) DO UPDATE SET reason = excluded.reason, detail = excluded.detail, \
        since_ms = excluded.since_ms \
        WHERE reason IS NOT excluded.reason OR detail IS NOT excluded.detail";
    Ok(tx.execute(sql, params![id, reason, detail, now_ms])? == 1)
}

pub(super) fn waits_no_more(tx: &Transaction<'_>, id: i64) -> Result<(), DbError> {
    tx.execute("DELETE FROM payout_wait WHERE invoice_id = ?1", [id])?;
    Ok(())
}

/// Removes the reasons of invoices that wait for no payout now.
pub(super) fn forget_waits(tx: &Transaction<'_>) -> Result<(), DbError> {
    let sql = "DELETE FROM payout_wait WHERE invoice_id IN \
        (SELECT id FROM invoice WHERE state NOT IN (?1, ?2, ?3))";
    tx.execute(sql, OPEN.map(State::name))?;
    Ok(())
}

/// The chain tip as the watcher last stored it, and when it was read.
pub(super) fn tip(conn: &Connection) -> Result<Option<(u32, u64)>, DbError> {
    let sql = "SELECT tip, tip_read_at_ms FROM scan";
    let tip: (Option<u32>, Option<u64>) =
        conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(tip.0.zip(tip.1))
}
