//! Chain code lives in the adapter crates only (ADR-0001). This test reads every manifest of the
//! workspace and fails when another one depends on a crate of a payout chain.
//!
//! It checks direct dependencies: the Zcash crates bring `secp256k1` in transitively for
//! transparent addresses, which is not EVM code.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

/// The settlement adapters. A new payout chain adds its crate here.
const ADAPTERS: &[&str] = &["crates/bsc-settle/Cargo.toml"];

/// Crate names, compared after `_` is read as `-`.
const EVM_CRATES: &[&str] = &[
    "ethnum",
    "evm",
    "k256",
    "libsecp256k1",
    "primitive-types",
    "rlp",
    "ruint",
    "sha3",
    "tiny-keccak",
    "web3",
];

/// Families with many crates each.
const EVM_PREFIXES: &[&str] = &[
    "alloy",
    "eth-",
    "ethabi",
    "ethereum",
    "ethers",
    "foundry",
    "keccak",
    "reth",
    "revm",
    "secp256k1",
];

fn is_evm(name: &str) -> bool {
    let name = name.replace('_', "-").to_lowercase();
    EVM_CRATES.contains(&name.as_str()) || EVM_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn evm_dependencies(manifest: &str) -> Vec<String> {
    let mut names: Vec<_> = common::dependencies(manifest)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    names.retain(|n| is_evm(n));
    names
}

#[test]
fn chain_crates_appear_only_in_the_adapters() {
    let manifests = common::files(&common::root(), &|n| n == "Cargo.toml");
    let names: Vec<_> = manifests.iter().map(|p| common::rel(p)).collect();
    let others = ["Cargo.toml", "crates/facilitator/Cargo.toml"];
    for expected in ADAPTERS.iter().chain(&others) {
        assert!(names.iter().any(|n| n == expected), "{expected} not read");
    }
    for (path, name) in manifests.iter().zip(&names) {
        if !ADAPTERS.contains(&name.as_str()) {
            let found = evm_dependencies(&std::fs::read_to_string(path).unwrap());
            assert!(found.is_empty(), "{name} depends on EVM crates: {found:?}");
        }
    }
}

#[test]
fn the_check_sees_every_way_to_declare_a_dependency() {
    for manifest in [
        "[dependencies]\nalloy = \"2\"",
        "[dependencies.alloy-primitives]\nversion = \"1\"",
        "[dependencies]\nhash = { package = \"sha3\", version = \"0.10\" }",
        "[dev-dependencies]\nsecp256k1 = \"0.33\"",
        "[build-dependencies]\nethers-core = \"2\"",
        "[workspace.dependencies]\ntiny_keccak = \"2\"",
        "[target.'cfg(unix)'.dependencies]\nk256 = \"0.13\"",
    ] {
        assert_eq!(evm_dependencies(manifest).len(), 1, "{manifest}");
    }
    assert!(evm_dependencies("[dependencies]\nsha2 = \"0.10\"").is_empty());
}
