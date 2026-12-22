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
        // A build script runs on the build host and ships nothing.
        let Some((package, _)) = path.split_once("/src/") else {
            assert!(path.ends_with("/build.rs"), "{path}: a main outside src");
            continue;
        };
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

/// Names by which rustls, reqwest and tonic replace the provider, weaken what a client checks, or
/// write session keys to a file. Each is a part of the longer names, so a renamed method of the
/// same family is found too.
const TLS_NAMES: &[&str] = &[
    "install_default",
    "builder_with_provider",
    "with_provider_and_",
    "builder_with_details",
    "preconfigured",
    "with_protocol_versions",
    "tls_version",
    "TLS12",
    "TLSv1_2",
    "TLS_1_2",
    "crypto::ring",
    "crypto::{",
    "ring::default_provider",
    "CryptoProvider {",
    "danger",
    "with_custom_certificate_verifier",
    "ServerCertVerifier",
    "root_cert",
    "tls_certs",
    "tls_backend",
    "tls_built_in",
    "KeyLog",
    "key_log",
    "keylog",
    "native_tls",
    "kx_groups",
];

fn tls_names_in(src: &str) -> Vec<&'static str> {
    let found = TLS_NAMES.iter().copied();
    found.filter(|name| src.contains(name)).collect()
}

#[test]
fn only_the_tls_module_installs_or_builds_a_provider() {
    for (path, src) in common::product_sources() {
        let found = tls_names_in(&src);
        assert!(found.is_empty() || path == TLS, "{path} uses {found:?}");
    }
}

#[test]
fn the_tls_check_sees_each_way_to_change_a_client() {
    for line in [
        "provider.map(CryptoProvider::install_default)",
        "builder.use_preconfigured_tls(config)",
        "builder.tls_backend_preconfigured(config)",
        "builder.tls_backend_native()",
        "builder.use_native_tls()",
        "builder.min_tls_version(v)",
        "builder.tls_version_max(v)",
        "builder.tls_sslkeylogfile(true)",
        "endpoint.use_key_log()",
        "builder.danger_accept_invalid_certs(true)",
        "builder.tls_danger_accept_invalid_hostnames(true)",
        "config.dangerous().set_certificate_verifier(v)",
        "builder.add_root_certificate(cert)",
        "builder.tls_certs_only(certs)",
        "provider.kx_groups.clear()",
    ] {
        assert!(!tls_names_in(line).is_empty(), "{line}");
    }
    let plain = "reqwest::Client::builder().timeout(deadline).no_proxy().build()";
    assert!(tls_names_in(plain).is_empty());
}

/// The way `src` reads an environment variable, if it does. Program arguments, and what cargo sets
/// at build time, are not the environment.
fn environment_read(src: &str) -> Option<&'static str> {
    let fixed = [
        "env::var",
        "env::*",
        "env::set_var",
        "env::{self as ",
        "var_os(",
        "option_env!",
        "dotenv",
        "from_env(",
        "from_env::",
        "from_env_lossy(",
        "default_env(",
        "envy::",
        "Environment::default(",
        "Environment::with_",
        "/environ\"",
    ];
    if let Some(found) = fixed.into_iter().find(|p| src.contains(p)) {
        return Some(found);
    }
    let renamed = |before: &str| before.trim_end().ends_with([':', '{', ',']);
    if src
        .match_indices("env as ")
        .any(|(at, _)| renamed(&src[..at]))
    {
        return Some("env as");
    }
    let group = |rest: &str| {
        let names = rest.split(';').next().unwrap();
        let mut words = names.split(|c: char| !c.is_alphanumeric() && c != '_');
        words.any(|w| ["var", "vars", "var_os", "vars_os"].contains(&w))
    };
    if src.split("env::{").skip(1).any(group) {
        return Some("env::{var}");
    }
    let of_cargo = |rest: &str| rest.starts_with("\"CARGO_") || rest.starts_with("\"OUT_DIR\"");
    let compiled_in = src.split("env!(").skip(1).any(|rest| !of_cargo(rest));
    compiled_in.then_some("env!(")
}

/// Whether a manifest turns on a feature called `env`. For any crate, because a member may take
/// clap under another name.
fn env_feature(manifest: &str) -> bool {
    let of_dependency = common::dependencies(manifest).iter().any(|(_, spec)| {
        let features = spec.get("features").and_then(|f| f.as_array());
        features.is_some_and(|f| f.iter().any(|x| x.as_str() == Some("env")))
    });
    let table: toml::Table = manifest.parse().unwrap();
    let features = table.get("features").map(ToString::to_string);
    of_dependency || features.is_some_and(|f| f.contains("/env\""))
}

/// Secrets enter as files (`pay_core::secrets`), so no shipped code reads the environment.
#[test]
fn no_code_reads_the_environment() {
    for (path, src) in common::product_sources() {
        assert_eq!(environment_read(&src), None, "{path}");
    }
    for manifest in common::files(&common::root(), &|n| n == "Cargo.toml") {
        let text = std::fs::read_to_string(&manifest).unwrap();
        let name = common::rel(&manifest);
        assert!(!env_feature(&text), "{name}: an `env` feature is on");
    }
}

