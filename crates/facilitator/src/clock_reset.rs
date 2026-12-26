//! What is done once after the clock of the server was ahead and was set right (`spec/v1.md` section 4).
//!
//! No call is accepted while the clock is behind the latest time at which one was. Setting that time
//! back would make old calls new, since their ids were let go. So whoever runs this has changed the key
//! of every merchant, and it is checked that none of the keys was ever used.

use std::path::Path;
use std::sync::Arc;

use pay_core::datadir::DataDir;

use crate::accepted;
use crate::api::Keys;
use crate::db::Db;
use crate::invoice;

pub use crate::accepted::ResetError;
pub use crate::invoice::IssuedLater;

/// What was found and done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockReset {
    /// The latest time at which a call was accepted, from before this run. 0 when there was nothing to
    /// set back.
    pub accepted_ms: u64,
    /// How many keys were read.
    pub keys: usize,
    /// The merchants with invoices from a time that is still to come, in the order of their rows. No
    /// invoice is changed, and each still counts for its day.
    pub later: Vec<IssuedLater>,
}

/// Sets the latest time at which a call was accepted in the database of `data_dir` back to 0. The keys
/// are read from `keys_dir` as the service reads them. The data directory is held for as long as this
/// runs, so no service uses it. Nothing is changed when this fails, or when that time is 0 already.
pub fn run(data_dir: &Path, keys_dir: &Path, now_ms: i64) -> Result<ClockReset, ResetError> {
    let dir = Arc::new(DataDir::open(data_dir).map_err(crate::db::DbError::from)?);
    let mut db = Db::open_existing(&dir)?;
    let keys = Keys::load(&db, keys_dir)?;
    let keys = keys.fingerprints();
    db.write(|tx| {
        Ok(ClockReset {
            accepted_ms: accepted::set_back(tx, &keys, now_ms)?,
            keys: keys.len(),
            later: invoice::issued_after(tx, now_ms)?,
        })
    })
}
