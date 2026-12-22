//! The binary refuses a readable key file, takes no key from the environment and never prints one.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const CANARY: &str = "canary-not-a-key";

fn check(key: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    cmd.arg("check")
        .env("SETTLER_KEY", CANARY)
        .env("SETTLER_KEY_FILE", "/dev/null");
    if let Some(path) = key {
        cmd.arg("--settler-key-file").arg(path);
    }
    cmd.output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn a_key_file_must_be_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settler.key");
    std::fs::write(&path, CANARY).unwrap();
    for (mode, accepted) in [(0o600, true), (0o640, false), (0o644, false)] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let out = check(Some(&path));
        assert_eq!(out.status.success(), accepted, "{mode:o}: {}", text(&out));
        assert_eq!(text(&out).contains("must be 0600"), !accepted);
        assert!(!text(&out).contains(CANARY));
    }
}

#[test]
fn a_key_given_as_the_path_is_not_printed() {
    let out = check(Some(Path::new(CANARY)));
    assert!(!out.status.success());
    assert!(text(&out).contains("settler key"));
    assert!(!text(&out).contains(CANARY));
}

#[test]
fn a_key_in_the_environment_is_not_used() {
    let out = check(None);
    assert!(!out.status.success());
    assert!(text(&out).contains("--settler-key-file"));
    assert!(!text(&out).contains(CANARY));
}
