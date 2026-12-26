//! The command that an operator runs after a restore of the database: it refuses a directory that is
//! not private or is in use, and prints no nonce.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use facilitator::db::FILE;
use pay_core::datadir::DataDir;
use rusqlite::Connection;

mod world;

use world::support::{data_dir, put, HEIGHT};
use world::{world, World};

/// Held while a test starts a command, and while a test holds a directory that must be free after it.
///
/// The tests run as threads of one process. A child has a copy of every open file of the process until
/// its own program starts, and with a copy of the directory that another test holds, it keeps the lock
/// on it for that moment after the test let it go.
static STARTS: Mutex<()> = Mutex::new(());

fn no_start_meanwhile() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn output(command: &mut Command) -> Output {
    let _alone = no_start_meanwhile();
    command.output().unwrap()
}

/// Runs the command, and gives whether it succeeded and all that it printed.
fn restored(data_dir: &Path) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    command.arg("restored").arg("--data-dir").arg(data_dir);
    let out = output(&mut command);
    let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
    (out.status.success(), text.concat())
}

/// A data directory that nothing holds, with a served invoice in row 2 and two that were not.
fn closed() -> tempfile::TempDir {
    // Dropped last, after the directory.
    let _alone = no_start_meanwhile();
    let mut world = world();
    for merchant in [0, 0, 1] {
        world.issue(merchant, HEIGHT);
    }
    world.change("UPDATE invoice SET served_at_ms = 5 WHERE id = 2");
    world.change("UPDATE invoice SET state = 'UNDERPAID' WHERE id = 3");
    let World { tmp, .. } = world;
    tmp
}

/// When each invoice was refused, in the order of the rows.
fn refused_at(data_dir: &Path) -> Vec<Option<i64>> {
    let raw = Connection::open(data_dir.join(FILE)).unwrap();
    let sql = "SELECT refused_at_ms FROM invoice ORDER BY id";
    let mut statement = raw.prepare(sql).unwrap();
    let times = statement.query_map([], |row| row.get(0)).unwrap();
    times.map(Result::unwrap).collect()
}

fn refused(data_dir: &Path) -> usize {
    refused_at(data_dir).iter().flatten().count()
}

/// What the command prints for [`closed`], when it refuses `now` invoices.
fn list(now: usize) -> String {
    format!(
        "invoices in the database: 3\n\
        invoice 1 of merchant 1: CREATED\n\
        invoice 3 of merchant 2: UNDERPAID\n\
        invoices refused by this run: {now}\n\
        invoices refused in all: 2\n"
    )
}

/// The whole output is compared, so nothing else is printed in any form.
#[test]
fn the_command_prints_the_row_and_the_state_of_each_invoice_and_their_number() {
    let dir = closed();
    assert_eq!(restored(dir.path()), (true, list(2)));
    let times = refused_at(dir.path());
    assert_eq!(refused(dir.path()), 2);
    // Run again, it gives the same list and writes no time.
    assert_eq!(restored(dir.path()), (true, list(0)));
    assert_eq!(refused_at(dir.path()), times);
}

/// The list may be the only way to know which invoices to look at, and the refusal is in the database
/// before the first line is printed.
#[test]
fn a_list_that_cannot_be_printed_is_printed_by_the_next_run() {
    let (reader, closed_pipe) = std::io::pipe().unwrap();
    drop(reader);
    let full = File::options().write(true).open("/dev/full").unwrap();
    for (to, why) in [
        (Stdio::from(closed_pipe), "Broken pipe (os error 32)"),
        (Stdio::from(full), "No space left on device (os error 28)"),
    ] {
        let dir = closed();
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("restored").arg("--data-dir").arg(dir.path());
        let out = output(command.stdout(to));
        let said = format!(
            "facilitator: the invoices are refused, but the list was not printed to its end: \
            run the command again before the service starts, and it prints the whole list: {why}\n"
        );
        assert_eq!(String::from_utf8(out.stderr).unwrap(), said);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(refused(dir.path()), 2);
        assert_eq!(restored(dir.path()), (true, list(0)));
    }
}

#[test]
fn a_data_directory_that_others_may_open_is_refused_and_nothing_is_marked() {
    let dir = closed();
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(dir.path(), mode(0o750)).unwrap();
    let why =
        "facilitator: no invoice was refused: the data directory has mode 0750; it must be 0700\n";
    assert_eq!(restored(dir.path()), (false, why.to_owned()));
    assert_eq!(refused(dir.path()), 0);
}

