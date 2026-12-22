//! Checks `spec/v1.md`: every rule has one row with one owner, and every test named there exists
//! or is marked as planned, never both.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

const OWNERS: &[&str] = &["facilitator", "contract", "merchant proxy"];
const RULES: &[&str] = &[
    "V0", "V1", "V2", "V3", "V4", "V5", "V6", "V7", "V8", "S1", "S2", "S3", "S4", "S5", "F1", "F2",
    "F3", "F4", "F5",
];

/// Names of the tests in the repository that run: comments and ignored tests do not count.
fn tests() -> BTreeSet<String> {
    let root = common::root();
    let mut names = BTreeSet::new();
    for path in common::files(&root.join("crates"), &|n| n.ends_with(".rs")) {
        let (mut test, mut ignored) = (false, false);
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let line = line.trim_start();
            test |= line.starts_with("#[test]") || line.starts_with("#[tokio::test");
            ignored |= line.starts_with("#[ignore");
            let line = line.strip_prefix("async ").unwrap_or(line);
            if let Some(name) = line.strip_prefix("fn ") {
                if test && !ignored {
                    names.insert(name.split('(').next().unwrap().to_owned());
                }
                (test, ignored) = (false, false);
            }
        }
    }
    for path in common::files(&root.join("contracts/test"), &|n| n.ends_with(".t.sol")) {
        for line in std::fs::read_to_string(path).unwrap().lines() {
            if let Some(name) = line.trim_start().strip_prefix("function test") {
                names.insert(format!("test{}", name.split('(').next().unwrap()));
            }
        }
    }
    names
}

/// Text between backticks.
fn quoted(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// A test reference is one or more quoted names, followed by `planned (Mn)` when none exists yet.
fn check_reference(text: &str, tests: &BTreeSet<String>) -> Result<(), String> {
    let names = quoted(text);
    if names.is_empty() {
        return Err(format!("no test named in: {text}"));
    }
    let planned = (1..=6).any(|m| text.contains(&format!("planned (M{m})")));
    for name in names {
        match (planned, tests.contains(name)) {
            (false, false) => return Err(format!("{name} does not exist and is not planned")),
            (true, true) => return Err(format!("{name} exists; remove the planned mark")),
            _ => {}
        }
    }
    Ok(())
}

fn check(spec: &str, tests: &BTreeSet<String>) -> Result<(), String> {
    let mut seen = Vec::new();
    for line in spec.lines() {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if line.starts_with('|') && RULES.contains(&cells[0]) {
            let [rule, _, owner, function, test] = cells[..] else {
                return Err(format!("{}: expected five cells", cells[0]));
            };
            if !OWNERS.contains(&owner) {
                return Err(format!("{rule}: owner {owner:?}"));
            }
            if quoted(function).len() != 1 {
                return Err(format!("{rule}: name one function"));
            }
            if rule == "V8" && !line.contains("**Not met**") {
                return Err("V8 must say that it is not met".to_owned());
            }
            check_reference(test, tests).map_err(|e| format!("{rule}: {e}"))?;
            seen.push(rule.to_owned());
        }
        if let Some((_, names)) = line
            .split_once("- Test: ")
            .or_else(|| line.split_once("- Tests: "))
        {
            check_reference(names, tests)?;
        }
    }
    if seen != RULES {
        return Err(format!("rules in the tables: {seen:?}"));
    }
    Ok(())
}

#[test]
fn every_rule_has_one_owner_and_a_test_that_exists_or_is_planned() {
    let spec = std::fs::read_to_string(common::root().join("spec/v1.md")).unwrap();
    let tests = tests();
    check(&spec, &tests).unwrap();

    // The check itself: each of these changes must be refused.
    let s3 = "nonce_lifetime_covers_the_timeout_and_the_confirmations";
    let v2_row = spec.lines().find(|l| l.starts_with("| V2 |")).unwrap();
    for (from, to) in [
        (v2_row, ""),
        (v2_row, &*format!("{v2_row}\n{v2_row}")),
        (
            "| merchant proxy | `serve::digest`",
            "| facilitator and proxy | `serve::digest`",
        ),
        ("**Not met**", "Met"),
        (s3, "a_test_that_does_not_exist"),
        (s3, &*format!("{s3}` planned (M3) `{s3}")),
    ] {
        assert!(spec.contains(from), "{from}");
        assert!(
            check(&spec.replacen(from, to, 1), &tests).is_err(),
            "{from} -> {to}"
        );
    }
}
