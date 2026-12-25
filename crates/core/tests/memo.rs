//! The memo of a payment follows `spec/v1.md` section 2.3 and the vectors that the pay page reads too.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use pay_core::memo::{for_nonce, nonce_of, pays};
use serde_json::Value;

/// The length of the memo field of a shielded output.
const FIELD: usize = 512;

fn vectors() -> Value {
    serde_json::from_str(&common::read("spec/vectors/memo.json")).unwrap()
}

fn texts(list: &Value) -> Vec<String> {
    let list = list.as_array().unwrap().iter();
    let texts: Vec<_> = list.map(|t| t.as_str().unwrap().to_owned()).collect();
    assert!(!texts.is_empty());
    texts
}

/// The memo as an output carries it: filled up with zero bytes.
fn padded(memo: &str) -> Vec<u8> {
    let mut field = memo.as_bytes().to_vec();
    field.resize(FIELD, 0);
    field
}

#[test]
fn the_memo_of_a_nonce_follows_the_vectors() {
    let file = vectors();
    for row in file["accepted"].as_array().unwrap() {
        let (nonce, memo) = (row["nonce"].as_str().unwrap(), row["memo"].as_str());
        assert_eq!(for_nonce(nonce).as_deref(), memo);
        let memo = memo.unwrap();
        for field in [memo.as_bytes().to_vec(), padded(memo)] {
            assert_eq!(nonce_of(&field), Some(nonce));
            assert!(pays(&field, nonce));
        }
    }
    for nonce in texts(&file["refused_nonces"]) {
        assert_eq!(for_nonce(&nonce), None, "{nonce:?}");
        // No memo pays a nonce that is none, the one made of its own text included.
        assert!(!pays(&padded(&format!("x402:v1:nonce={nonce}")), &nonce));
    }
}

#[test]
fn a_memo_of_another_form_pays_no_invoice() {
    let refused = &vectors()["refused_memos"];
    let nonce = refused["nonce"].as_str().unwrap();
    assert!(pays(&padded(&for_nonce(nonce).unwrap()), nonce));
    for memo in texts(&refused["memos"]) {
        assert!(!pays(memo.as_bytes(), nonce), "{memo:?}");
        assert!(!pays(&padded(&memo), nonce), "{memo:?}");
    }
    // The empty memo of the protocol, no bytes, and bytes that are no text.
    let mut no_memo = vec![0xf6];
    no_memo.resize(FIELD, 0);
    for bytes in [no_memo, Vec::new(), vec![0; FIELD], vec![0xff; FIELD]] {
        assert_eq!(nonce_of(&bytes), None);
    }
}
