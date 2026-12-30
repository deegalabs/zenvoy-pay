//! The command that an operator runs after a clock was ahead: what it prints, what it refuses, and that
//! it prints no key and no fingerprint. What it changes for the calls is in `api.rs`.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use facilitator::db::FILE;
use merchant_client::mac;
use pay_core::datadir::DataDir;
use rusqlite::Connection;

mod command;
mod world;

use command::{no_start_meanwhile, output};
use world::support::HEIGHT;
use world::world;

/// The command reads the clock of the machine, and this is far ahead of it: the year 2100.
const AHEAD: u64 = 4_102_444_800_000;

/// A data directory and a directory of keys that nothing holds.
struct Stopped {
    data: tempfile::TempDir,
    keys: tempfile::TempDir,
}

fn key(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

/// A call of `shop-1` and one of `shop-3` were accepted under the keys 1 and 3, the last one at
/// [`AHEAD`]. Every key file holds a new key: 11, 12 and 13.
fn stopped() -> Stopped {
    // Dropped last, after the directory.
    let _alone = no_start_meanwhile();
    let mut world = world();
    for (merchant, now_ms) in [(0, 5), (0, AHEAD - 2), (0, AHEAD - 1), (1, 6), (2, AHEAD)] {
        world.issue_at(merchant, HEIGHT, now_ms);
    }
    let raw = Connection::open(world.tmp.path().join(FILE)).unwrap();
    raw.execute("UPDATE accepted SET latest_ms = ?1", [AHEAD])
        .unwrap();
    for n in [1, 3] {
        let used = mac::Key::from_hex(key(n).as_bytes()).unwrap();
        let used = mac::fingerprint(&used).unwrap();
        let sql = "INSERT INTO used_key (fingerprint, merchant_id, resets) VALUES (?1, ?2, 0)";
        raw.execute(sql, (used.bytes(), n)).unwrap();
    }
    let keys = tempfile::tempdir().unwrap();
    let mode = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(keys.path(), mode).unwrap();
    let stopped = Stopped {
        data: world.tmp,
        keys,
    };
    for n in 1..=3 {
        stopped.write_key(n, n + 10);
    }
    stopped
}

impl Stopped {
    /// The key `other` in the file of `shop-<n>`.
    fn write_key(&self, n: u8, other: u8) {
        let file = self.keys.path().join(format!("shop-{n}"));
        std::fs::write(&file, key(other)).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("clock-reset");
        command.arg("--data-dir").arg(self.data.path());
        command.arg("--merchant-keys-dir").arg(self.keys.path());
        command
    }

    /// Runs the command, and gives its exit code, what it printed and what it printed as an error.
    fn run(&self) -> (Option<i32>, String, String) {
        let out = output(&mut self.command());
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (out.status.code(), text(out.stdout), text(out.stderr))
    }

    /// The command prints this error and nothing else, and the time stays.
    #[track_caller]
    fn refuses(&self, why: &str) {
        let said = format!("facilitator: nothing was reset: {why}\n");
        assert_eq!(self.run(), (Some(1), String::new(), said));
        assert_eq!(accepted(self.data.path()), (AHEAD, 0));
    }
}

/// The time of the last accepted call, and how often it was set back.
fn accepted(data_dir: &Path) -> (u64, u64) {
    let raw = Connection::open(data_dir.join(FILE)).unwrap();
    let sql = "SELECT latest_ms, resets FROM accepted";
    raw.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
}

/// What the command prints for [`stopped`].
fn list(before: u64) -> String {
    format!(
        "accepted time before: {before}\n\
        keys checked: 3\n\
        merchant 1: 2 invoices issued after now, the latest at {}\n\
        merchant 3: 1 invoices issued after now, the latest at {AHEAD}\n",
        AHEAD - 1
    )
}

/// The whole output is compared, so nothing else is printed in any form.
#[test]
fn the_command_sets_the_time_back_and_prints_whose_invoices_are_from_later() {
    let stopped = stopped();
    assert_eq!(stopped.run(), (Some(0), list(AHEAD), String::new()));
    assert_eq!(accepted(stopped.data.path()), (0, 1));
    // Run again, it changes nothing and prints the list again.
    assert_eq!(stopped.run(), (Some(0), list(0), String::new()));
    assert_eq!(accepted(stopped.data.path()), (0, 1));
}

#[test]
fn a_reset_whose_list_cannot_be_printed_is_told_as_done_and_the_next_run_prints_it() {
    let (reader, closed_pipe) = std::io::pipe().unwrap();
    drop(reader);
    let full = File::options().write(true).open("/dev/full").unwrap();
    for (to, why) in [
        (Stdio::from(closed_pipe), "Broken pipe (os error 32)"),
        (Stdio::from(full), "No space left on device (os error 28)"),
    ] {
        let stopped = stopped();
        let out = output(stopped.command().stdout(to));
        let said = format!(
            "facilitator: the time of the last accepted call is 0 now, but the list was not printed \
            to its end: run the command again before the service starts, and it prints the whole \
            list: {why}\n"
        );
        assert_eq!(String::from_utf8(out.stderr).unwrap(), said);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(accepted(stopped.data.path()), (0, 1));
        assert_eq!(stopped.run(), (Some(0), list(0), String::new()));
    }
}

/// Each by the name of its file, which is what the operator changes. No key is printed.
#[test]
fn every_key_that_was_used_before_is_named() {
    let stopped = stopped();
    stopped.write_key(1, 1);
    let every = "every key must be a new one, and these were used before";
    stopped.refuses(&format!("{every}: shop-1"));
    stopped.write_key(3, 3);
    stopped.refuses(&format!("{every}: shop-1, shop-3"));
    // Another merchant used it.
    stopped.write_key(1, 3);
    stopped.write_key(3, 1);
    stopped.refuses(
        "these keys may not be used: shop-1 (used by another merchant), \
        shop-3 (used by another merchant)",
    );
}

#[test]
fn a_directory_that_the_service_would_not_take_is_refused_and_the_time_stays() {
    let mode = std::fs::Permissions::from_mode;
    let stopped = stopped();
    let _ = std::fs::remove_file(stopped.keys.path().join("shop-2"));
    let (code, printed, said) = stopped.run();
    assert_eq!((code, printed.as_str()), (Some(1), ""));
    let why = "facilitator: nothing was reset: the key of shop-2: ";
    assert!(said.starts_with(why) && said.lines().count() == 1, "{said}");
    assert_eq!(accepted(stopped.data.path()), (AHEAD, 0));
    stopped.write_key(2, 12);

    std::fs::set_permissions(stopped.keys.path(), mode(0o750)).unwrap();
    let (code, printed, said) = stopped.run();
    assert_eq!((code, printed.as_str()), (Some(1), ""));
    let why = "facilitator: nothing was reset: the directory of the keys: ";
    assert!(said.starts_with(why) && said.lines().count() == 1, "{said}");
    assert_eq!(accepted(stopped.data.path()), (AHEAD, 0));
    std::fs::set_permissions(stopped.keys.path(), mode(0o700)).unwrap();

    let held = DataDir::open(stopped.data.path()).unwrap();
    stopped.refuses("the data directory is in use by another process or command");
    drop(held);

    std::fs::set_permissions(stopped.data.path(), mode(0o750)).unwrap();
    stopped.refuses("the data directory has mode 0750; it must be 0700");
    std::fs::set_permissions(stopped.data.path(), mode(0o700)).unwrap();

    for beside in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(stopped.data.path().join(format!("{FILE}{beside}")));
    }
    let said = "facilitator: nothing was reset: no database was found in the data directory\n";
    let refused = (Some(1), String::new(), said.to_owned());
    assert_eq!(stopped.run(), refused);
    assert!(!stopped.data.path().join(FILE).exists());
}

#[test]
fn the_help_says_that_every_key_changes_first() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    let out = output(command.args(["clock-reset", "--help"]));
    let help = String::from_utf8(out.stdout).unwrap();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in [
        "only after the clock was ahead and was set right",
        "first give every merchant a new key",
        "It knows only the calls that the database holds",
        "The service must be stopped",
        "Those invoices are not changed",
    ] {
        assert!(help.contains(part), "{part}: {help}");
    }
}