#[test]
fn a_data_directory_that_is_in_use_is_refused_and_nothing_is_marked() {
    let dir = closed();
    let held = DataDir::open(dir.path()).unwrap();
    let why = "facilitator: no invoice was refused: \
        the data directory is in use by another process or command\n";
    assert_eq!(restored(dir.path()), (false, why.to_owned()));
    drop(held);
    assert_eq!(refused(dir.path()), 0);
}

/// Taken for any state of this program, it would tell the operator something the file does not say.
#[test]
fn a_state_that_the_program_does_not_know_stops_the_command_and_nothing_is_marked() {
    let dir = closed();
    let raw = Connection::open(dir.path().join(FILE)).unwrap();
    raw.execute_batch(
        "DROP TRIGGER invoice_state_moves_forward; \
        UPDATE invoice SET state = 'ELSEWHERE' WHERE id = 3",
    )
    .unwrap();
    drop(raw);
    let why = "facilitator: no invoice was refused: \
        the database holds a state this program did not write\n";
    assert_eq!(restored(dir.path()), (false, why.to_owned()));
    assert_eq!(refused(dir.path()), 0);
}

#[test]
fn the_cause_of_a_failure_is_printed_once() {
    let missing = closed();
    std::fs::remove_dir_all(missing.path()).unwrap();
    let why = "facilitator: no invoice was refused: \
        cannot read the data directory: No such file or directory (os error 2)\n";
    assert_eq!(restored(missing.path()), (false, why.to_owned()));

    for (mode, cause) in [
        (0o000, "Permission denied"),
        (0o400, "attempt to write a readonly database"),
    ] {
        let dir = closed();
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(dir.path().join(FILE), mode).unwrap();
        let (is_done, said) = restored(dir.path());
        assert!(!is_done);
        assert!(said.starts_with("facilitator: no invoice was refused: "));
        assert_eq!(said.matches(cause).count(), 1, "{said}");
        assert_eq!(said.lines().count(), 1, "{said}");
    }
}

/// The names and the bytes of the files in a directory.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let entries = std::fs::read_dir(dir).unwrap().map(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        (name, std::fs::read(entry.path()).unwrap())
    });
    let mut files: Vec<_> = entries.collect();
    files.sort();
    files
}

/// A wrong path would otherwise look like a restore with nothing to refuse. A file in which the
/// service never made a table holds no database either: a copy that failed can leave an empty one, and
/// a first start that was cut short the others.
#[test]
fn a_data_directory_without_a_database_is_refused_and_stays_as_it_was() {
    let marked = format!("PRAGMA application_id = {}", 0x7a70_6179);
    // What is run on the file, when there is one, and whether it has bytes after that.
    let cases = [
        (None, false),
        (Some(""), false),
        (Some("PRAGMA journal_mode = wal"), true),
        (Some(marked.as_str()), true),
    ];
    for (made, has_bytes) in cases {
        let alone = no_start_meanwhile();
        let (tmp, dir) = data_dir();
        drop(dir);
        drop(alone);
        let path = tmp.path().join(FILE);
        if let Some(sql) = made {
            put(&path, b"", 0o600);
            let raw = Connection::open(&path).unwrap();
            raw.execute_batch(sql).unwrap();
        }
        let before = files(tmp.path());
        assert_eq!(before.len(), usize::from(made.is_some()), "{made:?}");
        assert_eq!(before.iter().any(|(_, bytes)| !bytes.is_empty()), has_bytes);

        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("restored").arg("--data-dir").arg(tmp.path());
        let out = output(&mut command);
        let why = "facilitator: no invoice was refused: \
            no database was found in the data directory\n";
        assert_eq!(String::from_utf8(out.stderr).unwrap(), why, "{made:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
        assert!(!out.status.success());
        assert!(files(tmp.path()) == before, "{made:?}");
    }
}

#[test]
fn the_help_says_that_every_invoice_not_yet_served_is_refused() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    let out = output(command.args(["restored", "--help"]));
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(
        help.contains("refuses every invoice that was not served yet"),
        "{help}"
    );
    assert!(help.contains("only after a restore"), "{help}");
}
