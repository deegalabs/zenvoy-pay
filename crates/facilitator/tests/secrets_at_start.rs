//! The binary refuses a readable key file, takes no key from the environment and never prints one.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const CANARY: &str = "canary-not-a-key";
/// Account 1 of the published anvil mnemonic.
const KEY: &str = "59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const URL: &str = "https://node.example/canary-not-a-key";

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

/// Runs `check` with these file contents and modes, and returns its error. It cannot succeed: the
/// contract has no address yet, and the files are read before that is noticed.
fn refusal(key: (&str, u32), url: (&str, u32)) -> String {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, (content, mode): (&str, u32)| {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    };
    let (key, url) = (write("key", key), write("url", url));
    let out = check(&[("--settler-key-file", &key), ("--bsc-rpc-url-file", &url)]);
    assert!(!out.status.success());
    let text = text(&out);
    for secret in [CANARY, KEY, "node.example"] {
        assert!(!text.contains(secret), "{text}");
    }
    text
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
        let text = refusal((KEY, mode), (URL, 0o600));
        assert!(text.contains("settler key") && text.contains("must be 0600"));
        let text = refusal((KEY, 0o600), (URL, mode));
        assert!(text.contains("BSC node URL") && text.contains("must be 0600"));
    }
}

#[test]
fn the_files_are_decoded_and_nothing_in_them_is_printed() {
    assert!(refusal((CANARY, 0o600), (URL, 0o600)).contains("settler key: "));
    assert!(refusal((KEY, 0o600), (CANARY, 0o600)).contains("BSC node: "));
    let text = refusal((KEY, 0o600), (URL, 0o600));
    assert!(text.contains("no settlement contract is configured"));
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
