//! Network values are written once, in `crates/core/src/params.rs`, and select testnets only.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use pay_core::params::TESTNET;

const PARAMS: &str = "crates/core/src/params.rs";

/// Whether `src` holds the integer literal `id`, in any base, with or without a type suffix.
fn has_literal(src: &str, id: u64) -> bool {
    src.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(|token| token.replace('_', "").to_lowercase())
        .any(|token| {
            let digits = token.split(['u', 'i']).next().unwrap();
            let (digits, base) = match digits.get(..2) {
                Some("0x") => (&digits[2..], 16),
                Some("0o") => (&digits[2..], 8),
                Some("0b") => (&digits[2..], 2),
                _ => (digits, 10),
            };
            u64::from_str_radix(digits, base) == Ok(id)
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
fn the_literal_search_reads_suffixes_and_every_base() {
    for yes in [
        "x(97)",
        "97u64",
        "97_u64",
        "0x61",
        "0x0061u64",
        "0o141",
        "0b110_0001",
        "097",
        "=97;",
    ] {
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
            "networktype::{",
            "network::main",
            "network::{",
            "zcash:main",
        ] {
            assert!(!lower.contains(pattern), "{path} names {pattern}");
        }
        let server = lower.contains("zec.rocks");
        assert!(!server || path == PARAMS, "{path} names a lightwalletd");
    }
}
