//! What is done once after the invoice database was put back from a backup (`spec/v1.md` rule V6).
//!
//! The restored file does not hold what was served after the backup was made, and nothing in it says
//! that it is one. So whoever restored it runs this, and no invoice that the file holds as not served
//! is served after that.

use std::path::Path;
use std::sync::Arc;

use pay_core::datadir::DataDir;

use crate::db::{refuse_unserved, refused, Db, DbError, Refused, Restored};

/// Refuses every invoice in the database of `data_dir` that was not served, and gives all that are
/// refused, also by an earlier run. The directory is held for as long as this runs, so no service uses it. One
/// without a database is refused: its path is wrong, or the backup is not in place.
pub fn run(data_dir: &Path, now_ms: i64) -> Result<Restored, DbError> {
    let dir = Arc::new(DataDir::open(data_dir)?);
    Db::open_existing(&dir)?.write(|tx| refuse_unserved(tx, now_ms))
}

/// Gives every invoice that a restore refused, as it is now, and refuses none. The directory is held for as
/// long as this runs. A database of an older version is refused and stays as it is.
pub fn list(data_dir: &Path) -> Result<Vec<Refused>, DbError> {
    let dir = Arc::new(DataDir::open(data_dir)?);
    refused(Db::open_present(&dir)?.conn())
}
