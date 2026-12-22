//! The binary refuses a readable key file, takes no key from the environment and never prints one.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../bsc-settle/tests/node/mod.rs"]
mod node;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bsc_settle::Address;
use node::Node;
use pay_core::params::TESTNET;

const CANARY: &str = "canary-not-a-key";
/// Account 1 of the published anvil mnemonic.
const KEY: &str = "59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
/// No program listens there, so no test leaves this machine.
const URL: &str = "http://127.0.0.1:1/canary-not-a-key";

fn check(args: &[(&str, &Path)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    cmd.arg("check")
        .env("SETTLER_KEY", CANARY)
        .env("SETTLER_KEY_FILE", "/dev/null");
    for (name, path) in args {
        cmd.arg(name).arg(path);
    }
    cmd.output().unwrap()
}

/// Runs `check` with these file contents and modes.
fn check_files(key: (&str, u32), url: (&str, u32)) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, (content, mode): (&str, u32)| -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    };
    let (key, url) = (write("key", key), write("url", url));
    check(&[("--settler-key-file", &key), ("--bsc-rpc-url-file", &url)])
}

/// `check` with these files fails, and prints this line and nothing else: comparing the whole output
/// finds a secret in any form.
fn refused(key: (&str, u32), url: (&str, u32), line: &str) {
    let out = check_files(key, url);
    assert_eq!(text(&out), format!("facilitator: {line}\n"));
    assert!(!out.status.success());
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn both_files_must_be_private() {
    for mode in [0o640, 0o644] {
        let why = format!("the secret file has mode {mode:04o}; it must be 0600 or stricter");
        refused((KEY, mode), (URL, 0o600), &format!("settler key: {why}"));
        refused((KEY, 0o600), (URL, mode), &format!("BSC node URL: {why}"));
    }
}

#[test]
fn the_files_are_decoded_and_nothing_in_them_is_printed() {
    let why = "the settler key must be 64 hexadecimal digits, with or without 0x, and nothing else";
    let line = format!("settlement: settler key: {why}: {why}");
    refused((CANARY, 0o600), (URL, 0o600), &line);
    let why = "the RPC URL must be https, or http to a loopback IP address, without a user name";
    let line = format!("settlement: BSC node: {why}: {why}");
    refused((KEY, 0o600), (CANARY, 0o600), &line);
    let why = "no connection to the node";
    let line = format!("settlement: BSC node: {why}: {why}");
    refused((KEY, 0o600), (URL, 0o600), &line);
}

#[test]
fn a_contract_with_another_token_does_not_start_and_no_secret_is_printed() {
    let node = Node::start();
    let configured = Address::from_bytes(TESTNET.settlement.token.unwrap()).unwrap();
    let other = Address::from_bytes(node::TOKEN).unwrap();
    let why = format!("the configured token is {configured}, but the contract pays in {other}");
    let url = String::from_utf8(node.url().expose().to_vec()).unwrap() + "/" + CANARY;
    refused((KEY, 0o600), (&url, 0o600), &format!("settlement: {why}"));
}

/// The whole output is compared, so nothing else is printed in any form.
#[test]
fn a_start_that_passes_prints_one_line_and_asks_the_deployed_contract() {
    let node = Node::start();
    node.set(|s| s.token = hex::encode(TESTNET.settlement.token.unwrap()));
    let url = String::from_utf8(node.url().expose().to_vec()).unwrap() + "/" + CANARY;
    let out = check_files((KEY, 0o600), (&url, 0o600));
    let contract = Address::from_bytes(TESTNET.settlement.contract.unwrap()).unwrap();
    let line = format!("settlement through eip155:97:{contract}: ok\n");
    assert_eq!(text(&out), line);
    assert!(out.status.success());

    let contract = contract.to_string().to_lowercase();
    let requests = node.state().requests;
    let calls: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "eth_call")
        .map(|r| r["params"][0]["to"].as_str().unwrap().to_lowercase())
        .collect();
    assert_eq!(calls, [contract.as_str(); 3]);
}

#[test]
fn a_key_given_as_the_path_is_not_printed() {
    let key = Path::new(CANARY);
    let out = check(&[("--settler-key-file", key), ("--bsc-rpc-url-file", key)]);
    assert!(!out.status.success());
    assert!(text(&out).contains("settler key"));
    assert!(!text(&out).contains(CANARY));
}

#[test]
fn a_key_in_the_environment_is_not_used() {
    let out = check(&[]);
    assert!(!out.status.success());
    assert!(text(&out).contains("--settler-key-file"));
    assert!(!text(&out).contains(CANARY));
}
