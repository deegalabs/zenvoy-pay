//! The wire types of the facilitator's API: what each side writes, what decodes, and what an
//! answer nobody knows becomes.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use merchant_client::api::{
    Amount, Challenge, Digest, Extra, InvoiceAnswer, InvoiceRequest, MemoBinding, Nonce, Reason,
    Txid, VerifyAnswer, VerifyRequest, INVOICES, KEY_ID, MAC, PREFIX, REQUEST_ID, TIMESTAMP,
    VERIFY,
};
use serde_json::{json, Value};

const SPEC: &str = include_str!("../../../spec/v1.md");

fn nonce(text: &str) -> Nonce {
    Nonce::try_from(text.to_owned()).unwrap()
}

fn amount(text: &str) -> Amount {
    Amount::try_from(text.to_owned()).unwrap()
}

fn challenge() -> Challenge {
    Challenge {
        scheme: "exact".to_owned(),
        network: "zcash:testnet".to_owned(),
        asset: "ZEC".to_owned(),
        amount: amount("100000"),
        pay_to: "utest1example".to_owned(),
        max_timeout_seconds: 300,
        extra: Extra {
            memo_binding: MemoBinding {
                version: 1,
                nonce: nonce("AAECAwQFBgcICQoLDA0ODw"),
            },
        },
    }
}

fn challenge_json() -> Value {
    json!({
        "scheme": "exact",
        "network": "zcash:testnet",
        "asset": "ZEC",
        "amount": "100000",
        "payTo": "utest1example",
        "maxTimeoutSeconds": 300,
        "extra": { "memoBinding": { "version": 1, "nonce": "AAECAwQFBgcICQoLDA0ODw" } }
    })
}

#[test]
fn the_names_of_the_api_are_those_of_the_spec() {
    for name in [KEY_ID, TIMESTAMP, REQUEST_ID, MAC] {
        assert!(name.starts_with(PREFIX), "{name}");
        assert!(SPEC.contains(&format!("`{name}`")), "{name}");
    }
    for call in [INVOICES, VERIFY] {
        assert!(SPEC.contains(&format!("`POST {call}`")), "{call}");
    }
    for reason in Reason::ALL {
        assert!(SPEC.contains(&format!("`{}`", reason.name())), "{reason:?}");
    }
    for result in ["serve", "not-yet", "already-served", "refused"] {
        assert!(SPEC.contains(&format!("`{result}`")), "{result}");
    }
}

#[test]
fn each_body_of_the_api_is_written_as_the_spec_shows_it() {
    let digest = Digest::from([0xab; 32]);
    let hex = "ab".repeat(32);
    let request = InvoiceRequest {
        request_digest: digest,
        amount: amount("100000"),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({ "request_digest": hex, "amount": "100000" })
    );

    let answer = InvoiceAnswer {
        challenge: challenge(),
        closes_at_ms: 1_800_000_300_000,
        server_time_ms: 1_800_000_000_000,
    };
    assert_eq!(
        serde_json::to_value(&answer).unwrap(),
        json!({
            "challenge": challenge_json(),
            "closes_at_ms": 1_800_000_300_000_u64,
            "server_time_ms": 1_800_000_000_000_u64
        })
    );

    let txid = Txid::try_from("cd".repeat(32)).unwrap();
    let verify = VerifyRequest {
        nonce: nonce("AAECAwQFBgcICQoLDA0ODw"),
        txid: Some(txid.clone()),
        request_digest: digest,
    };
    assert_eq!(
        serde_json::to_value(&verify).unwrap(),
        json!({ "nonce": "AAECAwQFBgcICQoLDA0ODw", "txid": "cd".repeat(32), "request_digest": hex })
    );
    let without = VerifyRequest {
        txid: None,
        ..verify
    };
    assert_eq!(
        serde_json::to_value(&without).unwrap(),
        json!({ "nonce": "AAECAwQFBgcICQoLDA0ODw", "request_digest": hex })
    );

    let answers = [
        (
            VerifyAnswer::Serve {
                txid,
                network: "zcash:testnet".to_owned(),
            },
            json!({ "result": "serve", "txid": "cd".repeat(32), "network": "zcash:testnet" }),
        ),
        (
            VerifyAnswer::NotYet {
                challenge: challenge(),
            },
            json!({ "result": "not-yet", "challenge": challenge_json() }),
        ),
        (
            VerifyAnswer::AlreadyServed,
            json!({ "result": "already-served" }),
        ),
        (
            VerifyAnswer::Refused {
                reason: Reason::AnotherRequest,
            },
            json!({ "result": "refused", "reason": "another-request" }),
        ),
    ];
    for (answer, text) in answers {
        assert_eq!(serde_json::to_value(&answer).unwrap(), text);
        assert_eq!(
            serde_json::from_value::<VerifyAnswer>(text).unwrap(),
            answer
        );
    }
}

