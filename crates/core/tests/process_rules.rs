//! Rules every binary of the workspace follows, checked on the source.
//!
//! A source scan cannot see a dependency's own behaviour or a name built to evade it; review and
//! `cargo deny` cover those.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

const TLS: &str = "crates/core/src/tls.rs";

/// Binaries without a single dependency, so without a TLS client. A binary leaves this list, and
/// installs the provider first, in the change that gives it its first dependency.
const NO_TLS_YET: &[&str] = &["crates/merchant", "crates/verify-evidence"];

/// How every other `main` starts: it installs the provider and does nothing else if that fails.
const START: &str = "let tls = pay_core::tls::install_tls_provider();
    match tls.context(\"TLS provider\").and_then(|()| run(";

#[test]
fn every_main_installs_the_tls_provider_first() {
    let mut mains = 0;
    for (path, src) in common::product_sources() {
        let Some((_, rest)) = src.split_once("fn main()") else {
            continue;
        };
        let package = path.split_once("/src/").unwrap().0;
        if NO_TLS_YET.contains(&package) {
            let manifest = common::root().join(package).join("Cargo.toml");
            let found = common::dependencies(&std::fs::read_to_string(manifest).unwrap());
            assert!(found.is_empty(), "{package} has dependencies: {found:?}");
            continue;
        }
        mains += 1;
        let body = rest.split_once('{').unwrap().1.trim_start();
        assert!(
            body.starts_with(START),
            "{path}: main must start with:\n{START}"
        );
    }
    assert!(mains > 0, "no binary checked");
}

#[test]
fn only_the_tls_module_installs_or_builds_a_provider() {
    for (path, src) in common::product_sources() {
        if path == TLS {
            continue;
        }
        for pattern in [
            "install_default(",
            "builder_with_provider(",
            "with_provider_and_",
            "builder_with_details(",
            "use_preconfigured_tls(",
            "with_protocol_versions(",
            "max_tls_version(",
            "TLS12",
            "crypto::ring",
            "crypto::{",
            "ring::default_provider",
            "CryptoProvider {",
            "dangerous",
            "danger_accept",
            "tls_danger",
            "KeyLog",
            "key_log",
            "native_tls",
        ] {
            assert!(!src.contains(pattern), "{path} uses {pattern}");
        }
    }
}

/// Secrets enter as files (`pay_core::secrets`), so no shipped code reads the environment.
#[test]
fn no_code_reads_the_environment() {
    for (path, src) in common::product_sources() {
        for pattern in [
            "env::var",
            "env::{",
            "env::*",
            "var_os(",
            "dotenv",
            "option_env!",
        ] {
            assert!(!src.contains(pattern), "{path} uses {pattern}");
        }
    }
    for manifest in common::files(&common::root(), &|n| n == "Cargo.toml") {
        let text = std::fs::read_to_string(&manifest).unwrap();
        for (name, spec) in common::dependencies(&text) {
            let features = spec.get("features").and_then(|f| f.as_array());
            let env = features.is_some_and(|f| f.iter().any(|x| x.as_str() == Some("env")));
            assert!(
                !(name.starts_with("clap") && env),
                "{}: clap's env feature is on",
                common::rel(&manifest)
            );
        }
    }
}

/// A crate without this table would escape `unsafe_code`, `unwrap_used` and the other lints.
#[test]
fn every_crate_takes_the_workspace_lints() {
    let crates = common::files(&common::root().join("crates"), &|n| n == "Cargo.toml");
    assert!(!crates.is_empty());
    for path in crates {
        let text = std::fs::read_to_string(&path).unwrap();
        let manifest: toml::Table = text.parse().unwrap();
        let lints = manifest.get("lints").and_then(|l| l.get("workspace"));
        let on = lints.and_then(toml::Value::as_bool) == Some(true);
        assert!(on, "{}: [lints] workspace = true", common::rel(&path));
    }
}

/// `cargo deny` and `cargo audit` read the advisory exceptions from two files.
#[test]
fn both_advisory_lists_hold_the_same_exceptions() {
    let ids = |file: &str| -> Vec<String> {
        let text = std::fs::read_to_string(common::root().join(file)).unwrap();
        let config: toml::Table = text.parse().unwrap();
        let ignore = config["advisories"]["ignore"].as_array().unwrap();
        let id = |e: &toml::Value| e.get("id").unwrap_or(e).as_str().unwrap().to_owned();
        ignore.iter().map(id).collect()
    };
    assert_eq!(ids("deny.toml"), ids(".cargo/audit.toml"));
}
