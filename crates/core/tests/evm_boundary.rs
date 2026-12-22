//! Chain code lives in the adapter crates only (ADR-0001). This test reads every manifest of the
//! workspace and fails when another one depends on a crate of a payout chain.
//!
//! It checks direct dependencies: the Zcash crates bring `secp256k1` in transitively for
//! transparent addresses, which is not EVM code.
//!
//! The throwaway probes in `spikes/` are not in the workspace and may use any crate. A product crate that
//! depends on one still fails, on `Cargo.lock`.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

/// The settlement adapters. A new payout chain adds its crate here.
const ADAPTERS: &[&str] = &["crates/bsc-settle/Cargo.toml"];

/// Crate names, compared after `_` is read as `-`.
const EVM_CRATES: &[&str] = &[
    "evm",
    "k256",
    "primitive-types",
    "ruint",
    "tiny-keccak",
    "web3",
];

/// Families with many crates each.
const EVM_PREFIXES: &[&str] = &[
    "alloy",
    "bnb-",
    "coins-",
    "eth-",
    "ethabi",
    "ethaddr",
    "ethash",
    "ethbloom",
    "ethcontract",
    "ether-",
    "ethereum",
    "ethers",
    "ethkey",
    "ethnum",
    "ethrex",
    "ethrpc",
    "ethsign",
    "evm-",
    "foundry",
    "hdwallet",
    "keccak",
    "libsecp256k1",
    "reth",
    "revm",
    "rlp",
    "secp256k1",
    "sha3",
    "solang",
];

fn is_evm(name: &str) -> bool {
    let name = name.replace('_', "-").to_lowercase();
    EVM_CRATES.contains(&name.as_str()) || EVM_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Whether the rule applies to a manifest, given its path from the root of the repository.
fn is_checked(name: &str) -> bool {
    !ADAPTERS.contains(&name) && !name.starts_with("spikes/")
}

fn evm_dependencies(manifest: &str) -> Vec<String> {
    let mut names: Vec<_> = common::dependencies(manifest)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    names.retain(|n| is_evm(n));
    names
}

/// Packages of the repository, adapters aside, that a lock file shows depending on an EVM crate.
fn evm_in_lock(lock: &str) -> Vec<String> {
    let mut packages = common::local_packages(lock);
    packages.retain(|(name, depends)| {
        !ADAPTERS.contains(&format!("crates/{name}/Cargo.toml").as_str())
            && depends.iter().any(|d| is_evm(d))
    });
    packages.into_iter().map(|(name, _)| name).collect()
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
        if is_checked(name) {
            let found = evm_dependencies(&std::fs::read_to_string(path).unwrap());
            assert!(found.is_empty(), "{name} depends on EVM crates: {found:?}");
        }
    }
    // The same rule on the resolved names, which no rename or `[patch]` hides.
    let lock = common::read("Cargo.lock");
    assert!(lock.contains("name = \"facilitator\""));
    assert_eq!(evm_in_lock(&lock), Vec::<String>::new());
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

    for name in [
        "ethbloom",
        "ethsign",
        "coins-bip32",
        "bnb-sdk",
        "evm",
        "evm-core",
        "ether_converter",
        "sha3-asm",
    ] {
        assert!(is_evm(name), "{name}");
    }
    for name in ["etherparse", "ethtool", "evmap", "sha2", "tonic"] {
        assert!(!is_evm(name), "{name}");
    }

    for name in [
        "Cargo.toml",
        "crates/merchant/Cargo.toml",
        "crates/spikes/Cargo.toml",
        "spikes-old/Cargo.toml",
    ] {
        assert!(is_checked(name), "{name}");
    }
    for name in ["crates/bsc-settle/Cargo.toml", "spikes/a/Cargo.toml"] {
        assert!(!is_checked(name), "{name}");
    }

    let package = |name: &str| {
        format!("[[package]]\nname = \"{name}\"\ndependencies = [\"sha2\", \"sha3 0.10.8\"]\n")
    };
    let lock = package("merchant") + &package("bsc-settle");
    assert_eq!(evm_in_lock(&lock), ["merchant"]);
    // A path dependency on a spike puts its package in the lock file, where it is found.
    assert_eq!(evm_in_lock(&package("some-spike")), ["some-spike"]);
}

/// The in-memory settlement chain must not reach a binary that ships.
#[test]
fn only_dev_dependencies_turn_on_the_fake_settlement() {
    let parent = common::root().join("crates/bsc-settle/src/lib.rs");
    let parent = std::fs::read_to_string(parent).unwrap();
    assert!(parent.contains("#[cfg(feature = \"fake\")]\npub mod fake;"));
    // A release that has it anyway, from test targets in the same build, does not compile.
    let guard = "\n#[cfg(all(feature = \"fake\", not(debug_assertions)))]\ncompile_error!(";
    assert!(parent.contains(guard));
    for path in common::files(&common::root(), &|n| n == "Cargo.toml") {
        let mut manifest: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        manifest.remove("dev-dependencies");
        let name = common::rel(&path);
        // The guard looks at the debug assertions, so no profile may set them.
        let profiles = manifest.get("profile").map(toml::Value::to_string);
        assert!(
            !profiles.is_some_and(|p| p.contains("debug-assertions")),
            "{name}"
        );
        // A feature may turn on another one, of the crate or of a dependency.
        let own = manifest.get("features").and_then(toml::Value::as_table);
        for turned_on in own.into_iter().flat_map(toml::Table::values) {
            assert!(!turned_on.to_string().contains("fake"), "{name}");
        }
        for (_, spec) in common::dependencies(&manifest.to_string()) {
            let features = spec.get("features").and_then(toml::Value::as_array);
            let fake = features.is_some_and(|f| f.iter().any(|f| f.as_str() == Some("fake")));
            assert!(!fake, "{name}");
        }
    }
}
