//! Checks `spec/v1.md`: every rule has one row with one owner, and every test named there exists
//! or is marked as planned, never both.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use pay_core::params::TESTNET;

const OWNERS: &[&str] = &["facilitator", "contract", "merchant proxy"];
const RULES: &[&str] = &[
    "V0", "V1", "V2", "V3", "V4", "V5", "V6", "V7", "V8", "S1", "S2", "S3", "S4", "S5", "F1", "F2",
    "F3", "F4", "F5", "F6", "F7", "F8", "F9",
];

/// Names of the tests in a Rust source that run. Comments and ignored tests do not count.
fn rust_tests(src: &str) -> Vec<String> {
    let (mut names, mut attributes, mut comment) = (Vec::new(), String::new(), false);
    for line in src.lines().map(str::trim) {
        // An attribute may take several lines.
        let open = attributes.matches('[').count() > attributes.matches(']').count();
        comment |= line.starts_with("/*");
        if comment {
            comment = !line.contains("*/");
        } else if open || line.starts_with("#[") {
            attributes.push_str(line);
        } else if !line.is_empty() && !line.starts_with("//") {
            let has = |a: &str| attributes.contains(a);
            let test = has("#[test]") || has("#[tokio::test");
            let off = has("#[ignore") || has("#[cfg(any())") || has("#[cfg_attr(") && has("ignore");
            if let (Some((before, rest)), true, false) = (line.split_once("fn "), test, off) {
                let qualifiers = ["pub", "pub(crate)", "pub(super)", "async"];
                if before.split_whitespace().all(|w| qualifiers.contains(&w)) {
                    names.push(rest.split('(').next().unwrap().to_owned());
                }
            }
            attributes.clear();
        }
    }
    names
}

fn tests() -> BTreeSet<String> {
    let root = common::root();
    let mut names = BTreeSet::new();
    for path in common::files(&root.join("crates"), &|n| n.ends_with(".rs")) {
        names.extend(rust_tests(&std::fs::read_to_string(path).unwrap()));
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

/// Whether a table cell looks like the id of a rule: V, S or F and a number.
fn is_rule_id(cell: &str) -> bool {
    let number = cell.strip_prefix(['V', 'S', 'F']).unwrap_or_default();
    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
}

/// Text between backticks.
fn quoted(text: &str) -> Vec<&str> {
    let quoted = text.split('`').skip(1).step_by(2);
    quoted.filter(|q| !q.trim().is_empty()).collect()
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
    for line in spec.lines().map(str::trim) {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if line.starts_with('|') && is_rule_id(cells[0]) {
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
    // Every parameter says which test holds it, or which rule will.
    let parameters = spec
        .split_once("## 2. Parameters")
        .ok_or("no parameters")?
        .1;
    let parameters = parameters.split("\n## ").next().unwrap_or_default();
    for section in parameters.split("\n### ").skip(1) {
        let mut lines = section.lines();
        let held = |l: &str| {
            ["- Test: ", "- Tests: ", "- Implemented with rule "]
                .iter()
                .any(|p| l.starts_with(p))
        };
        let title = lines.next().unwrap_or_default();
        if !lines.any(held) {
            return Err(format!("{title}: no test"));
        }
    }
    for (name, height) in [
        ("E", TESTNET.payment_deadline(0)),
        ("L", TESTNET.nonce_lifetime(0)),
    ] {
        let row = spec
            .lines()
            .find(|l| l.starts_with('|') && l.contains(&format!(" {name} | `")));
        if !row.is_some_and(|r| r.ends_with(&format!("| `i + {height}` |"))) {
            return Err(format!("{name} is not i + {height}"));
        }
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
        (v2_row, &*format!("{v2_row}\n  {v2_row}")),
        (
            v2_row,
            &*format!("{v2_row}\n{}", v2_row.replace("V2", "F6")),
        ),
        ("`serve::digest`", "``"),
        ("- Test: `every_402", "- See `every_402"),
        ("`i + 132`", "`i + 133`"),
        ("`i + 152`", "`i + 153`"),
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

#[test]
fn only_a_test_that_runs_counts() {
    for src in [
        "#[test]\nfn a() {}",
        "/// Text.\n#[tokio::test]\nasync fn a() {}",
        "#[tokio::test(\n    start_paused = true\n)]\nasync fn a() {}",
        "#[test]\n#[should_panic(expected = \"ignore cfg\")]\nfn a() {}",
        "#[cfg(unix)]\n#[test]\npub(crate) fn a() {}",
    ] {
        assert_eq!(rust_tests(src), ["a"], "{src}");
    }
    for src in [
        "fn a() {}",
        "// #[test]\nfn a() {}",
        "/*\n#[test]\nfn a() {}\n*/",
        "#[test] #[ignore]\nfn a() {}",
        "#[test]\n#[cfg_attr(all(), ignore)]\nfn a() {}",
        "#[cfg(any())]\n#[test]\nfn a() {}",
        "#[test]\nmod x {\nfn a() {}",
    ] {
        assert!(rust_tests(src).is_empty(), "{src}");
    }
}
