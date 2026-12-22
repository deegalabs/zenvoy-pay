//! Network values are written once, in `crates/core/src/params.rs`, and select testnets only.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use pay_core::params::TESTNET;

const PARAMS: &str = "crates/core/src/params.rs";

/// Whether `src` holds the integer literal `id`, in decimal or hexadecimal, with or without a
/// type suffix.
fn has_literal(src: &str, id: u64) -> bool {
    src.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(|token| token.replace('_', "").to_lowercase())
        .any(|token| {
            [id.to_string(), format!("0x{id:x}")].iter().any(|n| {
                token
                    .strip_prefix(n.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['u', 'i']))
            })
        })
}

#[test]
fn the_settlement_chain_id_is_written_only_in_params() {
    let id = TESTNET.settlement.chain_id;
    for (path, src) in common::product_sources() {
        assert_eq!(
            has_literal(&src, id),
            path == PARAMS,
            "chain id literal in {path}"
        );
    }
}

#[test]
fn the_literal_search_reads_suffixes_and_hexadecimal() {
    for yes in ["x(97)", "97u64", "97_u64", "0x61", "=97;"] {
        assert!(has_literal(yes, 97), "{yes}");
    }
    for no in ["970", "0x610", "197", "a97", "1_97"] {
        assert!(!has_literal(no, 97), "{no}");
    }
}

#[test]
fn nothing_selects_a_main_network() {
    for (path, src) in common::product_sources() {
        let lower = src.to_lowercase();
        for pattern in [
            "mainnet",
            "main_network",
            "networktype::main",
            "network::main",
        ] {
            assert!(!lower.contains(pattern), "{path} names {pattern}");
        }
    }
}
