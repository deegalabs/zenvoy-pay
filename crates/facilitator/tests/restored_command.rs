//! The command that an operator runs after a restore of the database: it refuses a directory that is
//! not private or is in use, and prints no nonce.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use facilitator::db::FILE;
use pay_core::datadir::DataDir;
use rusqlite::Connection;

mod world;

use world::support::{data_dir, HEIGHT};
use world::{world, World};

/// Runs the command, and gives whether it succeeded and all that it printed.
fn restored(data_dir: &Path) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    command.arg("restored").arg("--data-dir").arg(data_dir);
    let out = command.output().unwrap();
    let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
    (out.status.success(), text.concat())
}

/// A data directory that nothing holds, with a served invoice in row 2 and two that were not.
fn closed() -> tempfile::TempDir {
    let mut world = world();
    for _ in 0..3 {
        world.issue(0, HEIGHT);
    }
    world.change("UPDATE invoice SET served_at_ms = 5 WHERE id = 2");
    world.change("UPDATE invoice SET state = 'UNDERPAID' WHERE id = 3");
    let World { tmp, .. } = world;
    tmp
}

fn refused(data_dir: &Path) -> i64 {
    let raw = Connection::open(data_dir.join(FILE)).unwrap();
    let sql = "SELECT count(refused_at_ms) FROM invoice";
    raw.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// The whole output is compared, so nothing else is printed in any form.
#[test]
fn the_command_prints_the_row_and_the_state_of_each_invoice_and_their_number() {
    let dir = closed();
    let lines = "invoice 1: CREATED\ninvoice 3: UNDERPAID\ninvoices refused: 2\n";
    assert_eq!(restored(dir.path()), (true, lines.to_owned()));
    assert_eq!(refused(dir.path()), 2);
    let none = "invoices refused: 0\n";
    assert_eq!(restored(dir.path()), (true, none.to_owned()));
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

/// A wrong path would otherwise look like a restore with nothing to refuse. An empty file holds no
/// database either: it is what a copy that failed can leave.
#[test]
fn a_data_directory_without_a_database_is_refused_and_stays_as_it_was() {
    for files in [&[][..], &[FILE][..]] {
        let (tmp, dir) = data_dir();
        drop(dir);
        for name in files {
            std::fs::write(tmp.path().join(name), "").unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("restored").arg("--data-dir").arg(tmp.path());
        let out = command.output().unwrap();
        let why = "facilitator: no invoice was refused: \
            no database was found in the data directory\n";
        assert_eq!(String::from_utf8(out.stderr).unwrap(), why, "{files:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
        assert!(!out.status.success());
        let left = std::fs::read_dir(tmp.path()).unwrap().map(|entry| {
            let entry = entry.unwrap();
            assert_eq!(entry.metadata().unwrap().len(), 0);
            entry.file_name().into_string().unwrap()
        });
        assert_eq!(left.collect::<Vec<_>>(), files);
    }
}

#[test]
fn the_help_says_that_every_invoice_not_yet_served_is_refused() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    let out = command.args(["restored", "--help"]).output().unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(
        help.contains("refuses every invoice that was not served yet"),
        "{help}"
    );
    assert!(help.contains("only after a restore"), "{help}");
}
