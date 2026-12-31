//! The invoice database: one SQLite file in a [`DataDir`], opened here and nowhere else.
//!
//! The schema moves forward only, by the SQL files of `migrations/` in their order. The migrations
//! that a start has to run share one transaction with the version they leave, so a failure leaves the
//! version from before that start. A file of a later version, or a file that is not an invoice
//! database, is refused and its content stays as it was; a log that lies beside it may be folded into
//! it by the database library. Whoever puts a file into the data directory as the service user is
//! trusted with what the library does with it.
//!
//! No code of this process opens the database file, or a file the library keeps beside it, with
//! anything but the library while a connection
//! to it is open: closing any other handle of a file drops the locks the library holds on it, and
//! another program would then take the database for unused and remove its log.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pay_core::datadir::{DataDir, DataDirError};
use pay_core::invoice::State;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

/// The name of the database file in its data directory. The wallet database of the watcher is another
/// file.
pub const FILE: &str = "invoices.sqlite";

/// The name a backup has until it is whole and checked.
const PARTIAL: &str = "invoices.sqlite.partial";

/// What the database library may leave beside a database file.
const BESIDE: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// Marks a file as an invoice database of this service (`PRAGMA application_id`).
const APPLICATION_ID: i32 = 0x7a70_6179;

/// The schema, one entry per version.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001.sql"),
    include_str!("../migrations/0002.sql"),
    include_str!("../migrations/0003.sql"),
    include_str!("../migrations/0004.sql"),
    include_str!("../migrations/0005.sql"),
    include_str!("../migrations/0006.sql"),
    include_str!("../migrations/0007.sql"),
    include_str!("../migrations/0008.sql"),
    include_str!("../migrations/0009.sql"),
    include_str!("../migrations/0010.sql"),
    include_str!("../migrations/0011.sql"),
];

/// How long a statement waits for another connection of this process before it fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How often, and how far apart, a backup asks again for a database that is busy.
const BACKUP_TRIES: u32 = 50;
const BACKUP_WAIT: Duration = Duration::from_millis(100);

/// One connection is opened at a time, and one backup written: the first connection of a new file
/// creates it. The lock holds one entry for each open connection of this process: the address of its
/// data directory. While a directory has an entry, its database is read through the library only.
static OPENING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The entry of one open connection. It keeps the data directory held, so the address stays its own.
#[derive(Debug)]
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

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("the database has schema version {found}; this program knows up to {known}")]
    NewerSchema { found: i64, known: usize },
    #[error("the database has schema version {found}; this needs {oldest} or later")]
    OlderSchema { found: usize, oldest: usize },
    #[error("the file is not an invoice database of this service")]
    NotOurs,
    #[error("there is a log of a database and no database: restore the file it belongs to")]
    LogAlone,
    #[error("no database was found in the data directory")]
    NoDatabase,
    #[error("the database did not take the setting {0}")]
    Setting(&'static str),
    #[error("the database holds a {0} this program did not write")]
    Corrupt(&'static str),
    #[error("the directory of the backup holds a database file already: {0}")]
    BackupExists(String),
    #[error("the backup did not finish: the database stayed busy")]
    BackupBusy,
    #[error("the backup is damaged: {0}")]
    BackupDamaged(String),
}

/// The settings every connection has, read from the connection itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub journal_mode: String,
    pub synchronous: i64,
    pub foreign_keys: bool,
    pub trusted_schema: bool,
    pub recursive_triggers: bool,
    pub busy_timeout_ms: i64,
}

impl Settings {
    /// WAL, so a reader does not stop the writer; synchronous FULL, so a commit that was answered is
    /// on disk: this file holds the only record that an invoice was served. Recursive triggers, so
    /// that a statement which replaces a row runs the triggers that keep rows (`0001.sql`).
    pub fn required() -> Self {
        Self {
            journal_mode: "wal".to_owned(),
            synchronous: 2,
            foreign_keys: true,
            trusted_schema: false,
            recursive_triggers: true,
            busy_timeout_ms: BUSY_TIMEOUT.as_millis() as i64,
        }
    }
}

/// One connection to the invoice database. It keeps the data directory held.
#[derive(Debug)]
pub struct Db {
    // Closed before its entry is removed: fields are dropped in this order.
    conn: Connection,
    _live: Live,
}

impl Db {
    /// Opens the database of `dir`, creating or migrating it to the version of this program.
    pub fn open(dir: &Arc<DataDir>) -> Result<Self, DbError> {
        Self::open_with(dir, MIGRATIONS, 0)
    }

    /// As [`Db::open`], and never creates the database. A file that is missing, or in which this service
    /// never made a table, is refused, and the directory stays as it was.
    pub fn open_existing(dir: &Arc<DataDir>) -> Result<Self, DbError> {
        Self::open_since(dir, 1)
    }

    /// As [`Db::open_existing`], and also refuses a database from before version `oldest`, which stays at
    /// the version it has.
    pub(crate) fn open_since(dir: &Arc<DataDir>, oldest: usize) -> Result<Self, DbError> {
        Self::open_with(dir, MIGRATIONS, oldest)
    }

    /// As [`Db::open_since`] with the version of this program, so no table is changed.
    pub(crate) fn open_present(dir: &Arc<DataDir>) -> Result<Self, DbError> {
        Self::open_since(dir, MIGRATIONS.len())
    }

    /// With 0 as `oldest` a database that is missing is created.
    fn open_with(dir: &Arc<DataDir>, migrations: &[&str], oldest: usize) -> Result<Self, DbError> {
        let must_exist = oldest > 0;
        let mut live = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        dir.check_files()?;
        refuse_lone_log(dir)?;
        if !live.contains(&Live::of(dir)) {
            // No connection of this process is open on the file, so its bytes may be read.
            refuse_foreign_bytes(dir)?;
        }
        if must_exist && !dir.file(FILE)?.try_exists().map_err(DataDirError::Io)? {
            return Err(DbError::NoDatabase);
        }
        let mut conn = open_file(dir, FILE, must_exist)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        if untouched(&conn)? {
            if must_exist {
                return Err(DbError::NoDatabase);
            }
            // Into the file itself, before it has a write-ahead log: from its first commit on, the
            // file says whose it is.
            conn.pragma_update(None, "application_id", APPLICATION_ID)?;
        }
        // Before the first setting: the journal mode is written into the file.
        let found = recognise(&conn, migrations.len())?;
        if found == 0 && must_exist {
            return Err(DbError::NoDatabase);
        }
        if found < oldest {
            return Err(DbError::OlderSchema { found, oldest });
        }
        configure(&conn)?;
        migrate(&mut conn, migrations)?;
        // After the last step that can fail: an entry is removed only by the connection it is for.
        live.push(Live::of(dir));
        Ok(Self {
            conn,
            _live: Live(Arc::clone(dir)),
        })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Runs `work` in one transaction that holds the write lock from its start. Nothing of it stays
    /// when `work` fails.
    pub fn write<T, E: From<DbError>>(
        &mut self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;
        let done = work(&tx)?;
        tx.commit().map_err(DbError::from)?;
        Ok(done)
    }

    pub fn schema_version(&self) -> Result<i64, DbError> {
        Ok(user_version(&self.conn)?)
    }

    pub fn settings(&self) -> Result<Settings, DbError> {
        Ok(settings(&self.conn)?)
    }

    /// Writes a copy of the database into `to`, another data directory that holds no database yet,
    /// through SQLite's backup API: a copy of the file itself can be torn while the service writes.
    /// The copy gets the name of a database only after it was checked, so a backup that failed before
    /// that leaves no file that could be taken for one. An error after it (the directory could not be
    /// synced or read again) leaves the whole copy under its name. While a backup is written, no
    /// new connection of this process is opened, and dropping one does not return: both wait for it.
    pub fn backup_to(&self, to: &DataDir) -> Result<(), DbError> {
        self.backup_with(to, BACKUP_TRIES, BACKUP_WAIT)
    }

    fn backup_with(&self, to: &DataDir, tries: u32, wait: Duration) -> Result<(), DbError> {
        let _one = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        to.check_files()?;
        for name in [FILE, PARTIAL] {
            for beside in BESIDE {
                let found = format!("{name}{beside}");
                if to.file(&found)?.symlink_metadata().is_ok() {
                    return Err(DbError::BackupExists(found));
                }
            }
        }
        let copied = self.copy_to(to, tries, wait);
        // Whole or not, nothing of the copy stays under its first name.
        for beside in &BESIDE[1..] {
            let _ = std::fs::remove_file(to.file(&format!("{PARTIAL}{beside}"))?);
        }
        if let Err(failed) = copied {
            let _ = std::fs::remove_file(to.file(PARTIAL)?);
            return Err(failed);
        }
        if let Err(failed) = std::fs::rename(to.file(PARTIAL)?, to.file(FILE)?) {
            let _ = std::fs::remove_file(to.file(PARTIAL)?);
            return Err(DataDirError::Io(failed).into());
        }
        to.sync().map_err(DataDirError::Io)?;
        Ok(to.check_files()?)
    }

    fn copy_to(&self, to: &DataDir, tries: u32, wait: Duration) -> Result<(), DbError> {
        let mut copy = open_file(to, PARTIAL, false)?;
        {
            let backup = Backup::new(&self.conn, &mut copy)?;
            let mut tried = 0;
            // All pages in one step, so that no write of another connection falls between two steps.
            while backup.step(-1)? != StepResult::Done {
                tried += 1;
                if tried >= tries {
                    return Err(DbError::BackupBusy);
                }
                std::thread::sleep(wait);
            }
        }
        let check: String = copy.pragma_query_value(None, "integrity_check", |row| row.get(0))?;
        if check != "ok" {
            return Err(DbError::BackupDamaged(check));
        }
        if application_id(&copy)? != APPLICATION_ID {
            return Err(DbError::NotOurs);
        }
        copy.close().map_err(|(_, e)| e)?;
        Ok(())
    }
}

/// An invoice that a restore refused, for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The number of its row. The nonce is told to nobody but the payer and the merchant (rule F8).
    pub row: i64,
    /// The number of the row of its merchant.
    pub merchant_row: i64,
    /// The name of that merchant's API key, which is no secret.
    pub key_id: String,
    /// Tells it from another invoice that had the same row before the restore.
    pub issued_at_ms: i64,
    /// The clock of the run that refused it. Every invoice of one run has the same.
    pub refused_at_ms: i64,
    /// The last block of its lifetime.
    pub lifetime: u32,
    /// Its state now, which goes on after the refusal.
    pub state: State,
    pub amount_zat: u64,
    /// What its payments that are on the chain or can come there pay, by the last reading of each.
    pub found_zat: u64,
}