#[test]
fn the_environment_search_leaves_other_code_alone() {
    for yes in [
        "std::env::var(\"K\")",
        "use std::env::{self, var};",
        "use std::env as e;",
        "use std::{fs, env as e};",
        "use std::{\n    env as e,\n};",
        "use std::env::{self as e};",
        "use std::env::{consts::{ARCH}, var};",
        "use std::env::*;",
        "std::env::set_var(k, v)",
        "var_os(k)",
        "option_env!(\"KEY\")",
        "dotenv::dotenv()",
        "EnvFilter::from_env(k)",
        "EnvFilter::builder().try_from_env()",
        "EnvFilter::builder().from_env_lossy()",
        "envy::from_env::<Config>()",
        "envy::prefixed(k)",
        "Environment::with_prefix(k)",
        "env!(\"KEY\")",
        "EnvFilter::from_default_env()",
        "\"/proc/self/environ\"",
    ] {
        assert!(environment_read(yes).is_some(), "{yes}");
    }
    for no in [
        "std::env::args()",
        "use std::{env, fs};",
        "use std::env::{args, consts};",
        "env!(\"CARGO_PKG_VERSION\")",
        "env!(\"OUT_DIR\")",
        "use crate::wire::{envelope, Header};",
        "format!(\"{envelope}\")",
        "use crate::my_env as e;",
        "Payment::try_from_envelope(e)",
        "Environment::Test",
        "minijinja::Environment::new()",
        "// use the env as given",
        "use std::{env::{args}, marker::PhantomInvariant};",
        "route(\"/environment\")",
    ] {
        assert_eq!(environment_read(no), None, "{no}");
    }
    for yes in [
        "[dependencies]\ncli = { workspace = true, features = [\"env\"] }",
        "[features]\nx = [\"clap/env\"]",
        "[features]\nx = [\"clap?/env\"]",
    ] {
        assert!(env_feature(yes), "{yes}");
    }
    assert!(!env_feature(
        "[features]\nx = [\"tracing-subscriber/env-filter\"]"
    ));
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

/// Whether `src` allows a lint that `[workspace.lints.clippy]` denies, or their whole group.
fn turns_a_lint_off(src: &str) -> bool {
    let manifest: toml::Table = common::read("Cargo.toml").parse().unwrap();
    let denied = manifest["workspace"]["lints"]["clippy"].as_table().unwrap();
    ["allow(", "expect(", "warn("].iter().any(|attribute| {
        src.split(attribute).skip(1).any(|rest| {
            let named = rest.split(')').next().unwrap().split(',').map(str::trim);
            named
                .filter_map(|l| l.strip_prefix("clippy::"))
                .any(|l| l == "restriction" || denied.contains_key(l))
        })
    })
}

/// The lints themselves: the table is whole, every local package is one the test above reads, and
/// no shipped code turns one of them off.
#[test]
fn the_workspace_lints_cannot_be_left_out() {
    let workspace = &common::read("Cargo.toml").parse::<toml::Table>().unwrap()["workspace"];
    let expected: toml::Table = r#"
        rust = { unsafe_code = "forbid" }
        [clippy]
        unwrap_used = "deny"
        expect_used = "deny"
        panic = "deny"
        todo = "deny"
        unimplemented = "deny"
        dbg_macro = "deny"
    "#
    .parse()
    .unwrap();
    for (group, lints) in expected {
        for (lint, level) in lints.as_table().unwrap() {
            let set = workspace["lints"].get(&group).and_then(|g| g.get(lint));
            assert_eq!(set, Some(level), "{group}::{lint}");
        }
    }

    let manifests = common::files(&common::root().join("crates"), &|n| n == "Cargo.toml");
    let mut read: Vec<_> = manifests
        .iter()
        .map(|p| {
            let manifest: toml::Table = std::fs::read_to_string(p).unwrap().parse().unwrap();
            manifest["package"]["name"].as_str().unwrap().to_owned()
        })
        .collect();
    let mut locked: Vec<_> = common::local_packages(&common::read("Cargo.lock"))
        .into_iter()
        .map(|p| p.0)
        .collect();
    read.sort();
    locked.sort();
    assert_eq!(locked, read, "a local package lies outside crates/");

    for (path, src) in common::product_sources() {
        assert!(!turns_a_lint_off(&src), "{path} turns a workspace lint off");
    }

    for yes in [
        "#![allow(clippy::unwrap_used)]",
        "#[allow(dead_code,\n clippy::panic)]",
        "#[expect(clippy::todo)]",
        "#[allow(clippy::restriction)]",
    ] {
        assert!(turns_a_lint_off(yes), "{yes}");
    }
    for no in [
        "#[allow(clippy::too_many_arguments)]",
        "#[expect(clippy::result_large_err)]",
        "#![allow(clippy::all)]",
    ] {
        assert!(!turns_a_lint_off(no), "{no}");
    }

    let module = "#[cfg(test)]\n#[allow(clippy::unwrap_used)]\nmod tests {\n    a\n}\nfn b() {}";
    assert_eq!(common::product_part(module), "fn b() {}");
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

    // Nothing else in audit.toml, such as a severity threshold, may hide an advisory.
    let text = std::fs::read_to_string(common::root().join(".cargo/audit.toml")).unwrap();
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(config.len(), 1);
    assert_eq!(config["advisories"].as_table().unwrap().len(), 1);
}

#[test]
fn code_in_a_module_called_tests_or_target_is_read() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["target", "src/target", "src/tests"] {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("x.rs"), "").unwrap();
    }
    std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    let found = common::files(dir.path(), &|n| n.ends_with(".rs"));
    let found: Vec<_> = found
        .iter()
        .map(|p| p.strip_prefix(dir.path()).unwrap().to_str().unwrap())
        .collect();
    assert_eq!(found, ["src/target/x.rs", "src/tests/x.rs"]);
}
