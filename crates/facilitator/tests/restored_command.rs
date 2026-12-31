//! The command that an operator runs after a restore of the database, and the one that shows the refused
//! invoices again. Both refuse a directory that is not private or is in use, and print no nonce.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use facilitator::db::FILE;
use pay_core::datadir::DataDir;
use pay_core::params::TESTNET;
use rusqlite::Connection;

mod command;
mod world;

use command::{no_start_meanwhile, output};
use world::support::{data_dir, put, HEIGHT};
use world::{world, World, AMOUNT};

/// Runs the command, and gives whether it succeeded and all that it printed.
fn restored(data_dir: &Path) -> (bool, String) {
    run("restored", data_dir)
}

/// The same for the command that only shows.
fn shown(data_dir: &Path) -> (bool, String) {
    run("refused-invoices", data_dir)
}

fn run(name: &str, data_dir: &Path) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    command.arg(name).arg("--data-dir").arg(data_dir);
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
    // Two that are on the chain or can come there, and two that are not.
    for (txid, value_zat, place, height) in [
        ("01", 40, "mined", "7"),
        ("02", 30, "mempool", "NULL"),
        ("03", 5, "gone", "NULL"),
        ("04", 6, "not_on_chain", "NULL"),
    ] {
        world.change(&format!(
            "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, seen_mined, reading) \
            VALUES (3, x'{}', {value_zat}, '{place}', {height}, 1, 1)",
            txid.repeat(32)
        ));
    }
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

/// The lines of the two invoices of [`closed`] that are refused, with the times that the file holds.
fn lines(data_dir: &Path) -> String {
    let times = refused_at(data_dir);
    let (first, third) = (times[0].unwrap(), times[2].unwrap());
    let lifetime = TESTNET.nonce_lifetime(HEIGHT);
    format!(
        "invoice 1 of merchant 1 (shop-1), issued at 0, refused at {first}, lifetime to block \
        {lifetime}: CREATED, 0 of {AMOUNT} zat found\n\
        invoice 3 of merchant 2 (shop-2), issued at 0, refused at {third}, lifetime to block \
        {lifetime}: UNDERPAID, 70 of {AMOUNT} zat found\n"
    )
}

/// What the command prints for [`closed`], when it refused `now` invoices.
fn list(data_dir: &Path, now: usize) -> String {
    format!(
        "invoices in the database: 3\n{}\
        invoices refused by this run: {now}\n\
        invoices refused in all: 2\n",
        lines(data_dir)
    )
}

/// The whole output is compared, so nothing else is printed in any form.
#[test]
fn the_command_prints_the_row_and_the_state_of_each_invoice_and_their_number() {
    let dir = closed();
    let done = restored(dir.path());
    assert_eq!(done, (true, list(dir.path(), 2)));
    let times = refused_at(dir.path());
    assert_eq!(refused(dir.path()), 2);
    // Run again, it gives the same list and writes no time.
    assert_eq!(restored(dir.path()), (true, list(dir.path(), 0)));
    assert_eq!(refused_at(dir.path()), times);
}

/// The invoices that payers are about to use stay as they are, however often the list is read.
#[test]
fn the_refused_invoices_are_shown_and_none_is_refused() {
    let dir = closed();
    let none = "invoices refused in all: 0\n";
    assert_eq!(shown(dir.path()), (true, none.to_owned()));
    assert_eq!(refused(dir.path()), 0);

    assert!(restored(dir.path()).0);
    // As if it was issued after the restore.
    let raw = Connection::open(dir.path().join(FILE)).unwrap();
    let columns = "merchant_id, request_digest, amount_zat, network, rate, payout_amount, payee, \
        deployment, issued_height, deadline, lifetime, issued_at_ms, closes_at_ms, state";
    raw.execute(
        &format!(
            "INSERT INTO invoice (nonce, nonce_hash, invoice_key, {columns}) \
            SELECT 'AAAAAAAAAAAAAAAAAAAAAA', randomblob(32), randomblob(32), {columns} \
            FROM invoice WHERE id = 1"
        ),
        [],
    )
    .unwrap();
    drop(raw);
    let before = rows(dir.path());
    for _ in 0..2 {
        let expected = format!("{}invoices refused in all: 2\n", lines(dir.path()));
        assert_eq!(shown(dir.path()), (true, expected));
        assert_eq!(rows(dir.path()), before);
    }
    assert_eq!(refused(dir.path()), 2);
}

/// Every value of every invoice.
fn rows(data_dir: &Path) -> Vec<Vec<rusqlite::types::Value>> {
    let raw = Connection::open(data_dir.join(FILE)).unwrap();
    let mut statement = raw.prepare("SELECT * FROM invoice ORDER BY id").unwrap();
    let columns = statement.column_count();
    let rows = statement
        .query_map([], |row| (0..columns).map(|at| row.get(at)).collect())
        .unwrap();
    rows.map(Result::unwrap).collect()
}

#[test]
fn the_list_is_not_shown_of_a_directory_in_use_an_older_database_or_with_another_argument() {
    let dir = closed();
    let held = DataDir::open(dir.path()).unwrap();
    let why = "facilitator: the data directory is in use by another process or command\n";
    assert_eq!(shown(dir.path()), (false, why.to_owned()));
    drop(held);

    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    command.arg("refused-invoices").arg("--data-dir");
    let out = output(command.arg(dir.path()).arg("pasted"));
    let why = "facilitator: refused-invoices takes no other argument\n";
    assert_eq!(String::from_utf8(out.stderr).unwrap(), why);
    assert!(!out.status.success());

    let raw = Connection::open(dir.path().join(FILE)).unwrap();
    let version = || -> i64 {
        let sql = "SELECT user_version FROM pragma_user_version";
        raw.query_row(sql, [], |row| row.get(0)).unwrap()
    };
    let older = version() - 1;
    raw.pragma_update(None, "user_version", older).unwrap();
    let (is_done, said) = shown(dir.path());
    assert!(!is_done);
    assert!(said.contains("the database has schema version"), "{said}");
    assert_eq!(version(), older);
}

/// The list may be the only way to know which invoices to look at, and the refusal is in the database
/// before the first line is printed.
#[test]
fn a_list_that_could_not_be_printed_is_shown_afterwards() {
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
            `facilitator refused-invoices` prints the whole list and refuses nothing: {why}\n"
        );
        assert_eq!(String::from_utf8(out.stderr).unwrap(), said);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(refused(dir.path()), 2);
        let expected = format!("{}invoices refused in all: 2\n", lines(dir.path()));
        assert_eq!(shown(dir.path()), (true, expected));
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
