//! The hashes that the contract files a payout under, against `spec/vectors/keys.json`.
//! `contracts/test/Settlement.t.sol` checks the same file against the contract.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use bsc_settle::fake::FakeSettlement;
use bsc_settle::{invoice_key, nonce_hash, payment_hash, ChainId};
use pay_core::settlement::Settlement;
use serde_json::Value;

fn text<'a>(vector: &'a Value, field: &str) -> &'a str {
    vector[field].as_str().unwrap()
}

fn word(vector: &Value, field: &str) -> [u8; 32] {
    let mut word = [0; 32];
    let digits = text(vector, field).strip_prefix("0x").unwrap();
    hex::decode_to_slice(digits, &mut word).unwrap();
    word
}

/// Checks everything after the nonce hash.
fn check_keys(vector: &Value) {
    let hash = word(vector, "nonce_hash");
    let chain = ChainId::new(vector["chain_id"].as_u64().unwrap()).unwrap();
    assert_eq!(invoice_key(&hash, chain), word(vector, "invoice_key"));
    let merchant = text(vector, "merchant").parse().unwrap();
    let amount = text(vector, "amount").parse().unwrap();
    let paid = payment_hash(&merchant, amount);
    assert_eq!(paid, word(vector, "payment_hash"));

    let settlement = FakeSettlement::new(chain, merchant, 0);
    assert_eq!(
        settlement.invoice_key(&hash),
        word(vector, "invoice_key"),
        "the trait gives another key"
    );
}

#[test]
fn the_keys_are_those_of_the_shared_vectors() {
    let file: Value =
        serde_json::from_str(include_str!("../../../spec/vectors/keys.json")).unwrap();
    let vectors = file["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 4, "the vector set changed");
    for vector in vectors {
        let hash = nonce_hash(text(vector, "nonce"));
        assert_eq!(hash, word(vector, "nonce_hash"));
        let chain = ChainId::new(vector["chain_id"].as_u64().unwrap()).unwrap();
        let contract = text(vector, "merchant").parse().unwrap();
        let fake = FakeSettlement::new(chain, contract, 0);
        assert_eq!(fake.nonce_hash(text(vector, "nonce")), hash);
        check_keys(vector);
    }
    // A payout made on BSC testnet: its nonce was not kept.
    check_keys(&file["on_chain"]);
}
