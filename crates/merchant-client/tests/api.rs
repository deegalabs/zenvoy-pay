//! The wire types of the facilitator's API: what decodes, and what an unknown answer becomes.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use merchant_client::api::{Nonce, VerifyAnswer};

#[test]
fn an_answer_with_an_unknown_tag_is_one_that_serves_nothing() {
    let decode = |text: &str| serde_json::from_str::<VerifyAnswer>(text);
    for text in [
        r#"{"result":"serve-anyway"}"#,
        r#"{"result":"Serve","txid":"a","network":"b"}"#,
    ] {
        assert_eq!(decode(text).unwrap(), VerifyAnswer::Unknown, "{text}");
    }
    let serve = decode(r#"{"result":"serve","txid":"a","network":"b"}"#).unwrap();
    assert!(matches!(serve, VerifyAnswer::Serve { .. }));
    assert_eq!(
        decode(r#"{"result":"already-served"}"#).unwrap(),
        VerifyAnswer::AlreadyServed
    );
    for text in [r#"{"result":"serve"}"#, r#"{"txid":"a"}"#, "[]", ""] {
        assert!(decode(text).is_err(), "{text}");
    }
}

#[test]
fn a_nonce_is_1_to_64_characters_of_the_base64url_alphabet() {
    for good in ["a", "Zx9_abc-123", &"a".repeat(64)] {
        assert!(Nonce::try_from(good.to_owned()).is_ok(), "{good}");
    }
    for bad in ["", "a b", "a=", "a/b", "a\n", "é", &"a".repeat(65)] {
        assert!(Nonce::try_from(bad.to_owned()).is_err(), "{bad:?}");
        let quoted = serde_json::to_string(bad).unwrap();
        assert!(serde_json::from_str::<Nonce>(&quoted).is_err(), "{bad:?}");
    }
}

#[test]
fn a_nonce_does_not_show_in_debug_output() {
    let nonce = Nonce::try_from("Zx9_abc-123".to_owned()).unwrap();
    assert_eq!(format!("{nonce:?}"), "Nonce([redacted])");
}
