//! The program as a reader runs it: how it ends, how it refuses, and what it never prints. Nothing here
//! leaves this machine.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../bsc-settle/tests/node/mod.rs"]
mod node;
#[path = "../../zcash-watch/tests/support/mod.rs"]
mod support;

use std::path::Path;
use std::process::{Command, Output};

use bsc_settle::{payment_hash, Address, Payouts, TokenAmount};
use node::{receipt, settled, Node};
use pay_core::params::TESTNET;
use support::{incoming_text, key, key_text};

const TXID: &str = "00000000000000000000000000000000000000000000000000000000000000aa";
const PAYOUT: &str = "0x7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";
const PAYEE: &str = "0x00000000000000000000000000000000000A11cE";
/// A nonce may begin like an option.
const NONCE: &str = "--shop";
/// Nothing listens there. The path stands for a key of the reader's account at the server.
const DOWN: &str = "https://127.0.0.1:1/5eedc0de";
const BSC_DOWN: &str = "http://127.0.0.1:1/5eedc0de";

const NO: &str = "NOT CHECKED arguments";

fn run(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_verify-evidence"));
    command.args(args).env_clear().output().unwrap()
}

/// A failure prints its reason in the last line on standard error. Gives both outputs.
fn failed(args: &[&str], last: &str) -> (String, String) {
    let output = run(args);
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert_eq!(text.lines().last(), Some(last), "{text}");
    (String::from_utf8(output.stdout).unwrap(), text)
}

/// A failure that has nothing to show before its reason.
fn refused(args: &[&str], last: &str) -> String {
    let (out, text) = failed(args, last);
    assert_eq!(out, "", "{text}");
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

/// The arguments of a pair. A test changes one of them.
#[derive(Clone)]
struct Pair {
    file: String,
    shop: String,
    payee: String,
    server: String,
    node: String,
    txid: String,
    payout: String,
}

impl Pair {
    fn good(dir: &Path) -> Self {
        Self {
            file: key_file(dir, &incoming_text(1)),
            shop: shop(),
            payee: PAYEE.to_owned(),
            server: DOWN.to_owned(),
            node: BSC_DOWN.to_owned(),
            txid: TXID.to_owned(),
            payout: PAYOUT.to_owned(),
        }
    }

    fn args(&self) -> [&str; 12] {
        [
            "--incoming-viewing-key-file",
            &self.file,
            "--shop",
            &self.shop,
            "--payee",
            &self.payee,
            "--lightwalletd",
            &self.server,
            "--bsc-rpc",
            &self.node,
            &self.txid,
            &self.payout,
        ]
    }
}

/// A node with the published contract, which paid 5 units to [`PAYEE`] for [`NONCE`] in [`PAYOUT`].
fn paid_out() -> (Node, String) {
    let _ = pay_core::tls::install_tls_provider();
    let node = Node::start();
    let url = node.url();
    let url = std::str::from_utf8(url.expose()).unwrap().to_owned();
    let payouts = Payouts::new(&TESTNET.settlement, &url).unwrap();
    let payee: Address = PAYEE.parse().unwrap();
    let contract = TESTNET.settlement.contract.unwrap();
    let event = settled(contract, payouts.invoice_key(NONCE), *payee.as_bytes(), "5");
    let record = payment_hash(&payee, TokenAmount::new(5).unwrap());
    node.set(|s| {
        s.receipt = receipt([0x7a; 32], &[event]);
        s.payment = hex::encode(record);
    });
    (node, url)
}

#[test]
fn a_payer_checks_the_payout_of_their_own_nonce() {
    let (node, url) = paid_out();
    let output = run(&["--nonce", NONCE, "--bsc-rpc", &url, PAYOUT]);
    let contract = Address::from_bytes(TESTNET.settlement.contract.unwrap()).unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "zcash: not checked\n\
             bsc: chain 97, contract {contract}, block 16: 5 units to {PAYEE}\n\
             MATCH payout-only\n"
        )
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.status.code(), Some(0));

    // Another nonce with the same payout.
    let args = ["--nonce", "another", "--bsc-rpc", &url, PAYOUT];
    let (out, text) = failed(&args, "MISMATCH other-invoice");
    assert_eq!(out, "zcash: not checked\n");
    assert_eq!(text, "MISMATCH other-invoice\n");

    // The node learns the invoice key and not the nonce.
    let asked = format!("{:?}", node.state().requests);
    assert!(!asked.contains(NONCE) && !asked.contains("another"));
}

/// Whoever gives an option of the pair, or its Zcash id, would believe that the payment was checked.
#[test]
fn a_nonce_takes_nothing_of_the_zcash_half() {
    let (node, url) = paid_out();
    let whole = ["--nonce", NONCE, "--bsc-rpc", &url, PAYOUT];
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::good(dir.path());
    for (name, value) in [
        ("--incoming-viewing-key-file", &pair.file),
        ("--shop", &pair.shop),
        ("--payee", &pair.payee),
        ("--lightwalletd", &pair.server),
    ] {
        let text = refused(&[&[name, value], &whole[..]].concat(), NO);
        assert!(text.starts_with(&format!("{name}: ")), "{text}");
        assert!(!text.contains(value.as_str()), "{text}");
    }
    let text = refused(&["--nonce", NONCE, "--bsc-rpc", &url, TXID, PAYOUT], NO);
    assert!(text.starts_with("--nonce: "), "{text}");
    for wrong in ["", "a b", "x402:v1:nonce=a", &"a".repeat(65)] {
        let text = refused(&["--nonce", wrong, "--bsc-rpc", &url, PAYOUT], NO);
        assert!(text.starts_with("--nonce: "), "{wrong}: {text}");
    }
    let text = refused(&["--nonce", NONCE, "--bsc-rpc", &url, TXID], NO);
    assert!(text.starts_with("BSC_TX_HASH: "), "{text}");
    assert!(node.state().requests.is_empty());
}