/// What the restore rule found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// How many invoices the database holds.
    pub invoices: i64,
    /// How many this run refused.
    pub refused_now: usize,
    /// Every invoice that is refused, by this run or by an earlier one, in the order of the rows.
    pub refused: Vec<Refused>,
}

/// The condition on a row of `invoice` that no restore refused it. Every statement that asks for it
/// takes it from here.
pub(crate) const NOT_REFUSED: &str = "refused_at_ms IS NULL";

/// The condition on a row of `payment` that its transaction is on the chain or can come there.
pub(crate) const IS_FOUND: &str = "place IN ('mined', 'mempool')";

/// Refuses every invoice that was not served, whatever its state. Neither the state nor the mark of a
/// served invoice is written, nor the time of an earlier refusal. All the refused ones are given and
/// not only the new ones, so a list that was lost is given again.
pub(crate) fn refuse_unserved(tx: &Transaction<'_>, now_ms: i64) -> Result<Restored, DbError> {
    let refuse = format!(
        "UPDATE invoice SET refused_at_ms = ?1 WHERE served_at_ms IS NULL AND {NOT_REFUSED}"
    );
    let refused_now = tx.execute(&refuse, [now_ms])?;
    let invoices = tx.query_row("SELECT count(*) FROM invoice", [], |row| row.get(0))?;
    Ok(Restored {
        invoices,
        refused_now,
        refused: refused(tx)?,
    })
}

/// Every invoice that a restore refused, in the order of the rows. It writes nothing.
pub(crate) fn refused(conn: &Connection) -> Result<Vec<Refused>, DbError> {
    let mut statement = conn.prepare(&format!(
        "SELECT i.id, i.merchant_id, m.key_id, i.issued_at_ms, i.refused_at_ms, i.lifetime, i.state, \
        i.amount_zat FROM invoice i JOIN merchant m ON m.id = i.merchant_id \
        WHERE NOT (i.{NOT_REFUSED}) ORDER BY i.id"
    ))?;
    let mut rows = statement.query([])?;
    let mut refused = Vec::new();
    while let Some(row) = rows.next()? {
        let state: String = row.get("state")?;
        let id = row.get("id")?;
        refused.push(Refused {
            row: id,
            merchant_row: row.get("merchant_id")?,
            key_id: row.get("key_id")?,
            issued_at_ms: row.get("issued_at_ms")?,
            refused_at_ms: row.get("refused_at_ms")?,
            lifetime: row.get("lifetime")?,
            state: State::from_name(&state).ok_or(DbError::Corrupt("state"))?,
            amount_zat: row.get("amount_zat")?,
            found_zat: found_zat(conn, id)?,
        });
    }
    Ok(refused)
}

/// What the payments of the invoice in the row `id` pay that are on the chain or can come there.
pub(crate) fn found_zat(conn: &Connection, id: i64) -> Result<u64, DbError> {
    let sql = format!("SELECT value_zat FROM payment WHERE invoice_id = ?1 AND {IS_FOUND}");
    let mut statement = conn.prepare_cached(&sql)?;
    let mut found = 0_u64;
    // Added up here: a sum that is too large for a row is an error of the database.
    for value in statement.query_map([id], |row| row.get(0))? {
        found = found.saturating_add(value?);
    }
    Ok(found)
}

/// What the database holds that a wallet has to agree with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Followed {
    /// The lowest height an invoice was issued at.
    pub oldest_invoice: Option<u32>,
    /// Whether a wallet was followed already: heights it scanned, or anything it found, are kept.
    pub a_wallet: bool,
}

/// Reads [`Followed`]. Every table that is written from what a wallet found is asked;
/// a row of `review_tx` needs one of `review`.
pub(crate) fn followed(db: &Db) -> Result<Followed, DbError> {
    let sql = "SELECT (SELECT min(issued_height) FROM invoice), \
        EXISTS(SELECT 1 FROM scan WHERE scanned_height IS NOT NULL) \
        OR EXISTS(SELECT 1 FROM payment) OR EXISTS(SELECT 1 FROM detection) \
        OR EXISTS(SELECT 1 FROM review) \
        OR EXISTS(SELECT 1 FROM reported) OR EXISTS(SELECT 1 FROM listed)";
    let read = db.conn().query_row(sql, [], |row| {
        Ok(Followed {
            oldest_invoice: row.get(0)?,
            a_wallet: row.get(1)?,
        })
    });
    Ok(read?)
}

/// Whether a statement failed on a UNIQUE or PRIMARY KEY constraint.
pub(crate) fn is_unique_violation(error: &rusqlite::Error) -> bool {
    use rusqlite::ffi::{SQLITE_CONSTRAINT_PRIMARYKEY, SQLITE_CONSTRAINT_UNIQUE};
    matches!(error, rusqlite::Error::SqliteFailure(e, _)
        if e.extended_code == SQLITE_CONSTRAINT_UNIQUE
            || e.extended_code == SQLITE_CONSTRAINT_PRIMARYKEY)
}

/// The one call that opens a database file, for the service and for a backup of it. A file that is
/// missing is created, unless it `must_exist`.
fn open_file(dir: &DataDir, name: &str, must_exist: bool) -> Result<Connection, DbError> {
    // The path of a data directory is absolute, so the library reads it as a path and as nothing
    // else. NOFOLLOW: no part of it is a link; the links of its parents were followed when the
    // directory was opened.
    let create = if must_exist {
        OpenFlags::empty()
    } else {
        OpenFlags::SQLITE_OPEN_CREATE
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | create
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    Ok(Connection::open_with_flags(dir.file(name)?, flags)?)
}

/// Refuses a file that does not start as an invoice database of this service or as an unused one,
/// before the database library reads any of it. Read as plain bytes: only for a file that this
/// process has no connection to.
fn refuse_foreign_bytes(dir: &DataDir) -> Result<(), DbError> {
    match dir.database_head(FILE) {
        Ok(None) => Ok(()),
        Ok(Some(head)) if head.application_id() == APPLICATION_ID || head.is_blank() => Ok(()),
        Ok(Some(_)) | Err(DataDirError::NotADatabase(_)) => Err(DbError::NotOurs),
        Err(e) => Err(e.into()),
    }
}

/// Refuses a log that has lost its database, at every open.
fn refuse_lone_log(dir: &DataDir) -> Result<(), DbError> {
    if dir.log_without_database(FILE)? {
        return Err(DbError::LogAlone);
    }
    Ok(())
}

/// Whether the database is as the library makes it: no id, no version, nothing in it. Nothing is
/// written.
fn untouched(conn: &Connection) -> Result<bool, DbError> {
    let objects: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    Ok(application_id(conn)? == 0 && user_version(conn)? == 0 && objects == 0)
}

/// The migrations a database of this service has had, as the library reads them from the file and its
/// log. No statement of this function writes.
fn recognise(conn: &Connection, known: usize) -> Result<usize, DbError> {
    if application_id(conn)? != APPLICATION_ID {
        return Err(DbError::NotOurs);
    }
    let found = user_version(conn)?;
    let Ok(done) = usize::try_from(found) else {
        return Err(DbError::Corrupt("schema version"));
    };
    if done > known {
        return Err(DbError::NewerSchema { found, known });
    }
    if done == 0 {
        // Before its first migration a database is empty. Anything else was made by another program.
        let objects: i64 =
            conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
        if objects != 0 {
            return Err(DbError::NotOurs);
        }
    }
    Ok(done)
}

/// Gives a connection the settings of [`Settings::required`]. Each is set here, also where the
/// library's default is the same today.
fn configure(conn: &Connection) -> Result<(), DbError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let mode: String =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if mode != "wal" {
        return Err(DbError::Setting("journal_mode"));
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "trusted_schema", false)?;
    conn.pragma_update(None, "recursive_triggers", true)?;
    if settings(conn)? != Settings::required() {
        return Err(DbError::Setting(
            "journal, sync, foreign key, schema trust, trigger or wait",
        ));
    }
    Ok(())
}

