//! The program as an operator runs it: what it writes, and what it never prints.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use facilitator::accounts::{Accounts, Checks};

/// A seed that is easy to find in an output.
const MARKED: &str = "5eedc0de5eedc0de5eedc0de5eedc0de5eedc0de5eedc0de5eedc0de5eedc0de";

fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700)).unwrap();
    dir
}

/// Runs the program with no umask, so that a mode it leaves to the umask shows.
fn run(args: &[&str], at: &Path) -> Output {
    let mut shell = Command::new("sh");
    shell.args(["-c", "umask 0; exec \"$0\" \"$@\""]);
    shell.arg(env!("CARGO_BIN_EXE_bootstrap")).args(args);
    shell.current_dir(at).env_clear().output().unwrap()
}

fn shown(output: &Output) -> String {
    let [out, err] = [&output.stdout, &output.stderr].map(|b| String::from_utf8_lossy(b));
    format!("{out}{err}")
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn put_seed(path: &Path) {
    std::fs::write(path, MARKED).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o600)).unwrap();
}

#[test]
fn a_seed_and_its_keys_are_made_and_not_printed() {
    let dir = folder();
    let made = run(&["seed", "--seed-file", "seed"], dir.path());
    assert!(made.status.success(), "{}", shown(&made));
    let seed = std::fs::read_to_string(dir.path().join("seed")).unwrap();
    assert!(!shown(&made).contains(&seed[..8]));
    let keys = |out: &str| {
        let args = ["keys", "--seed-file", "seed", "--birthday", "4200000"];
        run(&[&args[..], &["--out-dir", out]].concat(), dir.path())
    };
    let first = keys("keys");
    assert!(first.status.success(), "{}", shown(&first));
    for name in ["hosted.ufvk", "evidence.ufvk"] {
        let key = std::fs::read_to_string(dir.path().join("keys").join(name)).unwrap();
        assert!(key.starts_with("uviewtest1"));
        assert!(!shown(&first).contains(&key[10..30]), "{name}");
    }
    assert!(!shown(&first).contains(&seed[..8]));
    assert!(!shown(&first).contains("uview"));
    assert_eq!(shown(&first).matches("check address: utest1").count(), 2);
    // No umask was set, and the modes are still the owner's alone.
    assert_eq!(mode(&dir.path().join("seed")), 0o600);
    assert_eq!(mode(&dir.path().join("keys")), 0o700);
    for name in ["hosted.ufvk", "evidence.ufvk", "birthday"] {
        assert_eq!(mode(&dir.path().join("keys").join(name)), 0o600, "{name}");
    }
    // The proof of a backup: the same seed, the same lines.
    assert_eq!(shown(&keys("again")), shown(&first));
    // Neither file is made twice.
    assert!(!run(&["seed", "--seed-file", "seed"], dir.path())
        .status
        .success());
    assert!(!keys("keys").status.success());
    let after = std::fs::read_to_string(dir.path().join("seed")).unwrap();
    assert!(after == seed);
}

/// The two tools agree on the names, the texts and the check addresses.
#[test]
fn the_service_reads_the_folder_that_the_tool_made() {
    let dir = folder();
    put_seed(&dir.path().join("seed"));
    let args = ["keys", "--seed-file", "seed", "--birthday", "4200000"];
    let made = run(&[&args[..], &["--out-dir", "keys"]].concat(), dir.path());
    assert!(made.status.success(), "{}", shown(&made));
    let shown = shown(&made);
    let after = |label: &str| {
        let line = shown.lines().find_map(|line| line.strip_prefix(label));
        line.unwrap().into()
    };
    let mut checks = Checks {
        hosted: after("hosted check address: "),
        evidence: after("evidence check address: "),
        birthday: "4200000".into(),
    };
    let keys = dir.path().join("keys");
    assert_eq!(
        Accounts::read(&keys, &checks).unwrap().birthday(),
        4_200_000
    );
    std::mem::swap(&mut checks.hosted, &mut checks.evidence);
    assert!(Accounts::read(&keys, &checks).is_err());
}

#[test]
fn a_seed_pasted_in_place_of_a_value_is_refused_and_not_printed() {
    let dir = folder();
    put_seed(&dir.path().join("seed"));
    let keys = ["keys", "--seed-file", "seed", "--out-dir", "keys"];
    let with_birthday = |more: &[&'static str]| [&keys[..], &["--birthday", "1"], more].concat();
    for args in [
        vec![MARKED],
        vec![MARKED, "--seed-file", "x"],
        vec!["help", MARKED],
        vec!["seed", MARKED],
        vec!["seed", "--seed-file", "x", MARKED],
        vec![
            "keys",
            "--seed-file",
            MARKED,
            "--birthday",
            "1",
            "--out-dir",
            "keys",
        ],
        [&keys[..], &["--birthday", MARKED]].concat(),
        with_birthday(&[MARKED]),
        with_birthday(&["--", MARKED]),
    ] {
        let output = run(&args, dir.path());
        assert!(!output.status.success(), "{args:?}");
        assert!(!shown(&output).contains("5eedc0de"), "{}", shown(&output));
        assert!(!dir.path().join("keys").exists());
        assert!(!dir.path().join("x").exists());
    }
}

#[test]
fn a_height_that_is_no_birthday_writes_nothing() {
    let dir = folder();
    put_seed(&dir.path().join("seed"));
    for height in ["0", "", "-1", "+1", "01", "1e6", "4294967296"] {
        let birthday = format!("--birthday={height}");
        let args = [
            "keys",
            "--seed-file",
            "seed",
            "--out-dir",
            "keys",
            &birthday,
        ];
        assert!(!run(&args, dir.path()).status.success(), "{height}");
        assert!(!dir.path().join("keys").exists());
    }
}
