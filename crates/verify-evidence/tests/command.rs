//! The program as a reader runs it: how it refuses, and what it never prints. Nothing here leaves this
//! machine.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

#[path = "../../zcash-watch/tests/support/mod.rs"]
mod support;

use std::path::Path;
use std::process::{Command, Output};

use support::{incoming_text, key, key_text};

const TXID: &str = "00000000000000000000000000000000000000000000000000000000000000aa";
/// Nothing listens there. The path stands for a key of the reader's account at the server.
const DOWN: &str = "https://127.0.0.1:1/5eedc0de";

fn run(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_verify-evidence"));
    command.args(args).env_clear().output().unwrap()
}

/// A failure prints nothing on standard output, and its reason in the last line on standard error.
fn refused(args: &[&str], last: &str) -> String {
    let output = run(args);
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(output.stdout.is_empty(), "{text}");
    assert_eq!(text.lines().last(), Some(last), "{text}");
    text
}

fn key_file(dir: &Path, text: &str) -> String {
    let path = dir.join("evidence.uivk");
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_owned()
}

fn shop() -> String {
    key(1).address(5).unwrap().text
}

const NO: &str = "NOT CHECKED arguments";

#[test]
fn a_server_that_is_down_is_told_without_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let (file, shop) = (key_file(dir.path(), &incoming_text(1)), shop());
    let args = ["--incoming-viewing-key-file", &file, "--shop", &shop];
    let text = refused(
        &[&args[..], &["--lightwalletd", DOWN, TXID]].concat(),
        "NOT CHECKED zcash-server",
    );
    assert_eq!(
        text,
        "the chain server could not be asked\nNOT CHECKED zcash-server\n"
    );
}

/// Each argument is refused by its name, before any question, and its value is not shown.
#[test]
fn an_argument_is_refused_by_name_and_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    let (file, shop) = (key_file(dir.path(), &incoming_text(1)), shop());
    let other = key(2).address(5).unwrap().text;
    let prefixed = format!("0x{TXID}");
    let with = |file: &str, shop: &str, server: &str, txid: &str| {
        let args = ["--incoming-viewing-key-file", file, "--shop", shop];
        let text = refused(&[&args[..], &["--lightwalletd", server, txid]].concat(), NO);
        for value in [file, shop, server, txid] {
            assert!(!text.contains(value), "{text}");
        }
        text
    };
    let pasted = incoming_text(1);
    for (text, name) in [
        (
            with(&pasted, &shop, DOWN, TXID),
            "--incoming-viewing-key-file: ",
        ),
        (
            with("missing", &shop, DOWN, TXID),
            "--incoming-viewing-key-file: ",
        ),
        (with(&file, &other, DOWN, TXID), "--shop: "),
        (with(&file, &pasted, DOWN, TXID), "--shop: "),
        (
            with(&file, &shop, "http://127.0.0.1:1/secret", TXID),
            "--lightwalletd: ",
        ),
        (
            with(&file, &shop, "https://me:secret@127.0.0.1:1", TXID),
            "--lightwalletd: ",
        ),
        (with(&file, &shop, DOWN, &prefixed), "ZCASH_TXID: "),
        (with(&file, &shop, DOWN, &TXID[1..]), "ZCASH_TXID: "),
        (with(&file, &shop, DOWN, &pasted), "ZCASH_TXID: "),
    ] {
        assert!(text.starts_with(name), "{name}: {text}");
    }
}

#[test]
fn a_full_viewing_key_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let full = key_text(1);
    let (file, shop) = (key_file(dir.path(), &full), shop());
    let args = ["--incoming-viewing-key-file", &file, "--shop", &shop, TXID];
    let text = refused(&args, NO);
    assert!(text.contains("a full viewing key"), "{text}");
    assert!(!text.contains("uview"), "{text}");
}

/// The library that reads the arguments shows a wrong one. This program does not.
#[test]
fn a_word_in_the_wrong_place_is_not_shown() {
    let pasted = incoming_text(1);
    let flag = format!("--{pasted}");
    let glued = format!("--help={pasted}");
    let whole = ["--incoming-viewing-key-file", "a", "--shop", "b", "c"];
    for wrong in [&pasted, &flag, &glued] {
        let text = refused(&[&whole[..], &[wrong]].concat(), NO);
        assert!(!text.contains("uivk"), "{text}");
    }
    // What is missing is named.
    let text = refused(&["--shop", &pasted], NO);
    assert!(
        text.contains("--incoming-viewing-key-file <PATH>"),
        "{text}"
    );
    assert!(!text.contains("uivk"), "{text}");
}

/// Nobody who reads the help takes a good end for a match.
#[test]
fn the_help_says_what_is_not_checked() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("NOT CHECKED bsc-side"), "{text}");
    assert!(text.contains("does not check the payout"), "{text}");
}