#[test]
fn an_answer_with_an_unknown_tag_is_one_that_serves_nothing() {
    let decode = |text: &str| serde_json::from_str::<VerifyAnswer>(text);
    for text in [
        r#"{"result":"serve-anyway"}"#,
        r#"{"result":"Serve","txid":"a","network":"b"}"#,
        r#"{"result":"SERVE"}"#,
        r#"{"result":" serve"}"#,
    ] {
        assert_eq!(decode(text).unwrap(), VerifyAnswer::Unknown, "{text}");
    }
    let txid = "cd".repeat(32);
    let serve = decode(&format!(
        r#"{{"result":"serve","txid":"{txid}","network":"zcash:testnet"}}"#
    ));
    assert!(matches!(serve.unwrap(), VerifyAnswer::Serve { .. }));
    for text in [
        r#"{"result":"serve"}"#,
        r#"{"result":"serve","txid":"a","network":"b"}"#,
        r#"{"txid":"a"}"#,
        r#"{"result":["serve"]}"#,
        "[]",
        "",
    ] {
        assert!(decode(text).is_err(), "{text}");
    }
}

#[test]
fn a_reason_nobody_knows_is_still_a_refusal() {
    let decode = |text: &str| serde_json::from_str::<VerifyAnswer>(text).unwrap();
    assert_eq!(
        decode(r#"{"result":"refused","reason":"a-reason-of-next-year"}"#),
        VerifyAnswer::Refused {
            reason: Reason::Unknown
        }
    );
    for reason in Reason::ALL {
        let text = format!(r#"{{"result":"refused","reason":"{}"}}"#, reason.name());
        assert_eq!(decode(&text), VerifyAnswer::Refused { reason: *reason });
        assert_eq!(
            serde_json::to_value(reason).unwrap(),
            Value::from(reason.name())
        );
    }
    assert!(!Reason::ALL.contains(&Reason::Unknown));
    let mut names: Vec<_> = Reason::ALL.iter().map(|r| r.name()).collect();
    names.dedup();
    assert_eq!(names.len(), Reason::ALL.len());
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
    assert_eq!(nonce("Zx9_abc-123").as_str(), "Zx9_abc-123");
}

#[test]
fn an_amount_is_a_whole_number_of_zatoshis_written_in_one_way() {
    for (good, value) in [
        ("1", 1),
        ("100000", 100_000),
        ("18446744073709551615", u64::MAX),
    ] {
        assert_eq!(amount(good).zatoshis(), value);
        assert_eq!(serde_json::to_value(amount(good)).unwrap(), json!(good));
        assert_eq!(Amount::try_from(value).unwrap(), amount(good));
    }
    for bad in [
        "",
        "0",
        "00",
        "01",
        "+1",
        "-1",
        "1.0",
        "1e3",
        " 1",
        "1 ",
        "0x10",
        "١",
        "18446744073709551616",
    ] {
        assert!(Amount::try_from(bad.to_owned()).is_err(), "{bad:?}");
        let quoted = serde_json::to_string(bad).unwrap();
        assert!(serde_json::from_str::<Amount>(&quoted).is_err(), "{bad:?}");
    }
    assert!(Amount::try_from(0_u64).is_err());
    // A number is not an amount: a reader that takes JSON numbers as floats would change it.
    assert!(serde_json::from_str::<Amount>("100000").is_err());
}

#[test]
fn a_digest_and_a_transaction_id_are_64_lower_case_hex_characters() {
    let hex = "0123456789abcdef".repeat(4);
    let digest: Digest = serde_json::from_value(json!(hex)).unwrap();
    assert_eq!(hex::encode(digest.bytes()), hex);
    assert_eq!(serde_json::to_value(digest).unwrap(), json!(hex));
    assert_eq!(Txid::try_from(hex.clone()).unwrap().as_str(), hex);

    let upper = hex.to_uppercase();
    let short = &hex[..62];
    let long = format!("{hex}00");
    let other = format!("{}g", &hex[..63]);
    let spaced = format!(" {}", &hex[..63]);
    for bad in [
        "",
        upper.as_str(),
        short,
        long.as_str(),
        other.as_str(),
        spaced.as_str(),
    ] {
        let quoted = serde_json::to_string(bad).unwrap();
        assert!(serde_json::from_str::<Digest>(&quoted).is_err(), "{bad:?}");
        assert!(serde_json::from_str::<Txid>(&quoted).is_err(), "{bad:?}");
        assert!(Txid::try_from(bad.to_owned()).is_err(), "{bad:?}");
    }
}

#[test]
fn a_body_with_a_field_nobody_asked_for_is_refused() {
    let hex = "ab".repeat(32);
    let invoice = json!({ "request_digest": hex, "amount": "1" });
    assert!(serde_json::from_value::<InvoiceRequest>(invoice.clone()).is_ok());
    let verify = json!({ "nonce": "abc", "request_digest": hex });
    assert!(serde_json::from_value::<VerifyRequest>(verify.clone()).is_ok());

    let with = |mut body: Value, field: &str| {
        body[field] = json!("x");
        body
    };
    assert!(serde_json::from_value::<InvoiceRequest>(with(invoice, "pay_to")).is_err());
    assert!(serde_json::from_value::<VerifyRequest>(with(verify, "amount")).is_err());
    assert!(serde_json::from_value::<Challenge>(with(challenge_json(), "payee")).is_err());

    let mut second = challenge_json();
    second["extra"]["memoBinding"]["version"] = json!(2);
    let decoded: Challenge = serde_json::from_value(second).unwrap();
    assert_eq!(decoded.extra.memo_binding.version, 2);
}

#[test]
fn what_names_a_payment_or_a_request_is_not_printed() {
    let request = VerifyRequest {
        nonce: nonce("AAECAwQFBgcICQoLDA0ODw"),
        txid: Some(Txid::try_from("cd".repeat(32)).unwrap()),
        request_digest: Digest::from([0xab; 32]),
    };
    let invoice = InvoiceRequest {
        request_digest: Digest::from([0xab; 32]),
        amount: amount("100000"),
    };
    let answer = InvoiceAnswer {
        challenge: challenge(),
        closes_at_ms: 2,
        server_time_ms: 1,
    };
    let printed = format!(
        "{request:?} {invoice:?} {answer:?} {:?} {:?}",
        VerifyAnswer::NotYet {
            challenge: challenge()
        },
        VerifyAnswer::Serve {
            txid: Txid::try_from("cd".repeat(32)).unwrap(),
            network: "zcash:testnet".to_owned()
        }
    );
    for secret in ["AAECAwQFBgcICQoLDA0ODw", &"ab".repeat(32), &"cd".repeat(32)] {
        assert!(!printed.contains(secret), "{printed}");
    }
    assert!(printed.contains("100000"), "{printed}");
}
