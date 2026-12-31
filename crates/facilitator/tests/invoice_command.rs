//! The command that tells an operator what became of one invoice. The nonce goes in on standard input and
//! never comes out.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::io::{Seek, Write};
use std::path::Path;
use std::process::Command;

use facilitator::db::FILE;
use rusqlite::Connection;

mod command;
mod world;

use command::{no_start_meanwhile, output};
use world::support::HEIGHT;
use world::{world, World};

/// Runs the command with this on standard input, and gives whether it succeeded and all it printed.
fn ask(data_dir: &Path, input: &str, more: &[&str]) -> (bool, String) {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(input.as_bytes()).unwrap();
    file.rewind().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    command.arg("invoice").arg("--data-dir").arg(data_dir);
    let out = output(command.args(more).stdin(file));
    let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
    (out.status.success(), text.concat())
}

/// Two invoices, and what is true of the second one.
fn closed(changes: &[&str]) -> (tempfile::TempDir, String) {
    let _alone = no_start_meanwhile();
    let mut world = world();
    world.issue(0, HEIGHT);
    let invoice = world.issue_at(2, HEIGHT, 7_000);
    world.change("DROP TRIGGER invoice_state_moves_forward");
    for change in changes {
        world.change(change);
    }
    let World { tmp, .. } = world;
    (tmp, invoice.nonce)
}

#[test]
fn the_command_says_what_became_of_the_invoice_and_whether_its_merchant_was_paid() {
    let not_finished = "not finished: do not pay by hand";
    let none_yet = "none yet; one can follow: do not pay by hand";
    for (state, payout) in [
        ("SETTLED", "paid"),
        ("CONFIRMED", not_finished),
        ("SETTLING", not_finished),
        ("FAILED_PAYOUT", not_finished),
        ("SEEN", none_yet),
        ("UNDER_REVIEW", none_yet),
        (
            "EXPIRED",
            "none: no payment was found before the invoice expired",
        ),
        (
            "PAYOUT_MISMATCH",
            "the contract holds another payout for this invoice; a person has to look at it",
        ),
    ] {
        let change = format!("UPDATE invoice SET state = '{state}' WHERE id = 2");
        let (dir, nonce) = closed(&[&change]);
        let (done, text) = ask(dir.path(), &format!("{nonce}\n"), &[]);
        assert!(done, "{text}");
        let start = format!(
            "invoice 2 of merchant 3\nissued at: 7000\nstate: {state}\nserved: no\n\
            refused after a restore: no\npayout to the merchant: "
        );
        let said = text.strip_prefix(&start).unwrap();
        assert_eq!(said, format!("{payout}\n"), "{state}");
        assert!(!text.contains(&nonce));
    }
}

/// #307: such an invoice is paid out like any other, and the operator sees both.
#[test]
fn a_refused_invoice_whose_payout_waits_is_told_with_the_reason() {
    let (dir, nonce) = closed(&[
        "UPDATE invoice SET state = 'SETTLING', refused_at_ms = 5 WHERE id = 2",
        "INSERT INTO payout_wait (invoice_id, reason, since_ms) VALUES (2, 'it rains', 5)",
    ]);
    let (done, text) = ask(dir.path(), &nonce, &[]);
    assert!(done);
    assert!(text.contains("\nrefused after a restore: yes\n"), "{text}");
    assert!(
        text.ends_with("\nlast recorded payout wait: it rains\n"),
        "{text}"
    );
}

/// The way to a paid transaction: no answer of the API gives it.
#[test]
fn the_transactions_of_the_payout_are_told_with_their_ends() {
    let mut changes = vec![
        "UPDATE invoice SET state = 'SETTLED' WHERE id = 2".to_owned(),
        "INSERT INTO payout (invoice_id, queued_at_ms) VALUES (2, 5)".to_owned(),
    ];
    let ends = [
        ("5", "'reverted'"),
        ("5", "'cannot_land'"),
        ("5", "NULL"),
        ("5", "'paid'"),
        ("NULL", "'never_sent'"),
        ("5", "'not_proven'"),
    ];
    for (n, (handed_in, end)) in (1..).zip(ends) {
        changes.push(format!(
            "INSERT INTO payout_attempt \
            (invoice_id, txid, record, signed_at_ms, handed_in_at_ms, outcome) \
            VALUES (2, x'{}', x'00', 5, {handed_in}, {end})",
            format!("{n:02x}").repeat(32)
        ));
    }
    let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
    let (dir, nonce) = closed(&changes);
    let (done, text) = ask(dir.path(), &nonce, &[]);
    assert!(done, "{text}");
    let [one, two, three, four, five, six] =
        ["01", "02", "03", "04", "05", "06"].map(|byte| byte.repeat(32));
    let end = format!(
        "payout to the merchant: paid\n\
        transaction 0x{one}: it was reverted\n\
        transaction 0x{two}: it can no longer be included\n\
        transaction 0x{three}: it may still be included\n\
        transaction 0x{four}: the contract held a payout of the invoice after it\n\
        transaction 0x{five}: it was never sent\n\
        transaction 0x{six}: what became of it is not known\n"
    );
    assert!(text.ends_with(&end), "{text}");
}

#[test]
fn a_nonce_that_nobody_has_or_that_is_an_argument_is_refused_and_not_printed() {
    let (dir, nonce) = closed(&[]);
    let other = format!("{}x", &nonce[1..]);
    let none = "facilitator: no invoice in this database has the nonce that was given\n";
    for input in ["", "\n", &other] {
        assert_eq!(ask(dir.path(), input, &[]), (false, none.to_owned()));
    }
    let why = "facilitator: invoice takes no other argument: give the nonce on standard input\n";
    assert_eq!(ask(dir.path(), "", &[&nonce]), (false, why.to_owned()));
}

#[test]
fn a_database_of_an_older_version_is_refused_and_stays_at_its_version() {
    let (dir, nonce) = closed(&[]);
    let raw = Connection::open(dir.path().join(FILE)).unwrap();
    let version = || -> i64 {
        let sql = "SELECT user_version FROM pragma_user_version";
        raw.query_row(sql, [], |row| row.get(0)).unwrap()
    };
    let older = version() - 1;
    raw.pragma_update(None, "user_version", older).unwrap();
    let (done, text) = ask(dir.path(), &nonce, &[]);
    assert!(!done);
    assert!(text.contains("the database has schema version"), "{text}");
    assert_eq!(version(), older);
}