#[test]
fn a_server_that_is_down_is_told_without_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let text = refused(&Pair::good(dir.path()).args(), "NOT CHECKED zcash-server");
    assert_eq!(
        text,
        "the chain server could not be asked\nNOT CHECKED zcash-server\n"
    );
    let args = ["--nonce", NONCE, "--bsc-rpc", BSC_DOWN, PAYOUT];
    let (_, text) = failed(&args, "NOT CHECKED bsc-node");
    assert_eq!(text, "no connection to the node\nNOT CHECKED bsc-node\n");
}

/// Each argument is refused by its name, before any question, and its value is not shown.
#[test]
fn an_argument_is_refused_by_name_and_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    let good = Pair::good(dir.path());
    let pasted = incoming_text(1);
    let (file, zcash, bsc) = (
        "--incoming-viewing-key-file: ",
        "--lightwalletd: ",
        "--bsc-rpc: ",
    );
    type Change<'a> = &'a dyn Fn(&mut Pair) -> &mut String;
    let changes: [(&str, Change, &str); 18] = [
        (file, &|p| &mut p.file, &pasted),
        (file, &|p| &mut p.file, "missing"),
        (
            "--shop: ",
            &|p| &mut p.shop,
            &key(2).address(5).unwrap().text,
        ),
        ("--shop: ", &|p| &mut p.shop, &pasted),
        ("--payee: ", &|p| &mut p.payee, &pasted),
        (
            "--payee: ",
            &|p| &mut p.payee,
            "0x00000000000000000000000000000000000a11cE",
        ),
        (
            "--payee: ",
            &|p| &mut p.payee,
            "0x0000000000000000000000000000000000000000",
        ),
        (zcash, &|p| &mut p.server, "http://127.0.0.1:1/secret"),
        (zcash, &|p| &mut p.server, "https://me:secret@127.0.0.1:1"),
        (bsc, &|p| &mut p.node, "http://node.example/secret"),
        (bsc, &|p| &mut p.node, "https://me:secret@127.0.0.1:1"),
        (bsc, &|p| &mut p.node, &pasted),
        ("ZCASH_TXID: ", &|p| &mut p.txid, &TXID[1..]),
        ("ZCASH_TXID: ", &|p| &mut p.txid, &pasted),
        // The two ids in the wrong order.
        ("ZCASH_TXID: ", &|p| &mut p.txid, PAYOUT),
        ("BSC_TX_HASH: ", &|p| &mut p.payout, TXID),
        ("BSC_TX_HASH: ", &|p| &mut p.payout, &PAYOUT[..65]),
        ("BSC_TX_HASH: ", &|p| &mut p.payout, &pasted),
    ];
    for (name, place, value) in changes {
        let mut pair = good.clone();
        value.clone_into(place(&mut pair));
        let text = refused(&pair.args(), NO);
        assert!(text.starts_with(name), "{name}: {text}");
        for value in pair.args().iter().filter(|a| !a.starts_with("--")) {
            assert!(!text.contains(value), "{text}");
        }
    }
    let text = refused(&good.args()[..11], NO);
    assert!(text.starts_with("BSC_TX_HASH: "), "{text}");
}

#[test]
fn a_full_viewing_key_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut pair = Pair::good(dir.path());
    pair.file = key_file(dir.path(), &key_text(1));
    let text = refused(&pair.args(), NO);
    assert!(text.contains("a full viewing key"), "{text}");
    assert!(!text.contains("uview"), "{text}");
}

/// The library that reads the arguments shows a wrong one. This program does not.
#[test]
fn a_word_in_the_wrong_place_is_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::good(dir.path());
    let pasted = incoming_text(1);
    let flag = format!("--{pasted}");
    let glued = format!("--help={pasted}");
    for wrong in [&pasted, &flag, &glued] {
        let text = refused(&[&pair.args()[..], &[wrong]].concat(), NO);
        assert!(!text.contains("uivk"), "{text}");
    }
    // What is missing is named.
    let text = refused(&["--shop", &pasted], NO);
    for name in [
        "--incoming-viewing-key-file <PATH>",
        "--payee <BSC_ADDRESS>",
        "--bsc-rpc <URL>",
    ] {
        assert!(text.contains(name), "{text}");
    }
    assert!(!text.contains(&pasted), "{text}");
}

/// Exit code 0 says that something was checked. A list of pairs from somebody else can hold any word in
/// the place of an id.
#[test]
fn help_or_version_beside_other_arguments_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let pair = Pair::good(dir.path());
    let args = pair.args();
    let alone = ["--nonce", NONCE, "--bsc-rpc", BSC_DOWN];
    for word in ["--help", "-h", "--version", "-V"] {
        refused(&[&args[..11], &[word]].concat(), NO);
        refused(&[&alone[..], &[word]].concat(), NO);
        assert_eq!(run(&[word]).status.code(), Some(0));
    }
    // One argument, and not the word.
    for other in ["-hgarbage", "-Vgarbage", "-hV", "-Vh", "--help=x", "-h=x"] {
        refused(&[other], NO);
    }
}

/// Nobody who reads the help takes the end of one mode for the end of the other.
#[test]
fn the_help_tells_the_two_good_ends_apart() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in [
        "On success the last line is `MATCH`.",
        "On success the last line is `MATCH payout-only`.",
        "a script compares the whole last line",
        "What a server says about its chain is its word",
        "--nonce <NONCE> --bsc-rpc <URL> <BSC_TX_HASH>",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}