fn settings(conn: &Connection) -> rusqlite::Result<Settings> {
    Ok(Settings {
        journal_mode: conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?,
        synchronous: conn.pragma_query_value(None, "synchronous", |row| row.get(0))?,
        foreign_keys: conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?,
        trusted_schema: conn.pragma_query_value(None, "trusted_schema", |row| row.get(0))?,
        recursive_triggers: conn
            .pragma_query_value(None, "recursive_triggers", |row| row.get(0))?,
        busy_timeout_ms: conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?,
    })
}

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

fn application_id(conn: &Connection) -> rusqlite::Result<i32> {
    conn.pragma_query_value(None, "application_id", |row| row.get(0))
}

fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<(), DbError> {
    // IMMEDIATE: the version is read under the write lock, so two connections do not both migrate.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let done = recognise(&tx, migrations.len())?;
    for (at, sql) in migrations.iter().enumerate().skip(done) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", at as i64 + 1)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock_reset::{self, ResetError};

    fn dir() -> (tempfile::TempDir, Arc<DataDir>) {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
        (tmp, dir)
    }

    /// A file as the service user makes it under the usual umask, whatever the umask of the test.
    fn put(path: &std::path::Path, bytes: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    fn tables(db: &Db) -> Vec<String> {
        let sql = "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name";
        let mut statement = db.conn().prepare(sql).unwrap();
        let names = statement.query_map([], |row| row.get(0)).unwrap();
        names.map(Result::unwrap).collect()
    }

    /// The tables of the version of this program.
    const TABLES: [&str; 15] = [
        "accepted",
        "detection",
        "invoice",
        "listed",
        "merchant",
        "payment",
        "payout",
        "payout_attempt",
        "payout_wait",
        "reported",
        "review",
        "review_tx",
        "scan",
        "seen_request",
        "used_key",
    ];

    /// The version after the one of this program.
    fn later() -> Vec<&'static str> {
        [MIGRATIONS, &[NEXT]].concat()
    }

    fn tables_later() -> Vec<&'static str> {
        let mut names = [&TABLES[..], &["extra"]].concat();
        names.sort_unstable();
        names
    }

    const NEXT: &str = "ALTER TABLE invoice ADD COLUMN note TEXT; CREATE TABLE extra (id INTEGER);";

    /// The files have the numbers from 1 on without a gap, and each one is in the list at its number.
    #[test]
    fn the_migrations_are_all_the_files_in_the_order_of_their_numbers() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        let numbered = (1..=MIGRATIONS.len()).map(|number| format!("{number:04}.sql"));
        assert_eq!(names, numbered.collect::<Vec<_>>());
        for (name, listed) in names.iter().zip(MIGRATIONS) {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), *listed);
        }
    }

    /// Every migration of this program, from the version before it, with rows of that version in
    /// place: add the rows of a new version here when a migration is added.
    #[test]
    fn each_migration_runs_from_the_version_before_it() {
        for target in 1..=MIGRATIONS.len() {
            let (_tmp, dir) = dir();
            let mut kept = Vec::new();
            // Before the first migration there is no file.
            if target > 1 {
                let before = Db::open_with(&dir, &MIGRATIONS[..target - 1], 0).unwrap();
                assert_eq!(before.schema_version().unwrap(), target as i64 - 1);
                before.conn().execute(MERCHANT, [1]).unwrap();
                before.conn().execute(INVOICE, [1]).unwrap();
                if target > 4 {
                    // One that was served, from the version on that writes it down.
                    before.conn().execute(INVOICE, [2]).unwrap();
                    let serve = "UPDATE invoice SET served_at_ms = 5 WHERE id = 2";
                    before.conn().execute(serve, []).unwrap();
                }
                kept = rows(&before);
                assert_eq!(kept.len(), if target > 4 { 3 } else { 2 });
                if target > 7 {
                    let list = "INSERT INTO listed (txid, height) VALUES (zeroblob(32), 5)";
                    before.conn().execute(list, []).unwrap();
                }
                if target > 6 {
                    let accept = "UPDATE accepted SET latest_ms = 7";
                    before.conn().execute(accept, []).unwrap();
                }
            }
            let after = Db::open_with(&dir, &MIGRATIONS[..target], 0).unwrap();
            assert_eq!(after.schema_version().unwrap(), target as i64);
            assert_eq!(rows(&after), kept);
            if target == 8 {
                // An invoice from before the mark is not refused.
                let sql = "SELECT group_concat(ifnull(served_at_ms, '-') || ' ' \
                    || ifnull(refused_at_ms, '-')) FROM invoice";
                let marks: String = after.conn().query_row(sql, [], |row| row.get(0)).unwrap();
                assert_eq!(marks, "- -,5 -");
            }
            if target == 9 {
                // The time stays, and it was never set back.
                assert_eq!(accepted(&after), (7, 0));
            }
            if target == 10 {
                // One that is listed already was never asked for, as far as is known.
                let sql = "SELECT height || ' ' || tried FROM listed";
                let listed: String = after.conn().query_row(sql, [], |row| row.get(0)).unwrap();
                assert_eq!(listed, "5 0");
            }
        }
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
        assert_eq!(tables(&db), TABLES);
    }

    #[test]
    fn a_later_migration_keeps_the_rows_and_runs_once() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        let merchant =
            "INSERT INTO merchant (key_id, account, diversifier_index, address, receiver, \
            payee, open_cap, daily_count_cap, daily_value_cap_zat, created_at_ms) \
            VALUES ('shop', 0, 1, 'utest1x', zeroblob(43), 'payee', 1, 1, 1, 0)";
        db.conn().execute(merchant, []).unwrap();
        drop(db);

        for _ in 0..2 {
            let db = Db::open_with(&dir, &later(), 0).unwrap();
            assert_eq!(db.schema_version().unwrap(), later().len() as i64);
            assert_eq!(tables(&db), tables_later());
            let kept: i64 = db
                .conn()
                .query_row("SELECT count(*) FROM merchant", [], |row| row.get(0))
                .unwrap();
            assert_eq!(kept, 1);
        }
    }

    #[test]
    fn a_database_of_a_later_version_is_refused_and_left_as_it_is() {
        let (_tmp, dir) = dir();
        drop(Db::open_with(&dir, &later(), 0).unwrap());
        match Db::open(&dir) {
            Err(DbError::NewerSchema { found, known }) => {
                assert_eq!((found, known), (later().len() as i64, MIGRATIONS.len()));
            }
            other => panic!("{other:?}"),
        }
        let db = Db::open_with(&dir, &later(), 0).unwrap();
        assert_eq!(db.schema_version().unwrap(), later().len() as i64);
        assert_eq!(tables(&db), tables_later());
    }

    #[test]
    fn a_migration_that_fails_leaves_the_version_before_it() {
        let (_tmp, dir) = dir();
        drop(Db::open(&dir).unwrap());
        let broken = "CREATE TABLE extra (id INTEGER); INSERT INTO missing VALUES (1);";
        let failed = Db::open_with(&dir, &[MIGRATIONS, &[broken]].concat(), 0);
        assert!(matches!(failed, Err(DbError::Sqlite(_))));
        let db = Db::open(&dir).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
        assert_eq!(tables(&db), TABLES);
    }

    /// The time of the last accepted call, and how often it was set back.
    fn accepted(db: &Db) -> (i64, i64) {
        let sql = "SELECT latest_ms, resets FROM accepted";
        let mut statement = db.conn().prepare(sql).unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
        let rows: Vec<_> = rows.unwrap().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 1);
        rows[0]
    }

    #[test]
    fn the_time_of_the_last_accepted_call_goes_back_only_to_0_and_that_is_counted() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        let run = |sql: &str| db.conn().execute(sql, []);
        for forward in ["latest_ms = 5", "latest_ms = 5", "latest_ms = 9"] {
            run(&format!("UPDATE accepted SET {forward}")).unwrap();
        }
        let refused = [
            ("UPDATE accepted SET latest_ms = 8", "goes back only to 0"),
            ("UPDATE accepted SET latest_ms = 0", "goes back only to 0"),
            // What is to be done in its place.
            (
                "UPDATE accepted SET latest_ms = 0",
                "facilitator clock-reset",
            ),
            (
                "UPDATE accepted SET latest_ms = NULL",
                "goes back only to 0",
            ),
            ("UPDATE accepted SET resets = NULL", "goes back only to 0"),
            ("UPDATE accepted SET resets = 1", "goes back only to 0"),
            (
                "UPDATE accepted SET latest_ms = 1, resets = resets + 1",
                "goes back only to 0",
            ),
            (
                "UPDATE accepted SET latest_ms = 10, resets = resets + 1",
                "goes back only to 0",
            ),
            (
                "UPDATE accepted SET latest_ms = 0, resets = resets + 2",
                "goes back only to 0",
            ),
            (
                "UPDATE accepted SET keys_unknown = 1",
                "goes back only to 0",
            ),
            (
                "UPDATE accepted SET latest_ms = 0, resets = NULL",
                "goes back only to 0",
            ),
            (
                "UPDATE accepted SET latest_ms = 0, resets = resets - 1",
                "goes back only to 0",
            ),
            (
                "UPDATE OR REPLACE accepted SET latest_ms = 8",
                "goes back only to 0",
            ),
            ("DELETE FROM accepted", "never deleted"),
            (
                "INSERT INTO accepted (id, latest_ms) VALUES (1, 0)",
                "has one row",
            ),
            (
                "INSERT OR REPLACE INTO accepted (id, latest_ms) VALUES (1, 0)",
                "has one row",
            ),
            (
                "REPLACE INTO accepted (latest_ms, resets) VALUES (0, 1)",
                "has one row",
            ),
        ];
        // A tool that is not the service may leave this setting off.
        for recursive in [true, false] {
            let set = db
                .conn()
                .pragma_update(None, "recursive_triggers", recursive);
            set.unwrap();
            for (sql, why) in refused {
                let error = run(sql).unwrap_err().to_string();
                assert!(error.contains(why), "{sql}: {error}");
                assert_eq!(accepted(&db), (9, 0), "{sql}");
            }
        }
        let back = "UPDATE accepted SET latest_ms = 0, resets = resets + 1";
        for resets in [1, 2] {
            run(back).unwrap();
            assert_eq!(accepted(&db), (0, resets));
            // What is 0 is not set back, so it is not counted.
            let error = run(back).unwrap_err().to_string();
            assert!(error.contains("goes back only to 0"), "{error}");
            run("UPDATE accepted SET latest_ms = 3").unwrap();
        }
        assert_eq!(accepted(&db), (3, 2));
        // The count is not below 0 without the trigger either.
        run("DROP TRIGGER accepted_time_goes_forward").unwrap();
        let error = run("UPDATE accepted SET resets = -1").unwrap_err();
        assert!(error.to_string().contains("CHECK"), "{error}");
        assert_eq!(accepted(&db), (3, 2));
    }

    #[test]
    fn a_used_key_is_written_once_and_kept() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        for id in [1, 2] {
            db.conn().execute(MERCHANT, [id]).unwrap();
        }
        let run = |sql: &str| db.conn().execute(sql, []);
        let insert = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES";
        run(&format!("{insert} (zeroblob(32), 1, 0)")).unwrap();
        let used = || -> String {
            let sql =
                "SELECT group_concat(hex(fingerprint) || merchant_id || resets) FROM used_key";
            db.conn().query_row(sql, [], |row| row.get(0)).unwrap()
        };
        let before = used();
        let replace = insert.replace("INSERT", "INSERT OR REPLACE");
        let by_row = "INSERT OR REPLACE INTO used_key (rowid, fingerprint, merchant_id, resets) \
            VALUES (1, randomblob(32), 1, 7)";
        for recursive in [true, false] {
            let set = db
                .conn()
                .pragma_update(None, "recursive_triggers", recursive);
            set.unwrap();
            for (sql, why) in [
                (format!("{insert} (zeroblob(32), 1, 0)"), "written once"),
                (format!("{replace} (zeroblob(32), 2, 1)"), "written once"),
                // The key is all that a row can be found or replaced by.
                (by_row.to_owned(), "no column named rowid"),
                ("UPDATE used_key SET resets = 1".to_owned(), "never changes"),
                (
                    "UPDATE used_key SET fingerprint = randomblob(32)".to_owned(),
                    "never changes",
                ),
                ("DELETE FROM used_key".to_owned(), "never deleted"),
                (format!("{insert} (zeroblob(31), 1, 0)"), "CHECK"),
                (format!("{insert} (NULL, 1, 0)"), "NOT NULL"),
                (format!("{insert} (randomblob(32), 3, 0)"), "FOREIGN KEY"),
                (format!("{insert} (randomblob(32), 1, -1)"), "CHECK"),
            ] {
                let error = run(&sql).unwrap_err().to_string();
                assert!(error.contains(why), "{sql}: {error}");
                assert_eq!(used(), before, "{sql}");
            }
        }
        run(&format!("{insert} (randomblob(32), 1, 0)")).unwrap();
        assert_ne!(used(), before);
    }

    #[test]
    fn a_request_id_is_kept_once_for_each_merchant() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        for id in [1, 2] {
            db.conn().execute(MERCHANT, [id]).unwrap();
        }
        let seen = |merchant: i64, id: &str| {
            let sql =
                "INSERT INTO seen_request (merchant_id, request_id, stamp_ms) VALUES (?1, ?2, 5)";
            db.conn().execute(sql, (merchant, id))
        };
        let (one, other) = ("a".repeat(22), "b".repeat(64));
        assert_eq!(seen(1, &one), Ok(1));
        assert!(is_unique_violation(&seen(1, &one).unwrap_err()));
        assert_eq!(seen(1, &other), Ok(1));
        assert_eq!(seen(2, &one), Ok(1));
        // The lengths of the canonical string, and a merchant that exists.
        assert!(seen(1, &"a".repeat(21)).is_err());
        assert!(seen(1, &"a".repeat(65)).is_err());
        assert!(seen(3, &one).is_err());
        // Forgetting one is a plain delete.
        let forgotten = db.conn().execute("DELETE FROM seen_request", []);
        assert_eq!(forgotten, Ok(3));
    }

    /// What is in a directory, by name and bytes.
    fn files(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                (name, std::fs::read(entry.path()).unwrap())
            })
            .collect();
        files.sort();
        files
    }

    /// Which keys were used is written down from version 9 on.
    #[test]
    fn a_clock_reset_leaves_a_database_without_used_keys_as_it_is() {
        for latest_ms in [0, 7] {
            let (tmp, dir) = dir();
            let before = Db::open_with(&dir, &MIGRATIONS[..8], 0).unwrap();
            let accept = "UPDATE accepted SET latest_ms = ?1";
            before.conn().execute(accept, [latest_ms]).unwrap();
            drop((before, dir));
            let kept = files(tmp.path());
            let refused = clock_reset::run(tmp.path(), &tmp.path().join("keys"), 5);
            assert!(
                matches!(refused, Err(ResetError::KeysUnknown)),
                "{refused:?}"
            );
            assert_eq!(files(tmp.path()), kept);
        }
    }

    /// The keys of the calls from before the upgrade stay unknown, whichever keys are used after it.
    #[test]
    fn a_clock_reset_is_refused_for_good_when_calls_were_accepted_before_version_9() {
        for (latest_ms, ids, refused) in [(7, 0, true), (0, 1, true), (0, 0, false)] {
            let (tmp, dir) = dir();
            let keys = tempfile::tempdir().unwrap();
            let before = Db::open_with(&dir, &MIGRATIONS[..8], 0).unwrap();
            before.conn().execute(MERCHANT, [1]).unwrap();
            let accept = "UPDATE accepted SET latest_ms = ?1";
            before.conn().execute(accept, [latest_ms]).unwrap();
            let seen = "INSERT INTO seen_request (merchant_id, request_id, stamp_ms) \
                SELECT 1, 'aaaaaaaaaaaaaaaaaaaaaa', 5 WHERE ?1 > 0";
            before.conn().execute(seen, [ids]).unwrap();
            drop(before);
            let after = Db::open(&dir).unwrap();
            after.conn().execute(accept, [8]).unwrap();
            let used = "INSERT INTO used_key (fingerprint, merchant_id, resets) \
                VALUES (randomblob(32), 1, 0)";
            after.conn().execute(used, []).unwrap();
            if refused {
                let clear = "UPDATE accepted SET keys_unknown = 0";
                let error = after.conn().execute(clear, []).unwrap_err().to_string();
                assert!(error.contains("goes back only to 0"), "{error}");
            }
            drop((after, dir));
            let key = keys.path().join("shop-1");
            std::fs::write(&key, "ab".repeat(32)).unwrap();
            for (path, mode) in [(keys.path(), 0o700), (&key, 0o600)] {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
                std::fs::set_permissions(path, mode).unwrap();
            }
            let done = clock_reset::run(tmp.path(), keys.path(), 5);
            assert_eq!(
                matches!(done, Err(ResetError::KeysUnknown)),
                refused,
                "{done:?}"
            );
            assert_eq!(done.is_ok(), !refused, "{done:?}");
        }
    }

    /// A database made by anything other than this module.
    fn other_database(dir: &DataDir, sql: &str) {
        let other = Connection::open(dir.file(FILE).unwrap()).unwrap();
        other.execute_batch(sql).unwrap();
    }

    /// The wallet database of the watcher, or any other file, under the name of this one. It is
    /// refused, and its bytes stay as they were: no journal mode, no file beside it. None of these
    /// has a log beside it; a log would be read, and may be folded into its file.
    #[test]
    fn a_database_of_another_program_is_refused_and_gets_no_invoice_schema() {
        let ours = APPLICATION_ID;
        let made: [String; 7] = [
            "CREATE TABLE accounts (id INTEGER)".to_owned(),
            "CREATE TABLE accounts (id INTEGER); PRAGMA user_version = 1".to_owned(),
            "CREATE TABLE accounts (id INTEGER); PRAGMA user_version = 1; \
                PRAGMA application_id = 4660"
                .to_owned(),
            // Marked as ours, with a table that no migration of ours made.
            format!("CREATE TABLE accounts (id INTEGER); PRAGMA application_id = {ours}"),
            // No table at all, and the mark of another program.
            "PRAGMA application_id = 4660".to_owned(),
            "PRAGMA user_version = 1".to_owned(),
            // A version that no program of ours wrote.
            format!("PRAGMA application_id = {ours}; PRAGMA user_version = -1"),
        ];
        for sql in &made {
            let (tmp, dir) = dir();
            other_database(&dir, sql);
            let before = files(tmp.path());
            assert_eq!(before.len(), 1, "{sql}");

            let refused = Db::open(&dir);
            if sql.ends_with("-1") {
                assert!(matches!(refused, Err(DbError::Corrupt(_))), "{sql}");
            } else {
                assert!(matches!(refused, Err(DbError::NotOurs)), "{sql}");
            }
            assert!(files(tmp.path()) == before, "{sql}");
        }

        // Not a database at all: shorter than a header, and long enough with other bytes.
        for bytes in [&b"x"[..], &[b'x'; 99][..], &[b'x'; 4096][..]] {
            let (tmp, dir) = dir();
            put(&dir.file(FILE).unwrap(), bytes);
            let before = files(tmp.path());
            assert!(matches!(Db::open(&dir), Err(DbError::NotOurs)));
            assert!(files(tmp.path()) == before);
        }
    }

    /// A log without its database is not removed: it may be all that is left of what was written.
    #[test]
    fn a_log_that_lost_its_database_is_refused_and_kept() {
        let (from_tmp, from) = dir();
        let db = Db::open(&from).unwrap();
        db.conn().execute_batch("CREATE TABLE kept (a)").unwrap();
        // The log is read as it is while its database is open; the library holds no lock on it.
        let written = std::fs::read(from_tmp.path().join(format!("{FILE}-wal"))).unwrap();
        assert!(!written.is_empty());
        for (log, bytes) in [("-wal", written), ("-shm", vec![0; 32_768])] {
            let name = format!("{FILE}{log}");
            for main in [None, Some(&b""[..])] {
                let (tmp, dir) = dir();
                put(&tmp.path().join(&name), &bytes);
                if let Some(main) = main {
                    put(&tmp.path().join(FILE), main);
                }
                let before = files(tmp.path());
                let refused = Db::open(&dir);
                assert!(matches!(refused, Err(DbError::LogAlone)), "{refused:?}");
                assert!(files(tmp.path()) == before);
            }
        }

        // The database is taken away under a service that has it open: the next connection is refused
        // too, and the log stays.
        let (tmp, dir) = self::dir();
        let open = Db::open(&dir).unwrap();
        open.conn().execute_batch("CREATE TABLE kept (a)").unwrap();
        let log = tmp.path().join(format!("{FILE}-wal"));
        let logged = std::fs::metadata(&log).unwrap().len();
        assert!(logged > 0);
        std::fs::remove_file(tmp.path().join(FILE)).unwrap();
        let refused = Db::open(&dir);
        assert!(matches!(refused, Err(DbError::LogAlone)), "{refused:?}");
        assert_eq!(std::fs::metadata(&log).unwrap().len(), logged);
        assert!(!tmp.path().join(FILE).exists());
        drop(open);

        // The same for a database that was cut to less than a header.
        for left in [0, 1, 99] {
            let (tmp, dir) = self::dir();
            let open = Db::open(&dir).unwrap();
            open.conn().execute_batch("CREATE TABLE kept (a)").unwrap();
            let log = tmp.path().join(format!("{FILE}-wal"));
            let logged = std::fs::read(&log).unwrap();
            assert!(!logged.is_empty());
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(tmp.path().join(FILE));
            file.unwrap().set_len(left).unwrap();
            let refused = Db::open(&dir);
            assert!(
                matches!(refused, Err(DbError::LogAlone)),
                "{left}: {refused:?}"
            );
            assert!(std::fs::read(&log).unwrap() == logged, "{left}");
            // Not dropped: closing it is not what this row is about.
            std::mem::forget(open);
        }

        // Another program's database with its log, the file itself without a mark: it is read, found
        // to hold something, and neither marked nor given a schema.
        for (theirs, tables) in [
            ("CREATE TABLE accounts (id INTEGER)", vec!["accounts"]),
            ("PRAGMA user_version = 1", vec![]),
        ] {
            let (other_tmp, other_dir) = self::dir();
            let other = Connection::open(other_dir.file(FILE).unwrap()).unwrap();
            other
                .execute_batch(&format!("PRAGMA journal_mode = wal; {theirs}"))
                .unwrap();
            let (tmp, dir) = self::dir();
            for name in [FILE.to_owned(), format!("{FILE}-wal")] {
                let bytes = std::fs::read(other_tmp.path().join(&name)).unwrap();
                put(&tmp.path().join(&name), &bytes);
            }
            drop(other);
            let refused = Db::open(&dir);
            assert!(
                matches!(refused, Err(DbError::NotOurs)),
                "{theirs}: {refused:?}"
            );
            let left = Connection::open(dir.file(FILE).unwrap()).unwrap();
            assert_eq!(application_id(&left).unwrap(), 0, "{theirs}");
            let names: Vec<String> = left
                .prepare("SELECT name FROM sqlite_schema")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(names, tables, "{theirs}");
        }

        // What a first start that was cut short can leave is no log of a database: it opens.
        let (tmp, dir) = self::dir();
        put(&tmp.path().join(format!("{FILE}-journal")), b"");
        let db = Db::open(&dir).unwrap();
        assert_eq!(tables(&db), TABLES);
    }

    /// The locks of this process on the database file, as the kernel lists them for its own open
    /// files. (The list of the whole system shifts while it is read.)
    fn locks(dir: &DataDir) -> usize {
        use std::os::unix::fs::MetadataExt;
        let inode = dir.file(FILE).unwrap().metadata().unwrap().ino();
        let (pid, inode) = (std::process::id().to_string(), format!(":{inode}"));
        let mut found = std::collections::BTreeSet::new();
        for open in std::fs::read_dir("/proc/self/fdinfo").unwrap() {
            // A file of another test may be closed while this reads the list.
            let Ok(info) = std::fs::read_to_string(open.unwrap().path()) else {
                continue;
            };
            for line in info.lines().filter(|line| line.starts_with("lock:")) {
                let fields: Vec<&str> = line.split_whitespace().skip(2).collect();
                if fields.first() == Some(&"POSIX")
                    && fields.contains(&pid.as_str())
                    && fields.iter().any(|field| field.ends_with(&inode))
                {
                    found.insert(fields.join(" "));
                }
            }
        }
        found.len()
    }

    /// A second connection of the same process leaves the first one its lock on the file: without it
    /// another program takes the database for unused.
    #[test]
    fn a_second_connection_leaves_the_lock_of_the_first() {
        let (_tmp, dir) = dir();
        let first = Db::open(&dir).unwrap();
        let held = locks(&dir);
        assert!(held > 0);
        let second = Db::open(&dir).unwrap();
        assert!(locks(&dir) >= held);
        drop(second);
        assert!(locks(&dir) >= held);
        // A failed open leaves it too.
        assert!(matches!(
            Db::open_with(&dir, &[], 0),
            Err(DbError::NewerSchema { .. })
        ));
        assert!(locks(&dir) >= held);
        drop(first);
        assert_eq!(locks(&dir), 0);
        // With no connection left the bytes are read again: the entry of each one was removed.
        let live = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(!live.contains(&Live::of(&dir)));
    }

    /// The entries are per directory: a connection to one database says nothing about another.
    #[test]
    fn a_connection_to_another_database_changes_nothing_for_this_one() {
        let (_a_tmp, a) = dir();
        let first = Db::open(&a).unwrap();
        let held = locks(&a);
        assert!(held > 0);
        let (b_tmp, b) = dir();
        drop(Db::open(&b).unwrap());
        // The entry of the first is still its own: another connection to it reads no bytes.
        let second = Db::open(&a).unwrap();
        assert!(locks(&a) >= held);
        drop(second);
        assert!(locks(&a) >= held);

        // And the other file is read as bytes while the first is open: it is not ours.
        put(&b_tmp.path().join(FILE), &[b'x'; 4096]);
        let before = files(b_tmp.path());
        assert!(matches!(Db::open(&b), Err(DbError::NotOurs)));
        assert!(files(b_tmp.path()) == before);
        drop(first);
    }

    /// Many first connections at once make one database.
    #[test]
    fn connections_opened_at_once_make_one_database() {
        for _ in 0..30 {
            let (_tmp, dir) = dir();
            let opening: Vec<_> = (0..8)
                .map(|_| {
                    let dir = Arc::clone(&dir);
                    std::thread::spawn(move || tables(&Db::open(&dir).unwrap()))
                })
                .collect();
            for opened in opening {
                assert_eq!(opened.join().unwrap(), TABLES);
            }
        }
    }

    /// A check of the directory while connections open and close finds nothing wrong with a log that
    /// is being removed.
    #[test]
    fn checks_while_connections_come_and_go_all_pass() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_tmp, dir) = dir();
        drop(Db::open(&dir).unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let cycles = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let other = {
            let (dir, stop, cycles) = (Arc::clone(&dir), Arc::clone(&stop), Arc::clone(&cycles));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    drop(Db::open(&dir).unwrap());
                    cycles.fetch_add(1, Ordering::Relaxed);
                }
            })
        };
        // Counted in what the other thread did: it is slow while other tests open databases.
        let mut failed = None;
        while failed.is_none() && cycles.load(Ordering::Relaxed) < 500 && !other.is_finished() {
            failed = dir.check_files().err();
        }
        stop.store(true, Ordering::Relaxed);
        other.join().unwrap();
        assert!(failed.is_none(), "{failed:?}");
    }

    /// The database is opened by its own name, never through a link under that name.
    #[test]
    fn a_link_under_the_name_of_the_database_is_not_opened() {
        let (tmp, dir) = dir();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join(FILE);
        put(&target, b"");
        std::os::unix::fs::symlink(&target, tmp.path().join(FILE)).unwrap();
        assert!(open_file(&dir, FILE, false).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"");
    }

    /// A database of a later version of this program is left byte for byte too.
    #[test]
    fn a_database_of_a_later_version_is_not_written() {
        let (tmp, dir) = dir();
        drop(Db::open_with(&dir, &later(), 0).unwrap());
        let before = files(tmp.path());
        assert!(matches!(Db::open(&dir), Err(DbError::NewerSchema { .. })));
        assert!(files(tmp.path()) == before);
    }

    /// From its first commit on, the file itself carries the mark, not only its log: a database whose
    /// first start was cut short opens again and gets its schema.
    #[test]
    fn a_new_file_is_marked_before_anything_else() {
        let head = |dir: &DataDir| {
            let mut bytes = std::fs::read(dir.file(FILE).unwrap()).unwrap();
            bytes.truncate(100);
            bytes
        };
        // Cut short after the file was made.
        let (_tmp, dir) = dir();
        let conn = open_file(&dir, FILE, false).unwrap();
        assert!(untouched(&conn).unwrap());
        drop(conn);
        assert_eq!(head(&dir), b"");
        assert_eq!(tables(&Db::open(&dir).unwrap()), TABLES);

        // Cut short after the mark.
        let (_tmp, dir) = self::dir();
        let conn = open_file(&dir, FILE, false).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        assert!(!untouched(&conn).unwrap());
        drop(conn);
        assert_eq!(head(&dir)[68..72], APPLICATION_ID.to_be_bytes());
        assert!(refuse_foreign_bytes(&dir).is_ok());
        assert_eq!(tables(&Db::open(&dir).unwrap()), TABLES);

        // A file the library made and nothing was written to: it has a first page and no mark.
        let (_tmp, dir) = self::dir();
        let conn = open_file(&dir, FILE, false).unwrap();
        conn.pragma_update(None, "journal_mode", "wal").unwrap();
        drop(conn);
        assert_eq!(head(&dir).len(), 100);
        assert!(refuse_foreign_bytes(&dir).is_ok());
        let db = Db::open(&dir).unwrap();
        assert_eq!(tables(&db), TABLES);
        drop(db);
        assert_eq!(head(&dir)[68..72], APPLICATION_ID.to_be_bytes());
    }

    /// Each required setting is set by this module, whatever the connection had before.
    #[test]
    fn a_connection_is_given_every_required_setting() {
        let (_tmp, dir) = dir();
        let conn = open_file(&dir, FILE, false).unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        conn.execute_batch(
            "PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; PRAGMA trusted_schema = ON; \
            PRAGMA recursive_triggers = OFF;",
        )
        .unwrap();
        let before = settings(&conn).unwrap();
        let required = Settings::required();
        assert_ne!(before.journal_mode, required.journal_mode);
        assert_ne!(before.synchronous, required.synchronous);
        assert_ne!(before.foreign_keys, required.foreign_keys);
        assert_ne!(before.trusted_schema, required.trusted_schema);
        assert_ne!(before.recursive_triggers, required.recursive_triggers);
        assert_ne!(before.busy_timeout_ms, required.busy_timeout_ms);
        configure(&conn).unwrap();
        assert_eq!(settings(&conn).unwrap(), required);
    }

    /// A directory whose relative name a database library would read as an address of another kind:
    /// the database is made in that directory and nowhere else.
    #[test]
    fn the_database_is_made_in_the_directory_that_was_checked() {
        use std::os::unix::fs::PermissionsExt;
        let made = tempfile::Builder::new()
            .prefix("file:")
            .tempdir_in(".")
            .unwrap();
        std::fs::set_permissions(made.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let name = made.path().file_name().unwrap().to_owned();
        let dir = Arc::new(DataDir::open(std::path::Path::new(&name)).unwrap());
        let db = Db::open(&dir).unwrap();
        assert!(made.path().join(FILE).is_file());
        drop(db);
    }

    /// A file that appears in the directory after it was opened is checked before the database is.
    #[test]
    fn the_files_of_the_directory_are_checked_at_every_open() {
        let (tmp, dir) = dir();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join(FILE);
        put(&target, b"");
        std::os::unix::fs::symlink(&target, tmp.path().join(FILE)).unwrap();
        let refused = Db::open(&dir);
        assert!(matches!(
            refused,
            Err(DbError::DataDir(DataDirError::NotAFile(_)))
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"");
    }

    const MERCHANT: &str =
        "INSERT INTO merchant (id, key_id, account, diversifier_index, address, \
        receiver, payee, open_cap, daily_count_cap, daily_value_cap_zat, created_at_ms) \
        VALUES (?1, 'shop-' || ?1, ?1, 0, 'utest1shop' || ?1, randomblob(43), 'payee', 1, 1, 1, 0)";

    const INVOICE: &str =
        "INSERT INTO invoice (id, nonce, merchant_id, request_digest, amount_zat, \
        network, rate, payout_amount, payee, deployment, nonce_hash, invoice_key, issued_height, \
        deadline, lifetime, issued_at_ms, closes_at_ms, state) \
        VALUES (?1, printf('%022d', ?1), 1, zeroblob(32), 1, 'net', '1', '1', 'payee', 'here', \
        randomblob(32), randomblob(32), 1, 2, 3, 0, 1, 'CREATED')";

    fn rows(db: &Db) -> Vec<String> {
        let sql = "SELECT 'merchant' || id || key_id || account || diversifier_index || address \
            || hex(receiver) || payee FROM merchant \
            UNION ALL SELECT 'invoice' || id || nonce || merchant_id || amount_zat || payee \
            || payout_amount || hex(nonce_hash) || hex(invoice_key) || state FROM invoice \
            ORDER BY 1";
        let mut statement = db.conn().prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn the_time_an_invoice_was_served_at_is_written_once() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        db.conn().execute(INVOICE, [1]).unwrap();
        let set = |time: Option<i64>| {
            let sql = "UPDATE invoice SET served_at_ms = ?1 WHERE id = 1";
            db.conn().execute(sql, [time])
        };
        set(Some(5)).unwrap();
        for time in [None, Some(4), Some(6)] {
            let error = set(time).unwrap_err().to_string();
            assert!(error.contains("served once"), "{time:?}: {error}");
        }
        // The rest of the row moves on.
        let paid = "UPDATE invoice SET state = 'SEEN' WHERE id = 1";
        db.conn().execute(paid, []).unwrap();
    }

    #[test]
    fn no_statement_takes_the_refusal_back() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for id in [1, 2, 3] {
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        let change = |sql: &str| db.conn().execute(sql, []);
        change("UPDATE invoice SET refused_at_ms = 5 WHERE id = 1").unwrap();
        for time in ["NULL", "4", "6"] {
            let sql = format!("UPDATE invoice SET refused_at_ms = {time} WHERE id = 1");
            let error = change(&sql).unwrap_err().to_string();
            assert!(error.contains("refused once"), "{time}: {error}");
        }
        // The rest of the row moves on.
        change("UPDATE invoice SET state = 'SEEN' WHERE id = 1").unwrap();

        // One that was served is not refused, nor is it with the statement that marks it as served.
        change("UPDATE invoice SET served_at_ms = 5 WHERE id = 2").unwrap();
        for sql in [
            "UPDATE invoice SET refused_at_ms = 6 WHERE id = 2",
            "UPDATE invoice SET refused_at_ms = 6, served_at_ms = 6 WHERE id = 3",
        ] {
            let error = change(sql).unwrap_err().to_string();
            assert!(error.contains("never when it was served"), "{sql}: {error}");
        }
    }

    #[test]
    fn the_time_of_a_refusal_is_not_below_zero() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        db.conn().execute(INVOICE, [1]).unwrap();
        let set = |time: i64| {
            let sql = "UPDATE invoice SET refused_at_ms = ?1 WHERE id = 1";
            db.conn().execute(sql, [time])
        };
        let error = set(-1).unwrap_err().to_string();
        assert!(error.contains("CHECK constraint failed"), "{error}");
        assert_eq!(set(0), Ok(1));
    }

    /// The library is told to give rows in the other order where a statement asks for none.
    #[test]
    fn the_restore_rule_writes_the_time_it_is_given_and_lists_by_row() {
        let (_tmp, dir) = dir();
        let mut db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for id in [2, 3, 1] {
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        db.conn()
            .pragma_update(None, "reverse_unordered_selects", true)
            .unwrap();
        let restored = db.write(|tx| refuse_unserved(tx, 1_234)).unwrap();
        let listed: Vec<_> = restored.refused.iter().map(|refused| refused.row).collect();
        assert_eq!(listed, [1, 2, 3]);
        let at_that_time = "SELECT count(*) FROM invoice WHERE refused_at_ms = 1234";
        let marked: i64 = db
            .conn()
            .query_row(at_that_time, [], |row| row.get(0))
            .unwrap();
        assert_eq!(marked, 3);
    }

    #[test]
    fn no_statement_marks_a_refused_invoice_as_served() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for id in [1, 2] {
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        let refuse = "UPDATE invoice SET refused_at_ms = 5 WHERE id = 1";
        db.conn().execute(refuse, []).unwrap();
        let update = "UPDATE invoice SET served_at_ms = 6 WHERE id = ?1";
        let upsert = format!("{INVOICE} ON CONFLICT DO UPDATE SET served_at_ms = 6");
        for sql in [update, &upsert] {
            let error = db.conn().execute(sql, [1]).unwrap_err().to_string();
            assert!(error.contains("never marked as served"), "{sql}: {error}");
            // The same statement marks one that was not refused.
            assert_eq!(db.conn().execute(sql, [2]), Ok(1), "{sql}");
        }
    }

    /// On a connection of the service, a merchant and an invoice stay as they were written, whatever
    /// form the statement has: one that replaces a row, one that deletes it, one that names the row
    /// id by another of its names.
    #[test]
    fn no_statement_of_the_service_replaces_deletes_or_renumbers_a_row() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        for id in [1, 2] {
            db.conn().execute(MERCHANT, [id]).unwrap();
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        let before = rows(&db);
        assert_eq!(before.len(), 4);

        let replace_merchant = MERCHANT.replace("INSERT INTO", "INSERT OR REPLACE INTO");
        let replace_by_key = replace_merchant
            .replace("'shop-' || ?1", "'shop-2'")
            .replace("(?1, ", "(?1 + 7, ");
        let replace_invoice = INVOICE.replace("INSERT INTO", "INSERT OR REPLACE INTO");
        let replace_by_nonce = replace_invoice
            .replace("(?1, printf", "(?1 + 7, printf")
            .replace("'payee'", "'another'");
        let refused: [(&str, &str); 14] = [
            (&replace_merchant, "never deleted"),
            (&replace_by_key, "never deleted"),
            (
                "UPDATE OR REPLACE merchant SET key_id = 'shop-2' WHERE id = ?1",
                "never deleted",
            ),
            ("DELETE FROM merchant WHERE id = ?1", "never deleted"),
            (
                "UPDATE merchant SET id = id + 70 WHERE id = ?1",
                "never changes",
            ),
            (
                "UPDATE merchant SET rowid = 77 WHERE id = ?1",
                "never changes",
            ),
            (
                "UPDATE merchant SET _rowid_ = 78 WHERE id = ?1",
                "never changes",
            ),
            (
                "UPDATE merchant SET oid = 79 WHERE id = ?1",
                "never changes",
            ),
            (&replace_invoice, "never deleted"),
            (&replace_by_nonce, "never deleted"),
            ("DELETE FROM invoice WHERE id = ?1", "never deleted"),
            (
                "UPDATE invoice SET rowid = 77 WHERE id = ?1",
                "never change",
            ),
            (
                "UPDATE invoice SET _rowid_ = 78 WHERE id = ?1",
                "never change",
            ),
            (
                "UPDATE OR REPLACE invoice SET nonce = printf('%022d', 2) WHERE id = ?1",
                "never change",
            ),
        ];
        for (sql, why) in refused {
            let error = db.conn().execute(sql, [1]).unwrap_err().to_string();
            assert!(error.contains(why), "{sql}: {error}");
            assert_eq!(rows(&db), before, "{sql}");
        }

        // What may change still does: the state of an invoice, the key id, payee and caps of a
        // merchant.
        let allowed = [
            "UPDATE invoice SET state = 'EXPIRED' WHERE id = ?1",
            "UPDATE merchant SET key_id = 'shop-9', payee = 'other', open_cap = 2 WHERE id = ?1",
        ];
        for sql in allowed {
            assert_eq!(db.conn().execute(sql, [1]), Ok(1), "{sql}");
        }
        assert_ne!(rows(&db), before);
    }

    /// A database held under a foreign connection, for the backups that must fail.
    /// The states on the way from CREATED to `to`, by the moves of `State`.
    fn way_to(to: State) -> Vec<State> {
        let mut ways = vec![vec![State::Created]];
        while let Some(way) = ways.iter().find(|way| way.last() != Some(&to)).cloned() {
            ways.retain(|other| *other != way);
            let next = way.last().unwrap().next().iter();
            for state in next.filter(|state| !way.contains(state)) {
                if *state == to {
                    return [way, vec![to]].concat();
                }
                ways.push([way.clone(), vec![*state]].concat());
            }
        }
        ways.remove(0)
    }

    #[test]
    fn the_database_moves_a_state_only_as_the_table_of_states_does() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        let set = |id: i64, state: State| {
            let sql = "UPDATE invoice SET state = ?2 WHERE id = ?1";
            db.conn().execute(sql, (id, state.name()))
        };
        let mut id = 0;
        for from in State::ALL {
            for to in State::ALL {
                id += 1;
                db.conn().execute(INVOICE, [id]).unwrap();
                for state in way_to(*from) {
                    set(id, state).unwrap();
                }
                let moved = set(id, *to);
                if from == to || from.can_become(*to) {
                    assert_eq!(moved, Ok(1), "{from} to {to}");
                } else {
                    let error = moved.unwrap_err().to_string();
                    assert!(error.contains("does not move this way"), "{error}");
                }
            }
        }
        assert_eq!(id, 100);
        for no_state in ["PAID_TWICE", "created", ""] {
            let sql = "UPDATE invoice SET state = ?1 WHERE id = 1";
            assert!(db.conn().execute(sql, [no_state]).is_err(), "{no_state}");
        }
    }

    #[test]
    fn an_invoice_is_inserted_only_as_created() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for (id, state) in State::ALL.iter().enumerate() {
            let insert = INVOICE.replace("'CREATED'", &format!("'{state}'"));
            // A row of its own for each, so that nothing but the state is in the way.
            match db.conn().execute(&insert, [id as i64 + 1]) {
                Ok(_) => assert_eq!(*state, State::Created),
                Err(e) => assert!(e.to_string().contains("starts as CREATED"), "{state}: {e}"),
            }
        }
        assert_eq!(rows(&db).len(), 2);
    }

    /// What the tables of version 2 refuse, whoever writes them.
    #[test]
    fn the_tables_of_payments_refuse_rows_that_say_two_things() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for id in [1, 2] {
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        let payment = |values: &str| {
            let sql = format!(
                "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, seen_mined, \
                reading) VALUES ({values})"
            );
            db.conn().execute(&sql, []).is_ok()
        };
        assert!(payment("1, zeroblob(32), 5, 'mined', 7, 1, 1"));
        assert!(!payment("1, zeroblob(32), 5, 'mined', 7, 1, 1"));
        // One transaction may pay two invoices.
        assert!(payment("2, zeroblob(32), 5, 'mempool', NULL, 0, 1"));
        for refused in [
            "1, randomblob(32), 5, 'mined', NULL, 1, 1",
            "1, randomblob(32), 5, 'mempool', 7, 0, 1",
            "1, randomblob(32), 5, 'gone', 7, 1, 1",
            "1, randomblob(32), 5, 'mined', 7, 0, 1",
            "1, randomblob(32), 5, 'elsewhere', NULL, 0, 1",
            "1, randomblob(32), 0, 'mempool', NULL, 0, 1",
            "1, randomblob(31), 5, 'mempool', NULL, 0, 1",
            "9, randomblob(32), 5, 'mempool', NULL, 0, 1",
        ] {
            assert!(!payment(refused), "{refused}");
        }

        let report = |values: &str| {
            let sql = format!(
                "INSERT INTO reported (txid, pool, action, reason, invoice_id, at_ms) \
                VALUES (zeroblob(32), {values}, 0)"
            );
            db.conn().execute(&sql, []).is_ok()
        };
        assert!(report("'transaction', -1, 'why', NULL"));
        assert!(!report("'transaction', -1, 'why', NULL"));
        // For each invoice it concerns, once.
        assert!(report("'transaction', -1, 'why', 1"));
        assert!(report("'transaction', -1, 'why', 2"));
        assert!(!report("'transaction', -1, 'why', 2"));
        assert!(!report("'transaction', 0, 'why', NULL"));
        assert!(!report("'orchard', -1, 'why', NULL"));
        assert!(!report("NULL, 0, 'why', NULL"));

        // One row of the scan, which starts empty.
        let heights = "SELECT count(*) = 1 AND count(scanned_height) + count(decided_height) \
            + count(tip) = 0 FROM scan";
        let empty: bool = db.conn().query_row(heights, [], |row| row.get(0)).unwrap();
        assert!(empty);
        let scan = |set: &str| db.conn().execute(&format!("UPDATE scan SET {set}"), []);
        assert!(scan("scanned_height = 5, decided_height = 6").is_err());
        assert!(scan("decided_height = 6").is_err());
        assert!(scan("tip = 6").is_err());
        assert_eq!(scan("scanned_height = 5, decided_height = 5"), Ok(1));
        assert!(db
            .conn()
            .execute("INSERT INTO scan (id) VALUES (2)", [])
            .is_err());
    }

    #[test]
    fn a_signed_transaction_and_its_payout_stay_as_they_were_stored() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        db.conn().execute(MERCHANT, [1]).unwrap();
        for id in [1, 2] {
            db.conn().execute(INVOICE, [id]).unwrap();
        }
        let run = |sql: &str| db.conn().execute(sql, []);
        let attempt = "INSERT INTO payout_attempt (invoice_id, txid, record, signed_at_ms) VALUES";
        assert!(run(&format!("{attempt} (1, zeroblob(32), x'01', 5)")).is_err());
        let payout = "INSERT INTO payout (invoice_id, queued_at_ms) VALUES (1, 5)";
        run(payout).unwrap();
        run(&format!("{attempt} (1, zeroblob(32), x'01', 5)")).unwrap();
        for (sql, why) in [
            (payout, "UNIQUE"),
            ("DELETE FROM payout", "never deleted"),
            ("DELETE FROM payout_attempt", "never deleted"),
            (
                "UPDATE payout_attempt SET txid = randomblob(32)",
                "never changes",
            ),
            ("UPDATE payout_attempt SET record = x'02'", "never changes"),
            ("UPDATE payout_attempt SET invoice_id = 2", "never changes"),
            (
                "UPDATE payout_attempt SET signed_at_ms = 6",
                "never changes",
            ),
            ("UPDATE payout_attempt SET outcome = 'lost'", "CHECK"),
            // The node never had it, so nothing became of it there.
            ("UPDATE payout_attempt SET outcome = 'reverted'", "CHECK"),
        ] {
            let error = run(sql).unwrap_err().to_string();
            assert!(error.contains(why), "{sql}: {error}");
        }
        run("UPDATE payout_attempt SET handed_in_at_ms = 7").unwrap();
        for changed in ["8", "NULL"] {
            let sql = format!("UPDATE payout_attempt SET handed_in_at_ms = {changed}");
            let error = run(&sql).unwrap_err().to_string();
            assert!(error.contains("never changes"), "{error}");
        }
        // The end of it can change: the block that held it can be left.
        for outcome in ["'reverted'", "NULL", "'cannot_land'", "'paid'"] {
            run(&format!("UPDATE payout_attempt SET outcome = {outcome}")).unwrap();
        }
    }

    fn foreign(sql: &str) -> (tempfile::TempDir, Db) {
        let (tmp, dir) = dir();
        other_database(&dir, sql);
        let conn = Connection::open(dir.file(FILE).unwrap()).unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let live = Live(dir);
        (tmp, Db { conn, _live: live })
    }

    /// A backup that fails leaves its directory as it found it, so that nothing there can be taken
    /// for a backup and restored, and the next try is not told that one exists.
    #[test]
    fn a_backup_that_fails_leaves_no_file() {
        let ours = format!("PRAGMA application_id = {APPLICATION_ID}; CREATE TABLE t (a)");

        // The source stays busy.
        let (tmp, db) = foreign(&ours);
        let holder = Connection::open(tmp.path().join(FILE)).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (to_tmp, to) = dir();
        let failed = db.backup_with(&to, 3, Duration::from_millis(1));
        assert!(matches!(failed, Err(DbError::BackupBusy)), "{failed:?}");
        assert_eq!(files(to_tmp.path()), []);
        // It was the wait that failed: with the source free the same call makes the copy.
        holder.execute_batch("ROLLBACK").unwrap();
        db.backup_with(&to, 3, Duration::from_millis(1)).unwrap();
        let names: Vec<String> = files(to_tmp.path()).into_iter().map(|f| f.0).collect();
        assert_eq!(names, [FILE]);

        // The copy is not a database of this service.
        let (_tmp, db) = foreign("PRAGMA application_id = 4660; CREATE TABLE t (a)");
        let (to_tmp, to) = dir();
        assert!(matches!(db.backup_to(&to), Err(DbError::NotOurs)));
        assert_eq!(files(to_tmp.path()), []);

        // The copy does not pass the library's own check: its header counts free pages it has not.
        let (tmp, db) = foreign(&ours);
        let Db { conn, _live: live } = db;
        drop(conn);
        let path = tmp.path().join(FILE);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[36..40].copy_from_slice(&5u32.to_be_bytes());
        std::fs::write(&path, bytes).unwrap();
        let conn = Connection::open(&path).unwrap();
        let db = Db { conn, _live: live };
        let (to_tmp, to) = dir();
        let failed = db.backup_to(&to);
        assert!(
            matches!(failed, Err(DbError::BackupDamaged(_))),
            "{failed:?}"
        );
        assert_eq!(files(to_tmp.path()), []);
    }

    /// A directory that holds any file of a database, whole or left over, takes no backup.
    #[test]
    fn a_backup_never_writes_into_a_directory_that_holds_a_database() {
        let (_tmp, dir) = dir();
        let db = Db::open(&dir).unwrap();
        for name in [FILE, PARTIAL] {
            for beside in BESIDE {
                let (to_tmp, to) = self::dir();
                let left = format!("{name}{beside}");
                put(&to_tmp.path().join(&left), b"left");
                let refused = db.backup_to(&to);
                assert!(
                    matches!(&refused, Err(DbError::BackupExists(found)) if *found == left),
                    "{left}: {refused:?}"
                );
                assert_eq!(files(to_tmp.path()), [(left, b"left".to_vec())]);
            }
        }

        // A directory that would not pass as a data directory is not written to either.
        let (to_tmp, to) = self::dir();
        std::fs::create_dir(to_tmp.path().join("inner")).unwrap();
        let refused = db.backup_to(&to);
        assert!(
            matches!(refused, Err(DbError::DataDir(DataDirError::NotAFile(_)))),
            "{refused:?}"
        );
        assert_eq!(std::fs::read_dir(to_tmp.path()).unwrap().count(), 1);
    }

    /// Two backups into one directory at the same time: one is written, the other is told that a
    /// database is there, and what is left is one whole copy.
    #[test]
    fn two_backups_at_once_into_one_directory_make_one_copy() {
        let (_tmp, dir) = dir();
        let _kept = Db::open(&dir).unwrap();
        for _ in 0..20 {
            let (to_tmp, to) = self::dir();
            let both: Vec<_> = (0..2)
                .map(|_| {
                    let (dir, to) = (Arc::clone(&dir), Arc::clone(&to));
                    std::thread::spawn(move || Db::open(&dir).unwrap().backup_to(&to))
                })
                .collect();
            let ended: Vec<_> = both.into_iter().map(|one| one.join().unwrap()).collect();
            let written = ended.iter().filter(|end| end.is_ok()).count();
            let told = ended
                .iter()
                .filter(|end| matches!(end, Err(DbError::BackupExists(found)) if found == FILE))
                .count();
            assert_eq!((written, told), (1, 1), "{ended:?}");
            let names: Vec<String> = files(to_tmp.path()).into_iter().map(|f| f.0).collect();
            assert_eq!(names, [FILE]);
            assert_eq!(tables(&Db::open(&to).unwrap()), TABLES);
        }
    }
}
