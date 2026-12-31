//! What the database says of one invoice, for the operator who has its nonce from the payer or the
//! merchant (`spec/v1.md` rule F8: the nonce is read, and never given back).

use std::path::Path;
use std::sync::Arc;

use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::settlement::PayoutTxId;
use rusqlite::OptionalExtension;

use crate::db::{Db, DbError, NOT_REFUSED};
use crate::payout;

/// One invoice. The numbers are those of the rows, as in the lines of the log. It has no `Debug`: the
/// transactions lead to the invoice.
#[derive(Clone, PartialEq, Eq)]
pub struct Found {
    pub row: i64,
    pub merchant_row: i64,
    pub issued_at_ms: i64,
    pub state: State,
    pub is_served: bool,
    /// Whether it was refused after a restore ([`crate::restore`]).
    pub is_refused: bool,
    /// The last reason to wait that the payout worker recorded. The invoice may have moved on since.
    pub waits_for: Option<String>,
    /// The transactions that the facilitator signed for its payout, oldest first, and what the database
    /// holds of the end of each. Without an end one may still be included. One can have been reverted or
    /// never sent, and one that somebody else sent is not among them.
    pub transactions: Vec<(PayoutTxId, Option<String>)>,
}

/// Looks for the invoice with this nonce in the database of `data_dir`, which is held meanwhile, so no
/// service uses it. A database of an older version is refused and stays as it is.
pub fn run(data_dir: &Path, nonce: &str) -> Result<Option<Found>, DbError> {
    let dir = Arc::new(DataDir::open(data_dir)?);
    let db = Db::open_present(&dir)?;
    let sql = format!(
        "SELECT i.id, i.merchant_id, i.issued_at_ms, i.state, i.served_at_ms IS NOT NULL, \
        NOT (i.{NOT_REFUSED}), w.reason \
        FROM invoice i LEFT JOIN payout_wait w ON w.invoice_id = i.id WHERE i.nonce = ?1"
    );
    let found = db.conn().query_row(&sql, [nonce], |row| {
        let state: String = row.get(3)?;
        Ok(State::from_name(&state).map(|state| {
            Ok::<_, rusqlite::Error>(Found {
                row: row.get(0)?,
                merchant_row: row.get(1)?,
                issued_at_ms: row.get(2)?,
                state,
                is_served: row.get(4)?,
                is_refused: row.get(5)?,
                waits_for: row.get(6)?,
                transactions: Vec::new(),
            })
        }))
    });
    match found.optional()? {
        None => Ok(None),
        Some(None) => Err(DbError::Corrupt("state")),
        Some(Some(found)) => {
            let mut found = found?;
            found.transactions = payout::signed(db.conn(), found.row)?;
            Ok(Some(found))
        }
    }
}
